//! Shared context discovery for inline `GROUP BY` level-of-detail (LOD) modifiers in
//! completion and hover.

use std::collections::HashSet;

use avenger_sql::library::{is_mark_channel, Family, FunctionKind};
use avenger_sql_syntax::{
    ast::{self, AstNode},
    SyntaxKind, SyntaxNode,
};

use crate::{collapse, hover::callee, quote, Document};

/// Mark position and series channel names matching `avenger-sql/src/analysis/lifting.rs`.
const POSITIONS: &[&str] = &["x", "y", "x2", "y2", "theta", "radius", "theta2", "radius2"];
const SERIES: &[&str] = &["color", "fill", "stroke", "stroke_dasharray", "pattern"];
const SCOPES: &[&str] = &["panel", "position", "series"];

/// One candidate grouping key visible to an inline `GROUP BY` clause.
#[derive(Clone, Debug)]
pub(crate) struct LodContextKey {
    pub label: String,
    pub insert: String,
    pub detail: Option<String>,
}

/// Valid keys and resolved mark-scope grains for an inline `GROUP BY` clause.
#[derive(Clone, Debug)]
pub(crate) struct LodContext {
    pub in_mark_channel: bool,
    pub keys: Vec<LodContextKey>,
    pub panel_keys: Vec<String>,
    pub position_keys: Vec<String>,
    pub series_keys: Vec<String>,
    pub colliding_scopes: HashSet<String>,
}

impl LodContext {
    /// Concrete grain description for an allowlist scope (`GROUP BY panel|position|series`).
    pub(crate) fn allowlist_keys(&self, scope: &str) -> Vec<String> {
        let mut out = self.panel_keys.clone();
        match scope {
            "position" => push_unique(&mut out, &self.position_keys),
            "series" => push_unique(&mut out, &self.series_keys),
            _ => {}
        }
        out
    }

    /// Concrete excluded keys for a denylist scope (`GROUP BY ALL EXCEPT (panel|position|series)`).
    pub(crate) fn excluded_keys(&self, scope: &str) -> Vec<String> {
        match scope {
            "panel" => self.panel_keys.clone(),
            "position" => self
                .position_keys
                .iter()
                .filter(|k| !contains_ci(&self.panel_keys, k))
                .cloned()
                .collect(),
            "series" => self
                .series_keys
                .iter()
                .filter(|k| !contains_ci(&self.panel_keys, k))
                .cloned()
                .collect(),
            _ => Vec::new(),
        }
    }

    pub(crate) fn scope_detail(&self, scope: &str, except: bool) -> String {
        if except {
            let keys = self.excluded_keys(scope);
            let label = match scope {
                "panel" => "exclude panel keys",
                "position" => "exclude mark position keys",
                _ => "exclude mark series keys",
            };
            format_key_summary(label, &keys)
        } else {
            let keys = self.allowlist_keys(scope);
            let label = match scope {
                "panel" if keys.is_empty() => return "grand total ()".to_string(),
                "panel" => "panel grain",
                "position" => "panel + position keys",
                _ => "panel + series keys",
            };
            format_key_summary(label, &keys)
        }
    }
}

fn format_key_summary(label: &str, keys: &[String]) -> String {
    if keys.is_empty() {
        format!("{label} ()")
    } else {
        format!("{label} ({})", keys.join(", "))
    }
}

fn contains_ci(list: &[String], needle: &str) -> bool {
    list.iter().any(|item| item.eq_ignore_ascii_case(needle))
}

fn push_unique(target: &mut Vec<String>, items: &[String]) {
    for item in items {
        if !contains_ci(target, item) {
            target.push(item.clone());
        }
    }
}

fn is_scope_name(name: &str) -> bool {
    SCOPES.iter().any(|s| s.eq_ignore_ascii_case(name))
}

fn unparen(mut expr: ast::Expr) -> ast::Expr {
    while let ast::Expr::ParenExpr(paren) = &expr {
        match paren.expr() {
            Some(inner) => expr = inner,
            None => break,
        }
    }
    expr
}

fn single_ident(expr: &ast::Expr) -> Option<String> {
    let ast::Expr::PathExpr(path_expr) = unparen(expr.clone()) else {
        return None;
    };
    let path = path_expr.path()?;
    let names = path.names()?;
    if names.len() == 1 {
        Some(names[0].clone())
    } else {
        None
    }
}

fn expr_label(expr: &ast::Expr) -> String {
    single_ident(expr).unwrap_or_else(|| collapse(&expr.syntax().text().to_string()))
}

fn contains_aggregate_or_late_window(doc: &Document, expr: &ast::Expr) -> bool {
    expr.syntax().descendants().any(|node| {
        if let Some(call) = ast::CallExpr::cast(node.clone()) {
            let is_agg = callee(call.syntax()).is_some_and(|name| name.eq_ignore_ascii_case("AGG"))
                || doc
                    .called(call.syntax())
                    .is_some_and(|c| c.function.kind == FunctionKind::Aggregate);
            if is_agg {
                return true;
            }
            if let Some(over) = call.over_clause() {
                let text = over.syntax().text().to_string().to_ascii_lowercase();
                if text.contains("position") || text.contains("series") {
                    return true;
                }
            }
        }
        false
    })
}

