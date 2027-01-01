//! `MEASURE<T>` parameters for components, tools, and aggregate functions.
//!
//! Callers pass arbitrary aggregate expressions (such as `COUNT(*)`, `AVG(temp WHERE valid)`, or
//! `MIN_BY(label, ts)`). At the call site, row sub-expressions inside each `AggregateFunction`
//! (`args`, `filter`, `order_by`) are extracted into hygienic hidden columns (`__agg_<p>_<i>`)
//! on `GROUP ROWS`, and the parameter expands when evaluated with `AGG(p)` inside an aggregate
//! scope (including `rasterize(AGG(p), ...)`).

use avenger_sql_syntax::ast::{self, AstNode};
use datafusion::{
    common::{
        tree_node::{Transformed, TreeNode, TreeNodeRecursion},
        Column, DFSchema, ScalarValue,
    },
    functions_aggregate::{count::count_udaf, first_last::first_value_udaf},
    logical_expr::{
        expr::AggregateFunction,
        utils::{find_aggregate_exprs, find_window_exprs},
        Expr,
    },
};

use super::{expr::Scope, generic, Pass};
use crate::library::Ty;

/// The `DEFAULT` of a `MEASURE<T>` parameter.
#[derive(Clone, Debug)]
pub(crate) enum MeasureDefault {
    /// `DEFAULT NULL`: optional parameter; guard reads with `IF p IS NOT NULL` / `p IS NULL`.
    Null,
    /// Closed aggregate expression with no free column references (e.g. `DEFAULT COUNT(*)`).
    Expr(ast::Expr),
}

/// A `MEASURE<T>` parameter bound in the current component, tool, or aggregate function body.
#[derive(Clone, Debug)]
pub(super) struct BoundMeasureParam {
    pub name: String,
    /// `None` when omitted or passed `NULL` for a `DEFAULT NULL` parameter.
    pub expr: Option<Expr>,
    /// Unqualified synthetic hidden column names (`__agg_<p>_<i>`) referenced by `expr`.
    pub hidden_cols: Vec<String>,
}

/// The aggregate scope used when binding `MEASURE<T>` arguments at a call site.
pub(super) fn call_measure_scope(scope: Scope<'_>) -> Scope<'_> {
    Scope {
        windows: false,
        groups: None,
        having_inputs: None,
        marked: false,
        raster_cell: true,
        ..scope.aggregates()
    }
}

fn default_measure_scope(empty: &DFSchema) -> Scope<'_> {
    Scope {
        windows: false,
        groups: None,
        having_inputs: None,
        marked: false,
        raster_cell: false,
        ..Scope::constant(empty, "a DEFAULT of a MEASURE parameter").aggregates()
    }
}

/// Builds a placeholder aggregate expression returning `ty` (or `INT64` for `ANY TYPE` /
/// unresolved generics) for definition-time checking of bodies that use `MEASURE<T>` params.
pub(super) fn placeholder_measure_expr(ty: Option<&Ty>) -> Expr {
    if let Some(ty) = ty.filter(|t| !generic::symbolic(t) && !t.contains_open_struct()) {
        let field = ty.field("");
        let null =
            crate::library::form::cast_to_field(Expr::Literal(ScalarValue::Null, None), &field);
        return Expr::AggregateFunction(AggregateFunction::new_udf(
            first_value_udaf(),
            vec![null],
            false,
            None,
            Vec::new(),
            None,
        ));
    }
    Expr::AggregateFunction(AggregateFunction::new_udf(
        count_udaf(),
        vec![Expr::Literal(ScalarValue::Int64(Some(1)), None)],
        false,
        None,
        Vec::new(),
        None,
    ))
}

pub(super) fn is_null_literal(expr: &ast::Expr) -> bool {
    matches!(expr, ast::Expr::Literal(lit) if lit.kind() == Some(ast::LiteralKind::Null))
}

/// Returns `true` if `expr` contains a call to `selected(...)`, whose column dependencies are
/// resolved dynamically from the active selection clauses at runtime.
fn contains_selection_read(expr: &Expr) -> bool {
    let mut found = false;
    let _ = expr.apply(|node| match node {
        Expr::ScalarFunction(sf) if avenger_selection_datafusion::is_selected(&sf.func) => {
            found = true;
            Ok(TreeNodeRecursion::Stop)
        }
        _ => Ok(TreeNodeRecursion::Continue),
    });
    found
}

