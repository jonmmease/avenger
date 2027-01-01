//! Inline `GROUP BY` level-of-detail (LOD) modifiers in aggregate calls.
//!
//! Each aggregate call with an inline `GROUP BY` modifier (`GROUP BY ()`, `GROUP BY a, b`,
//! `GROUP BY ALL`, or `GROUP BY ALL EXCEPT (b)`) is hoisted during expression planning into a
//! scoped [`LodFrame`] on [`Pass`] and replaced in the expression tree by a typed placeholder
//! (`$__lod_<id>`). Hoisting avoids identity collisions with base-grain aggregates (e.g.
//! `AVG(x) - AVG(x GROUP BY ())`), defers mark-channel key and scope resolution until
//! [`Pass::lift`] knows every channel key, and keeps `HAVING MAX`/`HAVING MIN` windows scoped to
//! the coarser grain.

use std::{collections::HashMap, sync::Arc};

use avenger_sql_syntax::{ast, ast::AstNode, SyntaxKind, TextRange};
use datafusion::{
    arrow::datatypes::Field,
    common::{
        tree_node::{Transformed, TreeNode, TreeNodeRecursion},
        Column, JoinType, NullEquality, Result,
    },
    logical_expr::{
        expr::Placeholder, utils::find_window_exprs, Expr, ExprSchemable, LogicalPlan,
        LogicalPlanBuilder,
    },
};

use super::{
    expr::{unparen, Scope},
    lifting,
    rows::{self, Qualifiers},
    Pass,
};

/// Prefix for synthetic placeholders standing in for hoisted inline-`GROUP BY` aggregates.
pub(crate) const LOD_PLACEHOLDER_PREFIX: &str = "$__lod_";

/// Sentinel mark-window name used for `HAVING MAX`/`HAVING MIN` inside an inline-`GROUP BY`
/// aggregate until its target grain `G'` is resolved.
pub(crate) const LOD_HAVING: &str = "__lod_having";

/// Unresolved inline `GROUP BY` specification parsed from [`ast::CallGroupBy`].
#[derive(Clone, Debug)]
pub(crate) enum LodSpec {
    /// `GROUP BY ()`
    GrandTotal,
    /// `GROUP BY ALL`
    All,
    /// `GROUP BY k1, k2, ...`
    Keys(Vec<LodKey>),
    /// `GROUP BY ALL EXCEPT (k1, k2, ...)`
    AllExcept(Vec<LodKey>),
}

/// One key item inside an inline `GROUP BY` or `GROUP BY ALL EXCEPT (...)`.
#[derive(Clone, Debug)]
pub(crate) struct LodKey {
    pub range: TextRange,
    /// Display text from the AST for diagnostics.
    pub text: String,
    /// Single identifier name (quoted or unquoted), if the unparenthesized AST is a 1-segment path.
    pub single_ident: Option<String>,
    /// Lowercase text ONLY if the unparenthesized AST is a single UNQUOTED `WORD` identifier
    /// matching `panel`, `position`, or `series` (so backticked `` `position` `` has `None` and
    /// always resolves as a column, never a mark scope).
    pub unquoted_scope: Option<String>,
    /// Planned expression in row scope (or `None` when deferred as a mark-scope candidate).
    pub expr: Option<Expr>,
}

/// Resolved target grain relative to the enclosing grouping key slice `G`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ResolvedGrain {
    /// Identical to enclosing base grain `G` (zero join overhead).
    Base,
    /// Strict subset of `G` (sorted, deduplicated indices into `G`).
    Coarser(Vec<usize>),
}

/// One hoisted inline-`GROUP BY` aggregate collected during expression planning.
#[derive(Clone, Debug)]
pub(crate) struct LodAggregate {
    pub placeholder_id: String,
    /// Always a pure `Expr::AggregateFunction(...)` (may contain `LOD_HAVING` windows in `params.filter`).
    pub agg_expr: Expr,
    pub spec: LodSpec,
    /// Range of the `CallGroupBy` AST node (for diagnostics & stage printing).
    pub clause_range: TextRange,
    pub resolved: Option<ResolvedGrain>,
}

/// Scoped collector frame on [`Pass`].
#[derive(Clone, Debug, Default)]
pub(crate) struct LodFrame {
    pub lods: Vec<LodAggregate>,
    /// Enclosing `PipeAggregate` group aliases & exprs (available to both pipe items and mark
    /// channels so aliased keys like `GROUP BY DATE_TRUNC(ts, MONTH) AS month` resolve by name
    /// without spurious "Unrecognized name: month" errors).
    pub outer_group_names: Vec<String>,
    pub outer_group_exprs: Vec<Expr>,
    pub outer_group_cols: Vec<super::Column>,
    /// True when the enclosing `PipeAggregate` evaluates repeated components per panel (leaving
    /// `outer_group_exprs` empty for the ungrouped per-panel aggregate).
    pub repeated_panels: bool,
}

