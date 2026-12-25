//! `AGGREGATE<T>` parameters for components, tools, and aggregate functions.
//!
//! Callers pass arbitrary aggregate expressions (such as `COUNT(*)`, `AVG(temp WHERE valid)`, or
//! `MIN_BY(label, ts)`). At the call site, row sub-expressions inside each `AggregateFunction`
//! (`args`, `filter`, `order_by`) are extracted into hygienic hidden columns (`__agg_<p>_<i>`)
//! on `GROUP ROWS`, and the parameter expands to the rewritten aggregate expression inside an
//! aggregate scope (including `rasterize(agg, ...)`).

use avenger_sql_syntax::{
    ast::{self, AstNode},
    TextRange,
};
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

/// The `DEFAULT` of an `AGGREGATE<T>` parameter.
#[derive(Clone, Debug)]
pub(crate) enum AggregateDefault {
    /// `DEFAULT NULL`: optional parameter; guard reads with `IF p IS NOT NULL` / `p IS NULL`.
    Null,
    /// Closed aggregate expression with no free column references (e.g. `DEFAULT COUNT(*)`).
    Expr(ast::Expr),
}

/// An `AGGREGATE<T>` parameter bound in the current component, tool, or aggregate function body.
#[derive(Clone, Debug)]
pub(super) struct BoundAggregateParam {
    pub name: String,
    /// `None` when omitted or passed `NULL` for a `DEFAULT NULL` parameter.
    pub expr: Option<Expr>,
    /// Unqualified synthetic hidden column names (`__agg_<p>_<i>`) referenced by `expr`.
    pub hidden_cols: Vec<String>,
    /// Definition range for diagnostics.
    #[allow(dead_code)]
    pub definition: TextRange,
}

