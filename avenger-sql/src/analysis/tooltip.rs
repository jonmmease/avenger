//! Deferred `tooltip(content => hit -> ...)` compilation.
//!
//! A tooltip lambda is analyzed against an empty row schema with read-only access to tables,
//! variables, and selections in scope. References to `<param>.data.<col>` (or whole
//! `<param>.data` structs) allocate `$__tooltip_{slot}_{idx}` placeholders and record captured
//! mark columns so the host can evaluate the deferred chart plan read-only on hover.

use std::sync::Arc;

use avenger_chart::{
    proto::{self, TooltipCapture, TooltipContent},
    FORMAT_VERSION,
};
use avenger_sql_syntax::{ast, ast::AstNode, SyntaxNode, TextRange};
use datafusion::{
    arrow::datatypes::{DataType, Field},
    common::{DFSchema, ExprSchema, ScalarValue},
    logical_expr::{expr::Placeholder, Expr, ExprSchemable, LogicalPlan, LogicalPlanBuilder},
};
use prost::Message;

use super::{
    build::subquery,
    component::{self, Mode},
    expr::{is_chart_expr, Scope},
    lifting, model, Pass,
};
use crate::{functions::constructor::fragment_field, library, library::Ty};

/// A compiled deferred tooltip plan attached to a chart query.
#[derive(Clone, Debug)]
pub struct PlannedTooltip {
    /// Slot index stored in `proto::TooltipContent.slot`.
    pub slot: u32,
    /// Single-row, single-column (`chart`) logical plan with `$__tooltip_{slot}_{idx}`
    /// placeholders for captured hit columns.
    pub plan: LogicalPlan,
    /// `(column_name, placeholder_name, data_type)` for each captured column.
    pub captures: Vec<(String, String, DataType)>,
}

/// Active state while analyzing the body of a `tooltip(content => hit -> ...)` lambda.
#[derive(Clone, Debug)]
pub(crate) struct TooltipContext {
    pub slot: u32,
    pub param_name: String,
    pub param_def: TextRange,
    pub grouped: bool,
    pub allowed_columns: Vec<(String, DataType)>,
    pub captures: Vec<(String, String, DataType)>,
    pub active_components: Vec<String>,
    /// Optional hint context `(caller_table_columns, detail_param_name, mark_name)` for
    /// `CREATE MARK` `TOOLS` tooltips when a column exists on the caller table but was not
    /// passed to the mark.
    pub missing_hint: Option<(Vec<String>, Option<String>, String)>,
}

impl TooltipContext {
    fn find_allowed(&self, name: &str) -> Option<&(String, DataType)> {
        self.allowed_columns
            .iter()
            .find(|(col, _)| col.eq_ignore_ascii_case(name))
    }

    fn missing_column_hint(&self, name: &str) -> Option<String> {
        let (table_cols, detail_param, mark_name) = self.missing_hint.as_ref()?;
        if !table_cols.iter().any(|c| c.eq_ignore_ascii_case(name)) {
            return None;
        }
        Some(match detail_param {
            Some(param) => format!(
                "pass `{name}` in `{param} => [...]` to capture it in a tooltip on `{mark_name}`"
            ),
            None => format!("`{name}` is not passed to `{mark_name}`"),
        })
    }

    fn capture(&mut self, canonical: &str, data_type: &DataType) -> Expr {
        let param = match self
            .captures
            .iter()
            .find(|(col, _, _)| col.eq_ignore_ascii_case(canonical))
        {
            Some((_, existing, _)) => existing.clone(),
            None => {
                let param = format!("$__tooltip_{}_{}", self.slot, self.captures.len());
                self.captures
                    .push((canonical.to_string(), param.clone(), data_type.clone()));
                param
            }
        };
        let field = Arc::new(Field::new(&param, data_type.clone(), true));
        Expr::Placeholder(Placeholder::new_with_field(param, Some(field)))
    }
}