fn is_literal_or_marker(expr: &ast::Expr) -> bool {
    match unparen(expr.clone()) {
        ast::Expr::Literal(_) => true,
        ast::Expr::CallExpr(call) => callee(call.syntax())
            .is_some_and(|name| matches!(name.to_ascii_lowercase().as_str(), "value" | "datum")),
        _ => false,
    }
}

fn unwrap_channel_value(param: &str, expr: ast::Expr) -> Option<ast::Expr> {
    let expr = unparen(expr);
    if let ast::Expr::CallExpr(call) = &expr {
        if callee(call.syntax()).is_some_and(|name| name.eq_ignore_ascii_case(param)) {
            let first = call.arg_list()?.arguments().find_map(|arg| match arg {
                ast::Argument::Arg(a) => a.expr(),
                _ => None,
            })?;
            return Some(first);
        }
    }
    Some(expr)
}

fn filter_outer_by_mark_group_by(
    outer: &[(String, Option<String>)],
    gb: &ast::CallGroupBy,
) -> Vec<String> {
    let matches_any = |candidates: &[String], label: &str, raw: Option<&str>| {
        contains_ci(candidates, label) || raw.is_some_and(|r| contains_ci(candidates, r))
    };
    if gb.all_kw().is_some() {
        if let Some(except) = gb.call_group_by_except() {
            let excluded: Vec<String> = except.keys().map(|k| expr_label(&k)).collect();
            outer
                .iter()
                .filter(|(label, raw)| !matches_any(&excluded, label, raw.as_deref()))
                .map(|(label, _)| label.clone())
                .collect()
        } else {
            outer.iter().map(|(label, _)| label.clone()).collect()
        }
    } else if gb.l_paren().is_some() && gb.r_paren().is_some() && gb.keys().next().is_none() {
        Vec::new()
    } else {
        let selected: Vec<String> = gb.keys().map(|k| expr_label(&k)).collect();
        outer
            .iter()
            .filter(|(label, raw)| matches_any(&selected, label, raw.as_deref()))
            .map(|(label, _)| label.clone())
            .collect()
    }
}