/// Returns `true` if `expr` references a row column or `selected(...)` outside any
/// `AggregateFunction` or hoisted LOD placeholder subtree.
fn has_bare_column_outside_aggregate(expr: &Expr) -> bool {
    let mut bare = false;
    let _ = expr.apply(|node| match node {
        Expr::AggregateFunction(_) => Ok(TreeNodeRecursion::Jump),
        node if super::lod::is_placeholder(node) => Ok(TreeNodeRecursion::Jump),
        Expr::Column(_) => {
            bare = true;
            Ok(TreeNodeRecursion::Stop)
        }
        Expr::ScalarFunction(sf) if avenger_selection_datafusion::is_selected(&sf.func) => {
            bare = true;
            Ok(TreeNodeRecursion::Stop)
        }
        _ => Ok(TreeNodeRecursion::Continue),
    });
    bare
}

/// Conjoins `cond` onto `af.params.filter` and onto any window filter embedded in it (such as a
/// `HAVING MAX`/`HAVING MIN` partition window).
fn conjoin_aggregate_filter(af: &mut AggregateFunction, cond: &Expr) {
    let filter = match af.params.filter.take() {
        Some(existing) => {
            let existing = existing
                .transform_up(|mut inner| match &mut inner {
                    Expr::WindowFunction(w) => {
                        let wf = match w.params.filter.take() {
                            Some(prev) => (*prev).and(cond.clone()),
                            None => cond.clone(),
                        };
                        w.params.filter = Some(Box::new(wf));
                        Ok(Transformed::yes(inner))
                    }
                    _ => Ok(Transformed::no(inner)),
                })
                .map(|t| t.data)
                .expect("infallible window filter rewrite");
            existing.and(cond.clone())
        }
        None => cond.clone(),
    };
    af.params.filter = Some(Box::new(filter));
}

/// Rewrites every `AggregateFunction` in `planned`, capturing row-referencing sub-expressions
/// (including dynamic `selected(...)` reads) in `args`, `filter`, and `order_by` as synthetic
/// hidden columns `__agg_{param_index}_{slot}`.
pub(super) fn capture_measure_inputs(
    planned: Expr,
    param_index: usize,
) -> (Expr, Vec<(String, Expr)>) {
    let mut hidden_columns: Vec<(String, Expr)> = Vec::new();
    let mut capture = |sub: &mut Expr| {
        if sub.any_column_refs() || contains_selection_read(sub) {
            let name = format!("__agg_{param_index}_{}", hidden_columns.len());
            let orig = std::mem::replace(sub, Expr::Column(Column::from_name(&name)));
            hidden_columns.push((name, orig));
        }
    };
    let rewritten = planned
        .transform_down(|node| match node {
            Expr::AggregateFunction(mut af) => {
                for arg in &mut af.params.args {
                    capture(arg);
                }
                if let Some(filter) = &mut af.params.filter {
                    capture(filter.as_mut());
                }
                for sort in &mut af.params.order_by {
                    capture(&mut sort.expr);
                }
                Ok(Transformed {
                    data: Expr::AggregateFunction(af),
                    transformed: true,
                    tnr: TreeNodeRecursion::Jump,
                })
            }
            other => Ok(Transformed::no(other)),
        })
        .map(|t| t.data)
        .expect("infallible rewrite");
    (rewritten, hidden_columns)
}

