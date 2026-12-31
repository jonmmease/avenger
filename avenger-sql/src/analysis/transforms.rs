//! The transforms of avenger-datafusion-transforms whose arguments read other scopes than a row:
//! `lump`, whose `weight` reads the rows of each category and whose `keep` reads the categories,
//! and the table function `impute`, of a pipe `CALL` and of `FROM`.
//!
//! A call of `lump` plans as the placeholder window of [`lump::window`], whose type is the lump's
//! struct, and the window node of its projection plans it through
//! [`avenger_datafusion_transforms::plan_windows`].

use std::sync::Arc;

use avenger_datafusion_rasterize::{RasterAxis, Rasterize};
use avenger_datafusion_transforms::{
    impute::{self, ImputeCall, Named},
    lump::{self, Keep, LumpCall, Nulls},
    table_function::{constant, ArgAt, ArgError},
};
use avenger_scales::scales::{
    geo::{LongitudeScale, MercatorLatScale, MillerLatScale, SinLatScale, MERCATOR_MAX_LAT},
    linear::LinearScale,
    log::LogScale,
    pow::PowScale,
    symlog::SymlogScale,
    time::TimeScale,
    ScaleImpl,
};
use avenger_sql_syntax::{
    ast::{self, AstNode},
    FunctionRole, TextRange,
};
use datafusion::{
    arrow::datatypes::{DataType, Field},
    common::{
        tree_node::{Transformed, TreeNode, TreeNodeRecursion},
        Column, DFSchema, ScalarValue,
    },
    logical_expr::{cast, expr::Placeholder, lit, utils::find_aggregate_exprs, Expr},
};

use super::{
    expr::Scope,
    model::{CallForm, Definition, EnumValue},
    query::alias_name,
    rows::{Col, Rows},
    Pass,
};
use crate::{
    library::{Need, Over},
    types,
};

/// The arguments of a call: the positional ones, and the named ones with their names in lower
/// case, each with its range.
pub(super) struct Arguments {
    pub(super) positional: Vec<(ast::Expr, TextRange)>,
    pub(super) named: Vec<(String, ast::Expr, TextRange)>,
}

/// The columns that `expr` reads outside its aggregates and its occurrences of `category`.
fn bare_columns(expr: &Expr, category: &Expr) -> Vec<Column> {
    let stripped = expr.clone().transform_down(|e| {
        let found = matches!(e, Expr::AggregateFunction(_)) || e == *category;
        match found {
            true => Ok(Transformed::new(
                Expr::Literal(ScalarValue::Null, None),
                true,
                TreeNodeRecursion::Jump,
            )),
            false => Ok(Transformed::no(e)),
        }
    });
    match stripped {
        Ok(stripped) => stripped.data.column_refs().into_iter().cloned().collect(),
        Err(_) => Vec::new(),
    }
}

/// Whether `ty` is a temporal type (`DATE`, `DATETIME`, or `TIMESTAMP`) that defaults to `'time'`.
fn is_temporal_axis(ty: &DataType) -> bool {
    matches!(
        ty,
        DataType::Date32 | DataType::Date64 | DataType::Timestamp(_, _)
    )
}

/// Key identifying an auto-fitted `rasterize(...)` axis domain within a single `AGGREGATE`.
#[derive(Clone, PartialEq)]
pub(super) struct RasterDomainKey {
    expr: Expr,
    scale_type: &'static str,
    base: Option<u64>,
    exponent: Option<u64>,
    constant: Option<u64>,
}

impl RasterDomainKey {
    fn new(expr: &Expr, scale: &ParsedRasterScale) -> Self {
        Self {
            expr: expr.clone(),
            scale_type: scale.scale_type,
            base: scale.base.map(f64::to_bits),
            exponent: scale.exponent.map(f64::to_bits),
            constant: scale.constant.map(f64::to_bits),
        }
    }
}

/// An auto-fitted `rasterize(...)` axis domain deferred until the enclosing pipe `AGGREGATE`
/// builds a single shared 1-row fit plan over all distinct axes.
#[derive(Clone)]
pub(super) struct PendingRasterDomain {
    pub(super) key: RasterDomainKey,
    pub(super) placeholder_id: String,
    pub(super) summary_name: String,
    pub(super) column_name: String,
    pub(super) summary: Expr,
    pub(super) domain: Expr,
    pub(super) field: Arc<Field>,
}

/// A validated and normalized `x_scale` / `y_scale` specification for `rasterize(...)`.
struct ParsedRasterScale {
    scale_type: &'static str,
    base: Option<f64>,
    exponent: Option<f64>,
    constant: Option<f64>,
}

impl ParsedRasterScale {
    fn default_for(axis_ty: &DataType) -> Self {
        Self {
            scale_type: if is_temporal_axis(axis_ty) {
                "time"
            } else {
                "linear"
            },
            base: None,
            exponent: None,
            constant: None,
        }
    }

    fn to_axis(&self, values: Expr, size: Expr, domain: Option<Expr>) -> RasterAxis {
        let scale: Arc<dyn ScaleImpl> = match self.scale_type {
            "linear" => Arc::new(LinearScale),
            "log" => Arc::new(LogScale),
            "pow" => Arc::new(PowScale),
            "symlog" => Arc::new(SymlogScale),
            "time" => Arc::new(TimeScale),
            "longitude" => Arc::new(LongitudeScale),
            "mercator_lat" => Arc::new(MercatorLatScale),
            "miller_lat" => Arc::new(MillerLatScale),
            "sin_lat" => Arc::new(SinLatScale),
            other => unreachable!("validated raster scale type: {other}"),
        };
        let mut axis = RasterAxis::new(values, scale, size);
        if let Some(base) = self.base {
            axis = axis.with_option("base", base.into());
        }
        if let Some(exponent) = self.exponent {
            axis = axis.with_option("exponent", exponent.into());
        }
        if let Some(constant) = self.constant {
            axis = axis.with_option("constant", constant.into());
        }
        if let Some(domain) = domain {
            axis = axis.with_domain(domain);
        }
        axis
    }

    fn to_expr(&self, pass: &Pass<'_>) -> Expr {
        Pass::constructed_struct(
            vec![
                pass.string_literal("type"),
                pass.string_literal(self.scale_type),
                pass.string_literal("base"),
                lit(ScalarValue::Float64(self.base)),
                pass.string_literal("exponent"),
                lit(ScalarValue::Float64(self.exponent)),
                pass.string_literal("constant"),
                lit(ScalarValue::Float64(self.constant)),
            ],
            Vec::new(),
        )
    }
}

