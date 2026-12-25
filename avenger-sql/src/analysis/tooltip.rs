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
}

impl TooltipContext {
    fn find_allowed(&self, name: &str) -> Option<&(String, DataType)> {
        self.allowed_columns
            .iter()
            .find(|(col, _)| col.eq_ignore_ascii_case(name))
    }

    fn capture(&mut self, canonical: &str, data_type: &DataType) -> Expr {
        let param = if let Some((_, existing, _)) = self
            .captures
            .iter()
            .find(|(col, _, _)| col.eq_ignore_ascii_case(canonical))
        {
            existing.clone()
        } else {
            let idx = self.captures.len();
            let param = format!("$__tooltip_{}_{idx}", self.slot);
            self.captures
                .push((canonical.to_string(), param.clone(), data_type.clone()));
            param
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
    for ancestor in node.ancestors() {
        let Some(lambda) = ast::LambdaArg::cast(ancestor) else {
            continue;
        };
        let is_content = lambda
            .name_ref()
            .and_then(|n| n.text())
            .is_some_and(|t| t.eq_ignore_ascii_case("content"));
        if !is_content {
            continue;
        }
        let Some(arg_list) = lambda.syntax().parent().and_then(ast::ArgList::cast) else {
            continue;
        };
        let Some(call) = arg_list.syntax().parent().and_then(ast::CallExpr::cast) else {
            continue;
        };
        if is_tooltip_call_syntax(&call) {
            return true;
        }
    }
    false
}

/// Whether `call` syntactically invokes `tooltip(...)` or `<alias>.tooltip(...)`.
pub(crate) fn is_tooltip_call_syntax(call: &ast::CallExpr) -> bool {
    let Some(names) = call.path().and_then(|p| p.names()) else {
        return false;
    };
    names
        .last()
        .is_some_and(|last| last.eq_ignore_ascii_case("tooltip"))
}

/// Whether `call` has a `content => ...` argument (lambda or regular named arg).
pub(crate) fn has_content_arg(call: &ast::CallExpr) -> bool {
    let Some(list) = call.arg_list() else {
        return false;
    };
    list.arguments().any(|arg| {
        arg.label()
            .and_then(|n| n.text())
            .is_some_and(|t| t.eq_ignore_ascii_case("content"))
    })
}

/// Whether `expr` is a direct `hit.data` syntax reference to the active tooltip parameter.
pub(crate) fn is_tooltip_data_expr(expr: &ast::Expr, param_name: &str) -> bool {
    match unparen_expr(expr.clone()) {
        Some(ast::Expr::PathExpr(path)) => {
            path.path().and_then(|p| p.names()).is_some_and(|names| {
                names.len() == 2
                    && names[0].eq_ignore_ascii_case(param_name)
                    && names[1].eq_ignore_ascii_case("data")
            })
        }
        Some(ast::Expr::FieldExpr(field)) => {
            let Some(base) = field.expr().and_then(unparen_expr) else {
                return false;
            };
            let is_param = match base {
                ast::Expr::PathExpr(path) => {
                    path.path().and_then(|p| p.names()).is_some_and(|names| {
                        names.len() == 1 && names[0].eq_ignore_ascii_case(param_name)
                    })
                }
                _ => false,
            };
            is_param
                && field
                    .name_ref()
                    .and_then(|n| n.text())
                    .is_some_and(|t| t.eq_ignore_ascii_case("data"))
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

fn is_supported_capture_type(ty: &DataType) -> bool {
    !matches!(
        ty,
        DataType::BinaryView
            | DataType::Null
            | DataType::List(_)
            | DataType::LargeList(_)
            | DataType::FixedSizeList(_, _)
            | DataType::Struct(_)
            | DataType::Map(_, _)
            | DataType::Union(_, _)
    ) || false
}

fn is_chart_field(field: &Field) -> bool {
    crate::functions::composition::is_chart(field)
}

fn is_scalar_capture_field(field: &Field) -> bool {
    !is_chart_field(field) && is_supported_capture_type(field.data_type())
}

fn is_scalar_or_value_capture_field(field: &Field) -> bool {
    if is_chart_field(field) {
        return false;
    }
    !matches!(field.data_type(), DataType::Null)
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

/// Builds a `ScalarValue::BinaryView` literal holding a `proto::Fragment` for `Tool.kind`.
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
    let mut push_unique = |name: &str, dt: DataType| {
        if !allowed
            .iter()
            .any(|(existing, _)| existing.eq_ignore_ascii_case(name))
        {
            allowed.push((name.to_string(), dt));
        }
    };
    let Some(schema) = schema else {
        return (grouped, allowed);
    };
    if !grouped {
        for field in schema.fields() {
            if is_scalar_or_value_capture_field(field) {
                push_unique(field.name(), field.data_type().clone());
            }
        }
    } else {
        if let Some(groups) = groups {
            for group in groups {
                if let Expr::Column(col) = group {
                    if let Ok(field) = schema.field_from_column(col) {
                        if is_scalar_or_value_capture_field(field) {
                            push_unique(field.name(), field.data_type().clone());
                        }
                    }
                }
            }
        }
        for w in written {
            if !lifting::expr_aggregates(&w.value) {
                if let Expr::Column(col) = &w.value {
                    if let Ok(field) = schema.field_from_column(col) {
                        if is_scalar_or_value_capture_field(field) {
                            push_unique(field.name(), field.data_type().clone());
                        }
                    }
                }
            } else if !w.text.is_empty() {
                if let Ok((_, field)) = w.value.to_field(schema) {
                    if is_scalar_or_value_capture_field(&field) {
                        push_unique(&w.text, field.data_type().clone());
                    }
                }
            }
        }
    }
    // Keep helper unused-warning free on strict scalar check.
    let _ = is_scalar_capture_field;
    (grouped, allowed)
}

impl Pass<'_> {
    /// Handles a `FieldExpr` while inside a deferred tooltip lambda body.
    /// Returns `Some(result)` when the expression accesses the tooltip hit parameter.
    pub(crate) fn tooltip_field_expr(
        &mut self,
        field: &ast::FieldExpr,
        _scope: Scope,
    ) -> Option<Option<Expr>> {
        let param_name = self.tooltip_ctx.as_ref()?.param_name.clone();
        let inner = field.expr().and_then(unparen_expr)?;
        // `<param>.data.<col>`
        if is_tooltip_data_expr(&inner, &param_name) {
            let name_ref = field.name_ref()?;
            let col_name = name_ref.text()?;
            return Some(self.tooltip_capture_column(&col_name, name_ref.syntax().text_range()));
        }
        // `<param>.data` or `<param>.<unknown>`
        if let ast::Expr::PathExpr(path) = inner {
            let names = path.path().and_then(|p| p.names())?;
            if names.len() == 1 && names[0].eq_ignore_ascii_case(&param_name) {
                let name_ref = field.name_ref()?;
                let member = name_ref.text()?;
                let at = name_ref.syntax().text_range();
                if member.eq_ignore_ascii_case("data") {
                    return Some(self.tooltip_capture_struct(None, at));
                }
                self.error(
                    at,
                    format!("`{param_name}` has no field `{member}`; use `{param_name}.data.<column>` or `{param_name}.data`"),
                );
                return Some(None);
            }
        }
        None
    }

    /// Handles a `PathExpr` while inside a deferred tooltip lambda body.
    /// Returns `Some(result)` when the path starts with the tooltip hit parameter.
    pub(crate) fn tooltip_path_expr(
        &mut self,
        path: &ast::Path,
        _scope: Scope,
    ) -> Option<Option<Expr>> {
        let param_name = self.tooltip_ctx.as_ref()?.param_name.clone();
        let refs: Vec<ast::NameRef> = path.name_refs().collect();
        let names: Vec<String> = refs.iter().map(|n| n.text()).collect::<Option<_>>()?;
        if !names[0].eq_ignore_ascii_case(&param_name) {
            return None;
        }
        let range = path.syntax().text_range();
        let def = self.tooltip_ctx.as_ref()?.param_def;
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
        match names.as_slice() {
            [_] => {
                self.error(
                    range,
                    format!("Use `{param_name}.data.<column>` or `{param_name}.data` instead of bare `{param_name}`"),
                );
                Some(None)
            }
            [_, data] if data.eq_ignore_ascii_case("data") => {
                Some(self.tooltip_capture_struct(None, range))
            }
            [_, data, col] if data.eq_ignore_ascii_case("data") => {
                Some(self.tooltip_capture_column(col, refs[2].syntax().text_range()))
            }
            [_, other, ..] => {
                self.error(
                    refs[1].syntax().text_range(),
                    format!("`{param_name}` has no field `{other}`; use `{param_name}.data.<column>` or `{param_name}.data`"),
                );
                Some(None)
            }
            _ => {
                self.error(
                    range,
                    format!("Use `{param_name}.data.<column>` or `{param_name}.data`"),
                );
                Some(None)
            }
        }
    }

    fn tooltip_capture_column(&mut self, name: &str, range: TextRange) -> Option<Expr> {
        let ctx = self.tooltip_ctx.as_mut()?;
        let Some((canonical, dt)) = ctx.find_allowed(name).cloned() else {
            let msg = if ctx.grouped {
                format!(
                    "`{name}` is not available on this grouped mark's tooltip; only group keys, \
                     non-aggregate channels, and mark outputs can be captured"
                )
            } else {
                format!("No scalar column `{name}` exists on this mark for tooltip capture")
            };
            self.error(range, msg);
            return None;
        };
        if matches!(
            dt,
            DataType::List(_)
                | DataType::LargeList(_)
                | DataType::FixedSizeList(_, _)
                | DataType::Struct(_)
                | DataType::Map(_, _)
                | DataType::Union(_, _)
        ) {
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
                        let msg = if ctx.grouped {
                            format!(
                                "Required field `{fname}` is not available on this grouped mark's \
                                 tooltip"
                            )
                        } else {
                            format!(
                                "Required field `{fname}` is not a column on this mark for tooltip \
                                 capture"
                            )
                        };
                        self.error(range, msg);
                        return None;
                    };
                    let actual_ty = Ty::of_arrow(&dt);
                    let compatible = library::exact(&dt, fty)
                        || actual_ty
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
            Some(_) | None => ctx
                .allowed_columns
                .iter()
                .filter(|(_, dt)| {
                    !matches!(
                        dt,
                        DataType::List(_)
                            | DataType::LargeList(_)
                            | DataType::FixedSizeList(_, _)
                            | DataType::Struct(_)
                            | DataType::Map(_, _)
                            | DataType::Union(_, _)
                    )
                })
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
        let expr = datafusion::functions::core::expr_fn::named_struct(struct_args);
        Some(expr)
    }

    /// Compiles a `tools.tooltip(..., content => hit -> ...)` call attached to a mark.
    pub(crate) fn tooltip_content_call(
        &mut self,
        call: &ast::CallExpr,
        call_range: TextRange,
        written: &[lifting::Written],
        host_scope: Scope,
    ) -> Option<Expr> {
        if self.tooltip_ctx.is_some() {
            self.error(
                call_range,
                "A tooltip content expression cannot attach nested tooltips",
            );
            return None;
        }
        let list = call.arg_list()?;
        let mut lambda_arg: Option<ast::LambdaArg> = None;
        let mut option_args: Vec<(String, ast::Expr, TextRange)> = Vec::new();
        let mut ok = true;
        for arg in list.arguments() {
            match arg {
                ast::Argument::LambdaArg(lambda) => {
                    let is_content = lambda
                        .name_ref()
                        .and_then(|n| n.text())
                        .is_some_and(|t| t.eq_ignore_ascii_case("content"));
                    if !is_content {
                        self.unexpected_lambda(&lambda);
                        ok = false;
                        continue;
                    }
                    if lambda_arg.is_some() {
                        self.error(
                            lambda.syntax().text_range(),
                            "Duplicate named argument: content",
                        );
                        ok = false;
                        continue;
                    }
                    lambda_arg = Some(lambda);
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
                        continue;
                    }
                    if lower == "content" {
                        self.error(
                            named.syntax().text_range(),
                            "`content` requires a lambda with one parameter, such as `content => hit -> ...`",
                        );
                        ok = false;
                        continue;
                    }
                    let Some(expr) = named.expr() else {
                        ok = false;
                        continue;
                    };
                    option_args.push((lower, expr, named.syntax().text_range()));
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
        let Some(lambda) = lambda_arg else {
            return None;
        };
        let params: Vec<ast::Name> = lambda.names().collect();
        if params.len() != 1 {
            self.error(
                lambda.syntax().text_range(),
                "`tooltip(content => ...)` requires a lambda with exactly one parameter, such as `hit -> ...`",
            );
            return None;
        }
        let Some(param_name) = params[0].text() else {
            return None;
        };
        let param_def = params[0].syntax().text_range();
        let Some(body_ast) = lambda.expr() else {
            self.error(lambda.syntax().text_range(), "Missing tooltip lambda body");
            return None;
        };
        if !ok {
            return None;
        }
        // Build the base `proto::Tooltip` using the existing constructor for constant options.
        let mut tooltip = self.parse_tooltip_options(&option_args, call_range)?;

        let (grouped, allowed_columns) =
            allowed_capture_columns(host_scope.schema, written, host_scope.groups);
        let slot = self.tooltips.len() as u32;
        let saved_ctx = self.tooltip_ctx.replace(TooltipContext {
            slot,
            param_name,
            param_def,
            grouped,
            allowed_columns,
            captures: Vec::new(),
            active_components: Vec::new(),
        });
        let saved_outers = std::mem::take(&mut self.outers);
        let saved_with = std::mem::take(&mut self.with_names);
        let saved_locals = std::mem::take(&mut self.locals);
        let saved_groups = std::mem::take(&mut self.group_rows);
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
        let body_expr = self.expr(&body_ast, body_scope);
        self.outers = saved_outers;
        self.with_names = saved_with;
        self.locals = saved_locals;
        self.group_rows = saved_groups;
        let ctx = self.tooltip_ctx.take().expect("tooltip ctx restored");
        self.tooltip_ctx = saved_ctx;

        let body_expr = body_expr?;
        let body_expr = if matches!(&body_expr, Expr::Literal(ScalarValue::Null, _)) {
            let field = avenger_chart::chart_field("chart", true);
            Expr::Literal(
                ScalarValue::BinaryView(None),
                Some(field.metadata().clone().into()),
            )
        } else if is_chart_expr(&body_expr, Some(&empty_schema)) {
            body_expr
        } else {
            self.error(
                body_ast.syntax().text_range(),
                "A tooltip content expression must return a chart or NULL",
            );
            return None;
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
        let mut values: Vec<Option<avenger_chart::functions::Arg>> = vec![None; spec.params.len()];
        for (name, expr, range) in option_args {
            let Some(pos) = spec
                .params
                .iter()
                .position(|p| p.name.eq_ignore_ascii_case(name))
            else {
                self.error(*range, format!("Unknown tooltip parameter `{name}`"));
                return None;
            };
            let planned = self.expr(expr, opt_scope)?;
            let scalar = match planned {
                Expr::Literal(val, _) => val,
                _ => {
                    self.error(
                        *range,
                        format!("Tooltip option `{name}` must be a constant"),
                    );
                    return None;
                }
            };
            match crate::functions::arg(&scalar) {
                Ok(arg) => values[pos] = arg,
                Err(e) => {
                    self.error(*range, format!("tooltip(): {e}"));
                    return None;
                }
            }
        }
        let fragment = match spec.build(&values) {
            Ok(fragment) => fragment,
            Err(e) => {
                self.error(call_range, format!("tooltip(): {e}"));
                return None;
            }
        };
        match proto::Tooltip::decode(fragment.message) {
            Ok(tooltip) => Some(tooltip),
            Err(e) => {
                self.error(call_range, format!("tooltip(): {e}"));
                None
            }
        }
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
        let key = match &component.module {
            Some(m) => format!("{m}.{}", component.name),
            None => component.name.clone(),
        };
        if component.is_tool {
            self.error(
                range,
                format!(
                    "Tool `{}` cannot be called inside a tooltip content expression",
                    component.name
                ),
            );
            return None;
        }
        if component.focus != avenger_chart::proto::Focus::None {
            self.error(
                range,
                format!(
                    "Focusable component `{}` cannot be called inside a tooltip content expression",
                    component.name
                ),
            );
            return None;
        }
        if let Some(ctx) = &self.tooltip_ctx {
            if ctx
                .active_components
                .iter()
                .any(|c| c.eq_ignore_ascii_case(&key))
            {
                self.error(
                    range,
                    format!("Recursive tooltip component call to `{}`", component.name),
                );
                return None;
            }
        }
        let (setup_stmts, view_query) = component::split_view(&component.body);
        if !setup_stmts.is_empty() {
            self.error(
                range,
                format!(
                    "Component `{}` has setup statements and cannot be used inside a tooltip content expression",
                    component.name
                ),
            );
            return None;
        }
        let Some(view_query) = view_query else {
            self.error(
                range,
                format!("Component `{}` has no view query", component.name),
            );
            return None;
        };
        for param in &component.params {
            if param.mode != Mode::In || param.row || param.selection || param.stream.is_some() {
                self.error(
                    range,
                    format!(
                        "Component `{}` parameter `{}` is not a plain IN parameter; tooltip \
                         components must be passive and read-only",
                        component.name, param.name
                    ),
                );
                return None;
            }
        }
        let mut arg_exprs: Vec<(String, Expr)> = Vec::new();
        let mut param_bounds: Vec<(String, Ty)> = Vec::new();
        let mut positional = 0usize;
        let param_name_active = self.tooltip_ctx.as_ref()?.param_name.clone();
        if let Some(list) = call.arg_list() {
            for arg in list.arguments() {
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
                    .any(|(n, _)| n.eq_ignore_ascii_case(&target_param.name))
                {
                    self.error(
                        arg.syntax().text_range(),
                        format!("Duplicate argument `{}`", target_param.name),
                    );
                    return None;
                }
                let val_range = value_expr.syntax().text_range();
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
                    self.tooltip_capture_struct(param_struct_ty.as_ref(), val_range)?
                } else {
                    self.expr(&value_expr, scope)?
                };
                let planned = if let Some(expected) = &target_param.ty {
                    if let Some(ty) = Ty::of_arrow(expected.data_type()) {
                        self.coerce_to(planned, &ty, scope)?
                    } else {
                        planned
                    }
                } else {
                    planned
                };
                if let Some(bound) = &target_param.open_bound {
                    param_bounds.push((target_param.name.clone(), bound.clone()));
                }
                arg_exprs.push((target_param.name.clone(), planned));
            }
        }
        for param in &component.params {
            if !arg_exprs
                .iter()
                .any(|(n, _)| n.eq_ignore_ascii_case(&param.name))
            {
                if let Some(default) = &param.default {
                    arg_exprs.push((param.name.clone(), default.clone()));
                } else {
                    self.error(
                        range,
                        format!(
                            "Component `{}` missing required argument `{}`",
                            component.name, param.name
                        ),
                    );
                    return None;
                }
            }
        }

        if let Some(ctx) = self.tooltip_ctx.as_mut() {
            ctx.active_components.push(key.clone());
        }
        let saved_params = std::mem::replace(&mut self.params, arg_exprs);
        let saved_bounds = std::mem::replace(&mut self.param_bounds, param_bounds);
        let saved_with = std::mem::take(&mut self.with_names);
        let saved_outers = std::mem::take(&mut self.outers);
        let saved_columns = std::mem::take(&mut self.table_columns);
        let saved_records = std::mem::take(&mut self.param_records);
        let saved_groups = std::mem::take(&mut self.group_rows);
        self.bodies += 1;
        let rows = match &component.module {
            Some(module) => {
                self.module_context.push(module.clone());
                let result = self.in_module(|pass| pass.query(&view_query));
                self.module_context.pop();
                result
            }
            None => self.query(&view_query),
        };
        self.bodies -= 1;
        self.params = saved_params;
        self.param_bounds = saved_bounds;
        self.with_names = saved_with;
        self.outers = saved_outers;
        self.table_columns = saved_columns;
        self.param_records = saved_records;
        self.group_rows = saved_groups;
        if let Some(ctx) = self.tooltip_ctx.as_mut() {
            ctx.active_components.pop();
        }
        let plan = rows.plan?;
        if plan.schema().fields().len() != 1
            || !crate::functions::composition::is_chart(plan.schema().field(0))
        {
            self.error(
                range,
                format!(
                    "Tooltip component `{}` must return exactly one CHART column",
                    component.name
                ),
            );
            return None;
        }
        Some(Expr::ScalarSubquery(subquery(plan)))
    }
}