/// Builds a placeholder aggregate expression returning `ty` (or `INT64` for `ANY TYPE` /
/// unresolved generics) for definition-time checking of bodies that use `AGGREGATE<T>` params.
pub(super) fn placeholder_aggregate_expr(ty: Option<&Ty>) -> Expr {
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

/// Returns `true` if `expr` references a row column outside any `AggregateFunction` subtree.
fn has_bare_column_outside_aggregate(expr: &Expr) -> bool {
    let mut bare = false;
    let _ = expr.apply(|node| match node {
        Expr::AggregateFunction(_) => Ok(TreeNodeRecursion::Jump),
        Expr::Column(_) => {
            bare = true;
            Ok(TreeNodeRecursion::Stop)
        }
        _ => Ok(TreeNodeRecursion::Continue),
    });
    bare
}

/// Rewrites every `AggregateFunction` in `planned`, capturing row-referencing sub-expressions
/// (`args`, `filter`, `order_by`) as synthetic hidden columns `__agg_{param_index}_{slot}`.
pub(super) fn capture_aggregate_inputs(
    planned: Expr,
    param_index: usize,
) -> (Expr, Vec<(String, Expr)>, Vec<String>) {
    let mut hidden_columns: Vec<(String, Expr)> = Vec::new();
    let mut hidden_names: Vec<String> = Vec::new();
    let mut capture = |sub: &mut Expr| {
        if sub.any_column_refs() {
            let name = format!("__agg_{param_index}_{}", hidden_columns.len());
            let orig = std::mem::replace(sub, Expr::Column(Column::from_name(&name)));
            hidden_columns.push((name.clone(), orig));
            hidden_names.push(name);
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
    (rewritten, hidden_columns, hidden_names)
}

impl Pass<'_> {
    /// Validates the `DEFAULT` expression of an `AGGREGATE<T>` parameter at definition time.
    pub(super) fn check_aggregate_default(
        &mut self,
        param_name: &str,
        default: &ast::Expr,
        want: Option<&Ty>,
    ) -> Option<AggregateDefault> {
        if matches!(default, ast::Expr::Literal(lit) if lit.kind() == Some(ast::LiteralKind::Null))
        {
            return Some(AggregateDefault::Null);
        }
        let empty = DFSchema::empty();
        let scope = Scope {
            windows: false,
            groups: None,
            having_inputs: None,
            marked: false,
            raster_cell: false,
            ..Scope::constant(&empty, "a DEFAULT of an AGGREGATE parameter").aggregates()
        };
        let planned = self.expr(default, scope)?;
        let at = default.syntax().text_range();
        if find_aggregate_exprs([&planned]).is_empty() {
            self.error(
                at,
                format!(
                    "DEFAULT for AGGREGATE parameter `{param_name}` must be NULL or an aggregate expression such as COUNT(*)"
                ),
            );
            return None;
        }
        if !find_window_exprs([&planned]).is_empty() {
            self.error(
                at,
                format!("DEFAULT for AGGREGATE parameter `{param_name}` cannot contain a window function"),
            );
            return None;
        }
        if planned.any_column_refs() {
            self.error(
                at,
                format!("DEFAULT for AGGREGATE parameter `{param_name}` cannot reference columns"),
            );
            return None;
        }
        if let Some(want) = want.filter(|t| !generic::symbolic(t) && !t.contains_open_struct()) {
            let found = self.observed_ty(&planned, scope)?;
            if crate::library::form::coercion(&found, false, want).is_none() {
                self.error(
                    at,
                    format!(
                        "DEFAULT for AGGREGATE parameter `{param_name}` has type {found}, expected {want}"
                    ),
                );
                return None;
            }
        }
        Some(AggregateDefault::Expr(default.clone()))
    }

    /// Validates and binds one caller argument (or default expression) for an `AGGREGATE<T>`
    /// parameter, returning the bound parameter plus any extracted hidden `(name, expr)` columns.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn bind_aggregate_arg(
        &mut self,
        param_name: &str,
        param_index: usize,
        definition: TextRange,
        arg_ast: &ast::Expr,
        agg_scope: Scope,
        want: Option<&Ty>,
        is_generic: bool,
        allow_null: bool,
    ) -> Option<(BoundAggregateParam, Vec<(String, Expr)>, Option<Ty>)> {
        let at = arg_ast.syntax().text_range();
        if allow_null
            && matches!(arg_ast, ast::Expr::Literal(lit) if lit.kind() == Some(ast::LiteralKind::Null))
        {
            return Some((
                BoundAggregateParam {
                    name: param_name.to_string(),
                    expr: None,
                    hidden_cols: Vec::new(),
                    definition,
                },
                Vec::new(),
                None,
            ));
        }
        let planned = self.expr(arg_ast, agg_scope)?;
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
        if has_bare_column_outside_aggregate(&planned) {
            self.error(
                at,
                format!(
                    "`{param_name}` cannot reference row columns outside an aggregate function"
                ),
            );
            return None;
        }
        let found = self.observed_ty(&planned, agg_scope)?;
        let planned = if let Some(want) = want {
            if is_generic {
                planned
            } else {
                if crate::library::form::coercion(&found, false, want).is_none() {
                    self.error(
                        at,
                        format!(
                            "`{param_name}` expects AGGREGATE<{want}>, and the call gives {found}"
                        ),
                    );
                    return None;
                }
                if found != *want {
                    self.coerce_to(planned, want, agg_scope)?
                } else {
                    planned
                }
            }
        } else {
            planned
        };
        let (rewritten, hidden_columns, hidden_cols) =
            capture_aggregate_inputs(planned, param_index);
        Some((
            BoundAggregateParam {
                name: param_name.to_string(),
                expr: Some(rewritten),
                hidden_cols,
                definition,
            },
            hidden_columns,
            Some(found),
        ))
    }

    /// Evaluates a closed `DEFAULT` aggregate expression (such as `COUNT(*)`) at call time.
    pub(super) fn bind_aggregate_default_expr(
        &mut self,
        param_name: &str,
        definition: TextRange,
        default_ast: &ast::Expr,
        want: Option<&Ty>,
        is_generic: bool,
    ) -> Option<(BoundAggregateParam, Option<Ty>)> {
        let empty = DFSchema::empty();
        let scope = Scope {
            windows: false,
            groups: None,
            having_inputs: None,
            marked: false,
            raster_cell: false,
            ..Scope::constant(&empty, "a DEFAULT of an AGGREGATE parameter").aggregates()
        };
        let planned = self.expr(default_ast, scope)?;
        let found = self.observed_ty(&planned, scope)?;
        let planned = if let Some(want) = want {
            if is_generic || found == *want {
                planned
            } else {
                self.coerce_to(planned, want, scope)?
            }
        } else {
            planned
        };
        Some((
            BoundAggregateParam {
                name: param_name.to_string(),
                expr: Some(planned),
                hidden_cols: Vec::new(),
                definition,
            },
            Some(found),
        ))
    }

    /// Looks up a bound `AGGREGATE<T>` parameter by name.
    pub(super) fn aggregate_param(&self, name: &str) -> Option<&BoundAggregateParam> {
        self.aggregate_params
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(name))
    }

    /// Statically evaluates `<agg_param> IS [NOT] NULL` when `<agg_param>` names an active
    /// `AGGREGATE<T>` parameter (not shadowed by a local column).
    pub(super) fn aggregate_param_presence(&self, is: &ast::IsExpr) -> Option<bool> {
        is.null_kw()?;
        let ast::Expr::PathExpr(path) = is.expr()? else {
            return None;
        };
        let names = path.path()?.names()?;
        let [name] = names.as_slice() else {
            return None;
        };
        let param = self.aggregate_param(name)?;
        Some(param.expr.is_some() == is.not_kw().is_some())
    }

    /// Expands an `AGGREGATE<T>` parameter reference in `scope`, remapping its hidden column
    /// references to their qualified columns in `scope.schema`.
    pub(super) fn resolve_aggregate_param(
        &mut self,
        name: &str,
        at: TextRange,
        scope: Scope,
    ) -> Option<Expr> {
        let param = self.aggregate_param(name)?.clone();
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
                    "`{name}` is an aggregate parameter and can only be used inside `AGGREGATE` or `rasterize(...)`"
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
        let Some(schema) = scope.schema else {
            return None;
        };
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