impl Pass<'_> {
    /// The arguments of `arguments`, or `None` after an error: the positional arguments come
    /// before the named ones, and `function` takes no `TABLE` argument among them.
    pub(super) fn arguments(
        &mut self,
        arguments: impl Iterator<Item = ast::Argument>,
        function: &str,
    ) -> Option<Arguments> {
        let mut args = Arguments {
            positional: Vec::new(),
            named: Vec::new(),
        };
        let mut ok = true;
        for argument in arguments {
            let at = argument.syntax().text_range();
            match &argument {
                ast::Argument::Arg(arg) => {
                    if !args.named.is_empty() {
                        self.error(at, "A positional argument comes before the named arguments");
                        ok = false;
                    }
                    match arg.expr() {
                        Some(expr) => args.positional.push((expr, at)),
                        None => ok = false,
                    }
                }
                ast::Argument::NamedArg(arg) => {
                    let name = arg.name_ref().and_then(|name| name.text());
                    match (name, arg.expr()) {
                        (Some(name), Some(expr)) => {
                            let name = name.to_ascii_lowercase();
                            if args.named.iter().any(|(seen, ..)| *seen == name) {
                                self.error(
                                    at,
                                    format!("The argument {name} of {function} is given twice"),
                                );
                                ok = false;
                            }
                            args.named.push((name, expr, at));
                        }
                        _ => ok = false,
                    }
                }
                ast::Argument::LambdaArg(arg) => {
                    self.unexpected_lambda(arg);
                    ok = false;
                    continue;
                }
                ast::Argument::TableArg(_) | ast::Argument::NamedTableArg(_) => {
                    self.error(at, format!("{function} takes no TABLE argument here"));
                    ok = false;
                }
            }
        }
        ok.then_some(args)
    }

    /// The string literal `expr`, the argument `name` of `function`, such as a column name.
    fn literal_text(&mut self, expr: &ast::Expr, function: &str, name: &str) -> Option<String> {
        let at = expr.syntax().text_range();
        let empty = DFSchema::empty();
        let planned = self.expr(expr, Scope::constant(&empty, "a constant argument"))?;
        match planned {
            Expr::Literal(ScalarValue::Utf8(Some(value)), _)
            | Expr::Literal(ScalarValue::Utf8View(Some(value)), _)
            | Expr::Literal(ScalarValue::LargeUtf8(Some(value)), _) => Some(value),
            _ => {
                self.error(
                    at,
                    format!("The argument {name} of {function} must be a STRING literal"),
                );
                None
            }
        }
    }

    /// The `STRING` literal or variable `expr`, the argument `name` of `function`.
    fn text_value(
        &mut self,
        expr: &ast::Expr,
        function: &str,
        name: &str,
        scope: Scope,
    ) -> Option<Expr> {
        let at = expr.syntax().text_range();
        let empty = DFSchema::empty();
        let planned = self.expr(expr, Scope::constant(&empty, "a constant argument"))?;
        let text = |ty: &datafusion::arrow::datatypes::DataType| {
            matches!(
                ty,
                datafusion::arrow::datatypes::DataType::Utf8
                    | datafusion::arrow::datatypes::DataType::Utf8View
                    | datafusion::arrow::datatypes::DataType::LargeUtf8
            )
        };
        let ok = match &planned {
            Expr::Literal(value, _) => value.try_as_str().flatten().is_some(),
            planned if crate::library::is_parameter(planned) => {
                self.type_of(planned, scope).is_some_and(|ty| text(&ty))
            }
            _ => false,
        };
        match ok {
            true => Some(planned),
            false => {
                self.error(
                    at,
                    format!(
                        "The argument {name} of {function} must be a STRING literal or variable"
                    ),
                );
                None
            }
        }
    }

    /// A call of `lump`: the lump of each row's category, as a placeholder window.
    /// Records the named arguments of `args` that are string literals and that the parameters of
    /// `function` take as one value of a set, after its call planned.
    fn record_enum_options(&mut self, function: &str, args: &Arguments) {
        let function = self.library.get(function).expect("the function");
        for (name, expr, _) in &args.named {
            if let Some(range) = super::expr::string_literal(expr) {
                if function.takes_one_of(name) {
                    self.model.enum_values.push(EnumValue {
                        range,
                        param: name.clone(),
                    });
                }
            }
        }
    }

    pub(super) fn lump(
        &mut self,
        call: &ast::CallExpr,
        scope: Scope,
        range: TextRange,
    ) -> Option<Expr> {
        if !scope.windows {
            self.error(
                range,
                format!("Analytic function lump not allowed in {}", scope.clause),
            );
            return None;
        }
        let list = call.arg_list();
        if let Some(list) = &list {
            let clauses = list.distinct_kw().is_some()
                || list.star_arg().is_some()
                || list.null_treatment().is_some()
                || list.call_where().is_some()
                || list.order_by().is_some()
                || list.having_clause().is_some()
                || list.call_group_by().is_some()
                || list.call_limit().is_some();
            if clauses {
                self.error(
                    range,
                    "lump takes its category and named arguments, and no other clause",
                );
                return None;
            }
        }
        // In a mark's channel, a lump without `OVER` takes the whole input.
        let over = call.over_clause();
        if over.is_none() && !scope.marked {
            self.error(
                range,
                "Analytic function lump cannot be called without an OVER clause",
            );
            return None;
        }
        let args = self.arguments(list.iter().flat_map(|list| list.arguments()), "lump")?;
        let [(category, _)] = args.positional.as_slice() else {
            self.error(range, "lump takes one positional argument, the category");
            return None;
        };
        let function = self.library.get("lump").expect("lump is in the library");
        for (name, _, at) in &args.named {
            if name == "category" || function.param_named(name).is_none() {
                self.error(*at, format!("lump has no parameter named `{name}`"));
                return None;
            }
        }
        let named = |name: &str| (args.named.iter()).find(|(n, ..)| n == name);

        let at = category.syntax().text_range();
        let category = self.expr(category, scope.arguments())?;
        self.check_key(&category, scope.arguments(), at, "lump")?;
        let partition = match &over {
            Some(over) => {
                self.over(
                    over,
                    "lump",
                    Over::Required {
                        order_by: Need::Forbidden,
                        frame: false,
                    },
                    scope.arguments(),
                )?
                .partition
            }
            None => Vec::new(),
        };
        // The weight: an aggregate of the rows of each category.
        let weight = match named("weight") {
            Some((_, expr, _)) => {
                let at = expr.syntax().text_range();
                let weight_scope = Scope {
                    clause: "the weight of lump",
                    windows: false,
                    ..scope.aggregates()
                };
                let saved_lod = self.suspend_lod();
                let weight = self.expr(expr, weight_scope);
                self.restore_lod(saved_lod);
                let weight = weight?;
                if find_aggregate_exprs([&weight]).is_empty() {
                    self.error(at, "The weight of lump is an aggregate of the rows of each category, such as SUM(tons)");
                    return None;
                }
                if let Some(column) = bare_columns(&weight, &category).first() {
                    self.error(at, format!("The weight of lump reads the rows of each category through aggregates, and {} is not in one", column.name));
                    return None;
                }
                let ty = self.type_of(&weight, scope)?;
                if !ty.is_numeric() && !ty.is_null() {
                    let ty = types::googlesql_name(&ty);
                    self.error(at, format!("The weight of lump is a number; found {ty}"));
                    return None;
                }
                Some(weight)
            }
            None => None,
        };
        // `n` or `keep`.
        let keep = match (named("n"), named("keep")) {
            (Some((_, expr, _)), None) => {
                let at = expr.syntax().text_range();
                let empty = DFSchema::empty();
                match self.expr(expr, Scope::constant(&empty, "the n of lump"))? {
                    n @ Expr::Literal(ScalarValue::Int64(Some(1..)), _) => Keep::First(n),
                    // A variable below 1 keeps no category.
                    n if crate::library::is_parameter(&n)
                        && self.type_of(&n, scope).is_some_and(|ty| ty.is_integer()) =>
                    {
                        Keep::First(n)
                    }
                    _ => {
                        self.error(
                            at,
                            "The n of lump is a positive INT64 literal or an INT64 variable",
                        );
                        return None;
                    }
                }
            }
            (None, Some((_, expr, _))) => {
                let at = expr.syntax().text_range();
                let ranked =
                    lump::ranked(weight.as_ref().unwrap_or(&lump::count_star()), &category);
                let keep_scope = Scope {
                    clause: "the keep of lump",
                    groups: None,
                    ..scope.aggregates().windows()
                };
                let saved = self.categories.replace(ranked);
                let saved_lod = self.suspend_lod();
                let keep = self.expr(expr, keep_scope);
                self.restore_lod(saved_lod);
                self.categories = saved;
                let keep = keep?;
                if let Some(column) = bare_columns(&keep, &category).first() {
                    self.error(at, format!("The keep of lump reads the rows of each category through aggregates, such as SUM(tons) > 10, and {} is not in one", column.name));
                    return None;
                }
                let ty = self.type_of(&keep, scope)?;
                if !matches!(
                    ty,
                    datafusion::arrow::datatypes::DataType::Boolean
                        | datafusion::arrow::datatypes::DataType::Null
                ) {
                    let ty = types::googlesql_name(&ty);
                    self.error(
                        at,
                        format!("The keep of lump is a condition, a BOOL; found {ty}"),
                    );
                    return None;
                }
                Keep::Condition(keep)
            }
            _ => {
                self.error(range, "lump takes exactly one of n and keep");
                return None;
            }
        };
        let other = match named("other") {
            Some((_, expr, _)) => self.text_value(expr, "lump", "other", scope)?,
            None => Expr::Literal(ScalarValue::Utf8(Some("Other".to_string())), None),
        };
        let null_category = match named("null_category") {
            Some((_, expr, at)) => {
                let at = *at;
                let mode = self.text_value(expr, "lump", "null_category", scope)?;
                match mode
                    .as_literal()
                    .and_then(|value| value.try_as_str())
                    .flatten()
                {
                    Some(name) if Nulls::parse(name).is_none() => {
                        self.error(at, format!("The null_category of lump is 'keep', 'other' or 'drop'; found '{name}'"));
                        return None;
                    }
                    _ => mode,
                }
            }
            None => Nulls::Keep.expr(),
        };
        let category_type = self.type_of(&category, scope)?;
        let id = self.qualifiers.fresh("lump").table().to_string();
        let expr = lump::window(
            LumpCall {
                category,
                partition,
                weight,
                keep,
                other,
                null_category,
            },
            &id,
        );
        let ty = types::googlesql_name(&category_type);
        self.model.calls.push(CallForm {
            range,
            form: format!(
                "lump({ty}) -> STRUCT<value {ty}, other STRING, weight FLOAT64, category_count INT64>"
            ).into(),
            index: None,
        });
        self.record_enum_options("lump", &args);
        Some(expr)
    }

    /// A call of `rasterize`: bins rows into a 1D or 2D pixel grid through axis scales and
    /// aggregates each cell into a dense `ARRAY` inside a `Raster1D` / `Raster2D` struct.
    pub(super) fn rasterize(
        &mut self,
        call: &ast::CallExpr,
        scope: Scope,
        range: TextRange,
    ) -> Option<Expr> {
        if scope.raster_cell {
            self.error(range, "rasterize cannot be nested inside rasterize");
            return None;
        }
        if !scope.aggregates {
            let message = match scope.clause {
                super::expr::ARGUMENT => "Aggregations of aggregations are not allowed".to_string(),
                clause => format!("Aggregate function rasterize not allowed in {clause}"),
            };
            self.error(range, message);
            return None;
        }
        if let Some(over) = call.over_clause() {
            self.error(
                over.syntax().text_range(),
                "rasterize does not support an OVER clause",
            );
            return None;
        }
        let list = call.arg_list();
        if let Some(list) = &list {
            if list.distinct_kw().is_some() {
                self.error(range, "rasterize does not support DISTINCT");
                return None;
            }
            if list.star_arg().is_some() {
                self.error(range, "rasterize takes an aggregate expression, not *");
                return None;
            }
            if list.null_treatment().is_some() {
                self.error(
                    range,
                    "IGNORE NULLS and RESPECT NULLS are not supported on rasterize",
                );
                return None;
            }
            if let Some(condition) = list.call_where() {
                self.error(
                    condition.syntax().text_range(),
                    "rasterize Function does not support WHERE modifier",
                );
                return None;
            }
            if let Some(order) = list.order_by() {
                self.error(
                    order.range(),
                    "rasterize does not support ORDER BY in arguments",
                );
                return None;
            }
            if let Some(having) = list.having_clause() {
                self.error(
                    having.syntax().text_range(),
                    "rasterize does not support HAVING MAX or HAVING MIN",
                );
                return None;
            }
            if let Some(gb) = list.call_group_by() {
                self.error(
                    gb.syntax().text_range(),
                    "rasterize does not support GROUP BY in arguments",
                );
                return None;
            }
            if let Some(limit) = list.call_limit() {
                self.error(
                    limit.range(),
                    "Aggregate function rasterize does not support LIMIT in arguments",
                );
                return None;
            }
        }
        let args = self.arguments(list.iter().flat_map(|list| list.arguments()), "rasterize")?;
        let [(agg_ast, agg_range)] = args.positional.as_slice() else {
            self.error(
                range,
                "rasterize takes one positional argument, the cell aggregate expression",
            );
            return None;
        };
        for (name, _, at) in &args.named {
            if !matches!(
                name.as_str(),
                "x" | "width" | "x_domain" | "x_scale" | "y" | "height" | "y_domain" | "y_scale"
            ) {
                self.error(*at, format!("rasterize has no parameter named `{name}`"));
                return None;
            }
        }
        let named = |name: &str| args.named.iter().find(|(n, ..)| n == name);
        let Some((_, x_ast, _)) = named("x") else {
            self.error(range, "rasterize requires named argument `x`");
            return None;
        };
        let Some((_, width_ast, _)) = named("width") else {
            self.error(range, "rasterize requires named argument `width`");
            return None;
        };
        let y_pair = match (named("y"), named("height")) {
            (Some((_, y_ast, _)), Some((_, height_ast, _))) => Some((y_ast, height_ast)),
            (Some(_), None) => {
                self.error(range, "rasterize with `y` also requires `height`");
                return None;
            }
            (None, Some(_)) => {
                self.error(range, "rasterize with `height` also requires `y`");
                return None;
            }
            (None, None) => {
                if let Some((opt, _, at)) = named("y_domain").or_else(|| named("y_scale")) {
                    self.error(
                        *at,
                        format!("rasterize cannot use `{opt}` without `y` and `height`"),
                    );
                    return None;
                }
                None
            }
        };

        // Analyze arg 0 in per-cell aggregate scope.
        let agg_scope = Scope {
            clause: "an aggregate of rasterize",
            windows: false,
            groups: None,
            having_inputs: None,
            marked: false,
            raster_cell: true,
            ..scope.aggregates()
        };
        let planned_agg = self.expr(agg_ast, agg_scope)?;
        let cell_aggregate = self.check_raster_aggregate(planned_agg, *agg_range)?;

        // Analyze axis coordinates, dimensions, domains, and scale specs.
        let row_scope = Scope {
            marked: false,
            raster_cell: false,
            ..scope.arguments()
        };
        let (x_expr, x_ty, width_expr, x_scale, x_domain) = self.raster_axis_args(
            "x",
            "width",
            "x_domain",
            "x_scale",
            x_ast,
            width_ast,
            named("x_domain").map(|(_, e, _)| e),
            named("x_scale").map(|(_, e, _)| e),
            row_scope,
        )?;
        let y_args = match y_pair {
            Some((y_ast, height_ast)) => Some(self.raster_axis_args(
                "y",
                "height",
                "y_domain",
                "y_scale",
                y_ast,
                height_ast,
                named("y_domain").map(|(_, e, _)| e),
                named("y_scale").map(|(_, e, _)| e),
                row_scope,
            )?),
            None => None,
        };

        let schema = scope.schema?;
        if self.raster_domains.is_none() {
            self.error(
                range,
                format!(
                    "Aggregate function rasterize not allowed in {}",
                    scope.clause
                ),
            );
            return None;
        }

        let inner_agg_type = self.type_of(&cell_aggregate, agg_scope)?;

        let x_axis = x_scale.to_axis(x_expr.clone(), width_expr.clone(), None);
        let x_domain = match x_domain {
            Some(domain) => domain,
            None => self.raster_domain_placeholder(&x_expr, &x_scale, &x_axis, schema, range)?,
        };
        let mut query = Rasterize::new(x_axis.with_domain(x_domain.clone()));
        let y_meta = if let Some((y_expr, y_ty, height_expr, y_scale, y_domain)) = y_args {
            let y_axis = y_scale.to_axis(y_expr.clone(), height_expr.clone(), None);
            let y_domain = match y_domain {
                Some(domain) => domain,
                None => {
                    self.raster_domain_placeholder(&y_expr, &y_scale, &y_axis, schema, range)?
                }
            };
            query = query.with_y(y_axis.with_domain(y_domain.clone()));
            Some((y_ty, height_expr, y_scale, y_domain))
        } else {
            None
        };
        query = query.aggregate(cell_aggregate);

        let mut agg_exprs = match query.aggregate_exprs() {
            Ok(exprs) => exprs,
            Err(error) => {
                self.datafusion_error(range, error);
                return None;
            }
        };

        let values_expr = agg_exprs.remove(0);

        let is_2d = y_meta.is_some();
        let (outer, y_ty) = match y_meta {
            Some((y_ty, height_expr, y_scale, y_domain)) => {
                let outer = Self::constructed_struct(
                    vec![
                        self.string_literal("width"),
                        width_expr,
                        self.string_literal("height"),
                        height_expr,
                        self.string_literal("x_domain"),
                        x_domain,
                        self.string_literal("x_scale"),
                        x_scale.to_expr(self),
                        self.string_literal("y_domain"),
                        y_domain,
                        self.string_literal("y_scale"),
                        y_scale.to_expr(self),
                        self.string_literal("values"),
                        values_expr,
                    ],
                    Vec::new(),
                );
                (outer, Some(y_ty))
            }
            None => {
                let outer = Self::constructed_struct(
                    vec![
                        self.string_literal("width"),
                        width_expr,
                        self.string_literal("x_domain"),
                        x_domain,
                        self.string_literal("x_scale"),
                        x_scale.to_expr(self),
                        self.string_literal("values"),
                        values_expr,
                    ],
                    Vec::new(),
                );
                (outer, None)
            }
        };

        let result_name = self
            .type_of(&outer, scope)
            .map(|ty| types::googlesql_name(&ty))
            .unwrap_or_else(|| "STRUCT".to_string());
        let agg_desc = types::googlesql_name(&inner_agg_type);
        let x_name = types::googlesql_name(&x_ty);
        let form_text = match &y_ty {
            Some(y_ty) => format!(
                "rasterize(MEASURE<{agg_desc}>, x => {x_name}, width => INT64, y => {}, height => \
                 INT64) -> {result_name}",
                types::googlesql_name(y_ty)
            ),
            None => {
                format!(
                    "rasterize(MEASURE<{agg_desc}>, x => {x_name}, width => INT64) -> {result_name}"
                )
            }
        };
        self.model.calls.push(CallForm {
            range,
            form: form_text.into(),
            index: Some(usize::from(is_2d)),
        });
        self.record_enum_options("rasterize", &args);
        Some(outer)
    }

    /// Lowers `geo_rasterize(agg, longitude => ..., latitude => ..., width => ..., height => ...[,
    /// projection => ...][, longitude_domain => ...][, latitude_domain => ...])` into the same
    /// single-scan `Rasterize` UDAF pipeline using orthogonal geo scales, packing the result as a
    /// self-describing `GeoRaster` struct carrying `coord`.
    pub(super) fn geo_rasterize(
        &mut self,
        call: &ast::CallExpr,
        scope: Scope,
        range: TextRange,
    ) -> Option<Expr> {
        let list = call.arg_list();
        let args = self.arguments(
            list.iter().flat_map(|list| list.arguments()),
            "geo_rasterize",
        )?;
        let [(agg_ast, agg_range)] = args.positional.as_slice() else {
            self.error(
                range,
                "geo_rasterize takes one positional argument, the cell aggregate expression",
            );
            return None;
        };
        for (name, _, at) in &args.named {
            if !matches!(
                name.as_str(),
                "longitude"
                    | "latitude"
                    | "width"
                    | "height"
                    | "projection"
                    | "longitude_domain"
                    | "latitude_domain"
            ) {
                self.error(
                    *at,
                    format!("geo_rasterize has no parameter named `{name}`"),
                );
                return None;
            }
        }
        let named = |name: &str| args.named.iter().find(|(n, ..)| n == name);
        let Some((_, lon_ast, _)) = named("longitude") else {
            self.error(range, "geo_rasterize requires named argument `longitude`");
            return None;
        };
        let Some((_, lat_ast, _)) = named("latitude") else {
            self.error(range, "geo_rasterize requires named argument `latitude`");
            return None;
        };
        let Some((_, width_ast, _)) = named("width") else {
            self.error(range, "geo_rasterize requires named argument `width`");
            return None;
        };
        let Some((_, height_ast, _)) = named("height") else {
            self.error(range, "geo_rasterize requires named argument `height`");
            return None;
        };

        // Analyze arg 0 in per-cell aggregate scope.
        let agg_scope = Scope {
            clause: "an aggregate of geo_rasterize",
            windows: false,
            groups: None,
            having_inputs: None,
            marked: false,
            raster_cell: true,
            ..scope.aggregates()
        };
        let planned_agg = self.expr(agg_ast, agg_scope)?;
        let cell_aggregate = self.check_raster_aggregate(planned_agg, *agg_range)?;

        let row_scope = Scope {
            marked: false,
            raster_cell: false,
            ..scope.arguments()
        };
        let empty = DFSchema::empty();
        let const_scope = Scope::constant(&empty, "a geo_rasterize option");

        let projection_name: &'static str = match named("projection") {
            None => "mercator",
            Some((_, proj_ast, proj_range)) => {
                let planned = self.expr(proj_ast, const_scope)?;
                let Ok(value) = constant(&planned) else {
                    self.error(
                        *proj_range,
                        "The `projection` of geo_rasterize must be a constant STRING",
                    );
                    return None;
                };
                if value.is_null() {
                    "mercator"
                } else if let Some(text) = value.try_as_str().flatten() {
                    match text.to_ascii_lowercase().as_str() {
                        "mercator" => "mercator",
                        "equirectangular" => "equirectangular",
                        "miller" => "miller",
                        "cylindrical_equal_area" => "cylindrical_equal_area",
                        "identity" => "identity",
                        other => {
                            self.error(
                                *proj_range,
                                format!(
                                    "Unsupported geo_rasterize projection `{other}` (expected \
                                     'mercator', 'equirectangular', 'miller', \
                                     'cylindrical_equal_area', or 'identity')"
                                ),
                            );
                            return None;
                        }
                    }
                } else {
                    self.error(
                        *proj_range,
                        format!(
                            "The `projection` of geo_rasterize must be a STRING; found {}",
                            types::googlesql_name(&value.data_type())
                        ),
                    );
                    return None;
                }
            }
        };

        let (x_scale_type, y_scale_type, crs): (&'static str, &'static str, Option<&'static str>) =
            match projection_name {
                "mercator" => ("longitude", "mercator_lat", Some("EPSG:3857")),
                "equirectangular" => ("longitude", "linear", Some("OGC:CRS84")),
                "miller" => ("longitude", "miller_lat", None),
                "cylindrical_equal_area" => ("longitude", "sin_lat", None),
                "identity" => ("linear", "linear", None),
                _ => unreachable!(),
            };

        let x_scale = ParsedRasterScale {
            scale_type: x_scale_type,
            base: None,
            exponent: None,
            constant: None,
        };
        let y_scale = ParsedRasterScale {
            scale_type: y_scale_type,
            base: None,
            exponent: None,
            constant: None,
        };

        let parse_coord_axis = |pass: &mut Pass<'_>,
                                axis_name: &str,
                                dim_name: &str,
                                dom_name: &str,
                                axis_ast: &ast::Expr,
                                dim_ast: &ast::Expr,
                                dom_ast: Option<&ast::Expr>,
                                clamp_lat: Option<f64>|
         -> Option<(Expr, Expr, Option<Expr>)> {
            let axis_range = axis_ast.syntax().text_range();
            let axis_expr = pass.expr(axis_ast, row_scope)?;
            let axis_ty = pass.type_of(&axis_expr, row_scope)?;
            if !axis_ty.is_numeric() && !axis_ty.is_null() {
                pass.error(
                    axis_range,
                    format!(
                        "The `{axis_name}` of geo_rasterize must be numeric; found {}",
                        types::googlesql_name(&axis_ty)
                    ),
                );
                return None;
            }
            let dim_range = dim_ast.syntax().text_range();
            let dim_expr = pass.expr(dim_ast, const_scope)?;
            let dim_ty = pass.type_of(&dim_expr, const_scope)?;
            if !dim_ty.is_numeric() && !dim_ty.is_null() {
                pass.error(
                    dim_range,
                    format!(
                        "The `{dim_name}` of geo_rasterize must be an integer or NULL; found {}",
                        types::googlesql_name(&dim_ty)
                    ),
                );
                return None;
            }
            let dim_expr = if dim_ty == DataType::Int64 {
                dim_expr
            } else {
                cast(dim_expr, DataType::Int64)
            };
            let dom_expr = match dom_ast {
                None => None,
                Some(d_ast) => {
                    let d_range = d_ast.syntax().text_range();
                    let d_expr = pass.expr(d_ast, const_scope)?;
                    let d_ty = pass.type_of(&d_expr, const_scope)?;
                    if d_ty.is_null() {
                        None
                    } else {
                        let DataType::List(elem_field) = d_ty else {
                            pass.error(
                                d_range,
                                format!(
                                    "The `{dom_name}` of geo_rasterize must be an ARRAY; found {}",
                                    types::googlesql_name(&d_ty)
                                ),
                            );
                            return None;
                        };
                        let elem_ty = elem_field.data_type();
                        if !elem_ty.is_numeric() && !elem_ty.is_null() {
                            pass.error(
                                d_range,
                                format!(
                                    "The `{dom_name}` elements of geo_rasterize must be numeric; \
                                     found {}",
                                    types::googlesql_name(elem_ty)
                                ),
                            );
                            return None;
                        }
                        let mut d_f64 = cast(
                            d_expr,
                            DataType::List(Arc::new(Field::new("item", DataType::Float64, true))),
                        );
                        if let Some(limit) = clamp_lat {
                            if let Ok(ScalarValue::List(list)) = constant(&d_f64) {
                                use datafusion::arrow::array::{Array, Float64Array, ListArray};
                                use datafusion::arrow::buffer::OffsetBuffer;
                                if list.len() == 1 && !list.is_null(0) {
                                    let values = list.value(0);
                                    if values.len() == 2 {
                                        let arr = values
                                            .as_any()
                                            .downcast_ref::<Float64Array>()
                                            .expect("cast to Float64");
                                        if !arr.is_null(0) && !arr.is_null(1) {
                                            let clamped = Arc::new(Float64Array::from(vec![
                                                arr.value(0).clamp(-limit, limit),
                                                arr.value(1).clamp(-limit, limit),
                                            ]));
                                            let field = Arc::new(Field::new(
                                                "item",
                                                DataType::Float64,
                                                true,
                                            ));
                                            let out = ListArray::new(
                                                field,
                                                OffsetBuffer::from_lengths([2]),
                                                clamped,
                                                None,
                                            );
                                            d_f64 = lit(ScalarValue::List(Arc::new(out)));
                                        }
                                    }
                                }
                            }
                        }
                        Some(d_f64)
                    }
                }
            };
            Some((axis_expr, dim_expr, dom_expr))
        };

        let clamp_lat = (projection_name == "mercator").then_some(MERCATOR_MAX_LAT);
        let (lon_expr, width_expr, lon_domain) = parse_coord_axis(
            self,
            "longitude",
            "width",
            "longitude_domain",
            lon_ast,
            width_ast,
            named("longitude_domain").map(|(_, e, _)| e),
            None,
        )?;
        let (lat_expr, height_expr, lat_domain) = parse_coord_axis(
            self,
            "latitude",
            "height",
            "latitude_domain",
            lat_ast,
            height_ast,
            named("latitude_domain").map(|(_, e, _)| e),
            clamp_lat,
        )?;

        let schema = scope.schema?;
        if self.raster_domains.is_none() {
            self.error(
                range,
                format!(
                    "Aggregate function geo_rasterize not allowed in {}",
                    scope.clause
                ),
            );
            return None;
        }

        let inner_agg_type = self.type_of(&cell_aggregate, agg_scope)?;
        let x_axis = x_scale.to_axis(lon_expr.clone(), width_expr.clone(), None);
        let y_axis = y_scale.to_axis(lat_expr.clone(), height_expr.clone(), None);
        let lon_domain = match lon_domain {
            Some(domain) => domain,
            None => self.raster_domain_placeholder(&lon_expr, &x_scale, &x_axis, schema, range)?,
        };
        let lat_domain = match lat_domain {
            Some(domain) => domain,
            None => self.raster_domain_placeholder(&lat_expr, &y_scale, &y_axis, schema, range)?,
        };

        let query = Rasterize::new(x_axis.with_domain(lon_domain.clone()))
            .with_y(y_axis.with_domain(lat_domain.clone()))
            .aggregate(cell_aggregate);
        let mut agg_exprs = match query.aggregate_exprs() {
            Ok(exprs) => exprs,
            Err(error) => {
                self.datafusion_error(range, error);
                return None;
            }
        };
        let values_expr = agg_exprs.remove(0);

        let coord_expr = Self::constructed_struct(
            vec![
                self.string_literal("kind"),
                self.string_literal("orthogonal"),
                self.string_literal("projection"),
                self.string_literal(projection_name),
                self.string_literal("crs"),
                lit(ScalarValue::Utf8(crs.map(str::to_string))),
            ],
            Vec::new(),
        );
        let outer = Self::constructed_struct(
            vec![
                self.string_literal("width"),
                width_expr,
                self.string_literal("height"),
                height_expr,
                self.string_literal("coord"),
                coord_expr,
                self.string_literal("longitude_domain"),
                lon_domain,
                self.string_literal("latitude_domain"),
                lat_domain,
                self.string_literal("values"),
                values_expr,
            ],
            Vec::new(),
        );

        let result_name = self
            .type_of(&outer, scope)
            .map(|ty| types::googlesql_name(&ty))
            .unwrap_or_else(|| "STRUCT".to_string());
        let agg_desc = types::googlesql_name(&inner_agg_type);
        self.model.calls.push(CallForm {
            range,
            form: format!(
                "geo_rasterize(MEASURE<{agg_desc}>, longitude => FLOAT64, latitude => FLOAT64, \
                 width => INT64, height => INT64) -> {result_name}"
            )
            .into(),
            index: Some(0),
        });
        self.record_enum_options("geo_rasterize", &args);
        Some(outer)
    }

    /// Validates that `expr` is a direct aggregate function eligible for per-cell rasterization.
    fn check_raster_aggregate(&mut self, expr: Expr, at: TextRange) -> Option<Expr> {
        let mut unaliased = &expr;
        while let Expr::Alias(alias) = unaliased {
            unaliased = alias.expr.as_ref();
        }
        let Expr::AggregateFunction(agg) = unaliased else {
            self.error(
                at,
                "rasterize takes a direct aggregate function, such as COUNT(*) or AVG(v)",
            );
            return None;
        };
        if agg.params.distinct {
            self.error(at, "rasterize aggregates do not support DISTINCT");
            return None;
        }
        let sensitivity = agg.func.order_sensitivity();
        let order_by = match sensitivity.is_insensitive() {
            true => &[][..],
            false => agg.params.order_by.as_slice(),
        };
        if !order_by.is_empty()
            && sensitivity.hard_requires()
            && !agg.func.supports_within_group_clause()
        {
            self.error(
                at,
                format!(
                    "{} requires ordered rows, which raster cells do not preserve",
                    agg.func.name()
                ),
            );
            return None;
        }
        Some(unaliased.clone())
    }

    /// Returns a typed placeholder for an auto-fitted `rasterize(...)` axis domain, registering
    /// a new [`PendingRasterDomain`] on the enclosing pipe `AGGREGATE` if this `(expr, scale)`
    /// pair has not been seen yet.
    fn raster_domain_placeholder(
        &mut self,
        expr: &Expr,
        scale: &ParsedRasterScale,
        axis: &RasterAxis,
        schema: &DFSchema,
        range: TextRange,
    ) -> Option<Expr> {
        let key = RasterDomainKey::new(expr, scale);
        let domains = self.raster_domains.as_ref().expect("inside pipe AGGREGATE");
        if let Some(entry) = domains.iter().find(|entry| entry.key == key) {
            return Some(Expr::Placeholder(Placeholder::new_with_field(
                entry.placeholder_id.clone(),
                Some(Arc::clone(&entry.field)),
            )));
        }
        let idx = domains.len();
        let placeholder_id = format!("$__raster_dom_{idx}");
        let summary_name = format!("__s_{idx}");
        let column_name = format!("__raster_dom_{idx}");
        let fit =
            match axis.domain_fit(schema, Expr::Column(Column::new_unqualified(&summary_name))) {
                Ok(fit) => fit,
                Err(error) => {
                    self.datafusion_error(range, error);
                    return None;
                }
            };
        let field = Arc::new(fit.field);
        self.raster_domains
            .as_mut()
            .expect("inside pipe AGGREGATE")
            .push(PendingRasterDomain {
                key,
                placeholder_id: placeholder_id.clone(),
                summary_name,
                column_name,
                summary: fit.summary,
                domain: fit.domain,
                field: Arc::clone(&field),
            });
        Some(Expr::Placeholder(Placeholder::new_with_field(
            placeholder_id,
            Some(field),
        )))
    }

    /// Analyzes one axis of `rasterize`: coordinate expression, pixel dimension, scale spec, and
    /// optional domain.
    #[allow(clippy::too_many_arguments)]
    fn raster_axis_args(
        &mut self,
        axis_name: &str,
        dim_name: &str,
        domain_name: &str,
        scale_name: &str,
        axis_ast: &ast::Expr,
        dim_ast: &ast::Expr,
        domain_ast: Option<&ast::Expr>,
        scale_ast: Option<&ast::Expr>,
        row_scope: Scope,
    ) -> Option<(Expr, DataType, Expr, ParsedRasterScale, Option<Expr>)> {
        let axis_range = axis_ast.syntax().text_range();
        let axis_expr = self.expr(axis_ast, row_scope)?;
        let axis_ty = self.type_of(&axis_expr, row_scope)?;

        let empty = DFSchema::empty();
        let const_scope = Scope::constant(&empty, "a rasterize option");
        let dim_range = dim_ast.syntax().text_range();
        let dim_expr = self.expr(dim_ast, const_scope)?;
        let dim_ty = self.type_of(&dim_expr, const_scope)?;
        if !dim_ty.is_numeric() && !dim_ty.is_null() {
            self.error(
                dim_range,
                format!(
                    "The `{dim_name}` of rasterize must be an integer or NULL; found {}",
                    types::googlesql_name(&dim_ty)
                ),
            );
            return None;
        }
        let dim_expr = if dim_ty == DataType::Int64 {
            dim_expr
        } else {
            cast(dim_expr, DataType::Int64)
        };

        let (carried_scale, carried_domain) =
            self.carried_raster_axis_scale(axis_ast, &axis_ty, row_scope);
        let scale = match scale_ast {
            Some(ast) => match self.parse_raster_scale(ast, scale_name)? {
                Some(explicit) => explicit,
                None => carried_scale.unwrap_or_else(|| ParsedRasterScale::default_for(&axis_ty)),
            },
            None => carried_scale.unwrap_or_else(|| ParsedRasterScale::default_for(&axis_ty)),
        };
        if scale.scale_type == "time" {
            if !is_temporal_axis(&axis_ty) && !axis_ty.is_null() {
                self.error(
                    axis_range,
                    format!(
                        "The `{axis_name}` of rasterize with a 'time' scale must be DATE, \
                         DATETIME or TIMESTAMP; found {}",
                        types::googlesql_name(&axis_ty)
                    ),
                );
                return None;
            }
        } else if !axis_ty.is_numeric() && !axis_ty.is_null() {
            self.error(
                axis_range,
                format!(
                    "The `{axis_name}` of rasterize with a '{}' scale must be numeric; found {}",
                    scale.scale_type,
                    types::googlesql_name(&axis_ty)
                ),
            );
            return None;
        }

        let domain = match (domain_ast, carried_domain) {
            (Some(dom_ast), carried_dom) => {
                let dom_range = dom_ast.syntax().text_range();
                let dom_expr = self.expr(dom_ast, const_scope)?;
                let dom_ty = self.type_of(&dom_expr, const_scope)?;
                if dom_ty.is_null() {
                    carried_dom
                } else {
                    let DataType::List(elem_field) = dom_ty else {
                        self.error(
                            dom_range,
                            format!(
                                "The `{domain_name}` of rasterize must be an ARRAY; found {}",
                                types::googlesql_name(&dom_ty)
                            ),
                        );
                        return None;
                    };
                    let elem_ty = elem_field.data_type();
                    if scale.scale_type == "time" {
                        if !elem_ty.is_null() && !axis_ty.is_null() && elem_ty != &axis_ty {
                            self.error(
                                dom_range,
                                format!(
                                    "The `{domain_name}` elements must match `{axis_name}` ({}); \
                                     found {}",
                                    types::googlesql_name(&axis_ty),
                                    types::googlesql_name(elem_ty)
                                ),
                            );
                            return None;
                        }
                    } else if !elem_ty.is_numeric() && !elem_ty.is_null() {
                        self.error(
                            dom_range,
                            format!(
                                "The `{domain_name}` of rasterize with a '{}' scale must be a \
                                 numeric ARRAY; found ARRAY<{}>",
                                scale.scale_type,
                                types::googlesql_name(elem_ty)
                            ),
                        );
                        return None;
                    }
                    match carried_dom {
                        Some(fallback) => {
                            Some(datafusion::functions::core::expr_fn::coalesce(vec![
                                dom_expr, fallback,
                            ]))
                        }
                        None => Some(dom_expr),
                    }
                }
            }
            (None, Some(carried_dom)) => Some(carried_dom),
            (None, None) => None,
        };

        Some((axis_expr, axis_ty, dim_expr, scale, domain))
    }

    /// Reads a constant `scale(...)` carried by `axis_ast`'s record (if any), returning an
    /// optional continuous `ParsedRasterScale` and an optional explicit 2-element domain literal
    /// coerced to `axis_ty`.
    fn carried_raster_axis_scale(
        &mut self,
        axis_ast: &ast::Expr,
        axis_ty: &DataType,
        row_scope: Scope,
    ) -> (Option<ParsedRasterScale>, Option<Expr>) {
        use avenger_chart::proto::scale::Type as ScaleType;
        use datafusion::arrow::array::{Array, ListArray};
        use datafusion::arrow::buffer::OffsetBuffer;
        use datafusion::arrow::datatypes::Field;
        let Some(record) = self.record_of(axis_ast, row_scope) else {
            return (None, None);
        };
        let Some(scale_expr) = self.record_option(record, "scale").cloned() else {
            return (None, None);
        };
        let Ok(scalar) = constant(&scale_expr) else {
            return (None, None);
        };
        let Ok(Some(arg)) = crate::functions::arg(&scalar) else {
            return (None, None);
        };
        let Some(ctor) = avenger_chart::functions::constructor("scale") else {
            return (None, None);
        };
        let Ok(frag) = ctor.convert(&arg) else {
            return (None, None);
        };
        let Ok((proto_scale, explicit_dom)) =
            avenger_chart::functions::decode_scale_fragment(&frag)
        else {
            return (None, None);
        };
        let parsed = match proto_scale.r#type {
            Some(ScaleType::Linear(_)) => Some(ParsedRasterScale {
                scale_type: "linear",
                base: None,
                exponent: None,
                constant: None,
            }),
            Some(ScaleType::Time(_)) => Some(ParsedRasterScale {
                scale_type: "time",
                base: None,
                exponent: None,
                constant: None,
            }),
            Some(ScaleType::Log(l)) => Some(ParsedRasterScale {
                scale_type: "log",
                base: l.base,
                exponent: None,
                constant: None,
            }),
            Some(ScaleType::Pow(p)) => Some(ParsedRasterScale {
                scale_type: "pow",
                base: None,
                exponent: p.exponent,
                constant: None,
            }),
            Some(ScaleType::Symlog(s)) => Some(ParsedRasterScale {
                scale_type: "symlog",
                base: None,
                exponent: None,
                constant: s.constant,
            }),
            _ => None,
        };
        let domain_expr = explicit_dom.and_then(|dom_arr| {
            if dom_arr.len() < 2 {
                return None;
            }
            let target_ty = if is_temporal_axis(axis_ty) {
                axis_ty.clone()
            } else if axis_ty.is_numeric() {
                DataType::Float64
            } else {
                return None;
            };
            let casted = if dom_arr.data_type() == &target_ty {
                dom_arr
            } else if matches!(
                (dom_arr.data_type(), &target_ty),
                (DataType::Date32 | DataType::Date64, DataType::Timestamp(..))
            ) {
                let d64 = datafusion::arrow::compute::cast(&dom_arr, &DataType::Date64).ok()?;
                datafusion::arrow::compute::cast(&d64, &target_ty).ok()?
            } else {
                datafusion::arrow::compute::cast(&dom_arr, &target_ty).ok()?
            };
            let len = casted.len();
            let list = ListArray::try_new(
                Arc::new(Field::new("item", target_ty, true)),
                OffsetBuffer::from_lengths([len]),
                casted,
                None,
            )
            .ok()?;
            Some(lit(ScalarValue::List(Arc::new(list))))
        });
        if parsed.is_some() || domain_expr.is_some() {
            self.mark_record_taken(record);
        }
        (parsed, domain_expr)
    }

    /// Parses a constant `STRING` or `STRUCT` scale specification for `x_scale` / `y_scale`.
    /// Returns `Some(None)` when the argument is constant `NULL` (deferring to carried/default
    /// scale) and `None` on error.
    fn parse_raster_scale(
        &mut self,
        expr: &ast::Expr,
        scale_name: &str,
    ) -> Option<Option<ParsedRasterScale>> {
        let at = expr.syntax().text_range();
        let empty = DFSchema::empty();
        let planned = self.expr(expr, Scope::constant(&empty, "a rasterize scale"))?;
        let Ok(value) = constant(&planned) else {
            self.error(
                at,
                format!("The `{scale_name}` of rasterize must be a constant STRING or STRUCT"),
            );
            return None;
        };
        if value.is_null() {
            return Some(None);
        }
        let (scale_type, base, exponent, constant_val) = match &value {
            ScalarValue::Utf8(Some(s))
            | ScalarValue::Utf8View(Some(s))
            | ScalarValue::LargeUtf8(Some(s)) => (s.clone(), None, None, None),
            ScalarValue::Struct(struct_array) => {
                use datafusion::arrow::array::Array;
                if struct_array.is_null(0) {
                    self.error(
                        at,
                        format!(
                            "The `{scale_name}` of rasterize must be a non-null STRING or STRUCT"
                        ),
                    );
                    return None;
                }
                let mut scale_type: Option<String> = None;
                let mut base: Option<Option<f64>> = None;
                let mut exponent: Option<Option<f64>> = None;
                let mut constant_val: Option<Option<f64>> = None;
                for (field, col) in struct_array.fields().iter().zip(struct_array.columns()) {
                    let field_name = field.name();
                    match field_name.to_ascii_lowercase().as_str() {
                        "type" => {
                            if scale_type.is_some() {
                                self.error(at, format!("Duplicate field `type` in `{scale_name}`"));
                                return None;
                            }
                            let val = ScalarValue::try_from_array(col, 0).ok()?;
                            let Some(text) = val.try_as_str().flatten() else {
                                self.error(
                                    at,
                                    format!(
                                        "The `type` field of `{scale_name}` must be a non-null \
                                         STRING"
                                    ),
                                );
                                return None;
                            };
                            scale_type = Some(text.to_string());
                        }
                        opt @ ("base" | "exponent" | "constant") => {
                            let slot = match opt {
                                "base" => &mut base,
                                "exponent" => &mut exponent,
                                _ => &mut constant_val,
                            };
                            if slot.is_some() {
                                self.error(
                                    at,
                                    format!("Duplicate field `{opt}` in `{scale_name}`"),
                                );
                                return None;
                            }
                            let val = ScalarValue::try_from_array(col, 0).ok()?;
                            if val.is_null() {
                                *slot = Some(None);
                            } else if col.data_type().is_numeric() {
                                let casted =
                                    datafusion::arrow::compute::cast(col, &DataType::Float64)
                                        .ok()?;
                                let ScalarValue::Float64(Some(number)) =
                                    ScalarValue::try_from_array(&casted, 0).ok()?
                                else {
                                    return None;
                                };
                                *slot = Some(Some(number));
                            } else {
                                self.error(
                                    at,
                                    format!(
                                        "The `{opt}` field of `{scale_name}` must be numeric; \
                                         found {}",
                                        types::googlesql_name(col.data_type())
                                    ),
                                );
                                return None;
                            }
                        }
                        other => {
                            self.error(
                                at,
                                format!(
                                    "Unknown field `{other}` in `{scale_name}` (expected `type`, \
                                     `base`, `exponent`, or `constant`)"
                                ),
                            );
                            return None;
                        }
                    }
                }
                let Some(scale_type) = scale_type else {
                    self.error(
                        at,
                        format!("The `{scale_name}` struct must have a `type` field"),
                    );
                    return None;
                };
                (
                    scale_type,
                    base.flatten(),
                    exponent.flatten(),
                    constant_val.flatten(),
                )
            }
            _ => {
                self.error(
                    at,
                    format!(
                        "The `{scale_name}` of rasterize must be a constant STRING or STRUCT; \
                         found {}",
                        types::googlesql_name(&value.data_type())
                    ),
                );
                return None;
            }
        };

        match scale_type.to_ascii_lowercase().as_str() {
            "linear" => {
                for (opt, val) in [
                    ("base", base),
                    ("exponent", exponent),
                    ("constant", constant_val),
                ] {
                    if val.is_some() {
                        self.error(
                            at,
                            format!(
                                "`{opt}` is not supported for 'linear' scale in `{scale_name}`"
                            ),
                        );
                        return None;
                    }
                }
                Some(Some(ParsedRasterScale {
                    scale_type: "linear",
                    base: None,
                    exponent: None,
                    constant: None,
                }))
            }
            "time" => {
                for (opt, val) in [
                    ("base", base),
                    ("exponent", exponent),
                    ("constant", constant_val),
                ] {
                    if val.is_some() {
                        self.error(
                            at,
                            format!("`{opt}` is not supported for 'time' scale in `{scale_name}`"),
                        );
                        return None;
                    }
                }
                Some(Some(ParsedRasterScale {
                    scale_type: "time",
                    base: None,
                    exponent: None,
                    constant: None,
                }))
            }
            "log" => {
                for (opt, val) in [("exponent", exponent), ("constant", constant_val)] {
                    if val.is_some() {
                        self.error(
                            at,
                            format!("`{opt}` is not supported for 'log' scale in `{scale_name}`"),
                        );
                        return None;
                    }
                }
                let base = base.unwrap_or(10.0);
                if !base.is_finite() || base <= 0.0 || base == 1.0 {
                    self.error(
                        at,
                        format!(
                            "The `base` of 'log' scale in `{scale_name}` must be finite, \
                             positive, and not 1; found {base}"
                        ),
                    );
                    return None;
                }
                Some(Some(ParsedRasterScale {
                    scale_type: "log",
                    base: Some(base),
                    exponent: None,
                    constant: None,
                }))
            }
            "sqrt" => {
                for (opt, val) in [
                    ("base", base),
                    ("exponent", exponent),
                    ("constant", constant_val),
                ] {
                    if val.is_some() {
                        self.error(
                            at,
                            format!(
                                "`{opt}` is not supported for 'sqrt' scale in `{scale_name}` (use \
                                 'pow' to set a custom exponent)"
                            ),
                        );
                        return None;
                    }
                }
                Some(Some(ParsedRasterScale {
                    scale_type: "pow",
                    base: None,
                    exponent: Some(0.5),
                    constant: None,
                }))
            }
            "pow" => {
                for (opt, val) in [("base", base), ("constant", constant_val)] {
                    if val.is_some() {
                        self.error(
                            at,
                            format!("`{opt}` is not supported for 'pow' scale in `{scale_name}`"),
                        );
                        return None;
                    }
                }
                let exponent = exponent.unwrap_or(1.0);
                if !exponent.is_finite() {
                    self.error(
                        at,
                        format!(
                            "The `exponent` of 'pow' scale in `{scale_name}` must be finite; \
                             found {exponent}"
                        ),
                    );
                    return None;
                }
                Some(Some(ParsedRasterScale {
                    scale_type: "pow",
                    base: None,
                    exponent: Some(exponent),
                    constant: None,
                }))
            }
            "symlog" => {
                for (opt, val) in [("base", base), ("exponent", exponent)] {
                    if val.is_some() {
                        self.error(
                            at,
                            format!(
                                "`{opt}` is not supported for 'symlog' scale in `{scale_name}`"
                            ),
                        );
                        return None;
                    }
                }
                let constant_val = constant_val.unwrap_or(1.0);
                if !constant_val.is_finite() || constant_val <= 0.0 {
                    self.error(
                        at,
                        format!(
                            "The `constant` of 'symlog' scale in `{scale_name}` must be finite \
                             and positive; found {constant_val}"
                        ),
                    );
                    return None;
                }
                Some(Some(ParsedRasterScale {
                    scale_type: "symlog",
                    base: None,
                    exponent: None,
                    constant: Some(constant_val),
                }))
            }
            other => {
                self.error(
                    at,
                    format!(
                        "The `{scale_name}` of rasterize must be 'linear', 'log', 'sqrt', 'pow', \
                         'symlog', or 'time'; found '{other}'"
                    ),
                );
                None
            }
        }
    }

    /// The pipe `CALL` of `op` over `rows`.
    pub(super) fn pipe_call(&mut self, rows: Rows, op: &ast::PipeCall, range: TextRange) -> Rows {
        let Some(path) = op.path() else {
            return rows.fail();
        };
        let Some(names) = path.names() else {
            return rows.fail();
        };
        let path_range = path.syntax().text_range();
        if let Some(condition) = op.arg_list().and_then(|list| list.call_where()) {
            self.error(
                condition.syntax().text_range(),
                "WHERE modifier is not supported for non-aggregate function calls",
            );
            return rows.fail();
        }
        if let Some(gb) = op.arg_list().and_then(|list| list.call_group_by()) {
            self.error(
                gb.syntax().text_range(),
                "GROUP BY in arguments is not supported for non-aggregate function calls",
            );
            return rows.fail();
        }
        // A temporary or module table function takes the pipe input as its first argument.
        let Ok(function) = self.scope_function(&names, path_range) else {
            return rows.fail();
        };
        let function = function.filter(|function| function.kind == super::script::Kind::Table);
        if let Some(function) = function {
            let arguments = op
                .arg_list()
                .into_iter()
                .flat_map(|list| list.arguments())
                .collect();
            return self.call_table_function(
                function,
                &path,
                Some(rows),
                arguments,
                op.alias(),
                range,
            );
        }
        if !matches!(names.as_slice(), [name] if name.eq_ignore_ascii_case("impute")) {
            self.hidden_error(
                path_range,
                format!("Table-valued function not found: {}", names.join(".")),
                &names,
                super::script::Item::Function,
            );
            return rows.fail();
        }
        let alias = alias_name(op.alias());
        let arguments = op.arg_list().into_iter().flat_map(|list| list.arguments());
        self.impute(rows, arguments, alias, path_range, range)
    }

    /// `FROM impute(TABLE t, ...)`, whose first argument is its input, a table or a query.
    pub(super) fn impute_source(&mut self, source: &ast::TvfSource, path_range: TextRange) -> Rows {
        let range = source.syntax().text_range();
        let mut arguments = source
            .arg_list()
            .into_iter()
            .flat_map(|list| list.arguments());
        let input = match arguments.next() {
            Some(ast::Argument::TableArg(arg)) => match arg.path().and_then(|path| path.names()) {
                Some(names) => self.table_rows(&names, arg.syntax().text_range()),
                None => return Rows::failed(Vec::new(), Vec::new()),
            },
            Some(ast::Argument::Arg(arg)) => match arg.expr() {
                Some(ast::Expr::SubqueryExpr(subquery)) => {
                    match subquery.paren_query().and_then(|paren| paren.query()) {
                        Some(query) => {
                            let inner = self.query(&query);
                            self.close(inner, None, false, range)
                        }
                        None => return Rows::failed(Vec::new(), Vec::new()),
                    }
                }
                _ => {
                    self.error(arg.syntax().text_range(), "The first argument of impute in FROM is its input, as TABLE name or a query in parentheses");
                    return Rows::failed(Vec::new(), Vec::new());
                }
            },
            _ => {
                self.error(range, "The first argument of impute in FROM is its input, as TABLE name or a query in parentheses");
                return Rows::failed(Vec::new(), Vec::new());
            }
        };
        if let Some(at) = self.reference(&input) {
            self.error(at, super::recursive::CALL);
            return input.fail();
        }
        let alias = alias_name(source.alias()).or_else(|| Some(("impute".to_string(), path_range)));
        self.impute(input, arguments, alias, path_range, range)
    }

    /// The rows of `impute` over `rows`, of the arguments after the input, with the range
    /// variable of `alias`. The arguments name the visible columns of `rows`, as a table.
    fn impute(
        &mut self,
        rows: Rows,
        arguments: impl Iterator<Item = ast::Argument>,
        alias: Option<(String, TextRange)>,
        path_range: TextRange,
        range: TextRange,
    ) -> Rows {
        self.use_name(
            path_range,
            Definition::Function {
                name: "impute".to_string(),
                role: FunctionRole::Transform,
                definition: None,
                description: None,
                mark_window: None,
                mark_title: None,
                item: None,
            },
        );
        let Some(args) = self.arguments(arguments, "impute") else {
            return rows.fail();
        };
        // The input is a table of the visible columns, which the arguments name.
        let rows = self.close(rows, None, false, range);
        let Some(plan) = rows.plan.clone() else {
            return rows.fail();
        };
        if args.positional.len() != 3 {
            self.error(range, format!("impute takes 3 positional arguments, the key, the group columns and the column to impute; found {}", args.positional.len()));
            return rows.fail();
        }
        let scope = Scope::of(&rows, "an argument of impute");
        // The ranges of the arguments and of the elements of their arrays, for the errors of
        // `impute::plan`.
        let elements = |expr: &ast::Expr| -> Option<Vec<ast::Expr>> {
            match expr {
                ast::Expr::ArrayExpr(array) => Some(array.exprs().collect()),
                _ => None,
            }
        };
        let ranges = |expr: &ast::Expr| -> Vec<TextRange> {
            (elements(expr).unwrap_or_default().iter())
                .map(|element| element.syntax().text_range())
                .collect()
        };
        let column_of =
            |pass: &mut Self, expr: &ast::Expr, what: &str, key: bool| -> Option<Column> {
                let planned = pass.expr(expr, scope)?;
                if key {
                    pass.check_key(&planned, scope, expr.syntax().text_range(), "impute")?;
                }
                match planned {
                    Expr::Column(column) => Some(column),
                    _ => {
                        pass.error(
                            expr.syntax().text_range(),
                            format!("The {what} of impute is a column of its input"),
                        );
                        None
                    }
                }
            };
        let key = column_of(self, &args.positional[0].0, "key", true);
        let groups_expr = &args.positional[1].0;
        let groups = match elements(groups_expr) {
            Some(exprs) => (exprs.iter())
                .map(|expr| column_of(self, expr, "group column", true))
                .collect::<Option<Vec<_>>>(),
            None => {
                self.error(
                    groups_expr.syntax().text_range(),
                    "The group columns of impute are an array of columns, such as [region]",
                );
                None
            }
        };
        let value = column_of(self, &args.positional[2].0, "column to impute", false);
        let mut named = Vec::new();
        let mut flag = None;
        let mut ok = true;
        for (name, expr, at) in &args.named {
            let arg = match name.as_str() {
                "flag" => self.literal_text(expr, "impute", "flag").map(Named::Name),
                "partition_by" => match elements(expr) {
                    Some(exprs) => (exprs.iter())
                        .map(|expr| column_of(self, expr, "partition column", true))
                        .collect::<Option<Vec<_>>>()
                        .map(Named::Columns),
                    None => column_of(self, expr, "partition column", true)
                        .map(|column| Named::Columns(vec![column])),
                },
                "frame" | "keys" | "extra_keys" if elements(expr).is_some() => {
                    let empty = DFSchema::empty();
                    let constant = Scope::constant(&empty, "a constant argument");
                    (elements(expr).unwrap_or_default().iter())
                        .map(|element| self.expr(element, constant))
                        .collect::<Option<Vec<_>>>()
                        .map(Named::List)
                }
                _ => {
                    let empty = DFSchema::empty();
                    self.expr(expr, Scope::constant(&empty, "a constant argument"))
                        .map(Named::Value)
                }
            };
            match arg {
                Some(arg) => {
                    if let Named::Name(name) = &arg {
                        flag = Some((name.clone(), *at));
                    }
                    named.push((name.clone(), arg));
                }
                None => ok = false,
            }
        }
        let (Some(key), Some(groups), Some(value), true) = (key, groups, value, ok) else {
            return rows.fail();
        };
        let call = ImputeCall {
            key,
            groups,
            value,
            named,
        };
        let planned = match impute::plan(plan, call) {
            Ok(planned) => planned,
            Err(ArgError { at, message }) => {
                let positional = |i: usize| &args.positional[i].0;
                let at = match at {
                    ArgAt::Call => range,
                    ArgAt::Positional(i) => args.positional[i].1,
                    ArgAt::Element(i, j) => ranges(positional(i))
                        .get(j)
                        .copied()
                        .unwrap_or(args.positional[i].1),
                    ArgAt::Named(i) => args.named[i].2,
                    ArgAt::NamedElement(i, j) => ranges(&args.named[i].1)
                        .get(j)
                        .copied()
                        .unwrap_or(args.named[i].2),
                };
                self.error(at, message);
                return rows.fail();
            }
        };
        let mut columns = rows.columns.clone();
        if let Some((flag, at)) = flag {
            columns.push(Col {
                origins: Vec::new(),
                name: flag.clone(),
                column: Column::from_name(flag),
                definition: Some(at),
                description: None,
                record: None,
                open_bound: None,
            });
        }
        self.record_enum_options("impute", &args);
        let imputed = Rows::new(planned, columns, Vec::new());
        self.close(imputed, alias, false, range)
    }
}