/// Whether `node` sits inside the `content => <param> -> ...` lambda of a `tooltip(...)` call.
///
/// Component instance collection (`calls_in`) and written-ID scanning (`written_ids`) skip such
/// nodes because passive tooltip components are inlined into the deferred plan instead of
/// registered as live chart instances.
pub(crate) fn in_tooltip_content_lambda(node: &SyntaxNode) -> bool {
    node.ancestors().any(|ancestor| {
        let Some(lambda) = ast::LambdaArg::cast(ancestor) else {
            return false;
        };
        lambda
            .name_ref()
            .and_then(|n| n.text())
            .is_some_and(|t| t.eq_ignore_ascii_case("content"))
            && lambda
                .syntax()
                .parent()
                .and_then(ast::ArgList::cast)
                .and_then(|l| l.syntax().parent())
                .and_then(ast::CallExpr::cast)
                .is_some_and(|call| is_tooltip_call_syntax(&call))
    })
}

/// Whether `call` syntactically invokes `tooltip(...)` or `<alias>.tooltip(...)`.
pub(crate) fn is_tooltip_call_syntax(call: &ast::CallExpr) -> bool {
    call.path()
        .and_then(|p| p.names())
        .and_then(|names| names.last().cloned())
        .is_some_and(|last| last.eq_ignore_ascii_case("tooltip"))
}

/// Whether `call` has a `content => ...` argument (lambda or regular named arg).
pub(crate) fn has_content_arg(call: &ast::CallExpr) -> bool {
    call.arg_list().is_some_and(|list| {
        list.arguments().any(|arg| {
            arg.label()
                .and_then(|n| n.text())
                .is_some_and(|t| t.eq_ignore_ascii_case("content"))
        })
    })
}

/// Whether `expr` is a direct `hit.data` syntax reference to the active tooltip parameter.
pub(crate) fn is_tooltip_data_expr(expr: &ast::Expr, param_name: &str) -> bool {
    let eq = |s: &str, target: &str| s.eq_ignore_ascii_case(target);
    let single_param = |e: ast::Expr| {
        matches!(unparen_expr(e), Some(ast::Expr::PathExpr(p))
            if p.path().and_then(|p| p.names()).is_some_and(|ns| ns.len() == 1 && eq(&ns[0], param_name)))
    };
    match unparen_expr(expr.clone()) {
        Some(ast::Expr::PathExpr(p)) => p
            .path()
            .and_then(|p| p.names())
            .is_some_and(|ns| ns.len() == 2 && eq(&ns[0], param_name) && eq(&ns[1], "data")),
        Some(ast::Expr::FieldExpr(f)) => {
            f.expr().is_some_and(single_param)
                && f.name_ref()
                    .and_then(|n| n.text())
                    .is_some_and(|t| eq(&t, "data"))
        }
        _ => false,
    }
}

fn unparen_expr(mut expr: ast::Expr) -> Option<ast::Expr> {
    while let ast::Expr::ParenExpr(paren) = expr {
        expr = paren.expr()?;
    }
    Some(expr)
}

fn is_non_scalar(dt: &DataType) -> bool {
    matches!(
        dt,
        DataType::List(_)
            | DataType::LargeList(_)
            | DataType::FixedSizeList(_, _)
            | DataType::Struct(_)
            | DataType::Map(_, _)
            | DataType::Union(_, _)
    )
}

fn is_capturable_field(field: &Field) -> bool {
    !crate::functions::composition::is_chart(field) && !matches!(field.data_type(), DataType::Null)
}

/// Checks if `name` is a passive-forbidden built-in control or popup constructor.
pub(crate) fn is_forbidden_in_tooltip(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "popup"
            | "button"
            | "listbox"
            | "text_field"
            | "text_input"
            | "stream_new"
            | "stream_reduce"
    )
}