impl Pass<'_> {
    /// Validates the `DEFAULT` expression of a `MEASURE<T>` parameter at definition time.
    pub(super) fn check_measure_default(
        &mut self,
        param_name: &str,
        default: &ast::Expr,
        want: Option<&Ty>,
    ) -> Option<MeasureDefault> {
        if is_null_literal(default) {
            return Some(MeasureDefault::Null);
        }
        let empty = DFSchema::empty();
        let scope = default_measure_scope(&empty);
        let planned = self.expr(default, scope)?;
        let at = default.syntax().text_range();
        if find_aggregate_exprs([&planned]).is_empty() {
            self.error(
                at,
                format!(
                    "DEFAULT for MEASURE parameter `{param_name}` must be NULL or an aggregate expression such as COUNT(*)"
                ),
            );
            return None;
        }
        if !find_window_exprs([&planned]).is_empty() {
            self.error(
                at,
                format!(
                    "DEFAULT for MEASURE parameter `{param_name}` cannot contain a window function"
                ),
            );
            return None;
        }
        if planned.any_column_refs() {
            self.error(
                at,
                format!("DEFAULT for MEASURE parameter `{param_name}` cannot reference columns"),
            );
            return None;
        }
        if let Some(want) = want.filter(|t| !generic::symbolic(t) && !t.contains_open_struct()) {
            let found = self.observed_ty(&planned, scope)?;
            if crate::library::form::coercion(&found, false, want).is_none() {
                self.error(
                    at,
                    format!(
                        "DEFAULT for MEASURE parameter `{param_name}` has type {found}, expected {want}"
                    ),
                );
                return None;
            }
        }
        Some(MeasureDefault::Expr(default.clone()))
    }

    /// Validates and binds one caller argument or default for a `MEASURE<T>` parameter,
    /// returning the bound parameter, any extracted hidden `(name, expr)` columns, its return
    /// type, and any `(record_index, newly_made)` created from the caller's argument.
    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::type_complexity)]
    pub(super) fn bind_measure_param(
        &mut self,
        function_name: &str,
        param_name: &str,
        param_index: usize,
        arg: Option<&ast::Expr>,
        default: Option<&MeasureDefault>,
        agg_scope: Scope,
        want: Option<&Ty>,
        is_generic: bool,
        capture: bool,
    ) -> Option<(
        BoundMeasureParam,
        Vec<(String, Expr)>,
        Option<Ty>,
        Option<(usize, bool)>,
    )> {
        let allow_null = matches!(default, Some(MeasureDefault::Null));
        let empty = DFSchema::empty();
        let (expr_ast, scope, from_default) = match (arg, default) {
            (Some(expr), _) if allow_null && is_null_literal(expr) => {
                return Some((
                    BoundMeasureParam {
                        name: param_name.to_string(),
                        expr: None,
                        hidden_cols: Vec::new(),
                    },
                    Vec::new(),
                    None,
                    None,
                ));
            }
            (Some(expr), _) => (expr, agg_scope, false),
            (None, Some(MeasureDefault::Null)) => {
                return Some((
                    BoundMeasureParam {
                        name: param_name.to_string(),
                        expr: None,
                        hidden_cols: Vec::new(),
                    },
                    Vec::new(),
                    None,
                    None,
                ));
            }
            (None, Some(MeasureDefault::Expr(def_ast))) => {
                (def_ast, default_measure_scope(&empty), true)
            }
            (None, None) => return None,
        };
        let at = expr_ast.syntax().text_range();
        let saved_lod = self.suspend_lod();
        let planned = self.expr(expr_ast, scope);
        self.restore_lod(saved_lod);
        let planned = planned?;
        let (planned, arg_record) = if !from_default {
            let first = self.records.len();
            let (unwrapped, record) =
                self.argument_record(function_name, expr_ast, planned, scope)?;
            (unwrapped, Some((record, record >= first)))
        } else {
            (planned, None)
        };
        if !from_default {
            if find_aggregate_exprs([&planned]).is_empty() {
                self.error(
                    at,
                    format!(
                        "`{param_name}` expects an aggregate expression such as `COUNT(*)` or `AVG(x)`"
                    ),
                );
                return None;
            }
            if !find_window_exprs([&planned]).is_empty() {
                self.error(
                    at,
                    format!("`{param_name}` cannot contain a window function"),
                );
                return None;
            }
            if capture && has_bare_column_outside_aggregate(&planned) {
                self.error(
                    at,
                    format!(
                        "`{param_name}` cannot reference row columns outside an aggregate function"
                    ),
                );
                return None;
            }
        }
        let found = self.observed_ty(&planned, scope)?;
        let planned = match (want, is_generic) {
            (Some(want), false) => {
                if !from_default && crate::library::form::coercion(&found, false, want).is_none() {
                    self.error(
                        at,
                        format!(
                            "`{param_name}` expects MEASURE<{want}>, and the call gives {found}"
                        ),
                    );
                    return None;
                }
                if found != *want {
                    self.coerce_to(planned, want, scope)?
                } else {
                    planned
                }
            }
            _ => planned,
        };
        let (rewritten, hidden_columns) = if capture && !from_default {
            capture_measure_inputs(planned, param_index)
        } else {
            (planned, Vec::new())
        };
        let hidden_cols = hidden_columns.iter().map(|(n, _)| n.clone()).collect();
        Some((
            BoundMeasureParam {
                name: param_name.to_string(),
                expr: Some(rewritten),
                hidden_cols,
            },
            hidden_columns,
            Some(found),
            arg_record,
        ))
    }

    /// Looks up a bound `MEASURE<T>` parameter by name.
    pub(super) fn measure_param(&self, name: &str) -> Option<&BoundMeasureParam> {
        self.measure_params
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(name))
    }

    /// Statically evaluates `<measure_param> IS [NOT] NULL` when `<measure_param>` names an active
    /// `MEASURE<T>` parameter (not shadowed by a local column).
    pub(super) fn measure_param_presence(
        &self,
        is: &ast::IsExpr,
        schema: Option<&DFSchema>,
    ) -> Option<bool> {
        is.null_kw()?;
        let ast::Expr::PathExpr(path) = is.expr()? else {
            return None;
        };
        let names = path.path()?.names()?;
        let [name] = names.as_slice() else {
            return None;
        };
        if schema.is_some_and(|s| {
            s.iter()
                .any(|(_, field)| field.name().eq_ignore_ascii_case(name))
        }) {
            return None;
        }
        let param = self.measure_param(name)?;
        Some(param.expr.is_some() == is.not_kw().is_some())
    }

    /// Evaluates `AGG(measure [WHERE cond] [GROUP BY ...])` by validating the single bare
    /// `MEASURE<T>` parameter argument, expanding it in `scope`, conjoining any `WHERE` modifier
    /// onto every inner aggregate function, and hoisting any inline `GROUP BY` grain modifier.
    pub(super) fn eval_measure_call(
        &mut self,
        call: &ast::CallExpr,
        scope: Scope,
        range: avenger_sql_syntax::TextRange,
    ) -> Option<Expr> {
        if let Some(over) = call.over_clause() {
            self.error(
                over.syntax().text_range(),
                "AGG does not support an OVER clause",
            );
            return None;
        }
        let list = call.arg_list();
        if let Some(list) = &list {
            if list.distinct_kw().is_some() {
                self.error(range, "AGG does not support DISTINCT");
                return None;
            }
            if list.star_arg().is_some() {
                self.error(range, "AGG expects a MEASURE parameter, not *");
                return None;
            }
            if list.null_treatment().is_some() {
                self.error(
                    range,
                    "IGNORE NULLS and RESPECT NULLS are not supported on AGG",
                );
                return None;
            }
            if let Some(order) = list.order_by() {
                self.error(order.range(), "AGG does not support ORDER BY");
                return None;
            }
            if let Some(having) = list.having_clause() {
                self.error(
                    having.syntax().text_range(),
                    "AGG does not support HAVING MAX or HAVING MIN",
                );
                return None;
            }
            if let Some(limit) = list.call_limit() {
                self.error(limit.range(), "AGG does not support LIMIT");
                return None;
            }
        }
        let args = self.arguments(list.iter().flat_map(|list| list.arguments()), "AGG")?;
        if !args.named.is_empty() {
            let (_, _, at) = &args.named[0];
            self.error(*at, "AGG takes no named arguments");
            return None;
        }
        let [(arg_ast, arg_range)] = args.positional.as_slice() else {
            self.error(range, "AGG takes exactly one MEASURE parameter argument");
            return None;
        };
        let Some(name) = (match arg_ast {
            ast::Expr::PathExpr(path) => path.path().and_then(|p| p.names()),
            _ => None,
        })
        .and_then(|names| match names.as_slice() {
            [name] => Some(name.clone()),
            _ => None,
        }) else {
            self.error(
                *arg_range,
                "AGG expects a single MEASURE parameter name, such as `AGG(m)`",
            );
            return None;
        };
        if self.measure_param(&name).is_none() {
            self.error(
                *arg_range,
                format!("`{name}` is not a MEASURE parameter in scope"),
            );
            return None;
        }
        let mut expr = self.resolve_measure_param(&name, *arg_range, scope)?;

        if let Some(where_clause) = list.as_ref().and_then(|l| l.call_where()) {
            let where_scope = Scope {
                clause: super::expr::WHERE_MODIFIER,
                aggregates: false,
                windows: false,
                marked: false,
                raster_cell: false,
                ..scope
            };
            let cond_ast = where_clause.expr()?;
            let cond = self.condition(&cond_ast, where_scope, super::expr::WHERE_MODIFIER)?;
            let mut lod_ids = Vec::new();
            expr = expr
                .transform_down(|node| match node {
                    Expr::AggregateFunction(mut af) => {
                        conjoin_aggregate_filter(&mut af, &cond);
                        Ok(Transformed {
                            data: Expr::AggregateFunction(af),
                            transformed: true,
                            tnr: TreeNodeRecursion::Jump,
                        })
                    }
                    Expr::Placeholder(ref p) if super::lod::is_placeholder(&node) => {
                        lod_ids.push(p.id.clone());
                        Ok(Transformed::no(node))
                    }
                    other => Ok(Transformed::no(other)),
                })
                .map(|t| t.data)
                .expect("infallible filter rewrite");
            if !lod_ids.is_empty() {
                if let Some(frame) = &mut self.lod_frame {
                    for lod in &mut frame.lods {
                        if lod_ids.contains(&lod.placeholder_id) {
                            if let Expr::AggregateFunction(af) = &mut lod.agg_expr {
                                conjoin_aggregate_filter(af, &cond);
                            }
                        }
                    }
                }
            }
        }
        if let Some(gb) = list.as_ref().and_then(|l| l.call_group_by()) {
            let gb_range = gb.syntax().text_range();
            if !self.check_lod_allowed(gb_range, scope) {
                return None;
            }
            if super::lod::has_placeholder(&expr) {
                self.error(
                    gb_range,
                    "Nested inline GROUP BY inside AGG(...) is not supported",
                );
                return None;
            }
            let spec = self.parse_lod_spec(&gb, scope)?;
            expr = self.hoist_lod_expr(expr, spec, gb_range, scope)?;
        }
        let ty_name = self
            .type_of(&expr, scope)
            .map(|ty| crate::types::googlesql_name(&ty))
            .unwrap_or_else(|| "ANY".to_string());
        self.model.calls.push(super::model::CallForm {
            range,
            index: Some(0),
            form: format!("AGG(MEASURE<{ty_name}>) -> {ty_name}").into(),
        });
        Some(expr)
    }

    /// Expands a `MEASURE<T>` parameter reference in `scope`, remapping its hidden column
    /// references to their qualified columns in `scope.schema`.
    pub(super) fn resolve_measure_param(
        &mut self,
        name: &str,
        at: avenger_sql_syntax::TextRange,
        scope: Scope,
    ) -> Option<Expr> {
        let param = self.measure_param(name)?.clone();
        let Some(expr) = param.expr else {
            self.report(
                at,
                format!(
                    "`{name}` was omitted (`NULL`); guard its use with `IF {name} IS NOT NULL`"
                ),
            );
            return None;
        };
        if !scope.aggregates {
            self.report(
                at,
                format!(
                    "`{name}` is a MEASURE parameter; evaluate it with `AGG({name})` inside `AGGREGATE` or `rasterize(...)`"
                ),
            );
            return None;
        }
        if !scope.raster_cell {
            let mut has_ordered_first_last = false;
            let _ = expr.apply(|node| {
                if let Expr::AggregateFunction(af) = node {
                    if !af.params.order_by.is_empty()
                        && af.func.name().eq_ignore_ascii_case("first_value")
                    {
                        has_ordered_first_last = true;
                        return Ok(TreeNodeRecursion::Stop);
                    }
                }
                Ok(TreeNodeRecursion::Continue)
            });
            if has_ordered_first_last {
                self.error(
                    at,
                    "pipe AGGREGATE does not support HAVING MAX, HAVING MIN, MAX_BY or MIN_BY",
                );
                return None;
            }
        }
        if param.hidden_cols.is_empty() {
            return Some(expr);
        }
        let schema = scope.schema?;
        // Find each captured hidden column in `scope.schema` by unqualified name.
        let mut mapping: Vec<(String, Column)> = Vec::with_capacity(param.hidden_cols.len());
        for hidden_name in &param.hidden_cols {
            let found = schema
                .iter()
                .filter(|(_, field)| field.name() == hidden_name)
                .last()
                .map(|(qual, field)| Column::new(qual.cloned(), field.name()));
            let Some(col) = found else {
                self.report(
                    at,
                    format!(
                        "`{name}` reads input rows that are no longer in scope (dropped before `AGGREGATE`)"
                    ),
                )
                .help("keep `FROM GROUP ROWS` row-preserving with `WHERE` or `EXTEND` before `AGGREGATE`");
                return None;
            };
            mapping.push((hidden_name.clone(), col));
        }
        let remapped = expr
            .transform_down(|node| match node {
                Expr::Column(col) if col.relation.is_none() => {
                    if let Some((_, target)) = mapping.iter().find(|(n, _)| n == &col.name) {
                        Ok(Transformed::yes(Expr::Column(target.clone())))
                    } else {
                        Ok(Transformed::no(Expr::Column(col)))
                    }
                }
                other => Ok(Transformed::no(other)),
            })
            .map(|t| t.data)
            .expect("infallible remap");
        Some(remapped)
    }
}