/// Whether `expr` is a hoisted inline-`GROUP BY` placeholder (`$__lod_*`).
pub(crate) fn is_placeholder(expr: &Expr) -> bool {
    matches!(expr, Expr::Placeholder(p) if p.id.starts_with(LOD_PLACEHOLDER_PREFIX))
}

/// Whether `expr` contains any hoisted inline-`GROUP BY` placeholder (`$__lod_*`).
pub(crate) fn has_placeholder(expr: &Expr) -> bool {
    let mut found = false;
    let _ = expr.apply(|node| {
        if is_placeholder(node) {
            found = true;
            return Ok(TreeNodeRecursion::Stop);
        }
        Ok(TreeNodeRecursion::Continue)
    });
    found
}

/// Replaces every `$__lod_*` placeholder in `expr` that appears in `map`.
pub(crate) fn substitute_placeholders(expr: Expr, map: &HashMap<String, Expr>) -> Result<Expr> {
    if map.is_empty() {
        return Ok(expr);
    }
    expr.transform_up(|node| match &node {
        Expr::Placeholder(p) => match map.get(&p.id) {
            Some(replacement) => Ok(Transformed::yes(replacement.clone())),
            None => Ok(Transformed::no(node)),
        },
        _ => Ok(Transformed::no(node)),
    })
    .map(|t| t.data)
}

/// Patches any [`LOD_HAVING`] sentinel window partition in `expr` to `partition`.
pub(crate) fn patch_lod_having(expr: Expr, partition: &[Expr]) -> Result<Expr> {
    expr.transform_up(|mut node| match &mut node {
        Expr::WindowFunction(window) if lifting::is_window_named(window, LOD_HAVING) => {
            window.params.partition_by = partition.to_vec();
            Ok(Transformed::yes(node))
        }
        _ => Ok(Transformed::no(node)),
    })
    .map(|t| t.data)
}

/// Returns `true` if `spec` contains an unquoted mark scope name (`panel`, `position`, `series`).
pub(crate) fn spec_uses_scope(spec: &LodSpec) -> bool {
    match spec {
        LodSpec::GrandTotal | LodSpec::All => false,
        LodSpec::Keys(keys) | LodSpec::AllExcept(keys) => {
            keys.iter().any(|k| k.unquoted_scope.is_some())
        }
    }
}

/// Returns the normalized, deduplicated, sorted subset indices for `indices` relative to `total`.
pub(crate) fn resolve_grain_indices(mut indices: Vec<usize>, total: usize) -> ResolvedGrain {
    indices.sort_unstable();
    indices.dedup();
    if indices.len() == total {
        ResolvedGrain::Base
    } else {
        ResolvedGrain::Coarser(indices)
    }
}