/// Computes the valid grouping keys and mark scopes visible to `call_group_by`.
pub(crate) fn context_for(doc: &Document, call_group_by: &ast::CallGroupBy) -> Option<LodContext> {
    let arg_list = call_group_by.syntax().parent()?;
    let owning_call = arg_list.parent()?;
    let mut enclosing_mark: Option<ast::CallExpr> = None;
    let mut pipe_agg: Option<ast::PipeAggregate> = None;
    for ancestor in owning_call.parent()?.ancestors() {
        if ancestor.kind() == SyntaxKind::QUERY {
            break;
        }
        if enclosing_mark.is_none() && ancestor.kind() == SyntaxKind::CALL_EXPR {
            if let Some(called) = doc.called(&ancestor) {
                if called.function.family == Family::Mark {
                    enclosing_mark = ast::CallExpr::cast(ancestor.clone());
                }
            }
        }
        if let Some(agg) = ast::PipeAggregate::cast(ancestor) {
            pipe_agg = Some(agg);
            break;
        }
    }
    let pipe_agg = pipe_agg?;
    let model = doc.model();
    let op_scope = model
        .operators
        .iter()
        .rfind(|scope| scope.range == pipe_agg.syntax().text_range());

    let mut outer_keys: Vec<(String, Option<String>, Option<String>)> = Vec::new();
    if let Some(group_by) = pipe_agg.group_by() {
        for item in group_by.grouping_items() {
            let ast::GroupingItem::GroupItem(group_item) = item else {
                continue;
            };
            let expr = group_item.expr();
            let raw_label = expr.as_ref().map(expr_label);
            let label = group_item
                .alias()
                .and_then(|a| a.name())
                .and_then(|n| n.text())
                .or_else(|| raw_label.clone());
            let Some(label) = label else {
                continue;
            };
            let ty = op_scope.and_then(|scope| {
                scope
                    .output
                    .iter()
                    .chain(scope.input.iter())
                    .find(|col| col.name.eq_ignore_ascii_case(&label))
                    .and_then(|col| col.ty.as_ref())
                    .map(avenger_sql::types::field_name)
            });
            if !outer_keys
                .iter()
                .any(|(existing, _, _)| existing.eq_ignore_ascii_case(&label))
            {
                outer_keys.push((label, raw_label, ty));
            }
        }
    }

    let Some(mark_call) = enclosing_mark else {
        let keys = outer_keys
            .into_iter()
            .map(|(label, _, detail)| LodContextKey {
                insert: quote(&label),
                label,
                detail,
            })
            .collect();
        return Some(LodContext {
            in_mark_channel: false,
            keys,
            panel_keys: Vec::new(),
            position_keys: Vec::new(),
            series_keys: Vec::new(),
            colliding_scopes: HashSet::new(),
        });
    };

    let outer_pairs: Vec<(String, Option<String>)> = outer_keys
        .iter()
        .map(|(name, raw, _)| (name.clone(), raw.clone()))
        .collect();
    let mark_arg_list = mark_call.arg_list();
    let panel_keys = match mark_arg_list.as_ref().and_then(|l| l.call_group_by()) {
        Some(mark_gb) => filter_outer_by_mark_group_by(&outer_pairs, &mark_gb),
        None => outer_keys.iter().map(|(name, _, _)| name.clone()).collect(),
    };

    let mut raw_keys: Vec<(String, Option<String>)> = outer_keys
        .into_iter()
        .filter(|(name, _, _)| contains_ci(&panel_keys, name))
        .map(|(name, _, ty)| (name, ty))
        .collect();
    let mut position_keys = Vec::new();
    let mut series_keys = Vec::new();

    if let (Some(mark_fn), Some(list)) = (
        doc.called(mark_call.syntax()).map(|c| c.function),
        mark_arg_list,
    ) {
        let mut positional = 0usize;
        for arg in list.arguments() {
            let (param, expr) = match arg {
                ast::Argument::Arg(a) => {
                    let param = mark_fn.positional_param(positional);
                    positional += 1;
                    (param, a.expr())
                }
                ast::Argument::NamedArg(a) => {
                    let param = a.name_ref().and_then(|n| n.text());
                    (param, a.expr())
                }
                _ => continue,
            };
            let (Some(param), Some(expr)) = (param, expr) else {
                continue;
            };
            let lower = param.to_ascii_lowercase();
            if lower == "detail" {
                if let ast::Expr::ArrayExpr(array) = unparen(expr) {
                    for elem in array.exprs() {
                        if is_literal_or_marker(&elem)
                            || contains_aggregate_or_late_window(doc, &elem)
                        {
                            continue;
                        }
                        let label = expr_label(&elem);
                        if !contains_ci(&series_keys, &label) {
                            series_keys.push(label.clone());
                        }
                        if !raw_keys
                            .iter()
                            .any(|(existing, _)| existing.eq_ignore_ascii_case(&label))
                        {
                            raw_keys.push((label, None));
                        }
                    }
                }
                continue;
            }
            if !is_mark_channel(&mark_fn.name, &param) {
                continue;
            }
            let Some(value) = unwrap_channel_value(&param, expr) else {
                continue;
            };
            if is_literal_or_marker(&value) || contains_aggregate_or_late_window(doc, &value) {
                continue;
            }
            let label = expr_label(&value);
            if POSITIONS.contains(&lower.as_str()) {
                if !contains_ci(&position_keys, &label) {
                    position_keys.push(label.clone());
                }
            } else if SERIES.contains(&lower.as_str()) && !contains_ci(&series_keys, &label) {
                series_keys.push(label.clone());
            }
            if !raw_keys
                .iter()
                .any(|(existing, _)| existing.eq_ignore_ascii_case(&label))
            {
                let detail = single_ident(&value).and_then(|col_name| {
                    op_scope.and_then(|scope| {
                        scope
                            .input
                            .iter()
                            .find(|col| col.name.eq_ignore_ascii_case(&col_name))
                            .and_then(|col| col.ty.as_ref())
                            .map(avenger_sql::types::field_name)
                    })
                });
                raw_keys.push((label, detail));
            }
        }
    }

    let mut colliding_scopes = HashSet::new();
    let keys = raw_keys
        .into_iter()
        .map(|(label, detail)| {
            let collides = is_scope_name(&label);
            if collides {
                colliding_scopes.insert(label.to_ascii_lowercase());
            }
            let (insert, detail) = if collides {
                (
                    format!("`{}`", label.replace('`', "``")),
                    Some(match detail {
                        Some(ty) => format!("{ty}; quoted to distinguish from mark scope"),
                        None => "quoted to distinguish from mark scope".to_string(),
                    }),
                )
            } else {
                let insert = if label.contains('(') || label.contains(' ') {
                    label.clone()
                } else {
                    quote(&label)
                };
                (insert, detail)
            };
            LodContextKey {
                label,
                insert,
                detail,
            }
        })
        .collect();

    Some(LodContext {
        in_mark_channel: true,
        keys,
        panel_keys,
        position_keys,
        series_keys,
        colliding_scopes,
    })
}

/// Finds the enclosing `CALL_GROUP_BY` (and whether we are inside `CALL_GROUP_BY_EXCEPT`) when
/// `name_ref` is a key directly inside it.
pub(crate) fn owning_group_by_key(name_ref: &SyntaxNode) -> Option<(ast::CallGroupBy, bool)> {
    if name_ref.kind() != SyntaxKind::NAME_REF {
        return None;
    }
    let path = name_ref.parent().filter(|p| p.kind() == SyntaxKind::PATH)?;
    let path_expr = path
        .parent()
        .filter(|p| p.kind() == SyntaxKind::PATH_EXPR)?;
    let container = path_expr.parent()?;
    if let Some(except) = ast::CallGroupByExcept::cast(container.clone()) {
        let gb = ast::CallGroupBy::cast(except.syntax().parent()?)?;
        return Some((gb, true));
    }
    let gb = ast::CallGroupBy::cast(container)?;
    Some((gb, false))
}