fn tooltip_fragment_expr(tooltip: proto::Tooltip) -> Expr {
    let tool = proto::Tool {
        kind: Some(proto::tool::Kind::Tooltip(tooltip)),
    };
    let fragment = proto::Fragment {
        version: FORMAT_VERSION,
        r#type: "avenger.chart.v1.Tool".to_string(),
        message: tool.encode_to_vec().into(),
        values: None,
    };
    let field = fragment_field("tooltip", "avenger.chart.v1.Tool.kind");
    Expr::Literal(
        ScalarValue::BinaryView(Some(fragment.encode_to_vec())),
        Some(field.metadata().clone().into()),
    )
}

/// Extracts the allowed capture columns from the host mark's schema and written channels.
fn allowed_capture_columns(
    schema: Option<&DFSchema>,
    written: &[lifting::Written],
    groups: Option<&[Expr]>,
) -> (bool, Vec<(String, DataType)>) {
    let grouped = written.iter().any(|w| lifting::expr_aggregates(&w.value));
    let mut allowed: Vec<(String, DataType)> = Vec::new();
    let Some(schema) = schema else {
        return (grouped, allowed);
    };
    let mut push = |name: &str, field: &Field| {
        if is_capturable_field(field)
            && !allowed
                .iter()
                .any(|(existing, _)| existing.eq_ignore_ascii_case(name))
        {
            allowed.push((name.to_string(), field.data_type().clone()));
        }
    };
    if !grouped {
        for field in schema.fields() {
            push(field.name(), field);
        }
        return (grouped, allowed);
    }
    for group in groups.into_iter().flatten() {
        if let Expr::Column(col) = group {
            if let Ok(field) = schema.field_from_column(col) {
                push(field.name(), field);
            }
        }
    }
    for w in written {
        if !lifting::expr_aggregates(&w.value) {
            if let Expr::Column(col) = &w.value {
                if let Ok(field) = schema.field_from_column(col) {
                    push(field.name(), field);
                }
            }
        } else if !w.text.is_empty() {
            if let Ok((_, field)) = w.value.to_field(schema) {
                push(&w.text, &field);
            }
        }
    }
    (grouped, allowed)
}