/// Builds coarser-grain sibling `Aggregate` plans over `shared_input` and joins each onto
/// `base_plan` (leaving `base_plan` on the left so its leading group columns stay aligned at
/// `0..base_groups.len()`). Returns the joined plan and a map from `$__lod_*` placeholder id to
/// the joined output column expression.
pub(crate) fn join_coarser(
    mut plan: LogicalPlan,
    shared_input: LogicalPlan,
    base_groups: &[Expr],
    base_group_cols: &[Column],
    lods: &[LodAggregate],
    qualifiers: &mut Qualifiers,
) -> Result<(LogicalPlan, HashMap<String, Expr>)> {
    // Group coarser aggregates by canonical sorted index list, preserving deterministic order.
    let mut by_grain: Vec<(Vec<usize>, Vec<&LodAggregate>)> = Vec::new();
    for lod in lods {
        let Some(ResolvedGrain::Coarser(indices)) = &lod.resolved else {
            continue;
        };
        if let Some((_, bucket)) = by_grain.iter_mut().find(|(k, _)| k == indices) {
            bucket.push(lod);
        } else {
            by_grain.push((indices.clone(), vec![lod]));
        }
    }

    let mut map = HashMap::new();
    for (indices, group_lods) in by_grain {
        let raw_grain_groups: Vec<Expr> = indices.iter().map(|&i| base_groups[i].clone()).collect();
        // Deduplicate identical patched aggregate expressions within this grain.
        let mut grain_aggs: Vec<Expr> = Vec::new();
        let mut slots: Vec<(&str, usize)> = Vec::with_capacity(group_lods.len());
        for lod in group_lods {
            let patched = patch_lod_having(lod.agg_expr.clone(), &raw_grain_groups)?;
            let slot = match grain_aggs.iter().position(|existing| existing == &patched) {
                Some(idx) => idx,
                None => {
                    let idx = grain_aggs.len();
                    grain_aggs.push(patched);
                    idx
                }
            };
            slots.push((lod.placeholder_id.as_str(), slot));
        }

        let mut grain_plan = shared_input.clone();
        let windows = find_window_exprs(&grain_aggs);
        if !windows.is_empty() {
            grain_plan = LogicalPlanBuilder::window_plan(grain_plan, windows.clone())?;
            grain_aggs = grain_aggs
                .into_iter()
                .map(|agg| rows::rebase(agg, &windows))
                .collect::<Result<Vec<_>>>()?;
        }

        let grain_group_exprs: Vec<Expr> = raw_grain_groups
            .iter()
            .enumerate()
            .map(|(k, e)| e.clone().alias(format!("__lod_g_{k}")))
            .collect();
        let aliased_aggs: Vec<Expr> = grain_aggs
            .into_iter()
            .enumerate()
            .map(|(j, a)| a.alias(format!("__lod_v_{j}")))
            .collect();

        let alias = qualifiers.fresh("__lod");
        let coarser = LogicalPlanBuilder::from(grain_plan)
            .aggregate(grain_group_exprs, aliased_aggs)?
            .alias(alias.clone())?
            .build()?;

        plan = if indices.is_empty() {
            LogicalPlanBuilder::from(plan)
                .cross_join(coarser)?
                .build()?
        } else {
            let left: Vec<Column> = indices
                .iter()
                .map(|&i| base_group_cols[i].clone())
                .collect();
            let right: Vec<Column> = (0..indices.len())
                .map(|k| Column::new(Some(alias.clone()), format!("__lod_g_{k}")))
                .collect();
            LogicalPlanBuilder::from(plan)
                .join_detailed(
                    coarser,
                    JoinType::Left,
                    (left, right),
                    None,
                    NullEquality::NullEqualsNull,
                )?
                .build()?
        };

        for (placeholder_id, slot) in slots {
            map.insert(
                placeholder_id.to_string(),
                Expr::Column(Column::new(Some(alias.clone()), format!("__lod_v_{slot}"))),
            );
        }
    }

    Ok((plan, map))
}

fn collapsed(node: &ast::Expr) -> String {
    node.syntax()
        .text()
        .to_string()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

impl Pass<'_> {
    pub(super) fn begin_lod(
        &mut self,
        outer_group_names: Vec<String>,
        outer_group_exprs: Vec<Expr>,
        outer_group_cols: Vec<super::Column>,
        repeated_panels: bool,
    ) -> Option<LodFrame> {
        self.lod_frame.replace(LodFrame {
            lods: Vec::new(),
            outer_group_names,
            outer_group_exprs,
            outer_group_cols,
            repeated_panels,
        })
    }

    pub(super) fn begin_mark_lod_with(
        &mut self,
        panel_names: Vec<String>,
        panel_exprs: Vec<Expr>,
        panel_cols: Vec<super::Column>,
    ) -> Option<LodFrame> {
        let repeated_panels = self.lod_frame.as_ref().is_some_and(|f| f.repeated_panels);
        self.lod_frame.replace(LodFrame {
            lods: Vec::new(),
            outer_group_names: panel_names,
            outer_group_exprs: panel_exprs,
            outer_group_cols: panel_cols,
            repeated_panels,
        })
    }

    /// Checks whether an inline `GROUP BY` modifier is valid in the active LOD frame.
    pub(super) fn check_lod_allowed(&mut self, range: TextRange, scope: Scope) -> bool {
        let Some(frame) = &self.lod_frame else {
            self.error(
                range,
                "GROUP BY in arguments is not supported in this context",
            );
            return false;
        };
        if frame.repeated_panels {
            self.error(
                range,
                "Inline GROUP BY in aggregate calls is not supported alongside repeated components",
            );
            return false;
        }
        if scope.raster_cell {
            self.error(
                range,
                "GROUP BY in arguments is not supported inside rasterize",
            );
            return false;
        }
        true
    }

    pub(super) fn end_lod(&mut self, saved: Option<LodFrame>) -> Vec<LodAggregate> {
        std::mem::replace(&mut self.lod_frame, saved)
            .map(|frame| frame.lods)
            .unwrap_or_default()
    }

    pub(super) fn suspend_lod(&mut self) -> Option<LodFrame> {
        self.lod_frame.take()
    }

    pub(super) fn restore_lod(&mut self, saved: Option<LodFrame>) {
        self.lod_frame = saved;
    }

    /// Parses an inline `GROUP BY` clause into an unresolved [`LodSpec`].
    pub(super) fn parse_lod_spec(
        &mut self,
        clause: &ast::CallGroupBy,
        scope: Scope,
    ) -> Option<LodSpec> {
        if clause.all_kw().is_some() {
            if let Some(except) = clause.call_group_by_except() {
                let mut keys = Vec::new();
                let mut ok = true;
                for key_ast in except.keys() {
                    match self.parse_lod_key(&key_ast, scope) {
                        Some(key) => keys.push(key),
                        None => ok = false,
                    }
                }
                if !ok || keys.is_empty() {
                    return None;
                }
                Some(LodSpec::AllExcept(keys))
            } else {
                Some(LodSpec::All)
            }
        } else if clause.l_paren().is_some()
            && clause.r_paren().is_some()
            && clause.keys().next().is_none()
        {
            Some(LodSpec::GrandTotal)
        } else {
            let mut keys = Vec::new();
            let mut ok = true;
            for key_ast in clause.keys() {
                match self.parse_lod_key(&key_ast, scope) {
                    Some(key) => keys.push(key),
                    None => ok = false,
                }
            }
            if !ok || keys.is_empty() {
                return None;
            }
            Some(LodSpec::Keys(keys))
        }
    }

    fn parse_lod_key(&mut self, key_ast: &ast::Expr, scope: Scope) -> Option<LodKey> {
        let range = key_ast.syntax().text_range();
        let text = collapsed(key_ast);
        let unwrapped = unparen(key_ast.clone());
        if let Some(ast::Expr::Literal(literal)) = &unwrapped {
            if literal.kind() == Some(ast::LiteralKind::Int) {
                self.error(range, "GROUP BY ordinal not allowed in aggregate call");
                return None;
            }
        }
        let (single_ident, unquoted_scope) = match &unwrapped {
            Some(ast::Expr::PathExpr(path_expr)) => {
                if let Some(path) = path_expr.path() {
                    let names = path.names();
                    if let Some(names) = names.filter(|n| n.len() == 1) {
                        let name = names[0].clone();
                        let unquoted = path.name_refs().next().and_then(|seg| {
                            let tok = seg.syntax().first_token()?;
                            if tok.kind() == SyntaxKind::WORD {
                                let lower = name.to_ascii_lowercase();
                                matches!(lower.as_str(), "panel" | "position" | "series")
                                    .then_some(lower)
                            } else {
                                None
                            }
                        });
                        (Some(name), unquoted)
                    } else {
                        (None, None)
                    }
                } else {
                    (None, None)
                }
            }
            _ => (None, None),
        };

        let expr = if scope.marked && unquoted_scope.is_some() {
            None
        } else if let Some(name) = &single_ident {
            let outer = self.lod_frame.as_ref().and_then(|frame| {
                let idx = frame
                    .outer_group_names
                    .iter()
                    .position(|g| g.eq_ignore_ascii_case(name))?;
                Some((
                    frame.outer_group_exprs.get(idx)?.clone(),
                    frame.outer_group_cols.get(idx).cloned(),
                ))
            });
            match outer {
                Some((outer_expr, outer_col)) => {
                    if let Some(col) = outer_col {
                        self.use_name(range, super::Definition::Column(col));
                    }
                    Some(outer_expr)
                }
                None => {
                    let key_scope = Scope {
                        clause: "GROUP BY",
                        aggregates: false,
                        windows: scope.marked,
                        marked: scope.marked,
                        ..scope
                    };
                    Some(self.expr(key_ast, key_scope)?)
                }
            }
        } else {
            let key_scope = Scope {
                clause: "GROUP BY",
                aggregates: false,
                windows: scope.marked,
                marked: scope.marked,
                ..scope
            };
            Some(self.expr(key_ast, key_scope)?)
        };

        Some(LodKey {
            range,
            text,
            single_ident,
            unquoted_scope,
            expr,
        })
    }

    /// Hoists every `Expr::AggregateFunction` in `expr` into the active [`LodFrame`], replacing
    /// each with a typed `$__lod_<id>` placeholder.
    pub(super) fn hoist_lod_expr(
        &mut self,
        expr: Expr,
        spec: LodSpec,
        clause_range: TextRange,
        scope: Scope,
    ) -> Option<Expr> {
        self.hoist_lod_expr_with(expr, spec, clause_range, None, scope)
    }

    pub(super) fn hoist_resolved_lod_expr(
        &mut self,
        expr: Expr,
        spec: LodSpec,
        clause_range: TextRange,
        resolved: ResolvedGrain,
        scope: Scope,
    ) -> Option<Expr> {
        self.hoist_lod_expr_with(expr, spec, clause_range, Some(resolved), scope)
    }

    fn hoist_lod_expr_with(
        &mut self,
        expr: Expr,
        spec: LodSpec,
        clause_range: TextRange,
        resolved: Option<ResolvedGrain>,
        scope: Scope,
    ) -> Option<Expr> {
        if !self.check_lod_allowed(clause_range, scope) {
            return None;
        }
        let schema = scope.schema?;
        let mut failed = None;
        let rewritten = expr.transform_down(|node| match node {
            Expr::AggregateFunction(af) => {
                let af_expr = Expr::AggregateFunction(af);
                let field = match af_expr.to_field(schema) {
                    Ok((_, field)) => field,
                    Err(err) => {
                        failed = Some(err);
                        return Ok(Transformed::no(af_expr));
                    }
                };
                let id = self.next_lod_id;
                self.next_lod_id += 1;
                let placeholder_id = format!("{LOD_PLACEHOLDER_PREFIX}{id}");
                let placeholder_field = Arc::new(
                    Field::new(&placeholder_id, field.data_type().clone(), true)
                        .with_metadata(field.metadata().clone()),
                );
                self.lod_frame
                    .as_mut()
                    .expect("checked lod_frame")
                    .lods
                    .push(LodAggregate {
                        placeholder_id: placeholder_id.clone(),
                        agg_expr: af_expr,
                        spec: spec.clone(),
                        clause_range,
                        resolved: resolved.clone(),
                    });
                Ok(Transformed::new(
                    Expr::Placeholder(Placeholder::new_with_field(
                        placeholder_id,
                        Some(placeholder_field),
                    )),
                    true,
                    TreeNodeRecursion::Jump,
                ))
            }
            other => Ok(Transformed::no(other)),
        });
        if let Some(err) = failed {
            self.datafusion_error(clause_range, err);
            return None;
        }
        match rewritten {
            Ok(t) => Some(t.data),
            Err(err) => {
                self.datafusion_error(clause_range, err);
                None
            }
        }
    }

    /// Resolves `spec` against a pipe `|> AGGREGATE`'s grouping keys.
    pub(super) fn resolve_spec_against(
        &mut self,
        spec: &LodSpec,
        group_names: &[String],
        group_exprs: &[Expr],
    ) -> Option<ResolvedGrain> {
        let match_key = |pass: &mut Self, key: &LodKey| -> Option<usize> {
            if let Some(name) = &key.single_ident {
                if let Some(idx) = group_names
                    .iter()
                    .position(|g| g.eq_ignore_ascii_case(name))
                {
                    return Some(idx);
                }
            }
            if let Some(expr) = &key.expr {
                if let Some(idx) = group_exprs.iter().position(|g| g == expr) {
                    return Some(idx);
                }
            }
            pass.error(
                key.range,
                format!(
                    "GROUP BY key `{}` is not in the enclosing GROUP BY",
                    key.text
                ),
            );
            None
        };

        let indices = match spec {
            LodSpec::GrandTotal => Vec::new(),
            LodSpec::All => (0..group_exprs.len()).collect(),
            LodSpec::Keys(keys) => {
                let mut matched = Vec::new();
                let mut ok = true;
                for key in keys {
                    match match_key(self, key) {
                        Some(idx) => matched.push(idx),
                        None => ok = false,
                    }
                }
                if !ok {
                    return None;
                }
                matched
            }
            LodSpec::AllExcept(keys) => {
                let mut excluded = Vec::new();
                let mut ok = true;
                for key in keys {
                    match match_key(self, key) {
                        Some(idx) => excluded.push(idx),
                        None => ok = false,
                    }
                }
                if !ok {
                    return None;
                }
                (0..group_exprs.len())
                    .filter(|i| !excluded.contains(i))
                    .collect()
            }
        };
        Some(resolve_grain_indices(indices, group_exprs.len()))
    }

    /// Resolves `lod`'s target grain against a pipe `|> AGGREGATE`'s grouping keys.
    pub(super) fn resolve_pipe_grain(
        &mut self,
        lod: &mut LodAggregate,
        group_names: &[String],
        group_exprs: &[Expr],
    ) -> bool {
        if lod.resolved.is_some() {
            return true;
        }
        let Some(resolved) = self.resolve_spec_against(&lod.spec, group_names, group_exprs) else {
            return false;
        };
        lod.resolved = Some(resolved);
        true
    }
}