impl Pass<'_> {
    fn resolve_tooltip_member(
        &mut self,
        param_name: &str,
        member: &str,
        member_range: TextRange,
        col: Option<(&str, TextRange)>,
        full_range: TextRange,
    ) -> Option<Expr> {
        if !member.eq_ignore_ascii_case("data") {
            self.error(
                member_range,
                format!(
                    "`{param_name}` has no field `{member}`; use `{param_name}.data.<column>` or \
                     `{param_name}.data`"
                ),
            );
            return None;
        }
        match col {
            Some((name, at)) => self.tooltip_capture_column(name, at),
            None => self.tooltip_capture_struct(None, full_range),
        }
    }

    #[allow(clippy::type_complexity)]
    fn with_tooltip_scope<R>(
        &mut self,
        params: Option<(Vec<(String, Expr)>, Vec<(String, Ty)>)>,
        f: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let saved_with = std::mem::take(&mut self.with_names);
        let saved_outers = std::mem::take(&mut self.outers);
        let saved_groups = std::mem::take(&mut self.group_rows);
        let saved_locals = params.is_none().then(|| std::mem::take(&mut self.locals));
        let saved_comp = params.map(|(p, b)| {
            (
                std::mem::replace(&mut self.params, p),
                std::mem::replace(&mut self.param_bounds, b),
                std::mem::take(&mut self.table_columns),
                std::mem::take(&mut self.param_records),
                std::mem::take(&mut self.bound_tools),
                std::mem::take(&mut self.restyle_params),
            )
        });
        let result = f(self);
        self.with_names = saved_with;
        self.outers = saved_outers;
        self.group_rows = saved_groups;
        if let Some(locals) = saved_locals {
            self.locals = locals;
        }
        if let Some((p, b, cols, records, btools, restyles)) = saved_comp {
            self.params = p;
            self.param_bounds = b;
            self.table_columns = cols;
            self.param_records = records;
            self.bound_tools = btools;
            self.restyle_params = restyles;
        }
        result
    }

    /// Handles a `FieldExpr` while inside a deferred tooltip lambda body.
    pub(crate) fn tooltip_field_expr(
        &mut self,
        field: &ast::FieldExpr,
        _scope: Scope,
    ) -> Option<Option<Expr>> {
        let param_name = self.tooltip_ctx.as_ref()?.param_name.clone();
        let inner = field.expr().and_then(unparen_expr)?;
        let name_ref = field.name_ref()?;
        let member = name_ref.text()?;
        let at = name_ref.syntax().text_range();
        if is_tooltip_data_expr(&inner, &param_name) {
            return Some(self.tooltip_capture_column(&member, at));
        }
        if let ast::Expr::PathExpr(path) = inner {
            let names = path.path().and_then(|p| p.names())?;
            if names.len() == 1 && names[0].eq_ignore_ascii_case(&param_name) {
                return Some(self.resolve_tooltip_member(&param_name, &member, at, None, at));
            }
        }
        None
    }

    /// Handles a `PathExpr` while inside a deferred tooltip lambda body.
    pub(crate) fn tooltip_path_expr(
        &mut self,
        path: &ast::Path,
        _scope: Scope,
    ) -> Option<Option<Expr>> {
        let (param_name, def) = {
            let ctx = self.tooltip_ctx.as_ref()?;
            (ctx.param_name.clone(), ctx.param_def)
        };
        let refs: Vec<ast::NameRef> = path.name_refs().collect();
        let names: Vec<String> = refs.iter().map(|n| n.text()).collect::<Option<_>>()?;
        if !names[0].eq_ignore_ascii_case(&param_name) {
            return None;
        }
        let range = path.syntax().text_range();
        self.use_name(
            refs[0].syntax().text_range(),
            model::Definition::Column(model::Column {
                name: param_name.clone(),
                qualifiers: vec![],
                definition: Some(def),
                ty: None,
                description: None,
            }),
        );
        let result = match names.as_slice() {
            [_] => {
                let msg = format!(
                    "Use `{param_name}.data.<column>` or `{param_name}.data` instead of bare \
                     `{param_name}`"
                );
                self.error(range, msg);
                None
            }
            [_, member, rest @ ..] => {
                let col = match rest {
                    [c] => Some((c.as_str(), refs[2].syntax().text_range())),
                    _ => None,
                };
                self.resolve_tooltip_member(
                    &param_name,
                    member,
                    refs[1].syntax().text_range(),
                    col,
                    range,
                )
            }
            [] => None,
        };
        Some(result)
    }

    fn tooltip_capture_column(&mut self, name: &str, range: TextRange) -> Option<Expr> {
        let ctx = self.tooltip_ctx.as_mut()?;
        let Some((canonical, dt)) = ctx.find_allowed(name).cloned() else {
            let hint = ctx.missing_column_hint(name);
            let msg = if let Some((table_cols, _, mark_name)) = &ctx.missing_hint {
                if table_cols.iter().any(|c| c.eq_ignore_ascii_case(name)) {
                    format!("Column `{name}` is not passed to `{mark_name}` for tooltip capture")
                } else {
                    format!("No scalar column `{name}` exists on `{mark_name}` for tooltip capture")
                }
            } else if ctx.grouped {
                format!(
                    "`{name}` is not available on this grouped mark's tooltip; only group keys, \
                     non-aggregate channels, and mark outputs can be captured"
                )
            } else {
                format!("No scalar column `{name}` exists on this mark for tooltip capture")
            };
            let diag = self.report(range, msg);
            if let Some(help) = hint {
                diag.help(help);
            }
            return None;
        };
        if is_non_scalar(&dt) {
            self.error(
                range,
                format!("Tooltip capture column `{canonical}` must be a scalar type, not {dt}"),
            );
            return None;
        }
        Some(ctx.capture(&canonical, &dt))
    }

    pub(crate) fn tooltip_capture_struct(
        &mut self,
        open_bound: Option<&Ty>,
        range: TextRange,
    ) -> Option<Expr> {
        let ctx = self.tooltip_ctx.as_mut()?;
        let requested: Vec<(String, DataType)> = match open_bound {
            Some(Ty::Struct(fields)) => {
                let mut out = Vec::with_capacity(fields.len());
                for (fname, fty) in fields {
                    let Some((canonical, dt)) = ctx.find_allowed(fname).cloned() else {
                        let hint = ctx.missing_column_hint(fname);
                        let scope = if ctx.grouped {
                            "on this grouped mark's tooltip"
                        } else {
                            "on this mark for tooltip capture"
                        };
                        let diag = self.report(
                            range,
                            format!("Required field `{fname}` is not available {scope}"),
                        );
                        if let Some(help) = hint {
                            diag.help(help);
                        }
                        return None;
                    };
                    let compatible = library::exact_field(&crate::types::plain(dt.clone()), fty)
                        || Ty::of_arrow(&dt)
                            .as_ref()
                            .is_some_and(|a| library::form::coercion(a, false, fty).is_some());
                    if !compatible {
                        self.error(
                            range,
                            format!(
                                "Field `{canonical}` has type {dt}, which does not match expected \
                                 type {fty:?}"
                            ),
                        );
                        return None;
                    }
                    out.push((canonical, dt));
                }
                out
            }
            _ => ctx
                .allowed_columns
                .iter()
                .filter(|(_, dt)| !is_non_scalar(dt))
                .cloned()
                .collect(),
        };
        if requested.is_empty() {
            self.error(range, "No scalar columns are available on `hit.data`");
            return None;
        }
        let mut struct_args = Vec::with_capacity(requested.len() * 2);
        for (canonical, dt) in requested {
            let captured = ctx.capture(&canonical, &dt);
            struct_args.push(Expr::Literal(ScalarValue::Utf8View(Some(canonical)), None));
            struct_args.push(captured);
        }
        Some(datafusion::functions::core::expr_fn::named_struct(
            struct_args,
        ))
    }

    /// Compiles a `tools.tooltip(..., content => hit -> ...)` call attached to a built-in mark.
    pub(crate) fn tooltip_content_call(
        &mut self,
        call: &ast::CallExpr,
        call_range: TextRange,
        written: &[lifting::Written],
        host_scope: Scope,
    ) -> Option<Expr> {
        let (grouped, allowed_columns) =
            allowed_capture_columns(host_scope.schema, written, host_scope.groups);
        self.tooltip_content_call_with_columns(
            call,
            call_range,
            grouped,
            allowed_columns,
            host_scope,
            None,
        )
    }

    /// Compiles a `tools.tooltip(..., content => hit -> ...)` call against an explicit allowed
    /// capture column list. Used directly by `CREATE MARK` / `CREATE COMPONENT` `TOOLS`
    /// parameter binding so deferred tooltip lambdas compile once in the caller's scope.
    pub(crate) fn tooltip_content_call_with_columns(
        &mut self,
        call: &ast::CallExpr,
        call_range: TextRange,
        grouped: bool,
        allowed_columns: Vec<(String, DataType)>,
        host_scope: Scope,
        missing_hint: Option<(Vec<String>, Option<String>, String)>,
    ) -> Option<Expr> {
        if self.tooltip_ctx.is_some() {
            self.error(
                call_range,
                "A tooltip content expression cannot attach nested tooltips",
            );
            return None;
        }
        let mut lambda_arg: Option<ast::LambdaArg> = None;
        let mut option_args: Vec<(String, ast::Expr, TextRange)> = Vec::new();
        let mut ok = true;
        for arg in call.arg_list()?.arguments() {
            match arg {
                ast::Argument::LambdaArg(lambda) => {
                    let is_content = lambda
                        .name_ref()
                        .and_then(|n| n.text())
                        .is_some_and(|t| t.eq_ignore_ascii_case("content"));
                    if !is_content {
                        self.unexpected_lambda(&lambda);
                        ok = false;
                    } else if lambda_arg.is_some() {
                        self.error(
                            lambda.syntax().text_range(),
                            "Duplicate named argument: content",
                        );
                        ok = false;
                    } else {
                        lambda_arg = Some(lambda);
                    }
                }
                ast::Argument::NamedArg(named) => {
                    let Some(name) = named.name_ref().and_then(|n| n.text()) else {
                        ok = false;
                        continue;
                    };
                    let lower = name.to_ascii_lowercase();
                    if matches!(lower.as_str(), "title" | "fields" | "hide_swatch") {
                        self.error(
                            named.syntax().text_range(),
                            format!("`tooltip(content => ...)` cannot also set `{lower}`"),
                        );
                        ok = false;
                    } else if lower == "content" {
                        self.error(
                            named.syntax().text_range(),
                            "`content` requires a lambda with one parameter, such as `content => hit -> ...`",
                        );
                        ok = false;
                    } else if let Some(expr) = named.expr() {
                        option_args.push((lower, expr, named.syntax().text_range()));
                    } else {
                        ok = false;
                    }
                }
                other => {
                    self.error(
                        other.syntax().text_range(),
                        "Pass `tooltip(content => ...)` options by name",
                    );
                    ok = false;
                }
            }
        }
        let lambda = lambda_arg?;
        let params: Vec<ast::Name> = lambda.names().collect();
        if params.len() != 1 {
            self.error(
                lambda.syntax().text_range(),
                "`tooltip(content => ...)` requires a lambda with exactly one parameter, such as `hit -> ...`",
            );
            return None;
        }
        let param_name = params[0].text()?;
        let param_def = params[0].syntax().text_range();
        let Some(body_ast) = lambda.expr() else {
            self.error(lambda.syntax().text_range(), "Missing tooltip lambda body");
            return None;
        };
        if !ok {
            return None;
        }
        let mut tooltip = self.parse_tooltip_options(&option_args, call_range)?;
        let slot = self.tooltips.len() as u32;
        let saved_ctx = self.tooltip_ctx.replace(TooltipContext {
            slot,
            param_name,
            param_def,
            grouped,
            allowed_columns,
            captures: Vec::new(),
            active_components: Vec::new(),
            missing_hint,
        });
        let empty_schema = DFSchema::empty();
        let body_scope = Scope {
            schema: Some(&empty_schema),
            columns: &[],
            vars: host_scope.vars,
            groups: None,
            aggregates: false,
            windows: false,
            marked: false,
            clause: "a tooltip content expression",
            ..host_scope
        };
        let body_expr = self.with_tooltip_scope(None, |pass| pass.expr(&body_ast, body_scope));
        let ctx = self.tooltip_ctx.take().expect("tooltip ctx restored");
        self.tooltip_ctx = saved_ctx;

        let body_expr = match body_expr? {
            Expr::Literal(ScalarValue::Null, _) => {
                let field = avenger_chart::chart_field("chart", true);
                Expr::Literal(
                    ScalarValue::BinaryView(None),
                    Some(field.metadata().clone().into()),
                )
            }
            expr if is_chart_expr(&expr, Some(&empty_schema)) => expr,
            _ => {
                self.error(
                    body_ast.syntax().text_range(),
                    "A tooltip content expression must return a chart or NULL",
                );
                return None;
            }
        };
        let plan = match LogicalPlanBuilder::empty(true)
            .project(vec![body_expr.alias("chart")])
            .and_then(|b| b.build())
        {
            Ok(plan) => plan,
            Err(e) => {
                self.datafusion_error(call_range, e);
                return None;
            }
        };
        let proto_captures: Vec<TooltipCapture> = ctx
            .captures
            .iter()
            .map(|(column, param, _)| TooltipCapture {
                column: column.clone(),
                param: param.clone(),
                internal: false,
            })
            .collect();
        self.tooltips.push(PlannedTooltip {
            slot,
            plan,
            captures: ctx.captures,
        });
        tooltip.content = Some(TooltipContent {
            slot,
            captures: proto_captures,
        });
        Some(tooltip_fragment_expr(tooltip))
    }

    fn parse_tooltip_options(
        &mut self,
        option_args: &[(String, ast::Expr, TextRange)],
        call_range: TextRange,
    ) -> Option<proto::Tooltip> {
        let Some(spec) = avenger_chart::functions::constructor("tooltip") else {
            self.error(call_range, "Internal error: missing tooltip constructor");
            return None;
        };
        let empty = DFSchema::empty();
        let opt_scope = Scope::constant(&empty, "a tooltip option");
        let mut values = vec![None; spec.params.len()];
        for (name, expr, range) in option_args {
            let Some(pos) = spec
                .params
                .iter()
                .position(|p| p.name.eq_ignore_ascii_case(name))
            else {
                self.error(*range, format!("Unknown tooltip parameter `{name}`"));
                return None;
            };
            let Expr::Literal(scalar, _) = self.expr(expr, opt_scope)? else {
                self.error(
                    *range,
                    format!("Tooltip option `{name}` must be a constant"),
                );
                return None;
            };
            values[pos] = match crate::functions::arg(&scalar) {
                Ok(arg) => arg,
                Err(e) => {
                    self.error(*range, format!("tooltip(): {e}"));
                    return None;
                }
            };
        }
        spec.build(&values)
            .map_err(|e| e.to_string())
            .and_then(|fragment| {
                proto::Tooltip::decode(fragment.message).map_err(|e| e.to_string())
            })
            .map_err(|e| self.error(call_range, format!("tooltip(): {e}")))
            .ok()
    }

    /// Inlines a passive `CREATE COMPONENT` call inside a deferred tooltip body.
    pub(crate) fn inline_tooltip_component(
        &mut self,
        names: &[String],
        call: &ast::CallExpr,
        scope: Scope,
    ) -> Option<Expr> {
        let range = call.syntax().text_range();
        let component = match self.in_scope(&self.components, names) {
            super::script::Found::One(component) => component.clone(),
            _ => {
                self.error(range, format!("Unknown component `{}`", names.join(".")));
                return None;
            }
        };
        let key = component.module.as_ref().map_or_else(
            || component.name.clone(),
            |m| format!("{m}.{}", component.name),
        );
        let (setup_stmts, view_query) = component::split_view(&component.body);
        let active = self.tooltip_ctx.as_ref().is_some_and(|ctx| {
            ctx.active_components
                .iter()
                .any(|c| c.eq_ignore_ascii_case(&key))
        });
        let err = if component.is_tool() {
            Some(format!(
                "Tool `{}` cannot be called inside a tooltip content expression",
                component.name
            ))
        } else if component.focus != avenger_chart::proto::Focus::None {
            Some(format!(
                "Focusable component `{}` cannot be called inside a tooltip content expression",
                component.name
            ))
        } else if active {
            Some(format!(
                "Recursive tooltip component call to `{}`",
                component.name
            ))
        } else if !setup_stmts.is_empty() {
            Some(format!(
                "Component `{}` has setup statements and cannot be used inside a tooltip content expression",
                component.name
            ))
        } else if view_query.is_none() {
            Some(format!("Component `{}` has no view query", component.name))
        } else {
            component
                .params
                .iter()
                .find(|p| p.mode != Mode::In || p.row || p.selection || p.stream.is_some())
                .map(|bad| {
                    format!(
                        "Component `{}` parameter `{}` is not a plain IN parameter; tooltip \
                         components must be passive and read-only",
                        component.name, bad.name
                    )
                })
        };
        if let Some(msg) = err {
            self.error(range, msg);
            return None;
        }
        let view_query = view_query?;
        let mut arg_exprs = Vec::new();
        let mut param_bounds = Vec::new();
        let mut positional = 0usize;
        let param_name_active = self.tooltip_ctx.as_ref()?.param_name.clone();
        for arg in call.arg_list().into_iter().flat_map(|l| l.arguments()) {
            let (target_param, value_expr) = match &arg {
                ast::Argument::Arg(a) => {
                    let Some(p) = component.params.get(positional) else {
                        self.error(
                            a.syntax().text_range(),
                            format!("Too many arguments for component `{}`", component.name),
                        );
                        return None;
                    };
                    positional += 1;
                    (p, a.expr()?)
                }
                ast::Argument::NamedArg(a) => {
                    let name = a.name_ref()?.text()?;
                    let Some(p) = component
                        .params
                        .iter()
                        .find(|p| p.name.eq_ignore_ascii_case(&name))
                    else {
                        self.error(
                            a.syntax().text_range(),
                            format!("Component `{}` has no parameter `{name}`", component.name),
                        );
                        return None;
                    };
                    (p, a.expr()?)
                }
                other => {
                    self.error(
                        other.syntax().text_range(),
                        "Unsupported argument in tooltip component call",
                    );
                    return None;
                }
            };
            if arg_exprs
                .iter()
                .any(|(n, _): &(String, Expr)| n.eq_ignore_ascii_case(&target_param.name))
            {
                self.error(
                    arg.syntax().text_range(),
                    format!("Duplicate argument `{}`", target_param.name),
                );
                return None;
            }
            let param_struct_ty = target_param.open_bound.clone().or_else(|| {
                target_param
                    .ty
                    .as_ref()
                    .and_then(|f| Ty::of_arrow(f.data_type()))
                    .filter(|ty| matches!(ty, Ty::Struct(_)))
            });
            let planned = if param_struct_ty.is_some()
                && is_tooltip_data_expr(&value_expr, &param_name_active)
            {
                self.tooltip_capture_struct(
                    param_struct_ty.as_ref(),
                    value_expr.syntax().text_range(),
                )?
            } else {
                self.expr(&value_expr, scope)?
            };
            let planned = match target_param
                .ty
                .as_ref()
                .and_then(|f| Ty::of_arrow(f.data_type()))
            {
                Some(ty) => self.coerce_to(planned, &ty, scope)?,
                None => planned,
            };
            if let Some(bound) = &target_param.open_bound {
                param_bounds.push((target_param.name.clone(), bound.clone()));
            }
            arg_exprs.push((target_param.name.clone(), planned));
        }
        for param in &component.params {
            if !arg_exprs
                .iter()
                .any(|(n, _)| n.eq_ignore_ascii_case(&param.name))
            {
                let Some(default) = &param.default else {
                    let msg = format!(
                        "Component `{}` missing required argument `{}`",
                        component.name, param.name
                    );
                    self.error(range, msg);
                    return None;
                };
                arg_exprs.push((param.name.clone(), default.clone()));
            }
        }

        if let Some(ctx) = self.tooltip_ctx.as_mut() {
            ctx.active_components.push(key);
        }
        let rows = self.with_tooltip_scope(Some((arg_exprs, param_bounds)), |pass| {
            pass.bodies += 1;
            let rows = match &component.module {
                Some(module) => {
                    pass.module_context.push(module.clone());
                    let result = pass.in_module(|p| p.query(&view_query));
                    pass.module_context.pop();
                    result
                }
                None => pass.query(&view_query),
            };
            pass.bodies -= 1;
            rows
        });
        if let Some(ctx) = self.tooltip_ctx.as_mut() {
            ctx.active_components.pop();
        }
        let plan = rows.plan?;
        if plan.schema().fields().len() != 1
            || !crate::functions::composition::is_chart(plan.schema().field(0))
        {
            let msg = format!(
                "Tooltip component `{}` must return exactly one CHART column",
                component.name
            );
            self.error(range, msg);
            return None;
        }
        Some(Expr::ScalarSubquery(subquery(plan)))
    }
}
