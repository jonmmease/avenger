//! Expressions: each construct of the typed tree, planned through its form.
//!
//! A name resolves by GoogleSQL's rules: a range variable first, as `t` in `t.x`, then a column of
//! the input, then the fields of a struct. An operator resolves among the forms of the library's
//! operators, and a call among its function's forms, so every cast of the plan comes from
//! GoogleSQL's coercion. The values of `CASE` and of an array take a common type by GoogleSQL's
//! supertype rule.
//!
//! Each planning function returns `None` after an error, which it reports once at its text, and
//! visits its children first, so the model resolves every name of an expression with an error.

use crate::library::search::{closest_name, did_you_mean};
use std::sync::Arc;

use avenger_sql_syntax::{
    ast::{self, AstNode, BinaryOp, LiteralKind, PrefixOp},
    TextRange,
};
use datafusion::{
    arrow::datatypes::{DataType, Field},
    common::{DFSchema, ExprSchema, ScalarValue},
    functions::core::expr_fn as core,
    functions_nested::expr_fn::make_array,
    logical_expr::{
        expr::{
            AggregateFunction, Case, Exists, InSubquery, NullTreatment, Placeholder, WindowFunction,
        },
        Expr, ExprSchemable, LogicalPlan, LogicalPlanBuilder, SortExpr, Subquery, TryCast,
        WindowFrame, WindowFrameBound, WindowFrameUnits, WindowFunctionDefinition,
    },
};

use super::{
    build::{self, cast, int, subquery},
    lifting,
    model::{self, CallForm, Definition, EnumValue, FieldBase, PlaceKind},
    rows::{Col, RangeVar, Rows},
    script::{CallerWindow, Item},
    selection_checks::Owner,
    Pass,
};
use crate::{
    library::{
        self, context, operator, structure::positional_supertype, Arg, CallError, DatePart,
        DefaultWindow, ErrorAt, Function, Need, Over, PlanContext, Planned, Subscript, Ty,
    },
    types,
};

pub(super) enum SubqueryKind {
    Scalar,
    Array,
    Membership,
    Exists,
}

/// A global aggregate produces one row even when no input matches. Find the
/// operations above it that can keep or discard that row, never add another.
fn scalar_aggregate(plan: &LogicalPlan) -> Option<(&LogicalPlan, Vec<&LogicalPlan>)> {
    let input = match plan {
        LogicalPlan::Aggregate(a) => return a.group_expr.is_empty().then_some((plan, Vec::new())),
        LogicalPlan::Projection(p) => &p.input,
        LogicalPlan::SubqueryAlias(a) => &a.input,
        LogicalPlan::Filter(f) => &f.input,
        LogicalPlan::Sort(s) => &s.input,
        LogicalPlan::Limit(l) => &l.input,
        _ => return None,
    };
    let (base, mut steps) = scalar_aggregate(input)?;
    // Leave initial projections intact for DataFusion's decorrelator.
    if steps.is_empty()
        && matches!(
            plan,
            LogicalPlan::Projection(_) | LogicalPlan::SubqueryAlias(_)
        )
    {
        return Some((plan, steps));
    }
    steps.push(plan);
    Some((base, steps))
}

/// The decorrelator appends the inner keys by name. Keep the value
/// distinct from those keys even when an input uses a quoted internal name.
fn private_name(plan: &LogicalPlan, base: &str) -> String {
    fn used(plan: &LogicalPlan, name: &str) -> bool {
        plan.schema()
            .fields()
            .iter()
            .any(|field| field.name() == name)
            || plan.inputs().into_iter().any(|p| used(p, name))
    }
    let mut name = base.to_owned();
    while used(plan, &name) {
        name.push('_');
    }
    name
}

/// LIMIT normally validates a bound once its placeholder is bound. Keep
/// that check when rewriting a per-key limit as a scalar expression.
fn checked_bound(n: Expr) -> Expr {
    if matches!(n, Expr::Literal(ScalarValue::Int64(Some(0..)), _)) {
        return n;
    }
    library::error::error_when(
        n.clone().is_null().or(n.clone().lt(int(0))),
        n,
        "LIMIT and OFFSET take a non-negative integer",
        Vec::new(),
    )
}

/// DataFusion cannot pull a correlation through LIMIT, and a filter it pulls
/// above the join can still name the aggregate's old qualifier. Keep the one
/// row instead, with a predicate that says whether to return its value.
/// Carry that predicate through subsequent projections: even SELECT IFNULL(...)
/// must yield no value for a discarded row.
fn project_scalar(
    plan: &LogicalPlan,
    steps: Vec<&LogicalPlan>,
    value: Expr,
) -> datafusion::common::Result<LogicalPlan> {
    use datafusion::logical_expr::{col, lit, when};

    let name = private_name(plan, "$scalar");
    let mut builder = LogicalPlanBuilder::from(plan.clone());
    let mut keep: Option<Expr> = None;
    for step in steps {
        let condition = match step {
            LogicalPlan::Sort(_) => continue,
            LogicalPlan::Filter(f) => f.predicate.clone(),
            LogicalPlan::Limit(l) => {
                let mut pass = l
                    .fetch
                    .as_deref()
                    .cloned()
                    .map_or(lit(true), |n| checked_bound(n).gt(int(0)));
                if let Some(skip) = l.skip.as_deref() {
                    pass = pass.and(checked_bound(skip.clone()).eq(int(0)));
                }
                pass
            }
            LogicalPlan::Projection(p) => {
                if let Some(predicate) = keep.take() {
                    // Compute the predicate once, even when several columns read it.
                    let mut marker = "$kept".to_owned();
                    let columns = builder.schema().columns();
                    while builder
                        .schema()
                        .fields()
                        .iter()
                        .chain(p.schema.fields())
                        .any(|f| f.name() == &marker)
                    {
                        marker.push('_');
                    }
                    let mut input: Vec<_> = columns.into_iter().map(Expr::Column).collect();
                    input.push(predicate.alias(&marker));
                    builder = builder.project(input)?;
                    let mut exprs = Vec::new();
                    for (expr, (q, field)) in p.expr.iter().zip(p.schema.iter()) {
                        exprs.push(
                            when(col(&marker), expr.clone().unalias())
                                .end()?
                                .alias_qualified(q.cloned(), field.name()),
                        );
                    }
                    exprs.push(col(&marker));
                    builder = builder.project(exprs)?;
                    keep = Some(col(&marker));
                } else {
                    builder = builder.project(p.expr.clone())?;
                }
                continue;
            }
            LogicalPlan::SubqueryAlias(a) => {
                builder = builder.alias(a.alias.clone())?;
                continue;
            }
            _ => unreachable!("only operations above a scalar aggregate"),
        };
        keep = Some(match keep {
            Some(prior) => when(prior, condition).end()?,
            None => condition,
        });
    }
    let value = match keep {
        Some(predicate) => when(predicate, value).end()?,
        None => value,
    };
    builder.project(vec![value.alias(name)])?.build()
}

/// A LATERAL plan reads its own left input. Its references and limits
/// belong to that join, even when the join is inside an ARRAY subquery.
fn at_query_level(plan: &LogicalPlan, test: impl Fn(&LogicalPlan) -> bool) -> bool {
    use datafusion::common::tree_node::{TreeNode, TreeNodeRecursion};
    let result = plan.apply(|node| {
        Ok(if matches!(node, LogicalPlan::Subquery(_)) {
            TreeNodeRecursion::Jump
        } else if test(node) {
            TreeNodeRecursion::Stop
        } else {
            TreeNodeRecursion::Continue
        })
    });
    matches!(result, Ok(TreeNodeRecursion::Stop))
}

fn correlated(plan: &LogicalPlan) -> bool {
    at_query_level(plan, LogicalPlan::contains_outer_reference)
}

/// Only a caller using project_scalar can handle a LIMIT above a global aggregate.
fn has_correlated_limit(plan: &LogicalPlan, allow_scalar_aggregate: bool) -> bool {
    at_query_level(plan, |node| {
        let LogicalPlan::Limit(limit) = node else {
            return false;
        };
        correlated(&limit.input) && !(allow_scalar_aggregate && scalar_aggregate(node).is_some())
    })
}

fn split_limit(plan: LogicalPlan) -> (LogicalPlan, Expr, Expr, Vec<SortExpr>) {
    let LogicalPlan::Limit(limit) = plan else {
        return (plan, int(0), int(i64::MAX), Vec::new());
    };
    let (input, order) = match Arc::unwrap_or_clone(limit.input) {
        LogicalPlan::Sort(sort) => (Arc::unwrap_or_clone(sort.input), sort.expr),
        input => (input, Vec::new()),
    };
    (
        input,
        limit.skip.map_or(int(0), |e| checked_bound(*e)),
        limit.fetch.map_or(int(i64::MAX), |e| checked_bound(*e)),
        order,
    )
}

/// What an expression can read, and the calls it can make.
#[derive(Clone, Copy)]
pub(crate) struct Scope<'r> {
    pub columns: &'r [Col],
    pub vars: &'r [RangeVar],
    /// The schema of the input, or `None` after an error, when the pass resolves names only.
    pub schema: Option<&'r DFSchema>,
    /// The clause, as an error names it, such as `pipe WHERE`.
    pub clause: &'static str,
    pub aggregates: bool,
    pub windows: bool,
    /// The group expressions of the aggregate whose items the scope plans, over which `HAVING MAX`
    /// finds the greatest value, or `None` for grouping sets.
    pub groups: Option<&'r [Expr]>,
    /// Volatile HAVING keys and filters to project before the partition windows.
    pub having_inputs: Option<&'r std::cell::RefCell<Vec<Expr>>>,
    /// Whether the scope is in the channels of a mark call in an item of a pipe `AGGREGATE`,
    /// where windows run on the rows, even in the arguments of an aggregate or a window.
    pub marked: bool,
    /// Whether the scope is the cell aggregate argument of `rasterize(...)`, where `MIN_BY`,
    /// `MAX_BY`, and `ANY_VALUE(... HAVING MIN/MAX ...)` lower directly to ordered `first_value`
    /// aggregates evaluated per grid cell.
    pub raster_cell: bool,
    /// Whether selection reads are allowed in a rowless scope solely so `instance_params` can
    /// validate and forward them as mark channel restyles (`CASE` / `IF` over selections).
    pub restyle_allowed: bool,
    /// Flow-sensitive union/enum narrowings active in this scope (overlay; `Scope` remains `Copy`).
    pub narrowings: Option<&'r super::narrow::Narrowings>,
}

impl<'r> Scope<'r> {
    pub(crate) fn of(rows: &'r Rows, clause: &'static str) -> Self {
        Self {
            columns: &rows.columns,
            vars: &rows.vars,
            schema: rows.schema(),
            clause,
            aggregates: false,
            windows: false,
            groups: Some(&[]),
            having_inputs: None,
            marked: false,
            raster_cell: false,
            restyle_allowed: false,
            narrowings: None,
        }
    }

    /// The scope of a constant, such as the count of a `LIMIT`, which reads no columns, over
    /// `empty`, an empty schema.
    pub(crate) fn constant(empty: &'r DFSchema, clause: &'static str) -> Self {
        Self {
            columns: &[],
            vars: &[],
            schema: Some(empty),
            clause,
            aggregates: false,
            windows: false,
            groups: Some(&[]),
            having_inputs: None,
            marked: false,
            raster_cell: false,
            restyle_allowed: false,
            narrowings: None,
        }
    }

    pub(crate) fn restyle_allowed(mut self) -> Self {
        self.restyle_allowed = true;
        self
    }

    pub(crate) fn aggregates(self) -> Self {
        Self {
            aggregates: true,
            ..self
        }
    }

    /// The scope of the items of an aggregate of the group expressions `groups`.
    pub(crate) fn grouped(self, groups: Option<&'r [Expr]>) -> Self {
        Self { groups, ..self }
    }

    pub(crate) fn windows(self) -> Self {
        Self {
            windows: true,
            ..self
        }
    }

    /// The scope of the arguments of an aggregate or a window function, which call neither, but
    /// for the windows on the rows of a mark's channels.
    pub(crate) fn arguments(self) -> Self {
        Self {
            clause: ARGUMENT,
            aggregates: false,
            windows: self.marked,
            raster_cell: false,
            narrowings: if self.clause == super::match_recognize::MEASURES_CLAUSE {
                None
            } else {
                self.narrowings
            },
            ..self
        }
    }
}

/// The clause of the arguments of an aggregate or a window function.
pub(crate) const ARGUMENT: &str = "an aggregate's argument";

/// The clause of the `WHERE` modifier of an aggregate call.
pub(crate) const WHERE_MODIFIER: &str = "WHERE modifier";

/// The clause of the items of a pipe `AGGREGATE`.
pub(crate) const AGGREGATE_ITEMS: &str = "pipe AGGREGATE";

/// The clause of the channels of a mark in an item of a pipe `AGGREGATE`, which take aggregates.
pub(crate) const MARK_CHANNEL: &str = "a mark's channel";

/// The range of the error `error` of a call at `range` whose arguments are at `ranges`.
fn error_range(error: &CallError, ranges: &[TextRange], range: TextRange) -> TextRange {
    match error.at {
        ErrorAt::Arg(index) => ranges.get(index).copied().unwrap_or(range),
        ErrorAt::Call => range,
    }
}

pub(super) fn is_chart_expr(expr: &Expr, schema: Option<&DFSchema>) -> bool {
    schema.is_some_and(|schema| {
        expr.to_field(schema)
            .is_ok_and(|(_, field)| crate::functions::composition::is_chart(&field))
    })
}

pub(super) fn is_geometry_expr(expr: &Expr, schema: Option<&DFSchema>) -> bool {
    schema.is_some_and(|schema| {
        expr.to_field(schema)
            .is_ok_and(|(_, field)| library::form::is_geometry(&field))
    })
}

fn is_null_literal(expr: &Expr) -> bool {
    matches!(expr, Expr::Literal(ScalarValue::Null, _))
}

pub(super) fn contains_declared_struct(ty: &Ty) -> bool {
    match ty {
        Ty::Struct(_) | Ty::OpenStruct(_) => true,
        Ty::Union(variants) => variants.iter().any(contains_declared_struct),
        _ => false,
    }
}

impl Pass<'_> {
    fn context<'s>(&'s self, schema: &'s DFSchema) -> PlanContext<'s> {
        PlanContext {
            schema,
            time_zone: &self.options.time_zone,
            locale: self.options.locale.as_deref(),
        }
    }

    /// The type of `expr` in `scope`.
    pub(crate) fn type_of(&self, expr: &Expr, scope: Scope) -> Option<DataType> {
        expr.get_type(scope.schema?).ok()
    }

    /// The GoogleSQL name of the type of `expr`.
    fn type_name(&self, expr: &Expr, scope: Scope) -> String {
        match self.field_of(expr, scope) {
            Some(field) => types::field_name(&field),
            None => "an unknown type".into(),
        }
    }

    /// A nullable field without a name of the type of `expr` in `scope`, preserving all
    /// Arrow extension metadata (`geoarrow.wkb`, `avenger.chart`, `avenger.literal`,
    /// `avenger.enum`, `avenger.union`, and nested field metadata).
    pub(crate) fn field_of(&self, expr: &Expr, scope: Scope) -> Option<Field> {
        let (_, field) = expr.to_field(scope.schema?).ok()?;
        Some(field.as_ref().clone().with_name("").with_nullable(true))
    }

    /// Cast `expr` to match `target` (preserving Arrow extension metadata) only when its current
    /// Arrow type or extension metadata differs.
    pub(super) fn cast_matching_field(&self, expr: Expr, target: &Field, scope: Scope) -> Expr {
        if types::has_extension(target) {
            if self.field_of(&expr, scope).as_ref().is_some_and(|f| {
                f.data_type() == target.data_type() && f.metadata() == target.metadata()
            }) {
                expr
            } else {
                library::form::cast_to_field(expr, target)
            }
        } else if self.type_of(&expr, scope).as_ref() == Some(target.data_type()) {
            expr
        } else {
            cast(expr, target.data_type().clone())
        }
    }

    /// The type of `expr` in `scope` as resolution sees it: preserves all Arrow extension
    /// metadata and empty-array literal polymorphism.
    pub(crate) fn observed_ty(&self, expr: &Expr, scope: Scope) -> Option<Ty> {
        let field = self.field_of(expr, scope)?;
        library::observed_field(expr, &field)
    }

    /// The struct constructor `value` with the extension metadata of its fields restored: a
    /// constructor gives each field the storage of its value, without its extension, and a cast
    /// to the struct's type declares the extension again.
    fn tagged_struct(&self, value: Expr, scope: Scope) -> Expr {
        let Expr::ScalarFunction(call) = &value else {
            return value;
        };
        let Some(DataType::Struct(fields)) = self.type_of(&value, scope) else {
            return value;
        };
        if call.name() != "named_struct" || call.args.len() != 2 * fields.len() {
            return value;
        }
        let mut tagged_any = false;
        let tagged: Vec<Field> = (fields.iter().zip(call.args.chunks(2)))
            .map(|(field, pair)| match self.field_of(&pair[1], scope) {
                Some(child) if types::has_extension(&child) => {
                    tagged_any = true;
                    child.with_name(field.name().clone())
                }
                _ => field.as_ref().clone(),
            })
            .collect();
        match tagged_any {
            true => cast(value, DataType::Struct(tagged.into())),
            false => value,
        }
    }

    fn observed<'a>(&self, expr: &'a Expr, scope: Scope) -> Option<(Ty, Option<&'a Expr>)> {
        Some((self.observed_ty(expr, scope)?, Some(expr)))
    }

    pub(super) fn call_input(
        &self,
        value: &Expr,
        syntax: Option<&ast::Expr>,
        scope: Scope,
    ) -> Option<library::inference::Input> {
        if let Some(bound) = syntax.and_then(|s| self.expr_open_bound(s, scope)) {
            return Some(library::inference::Input::new(bound, None));
        }
        let ty = self.observed_ty(value, scope)?;
        let mut input = library::inference::Input::new(ty, Some(value));
        fn annotate(input: &mut library::inference::Input, s: &ast::Expr) {
            input.literal = match &input.ty {
                Ty::Array(_) => inferred_list(s),
                Ty::Float64 => number_token(s.clone()).is_some(),
                Ty::String => matches!(unparen(s.clone()), Some(ast::Expr::Literal(_))),
                _ => input.literal,
            };
            if let Some(fields) = struct_arguments(s) {
                for (child, expr) in input.fields.iter_mut().zip(fields) {
                    annotate(child, &expr);
                }
            }
        }
        if let Some(s) = syntax {
            annotate(&mut input, s);
        }
        Some(input)
    }

    /// `expr` cast to `ty`, when its type is another.
    pub(crate) fn coerce_to(&self, expr: Expr, ty: &Ty, scope: Scope) -> Option<Expr> {
        if *ty == Ty::Chart && is_null_literal(&expr) {
            let field = avenger_chart::chart_field("", true);
            return Some(Expr::Literal(
                ScalarValue::BinaryView(None),
                Some(field.metadata().clone().into()),
            ));
        }
        if *ty == Ty::Geometry && is_null_literal(&expr) {
            return Some(library::form::null_geometry());
        }
        let target_field = ty.field("");
        if is_null_literal(&expr) && types::has_extension(&target_field) {
            return Some(library::form::cast_to_field(expr, &target_field));
        }
        let current_field = self.field_of(&expr, scope)?;
        let current = current_field.data_type();
        if let Some(empty) = library::typed_empty(&expr, ty) {
            return Some(empty);
        }
        // Union / enum / literal upcasting (including ARRAY<Member> -> ARRAY<Union>).
        if let Some(from_ty) = library::observed_field(&expr, &current_field) {
            if let Some(upcast) = library::union::upcast_expr(expr.clone(), &from_ty, ty) {
                return Some(upcast);
            }
        }
        // A physical INT64 list can still stand for an untyped [] in a
        // constructor. Seal its type before inlining the enclosing struct.
        if let (Ty::Struct(fs), Expr::ScalarFunction(f)) = (ty, &expr) {
            let stride = match f.name() {
                "named_struct" => 2,
                "struct" => 1,
                _ => 0,
            };
            if stride != 0
                && f.args.len() == stride * fs.len()
                && fs
                    .iter()
                    .any(|(_, t)| matches!(t, Ty::Array(_) | Ty::Struct(_) | Ty::Union(_)))
            {
                let mut call = f.clone();
                for ((_, t), args) in fs.iter().zip(call.args.chunks_exact_mut(stride)) {
                    if matches!(t, Ty::Array(_) | Ty::Struct(_) | Ty::Union(_)) {
                        args[stride - 1] = self.coerce_to(args[stride - 1].clone(), t, scope)?;
                    }
                }
                return Some(library::structure::positional_field(
                    Expr::ScalarFunction(call),
                    &target_field,
                ));
            }
        }
        if library::exact_field(&current_field, ty) {
            return Some(expr);
        }
        if current.is_decimal() && *ty == Ty::Float64 {
            return Some(library::decimal::to_float(expr));
        }
        if (ty.contains_struct() || ty.has_general()) && *current != DataType::Null {
            return Some(library::structure::positional_field(expr, &target_field));
        }
        Some(ty.cast(expr))
    }

    /// `expr` cast to `ty`, and then to the Arrow type `arrow` when it has another, such as a
    /// string of another layout: a column of an input of a node whose inputs have one schema,
    /// as [`common_arrow`] gives its Arrow types.
    pub(crate) fn conform_to(
        &self,
        expr: Expr,
        ty: &Ty,
        arrow: &DataType,
        scope: Scope,
    ) -> Option<Expr> {
        let expr = self.coerce_to(expr, ty, scope)?;
        let field = ty.field("");
        let target = if !field.metadata().is_empty() && !types::is_union(&field) {
            field.clone().with_data_type(arrow.clone())
        } else if types::has_extension(&field)
            && !types::has_extension(&types::plain(arrow.clone()))
        {
            field.clone()
        } else {
            field.clone().with_data_type(arrow.clone())
        };
        match self.field_of(&expr, scope) {
            Some(current)
                if current.data_type() == target.data_type()
                    && current.metadata() == target.metadata() =>
            {
                Some(expr)
            }
            _ if types::has_extension(&target) => {
                if ty.contains_struct() || ty.has_general() {
                    Some(library::structure::positional_field(expr, &target))
                } else {
                    Some(library::form::cast_to_field(expr, &target))
                }
            }
            _ if ty.contains_struct() || ty.has_general() => Some(library::structure::positional(
                expr,
                target.data_type().clone(),
            )),
            _ => Some(cast(expr, target.data_type().clone())),
        }
    }

    /// `values` cast to their common type, or `None` with an error at `range` when they have
    /// none, as `what` names them.
    fn common(
        &mut self,
        values: Vec<Expr>,
        range: TextRange,
        what: &str,
        scope: Scope,
    ) -> Option<(Vec<Expr>, Ty)> {
        self.common_or_origin(values, &[], range, what, scope)
    }

    /// Unify branch results for `CASE` or `IF`: when `expected` is a union or singleton literal,
    /// coerce every branch directly to it; otherwise infer via `common_or_origin`.
    pub(super) fn unify_branch_results(
        &mut self,
        values: Vec<Expr>,
        expected: Option<&Ty>,
        origins: &[super::narrow::OriginShape],
        range: TextRange,
        what: &str,
        scope: Scope,
    ) -> Option<(Vec<Expr>, Ty)> {
        match expected {
            Some(target) if matches!(target, Ty::Union(_) | Ty::StringLiteral(_)) => {
                let target_arrow = target.arrow();
                let coerced = values
                    .into_iter()
                    .map(|v| {
                        let found = self.observed_ty(&v, scope)?;
                        let input = library::inference::Input::new(found.clone(), Some(&v));
                        if input.cost(target).is_none() {
                            self.error(
                                range,
                                format!("{what} have incompatible types: expected {target}, found {found}"),
                            );
                            return None;
                        }
                        self.conform_to(v, target, &target_arrow, scope)
                    })
                    .collect::<Option<Vec<_>>>()?;
                Some((coerced, target.clone()))
            }
            _ => self.common_or_origin(values, origins, range, what, scope),
        }
    }

    /// Like [`Self::common`], but when normal `positional_supertype` fails and `origins` contains
    /// an origin union (or recursive `OriginShape::Struct` of origin unions) from a narrowed
    /// branch, attempts origin-union re-unification per Contract C.
    fn common_or_origin(
        &mut self,
        values: Vec<Expr>,
        origins: &[super::narrow::OriginShape],
        range: TextRange,
        what: &str,
        scope: Scope,
    ) -> Option<(Vec<Expr>, Ty)> {
        let observed: Vec<_> = (values.iter())
            .map(|value| self.observed(value, scope))
            .collect::<Option<_>>()?;
        let ty = match super::narrow::reunify_observed(&observed, origins) {
            Some(ty) => ty,
            None => {
                let types: Vec<String> = observed.iter().map(|(ty, _)| ty.to_string()).collect();
                self.error(
                    range,
                    format!("{what} have no common supertype: {}", types.join(", ")),
                );
                return None;
            }
        };
        let arrows: Vec<DataType> = (values.iter())
            .map(|value| self.type_of(value, scope))
            .collect::<Option<_>>()?;
        let arrow = common_arrow(&ty, &arrows);
        let values = (values.into_iter())
            .map(|value| self.conform_to(value, &ty, &arrow, scope))
            .collect::<Option<_>>()?;
        Some((values, ty))
    }

    /// The plan of the condition `expr` in `scope`, a `BOOL`, or `None` with an error, as `what`
    /// names it, such as `JOIN ON clause`.
    pub(crate) fn condition(&mut self, expr: &ast::Expr, scope: Scope, what: &str) -> Option<Expr> {
        let at = expr.syntax().text_range();
        let planned = self.expr(expr, scope)?;
        let predicate = self.boolean(planned, at, what, scope)?;
        // Filters without a join can use SQL equality directly.
        if what == "JOIN ON clause" || predicate.contains_outer() {
            return Some(struct_join_keys(predicate, scope.schema?));
        }
        Some(predicate)
    }

    /// `expr` as a `BOOL`, for a place that takes one, such as `WHERE`, or `None` with an error at
    /// `range`. `NULL` is a `BOOL`.
    pub(crate) fn boolean(
        &mut self,
        expr: Expr,
        range: TextRange,
        what: &str,
        scope: Scope,
    ) -> Option<Expr> {
        let ty = Ty::of_arrow(&self.type_of(&expr, scope)?);
        match ty {
            Some(Ty::Bool) => Some(expr),
            Some(Ty::Null) => Some(cast(expr, DataType::Boolean)),
            _ => {
                let name = self.type_name(&expr, scope);
                self.error(
                    range,
                    format!("{what} should return type BOOL, but returns {name}"),
                );
                None
            }
        }
    }

    /// The plan of `expr` in `scope`.
    pub(crate) fn expr(&mut self, expr: &ast::Expr, scope: Scope) -> Option<Expr> {
        let range = expr.syntax().text_range();
        if scope.clause == "Pipe IF condition" {
            if let ast::Expr::IsExpr(is) = expr {
                if let Some(present) = self
                    .table_columns
                    .presence(is)
                    .or_else(|| self.measure_param_presence(is, scope.schema))
                    .or_else(|| self.row_param_presence(is))
                {
                    return Some(datafusion::logical_expr::lit(present));
                }
            }
        }
        if self.read_selector(expr) {
            if self.plural(expr) {
                self.error(range, "COLUMNS requires a list of expressions");
                return None;
            }
            return self
                .selected_items(expr, scope)?
                .pop()
                .map(|item| item.expr);
        }
        match expr {
            ast::Expr::WithExpr(w) => self.with_expr(w, scope),
            ast::Expr::Literal(literal) => self.literal(literal),
            ast::Expr::TypedLiteral(literal) => self.typed_literal(literal),
            ast::Expr::IntervalExpr(interval) => self.interval(interval, scope),
            ast::Expr::ParamExpr(param) => self.param(param),
            ast::Expr::PathExpr(path) => {
                let p = path.path()?;
                if let Some(res) = self.tooltip_path_expr(&p, scope) {
                    return res;
                }
                if let Some(names) = p.names() {
                    if let [name] = names.as_slice() {
                        if self
                            .bound_tools
                            .iter()
                            .any(|(n, _)| n.eq_ignore_ascii_case(name))
                        {
                            self.error(
                                p.syntax().text_range(),
                                format!(
                                    "Tool parameter `{name}` can only be forwarded to `tools => ...` of a mark, `layer`, or component"
                                ),
                            );
                            return None;
                        }
                        if self
                            .restyle_params
                            .iter()
                            .any(|(n, _)| n.eq_ignore_ascii_case(name))
                        {
                            self.error(
                                p.syntax().text_range(),
                                format!(
                                    "Selection-restyle parameter `{name}` can only be forwarded directly to a mark channel (for example `opacity => {name}` or `opacity => COALESCE({name}, fallback)`)"
                                ),
                            );
                            return None;
                        }
                    }
                }
                self.path(&p, scope)
            }
            ast::Expr::FieldExpr(field) => {
                if let Some(res) = self.tooltip_field_expr(field, scope) {
                    return res;
                }
                if let Some(full_path) =
                    super::narrow::extract_path(&ast::Expr::FieldExpr(field.clone()))
                {
                    if let Some(effective) = self.effective_narrowings(scope) {
                        if let Some((prefix, narrowing)) = effective.longest_prefix(&full_path) {
                            let in_join_on = scope.clause == "JOIN ON clause";
                            if prefix.len() == full_path.len() {
                                let raw = self.with_narrowings_below(
                                    &effective,
                                    prefix,
                                    scope,
                                    |pass, reduced_scope| {
                                        let base = pass.child(field.expr(), reduced_scope)?;
                                        let name = field.name_ref()?;
                                        let text = name.text()?;
                                        pass.field(
                                            base,
                                            &text,
                                            name.syntax().text_range(),
                                            reduced_scope,
                                        )
                                    },
                                );
                                return raw.map(|e| {
                                    super::narrow::apply_narrowing(e, narrowing, in_join_on)
                                });
                            } else if prefix.len() + 1 == full_path.len()
                                && narrowing.variants.len() >= 2
                                && narrowing.origin_ty.is_tagged_union()
                            {
                                let base = self.with_narrowings_below(
                                    &effective,
                                    prefix,
                                    scope,
                                    |pass, reduced_scope| pass.child(field.expr(), reduced_scope),
                                )?;
                                let name = field.name_ref()?;
                                let text = name.text()?;
                                return self.union_shared_field(
                                    base,
                                    &narrowing.origin_ty,
                                    Some(&narrowing.variants),
                                    &text,
                                    name.syntax().text_range(),
                                );
                            }
                        }
                    }
                }
                let open_bound = field
                    .expr()
                    .and_then(|inner| self.expr_open_bound(&inner, scope));
                let base = self.child(field.expr(), scope);
                // The type before the `.`, whose fields an editor offers after it.
                if let (Some(planned), Some(syntax)) = (&base, field.expr()) {
                    if let Some(ty) = self.field_of(planned, scope) {
                        self.model.field_bases.push(FieldBase {
                            range: syntax.syntax().text_range(),
                            ty,
                        });
                    }
                }
                let name = field.name_ref()?;
                let text = name.text()?;
                let declared_ty = if open_bound.is_some() {
                    self.check_open_bound_field(
                        open_bound.as_ref(),
                        &text,
                        name.syntax().text_range(),
                    )?
                } else {
                    None
                };
                let mut value = self.field(base?, &text, name.syntax().text_range(), scope);
                if let (Some(expr), Some(want)) = (value.as_ref(), declared_ty.as_ref()) {
                    if !want.contains_open_struct() {
                        value =
                            self.value_of(expr.clone(), want, name.syntax().text_range(), scope);
                    }
                }
                // In (x).SAFE.f(), SAFE may be a legitimate field. Offer the
                // other spelling only after field lookup actually failed.
                if value.is_none() && text.eq_ignore_ascii_case("safe") {
                    let next = field
                        .syntax()
                        .parent()
                        .and_then(ast::Arg::cast)
                        .and_then(|arg| arg.syntax().parent())
                        .and_then(ast::CallExpr::cast)
                        .and_then(|call| call.path()?.names());
                    if let Some([f]) = next.as_deref() {
                        if self.library.get(f).is_some_and(|f| f.safe) {
                            if let Some(d) = self
                                .diagnostics
                                .last_mut()
                                .filter(|d| d.range == name.range())
                            {
                                d.help(format!(
                                    "parenthesize the function name, as in .(SAFE.{f})(...)"
                                ));
                            }
                        }
                    }
                }
                value
            }
            ast::Expr::SubscriptExpr(subscript) => self.subscript(subscript, scope),
            ast::Expr::PrefixExpr(prefix) => self.prefix(prefix, scope),
            ast::Expr::BinExpr(bin) => self.binary(bin, scope),
            ast::Expr::TypeTestExpr(test) => self.value_or_type_test(test, scope),
            ast::Expr::IsExpr(is) => {
                if let Some(present) = self.measure_param_presence(is, scope.schema) {
                    return Some(datafusion::logical_expr::lit(present));
                }
                let value = self.child(is.expr(), scope);
                let operand = is.expr()?.syntax().text_range();
                let value = value?;
                let tested = if is.null_kw().is_some() {
                    self.operator("$is_null", vec![(value, operand)], range, scope)
                } else if is.true_kw().is_some() {
                    self.operator("$is_true", vec![(value, operand)], range, scope)
                } else if is.false_kw().is_some() {
                    self.operator("$is_false", vec![(value, operand)], range, scope)
                } else {
                    let value = self.boolean(value, operand, "The operand of IS UNKNOWN", scope)?;
                    self.operator("$is_null", vec![(value, operand)], range, scope)
                }?;
                match is.not_kw() {
                    Some(_) => self.operator("$not", vec![(tested, range)], range, scope),
                    None => Some(tested),
                }
            }
            ast::Expr::IsDistinctExpr(is) => {
                let operands = self.operands([is.lhs(), is.rhs()], scope)?;
                let name = match is.not_kw() {
                    Some(_) => "$is_not_distinct_from",
                    None => "$is_distinct_from",
                };
                self.operator(name, operands, range, scope)
            }
            ast::Expr::BetweenExpr(between) => {
                let operands =
                    self.operands([between.value(), between.low(), between.high()], scope)?;
                let mut value = self.operator("$between", operands, range, scope)?;
                // BETWEEN expands into two comparisons. Evaluate a volatile input once.
                if let Expr::Between(test) = &mut value {
                    if test.expr.is_volatile() {
                        let id = format!("$between_{}", usize::from(range.start()));
                        let var = super::locals::variable(&id, self.type_of(&test.expr, scope)?);
                        let key = std::mem::replace(test.expr.as_mut(), var);
                        value = super::locals::bind(id, key, value);
                    }
                }
                self.negated(value, between.not_kw().is_some(), range, scope)
            }
            ast::Expr::InExpr(in_expr) => self.in_expr(in_expr, scope),
            ast::Expr::LikeExpr(like) => self.like(like, scope),
            ast::Expr::CaseExpr(case) => self.case(case, scope),
            ast::Expr::MatchExpr(m) => self.match_expr_typed(m, None, scope),
            ast::Expr::CastExpr(cast) => self.cast(cast, scope),
            ast::Expr::ExtractExpr(extract) => self.extract(extract, scope),
            ast::Expr::ArrayExpr(array) => self.array(array, scope),
            ast::Expr::StructExpr(structure) => self.structure(structure, scope),
            ast::Expr::BracedExpr(b) => self.constructor(b, None, scope),
            ast::Expr::TupleExpr(tuple) => {
                let values: Vec<Option<Expr>> = tuple
                    .exprs()
                    .map(|value| self.expr(&value, scope))
                    .collect();
                let values: Vec<Expr> = values.into_iter().collect::<Option<_>>()?;
                let args = (values.into_iter().enumerate())
                    .flat_map(|(index, value)| {
                        [self.string_literal(&format!("_field_{}", index + 1)), value]
                    })
                    .collect();
                Some(self.tagged_struct(core::named_struct(args), scope))
            }
            ast::Expr::ParenExpr(paren) => self.child(paren.expr(), scope),
            ast::Expr::CallExpr(call) => self.call(call, scope),
            ast::Expr::SubqueryExpr(subquery) => {
                let (rows, read) =
                    self.subquery_rows(subquery.paren_query()?, scope, SubqueryKind::Scalar)?;
                if rows.columns.len() != 1 {
                    self.error(
                        range,
                        "Scalar subquery cannot have more than one column unless using SELECT AS STRUCT to build STRUCT values",
                    );
                    return None;
                }
                if let Some(read) = read {
                    return self.group_rows_value(rows, read, range);
                }
                let plan = rows.plan.as_ref()?;
                self.check_limit(plan, range)?;
                if let Some(value) = self.with_subquery(plan, range) {
                    return value;
                }
                self.check_correlation(plan, scope, range)?;
                if !plan.all_out_ref_exprs().is_empty() && scalar_aggregate(plan).is_none() {
                    let column = Expr::Column(rows.columns[0].column.clone());
                    let chart = crate::functions::composition::is_chart(plan.schema().field(0));
                    let value = self.matching_rows(rows, column, None, range)?;
                    return Some(if chart {
                        library::subquery::chart(value)
                    } else {
                        value
                    });
                }
                let subquery = self.subquery_of(rows, range, SubqueryKind::Scalar)?;
                // A query over no row gives NULL, and DataFusion takes the nullability of a
                // subquery from its column, so the subquery of a column that is never NULL, such
                // as a literal, is declared as a value that can be NULL. A placeholder is
                // nullable until a run binds its value, which can make the column never NULL, so
                // the subquery of a plan that holds one is declared so too.
                // The physical plan of a subquery drops the extension name of a chart or of a
                // geometry, which the subquery of one declares again.
                let field = subquery.subquery.schema().field(0).clone();
                let nullable =
                    field.is_nullable() && super::placeholders(&subquery.subquery).is_empty();
                let value = Expr::ScalarSubquery(subquery);
                let value = match (crate::functions::composition::is_chart(&field), nullable) {
                    (true, _) => return Some(crate::library::subquery::chart(value)),
                    (false, true) => value,
                    (false, false) => crate::library::subquery::nullable(value),
                };
                Some(match types::has_extension(&field) {
                    true => library::structure::positional_field(value, &field),
                    false => value,
                })
            }
            ast::Expr::ExistsExpr(exists) => {
                let (rows, read) =
                    self.subquery_rows(exists.paren_query()?, scope, SubqueryKind::Exists)?;
                if let Some(read) = read {
                    return self.group_rows_exists(rows, read, range);
                }
                let plan = rows.plan.as_ref()?;
                let correlated = !plan.all_out_ref_exprs().is_empty();
                if matches!(
                    scope.clause,
                    ARGUMENT | WHERE_MODIFIER | "pipe ORDER BY clause" | "JOIN ON clause"
                ) {
                    self.report(
                        range,
                        format!("EXISTS is not supported in {}", scope.clause),
                    )
                    .help("compute EXISTS in an earlier |> EXTEND and use that column here");
                    return None;
                }
                self.check_limit(plan, range)?;
                let projected = matches!(scope.clause, "pipe EXTEND" | "pipe SELECT" | "pipe SET");
                // A global aggregate has one row even when the join finds
                // no key. A filter or limit above it can still discard that row.
                if correlated && scope.clause != super::pipe_case::CONDITION {
                    if let Some((input, steps)) = scalar_aggregate(plan) {
                        self.check_correlation(plan, scope, range)?;
                        let plan = project_scalar(input, steps, int(1))
                            .map_err(|e| self.datafusion_error(range, e))
                            .ok()?;
                        return Some(Expr::ScalarSubquery(subquery(plan)).is_not_null());
                    }
                }
                if projected
                    || correlated
                        && matches!(plan, LogicalPlan::Limit(_))
                        && scope.clause != super::pipe_case::CONDITION
                {
                    self.check_correlation(plan, scope, range)?;
                    let (input, skip, fetch, _) = split_limit(rows.plan?);
                    let count = datafusion::functions_aggregate::count::count_all().unalias();
                    let name = private_name(&input, "$exists");
                    let plan = LogicalPlanBuilder::from(input)
                        .aggregate(Vec::<Expr>::new(), vec![count.alias(name)])
                        .and_then(|b| b.build())
                        .map_err(|e| self.datafusion_error(range, e))
                        .ok()?;
                    let n = Expr::ScalarSubquery(subquery(plan));
                    return Some(
                        fetch
                            .gt(int(0))
                            .and(core::coalesce(vec![n, int(0)]).gt(skip)),
                    );
                }
                let subquery = self.subquery_of(rows, range, SubqueryKind::Exists)?;
                Some(Expr::Exists(Exists::new(subquery, false)))
            }
            ast::Expr::ArraySubqueryExpr(array) => {
                let (rows, read) =
                    self.subquery_rows(array.paren_query()?, scope, SubqueryKind::Array)?;
                if let Some(read) = read {
                    return self.group_rows_array(rows, read, range);
                }
                self.array_subquery(rows, scope, range)
            }
        }
    }

    /// The plan of an optional child, which the tree lacks after a syntax error.
    pub(super) fn child(&mut self, expr: Option<ast::Expr>, scope: Scope) -> Option<Expr> {
        self.expr(&expr?, scope)
    }

    /// The plans of the operands `exprs`, each with its range, after planning all of them.
    fn operands<const N: usize>(
        &mut self,
        exprs: [Option<ast::Expr>; N],
        scope: Scope,
    ) -> Option<Vec<(Expr, TextRange)>> {
        let planned: Vec<Option<(Expr, TextRange)>> = exprs
            .into_iter()
            .map(|expr| {
                let expr = expr?;
                let range = expr.syntax().text_range();
                Some((self.expr(&expr, scope)?, range))
            })
            .collect();
        planned.into_iter().collect()
    }

    fn negated(&mut self, value: Expr, not: bool, range: TextRange, scope: Scope) -> Option<Expr> {
        match not {
            true => self.operator("$not", vec![(value, range)], range, scope),
            false => Some(value),
        }
    }

    /// Compare a probe with each candidate (the element type for UNNEST).
    /// Other operators keep their normal signature and coercion rules.
    fn comparison_type(
        &self,
        name: &str,
        operands: &[(Expr, TextRange)],
        scope: Scope,
    ) -> Option<Ty> {
        if !matches!(
            name,
            "$equal"
                | "$not_equal"
                | "$is_distinct_from"
                | "$is_not_distinct_from"
                | "$in"
                | "$in_array"
        ) {
            return None;
        }
        let mut values = operands
            .iter()
            .map(|(e, _)| self.observed(e, scope))
            .collect::<Option<Vec<_>>>()?;
        if name == "$in_array" {
            let Ty::Array(element) = &values.get(1)?.0 else {
                return None;
            };
            // UNNEST compares individual elements. Allow numeric widening
            // without treating every element of a typed array as a literal.
            values[1] = ((**element).clone(), None);
        } else if !values.iter().any(|(ty, _)| ty.contains_struct()) {
            return None;
        }
        positional_supertype(&values)
    }

    /// The plan of the operator `name` of `operands`, each with its range, at `range`, through
    /// the operator's forms.
    pub(crate) fn operator(
        &mut self,
        name: &str,
        operands: Vec<(Expr, TextRange)>,
        range: TextRange,
        scope: Scope,
    ) -> Option<Expr> {
        if let Some(text) = operator::rejects_null(name) {
            if operands.iter().any(|(expr, _)| is_null_literal(expr)) {
                self.error(range, format!("Operands of {text} cannot be literal NULL"));
                return None;
            }
        }
        let library = self.library;
        let function = library.operator(name).expect("an operator of the library");
        let types: Vec<String> = (operands.iter())
            .map(|(expr, _)| self.type_name(expr, scope))
            .collect();
        match name {
            "$equal" | "$not_equal" | "$is_distinct_from" | "$is_not_distinct_from"
                if operands.len() == 2 =>
            {
                self.check_enum_comparison(&operands[0].0, &operands[1].0, range, scope)?;
            }
            "$in" if operands.len() >= 2 => {
                for (item, item_range) in &operands[1..] {
                    self.check_enum_comparison(&operands[0].0, item, *item_range, scope)?;
                }
            }
            "$in_array" if operands.len() == 2 => {
                self.check_enum_in_array(&operands[0].0, &operands[1].0, range, scope)?;
            }
            _ => {}
        }
        // Align comparison operands before ordinary overload resolution.
        // Keep the original types in diagnostics.
        let operands = if let Some(ty) = self.comparison_type(name, &operands, scope) {
            let array = Ty::Array(Box::new(ty.clone()));
            operands
                .into_iter()
                .enumerate()
                .map(|(i, (expr, at))| {
                    let target = if name == "$in_array" && i == 1 {
                        &array
                    } else {
                        &ty
                    };
                    Some((self.coerce_to(expr, target, scope)?, at))
                })
                .collect::<Option<_>>()?
        } else {
            operands
        };
        self.resolve(function, operands, range, scope, |error| {
            match error.no_form {
                true => format!(
                    "No matching signature for operator {} for argument types: {}",
                    operator::text(name),
                    types.join(", ")
                ),
                false => error.message,
            }
        })
    }

    fn literal(&mut self, literal: &ast::Literal) -> Option<Expr> {
        let range = literal.syntax().text_range();
        let value = match literal.kind()? {
            LiteralKind::Int => match literal.int_value().map(i64::try_from) {
                Some(Ok(value)) => ScalarValue::Int64(Some(value)),
                _ => {
                    self.error(
                        range,
                        format!("Invalid integer literal: {}", literal.syntax()),
                    );
                    return None;
                }
            },
            LiteralKind::Float => ScalarValue::Float64(Some(literal.float_value()?)),
            LiteralKind::String => return Some(self.string_literal(&literal.string_value()?)),
            LiteralKind::Bytes => ScalarValue::Binary(Some(literal.bytes_value()?)),
            LiteralKind::Null => ScalarValue::Null,
            LiteralKind::True => ScalarValue::Boolean(Some(true)),
            LiteralKind::False => ScalarValue::Boolean(Some(false)),
        };
        Some(Expr::Literal(value, None))
    }

    /// A `STRING` literal, a `Utf8View`.
    pub(crate) fn string_literal(&self, value: &str) -> Expr {
        Expr::Literal(ScalarValue::Utf8View(Some(value.to_string())), None)
    }

    /// A typed literal, such as `DATE '2024-01-01'`, whose text the pass reads when it plans it.
    pub(super) fn typed_literal(&mut self, literal: &ast::TypedLiteral) -> Option<Expr> {
        let range = literal.syntax().text_range();
        let (name, ty) = if literal.date_kw().is_some() {
            ("DATE", DataType::Date32)
        } else if literal.time_kw().is_some() {
            ("TIME", Ty::Time.arrow())
        } else if literal.datetime_kw().is_some() {
            ("DATETIME", types::datetime())
        } else if literal.timestamp_kw().is_some() {
            ("TIMESTAMP", types::timestamp())
        } else if literal.numeric_kw().is_some() || literal.decimal_kw().is_some() {
            ("NUMERIC", Ty::Numeric.arrow())
        } else if literal.bignumeric_kw().is_some() || literal.bigdecimal_kw().is_some() {
            ("BIGNUMERIC", Ty::BigNumeric.arrow())
        } else {
            self.error(range, "avenger-sql has no type for this literal yet");
            return None;
        };
        let text = literal.value()?;
        self.literal_as(&text, &ty, name, range, literal.syntax().to_string())
    }

    fn literal_as(
        &mut self,
        text: &str,
        ty: &DataType,
        name: &str,
        range: TextRange,
        written: String,
    ) -> Option<Expr> {
        if ty.is_decimal() && text.contains(['e', 'E']) {
            if let Some(value) =
                library::decimal::scientific_literal(text.trim(), &Ty::of_arrow(ty)?)
            {
                return Some(Expr::Literal(value, None));
            }
            self.error(range, format!("Invalid {name} literal: {written}"));
            return None;
        }
        let value = match name {
            "TIMESTAMP" => {
                let (text, zoned) = timestamp_text(text);
                match zoned {
                    true => ScalarValue::Utf8(Some(text)).cast_to(ty),
                    // A civil time is in the default time zone.
                    false => ScalarValue::Utf8(Some(text))
                        .cast_to(&DataType::Timestamp(
                            datafusion::arrow::datatypes::TimeUnit::Microsecond,
                            Some(Arc::from(self.options.time_zone.as_str())),
                        ))
                        .and_then(|value| value.cast_to(ty)),
                }
            }
            "DATETIME" => ScalarValue::Utf8(Some(text.trim().replacen(' ', "T", 1))).cast_to(ty),
            _ => ScalarValue::Utf8(Some(text.trim().to_string())).cast_to(ty),
        };
        match value {
            Ok(value) if !value.is_null() => Some(Expr::Literal(value, None)),
            _ => {
                self.error(range, format!("Invalid {name} literal: {written}"));
                None
            }
        }
    }

    fn positional_values(&mut self, call: &ast::CallExpr, name: &str) -> Option<Vec<ast::Expr>> {
        let list = call.arg_list()?;
        if let Some(star) = list.star_arg() {
            self.error(star.range(), format!("{name} takes no `*`"));
            return None;
        }
        list.arguments()
            .map(|arg| {
                if let ast::Argument::Arg(a) = &arg {
                    if a.amp().is_none() && a.replacement_path().is_none() {
                        return a.expr();
                    }
                }
                self.error(
                    arg.range(),
                    format!("{name} takes positional arguments only"),
                );
                None
            })
            .collect()
    }

    fn temporal_argument(
        &mut self,
        syntax: ast::Expr,
        mut value: Expr,
        target: &Ty,
        scope: Scope,
    ) -> Option<Expr> {
        let at = syntax.syntax().text_range();
        let actual = Ty::of_arrow(&self.type_of(&value, scope)?);
        if actual == Some(Ty::String) {
            self.contextual_literal(syntax, &Ty::String, target, &mut value, at)?;
        }
        let actual = Ty::of_arrow(&self.type_of(&value, scope)?);
        if !(actual == Some(Ty::Null)
            || actual.as_ref() == Some(target)
            || (*target == Ty::Datetime && actual == Some(Ty::Date)))
        {
            self.error(
                at,
                format!("Expected {target}, found {}", self.type_name(&value, scope)),
            );
            return None;
        }
        self.coerce_to(value, target, scope)
    }

    fn temporal_bucket(
        &mut self,
        call: &ast::CallExpr,
        function: &Function,
        safe: bool,
        scope: Scope,
    ) -> Option<Expr> {
        let name = &function.name;
        let args = self.positional_values(call, name)?;
        if !(2..=3).contains(&args.len()) {
            self.error(
                call.range(),
                format!("Expected {name}(value, width[, origin])"),
            );
            return None;
        }
        let value = self.expr(&args[0], scope)?;
        let width = self.expr(&args[1], scope)?;
        let width_ty = self.type_of(&width, scope)?;
        if width_ty != DataType::Null && !Ty::of_arrow(&width_ty).is_some_and(|t| t.is_interval()) {
            self.error(
                args[1].syntax().text_range(),
                format!("{name} requires an INTERVAL width"),
            );
            return None;
        }
        let width = self.coerce_to(width, &Ty::Interval, scope)?;
        let origin = if let Some(arg) = args.get(2) {
            Some(self.expr(arg, scope)?)
        } else {
            None
        };
        let mut observed = |v: &Expr, syntax: &ast::Expr| {
            let ty = self.type_of(v, scope)?;
            Ty::of_arrow(&ty).or_else(|| {
                self.error(
                    syntax.syntax().text_range(),
                    format!("{name} requires a DATE, DATETIME or TIMESTAMP"),
                );
                None
            })
        };
        let value_type = observed(&value, &args[0])?;
        let origin_type = match &origin {
            Some(v) => observed(v, &args[2])?,
            None => Ty::Null,
        };
        // Only the primary overload can infer a temporal type from text.
        // An exact type beats widening DATE to DATETIME.
        let selected = function
            .forms
            .iter()
            .enumerate()
            .filter_map(|(index, form)| {
                let ty = &form.signature.result;
                let cost = |input: &Ty| library::form::coercion(input, index == 0, ty);
                Some((index, ty, cost(&value_type)? + cost(&origin_type)?))
            })
            .min_by_key(|t| t.2);
        let Some((index, ty, _)) = selected else {
            self.report(
                call.range(),
                format!("{name} needs a DATE, DATETIME or TIMESTAMP and a compatible origin"),
            )
            .help("Cast string literals explicitly when using a different temporal type");
            return None;
        };
        let value = self.temporal_argument(args[0].clone(), value, ty, scope)?;
        let origin = if let Some(origin) = origin {
            self.temporal_argument(args[2].clone(), origin, ty, scope)?
        } else {
            let text = if *ty == Ty::Date {
                "1950-01-01"
            } else {
                "1950-01-01 00:00:00"
            };
            self.literal_as(
                text,
                &ty.arrow(),
                &ty.to_string(),
                call.range(),
                text.into(),
            )?
        };
        self.model.calls.push(CallForm {
            range: call.range(),
            index: Some(index),
            form: function.signatures()[index].text.clone().into(),
        });
        Some(library::bucket::udf(safe).call(vec![value, width, origin]))
    }

    fn generate_temporal(
        &mut self,
        call: &ast::CallExpr,
        function: &Function,
        safe: bool,
        scope: Scope,
    ) -> Option<Expr> {
        let name = &function.name;
        let date = name == "GENERATE_DATE_ARRAY";
        let args = self.positional_values(call, name)?;
        if !(args.len() == 3 || (date && args.len() == 2)) {
            let form = &function.signatures()[0].text;
            self.error(call.range(), format!("Expected {form}"));
            return None;
        }
        let ty = if date { Ty::Date } else { Ty::Timestamp };
        let mut bound = |syntax: &ast::Expr| {
            let value = self.expr(syntax, scope)?;
            self.temporal_argument(syntax.clone(), value, &ty, scope)
        };
        let start = bound(&args[0])?;
        let end = bound(&args[1])?;
        let (step, count, scale) = if let Some(step) = args.get(2) {
            let at = step.syntax().text_range();
            let Some(ast::Expr::IntervalExpr(interval)) = unparen(step.clone()) else {
                self.error(
                    at,
                    format!("{name} expects INTERVAL count unit, as in INTERVAL 1 DAY"),
                );
                return None;
            };
            if interval.to().is_some() {
                self.error(at, format!("{name} requires a single interval unit"));
                return None;
            }
            let unit = interval.from()?;
            let Some((step, scale)) = DatePart::parse(&unit.text()?, None)
                .and_then(|p| library::generate::Step::of(p, date))
            else {
                let help = if date {
                    "Use DAY, WEEK, MONTH, QUARTER or YEAR"
                } else {
                    "Use MICROSECOND, MILLISECOND, SECOND, MINUTE, HOUR or DAY. For one week use INTERVAL 7 DAY"
                };
                self.report(
                    unit.syntax().text_range(),
                    format!("Unsupported unit for {name}"),
                )
                .help(help);
                return None;
            };
            let syntax = interval.expr()?;
            let count = self.expr(&syntax, scope)?;
            // GoogleSQL folds a literal cast to STRING before interpreting a
            // step. An arbitrary string expression is still not a count.
            let count = match count {
                Expr::Cast(c)
                    if Ty::of_arrow(c.field.data_type()) == Some(Ty::String)
                        && matches!(
                            c.expr.as_ref(),
                            Expr::Literal(
                                ScalarValue::Int64(_)
                                    | ScalarValue::Utf8(_)
                                    | ScalarValue::Utf8View(_)
                                    | ScalarValue::Null,
                                _
                            )
                        ) =>
                {
                    *c.expr
                }
                other => other,
            };
            let count = if self.type_of(&count, scope)? == DataType::Null {
                cast(count, DataType::Int64)
            } else {
                self.interval_count(count, syntax.syntax().text_range(), scope)?
            };
            (step, count, scale)
        } else {
            (library::generate::Step::Days, int(1), 1)
        };
        self.model.calls.push(CallForm {
            range: call.range(),
            index: Some(0),
            form: function.signatures()[0].text.clone().into(),
        });
        Some(step.call(safe, start, end, count, scale))
    }

    /// `INTERVAL count part`, whose count is an `INT64`.
    fn interval(&mut self, interval: &ast::IntervalExpr, scope: Scope) -> Option<Expr> {
        let range = interval.syntax().text_range();
        let count = interval.expr()?;
        let count_range = count.syntax().text_range();
        let planned = self.expr(&count, scope);
        let part_name = interval.from()?;
        let part_text = part_name.text()?;
        if let Some(to) = interval.to() {
            let to_text = to.text()?;
            let parts = (
                DatePart::parse(&part_text, None),
                DatePart::parse(&to_text, None),
            );
            let (Some(from), Some(to_part)) = parts else {
                self.error(
                    range,
                    format!("Unsupported INTERVAL datetime fields {part_text} TO {to_text}"),
                );
                return None;
            };
            let Some(Expr::Literal(value, _)) = planned else {
                if planned.is_some() {
                    self.error(count_range, "INTERVAL ... TO ... takes a string literal");
                }
                return None;
            };
            let Some(Some(text)) = value.try_as_str() else {
                self.error(count_range, "INTERVAL ... TO ... takes a string literal");
                return None;
            };
            return match library::interval::of_text(text, from, to_part) {
                Ok(interval) => Some(interval),
                Err(message) => {
                    self.error(count_range, message);
                    None
                }
            };
        }
        let part = DatePart::parse(&part_text, None).filter(|&part| library::interval::takes(part));
        let Some(part) = part else {
            self.error(
                part_name.syntax().text_range(),
                format!("A valid date part name is required but found {part_text}"),
            );
            return None;
        };
        let count = self.interval_count(planned?, count_range, scope)?;
        Some(library::interval::of_part(count, part).expect("a part of an interval"))
    }

    fn interval_count(
        &mut self,
        mut count: Expr,
        count_range: TextRange,
        scope: Scope,
    ) -> Option<Expr> {
        // A string literal of an integer is a count, as in `INTERVAL '5' DAY`.
        if let Expr::Literal(value, _) = &count {
            if let Some(Some(text)) = value.try_as_str() {
                match text.trim().parse::<i64>() {
                    Ok(value) => count = int(value),
                    Err(_) => {
                        self.error(count_range, format!("Invalid interval literal: '{text}'"));
                        return None;
                    }
                }
            }
        }
        match Ty::of_arrow(&self.type_of(&count, scope)?) {
            Some(Ty::Int64) => {}
            _ => {
                let name = self.type_name(&count, scope);
                self.error(
                    count_range,
                    format!("Interval value must be coercible to INT64 type, but has type {name}"),
                );
                return None;
            }
        }
        self.coerce_to(count, &Ty::Int64, scope)
    }

    fn param(&mut self, param: &ast::ParamExpr) -> Option<Expr> {
        let id = match param.param() {
            Some(token) => format!("${}", token.text().trim_start_matches('@')),
            None => {
                self.positional += 1;
                format!("${}", self.positional)
            }
        };
        Some(Expr::Placeholder(Placeholder::new_with_field(id, None)))
    }

    /// The rows of the query in parentheses `paren`, a subquery of an expression in `scope`, which
    /// reads the columns of `scope` as outer references.
    /// The subquery reads the rows of the group of an aggregate when it gives a [`Read`] of
    /// `GROUP ROWS`.
    ///
    /// [`Read`]: super::group_rows::Read
    fn subquery_rows(
        &mut self,
        paren: ast::ParenQuery,
        scope: Scope,
        kind: SubqueryKind,
    ) -> Option<(Rows, Option<super::group_rows::Read>)> {
        if self.in_lambda() {
            let message = if scope.clause == "ARRAY_SORT ORDER BY" {
                "Subqueries inside ARRAY_SORT ordering keys are not supported"
            } else {
                "Subqueries inside lambda bodies are not supported"
            };
            self.error(paren.syntax().text_range(), message);
            return None;
        }
        let query = paren.query()?;
        let mut outer = Outer::of(scope);
        outer.match_recognize = self.mr_correlated_clause();
        self.outers.push(outer);
        let saved_narrowing = std::mem::take(&mut self.narrowing_stack);
        self.subqueries += 1;
        let rows = self.query(&query);
        self.subqueries -= 1;
        self.narrowing_stack = saved_narrowing;
        let outer = self.outers.pop().expect("the outer of the subquery");
        if !matches!(kind, SubqueryKind::Exists) && rows.columns.iter().any(Col::passthrough) {
            self.error(
                paren.range(),
                "Select a field with a column selector before using a table argument as a value",
            );
            return None;
        }
        if !self.locals.is_empty() {
            use datafusion::common::tree_node::TreeNode;
            let plan = rows.plan.as_ref()?;
            let input = match plan {
                LogicalPlan::Projection(p)
                    if matches!(kind, SubqueryKind::Scalar) && outer.group_rows.is_none() =>
                {
                    &p.input
                }
                _ => plan,
            };
            if input
                .exists(|node| Ok(node.expressions().iter().any(|e| self.reads_local(e))))
                .unwrap_or(false)
            {
                self.report(
                    paren.syntax().text_range(),
                    "A subquery can read a WITH variable only in its final scalar projection",
                )
                .help("compute the value in an earlier pipe and use a column for correlation");
                return None;
            }
        }
        Some((rows, outer.group_rows))
    }

    pub(super) fn subquery_of(
        &mut self,
        rows: Rows,
        range: TextRange,
        kind: SubqueryKind,
    ) -> Option<Subquery> {
        let plan = rows.plan?;
        let built = match (kind, rows.columns.as_slice()) {
            // EXISTS reads whether the query has rows, through a projection of a constant, as
            // DataFusion's decorrelation expects.
            (SubqueryKind::Exists, _) => {
                let name = private_name(&plan, "$exists");
                LogicalPlanBuilder::from(plan)
                    .project(vec![int(1).alias(name)])
                    .and_then(|b| b.build())
            }
            (kind, [col]) => {
                let column = Expr::Column(col.column.clone());
                // Leave a scalar aggregate visible to DataFusion's decorrelator. Wrapping
                // COUNT in first_value would change its empty-input value from zero to NULL.
                let correlated = !plan.all_out_ref_exprs().is_empty();
                let column = if correlated && matches!(kind, SubqueryKind::Membership) {
                    column.alias(private_name(&plan, "$candidate"))
                } else {
                    column
                };
                let aggregate = match kind {
                    SubqueryKind::Scalar if correlated => scalar_aggregate(&plan),
                    _ => None,
                };
                if let Some((input, steps)) = aggregate {
                    project_scalar(input, steps, column)
                } else {
                    LogicalPlanBuilder::from(plan)
                        .project(vec![column])
                        .and_then(|b| b.build())
                }
            }
            (_, _) => unreachable!("the callers check that a value's query has one column"),
        };
        let plan = match built {
            Ok(plan) => plan,
            Err(error) => {
                self.datafusion_error(range, error);
                return None;
            }
        };
        Some(subquery(plan))
    }

    /// split_limit can remove the final limit. project_scalar also handles
    /// limits above a global aggregate. Any other limit on correlated rows
    /// can be lost during decorrelation, or apply across all bindings.
    fn check_limit(&mut self, plan: &LogicalPlan, range: TextRange) -> Option<()> {
        let buried = plan
            .inputs()
            .into_iter()
            .any(|input| has_correlated_limit(input, true));
        if buried {
            self.report(range, "A LIMIT on correlated rows must be the last operation of the subquery")
                .help("move LIMIT to the end if that preserves the intended rows, or compute the limited rows per key before joining");
            return None;
        }
        Some(())
    }

    /// DataFusion can group by the inner key of an equality, including a
    /// cast of that key. A range predicate is legal in a filter EXISTS,
    /// which uses a semi join and never reaches this check.
    fn check_correlation(
        &mut self,
        plan: &LogicalPlan,
        scope: Scope,
        range: TextRange,
    ) -> Option<()> {
        use datafusion::logical_expr::{utils::split_conjunction, Operator};
        if !correlated(plan) {
            return Some(());
        }
        if matches!(
            scope.clause,
            ARGUMENT | WHERE_MODIFIER | "pipe ORDER BY clause" | "JOIN ON clause"
        ) {
            self.report(
                range,
                format!("A correlated subquery is not supported in {}", scope.clause),
            )
            .help("compute the value in an earlier |> EXTEND and use its column here");
            return None;
        }
        let key = |e: &Expr| {
            matches!(e, Expr::Column(_))
                || matches!(e, Expr::Cast(c) if matches!(*c.expr, Expr::Column(_)))
        };
        let unsupported = at_query_level(plan, |node| match node {
            LogicalPlan::Filter(f) => split_conjunction(&f.predicate).iter().any(|expr| {
                if !expr.contains_outer() {
                    return false;
                }
                let Expr::BinaryExpr(b) = expr else {
                    return true;
                };
                !(b.op == Operator::Eq
                    && ((key(&b.left) && !b.right.any_column_refs())
                        || (key(&b.right) && !b.left.any_column_refs())))
            }),
            _ => node.contains_outer_reference(),
        });
        if unsupported {
            self.report(range, "This correlated subquery requires an equality between an inner column and an outer value")
                .help("use a join for a range condition, or filter the outer rows with WHERE EXISTS");
            return None;
        }
        Some(())
    }

    /// A limit on a correlated query applies within each binding. Keep
    /// ordering inside the aggregate, where DataFusion groups by the join keys.
    fn matching_rows(
        &mut self,
        rows: Rows,
        value: Expr,
        probe: Option<Expr>,
        range: TextRange,
    ) -> Option<Expr> {
        let plan = rows.plan?;
        if probe.is_some() {
            if let Some((input, steps)) = scalar_aggregate(&plan) {
                // A one-element list containing NULL is distinct from no row.
                let plan = project_scalar(input, steps, make_array(vec![value]))
                    .map_err(|e| self.datafusion_error(range, e))
                    .ok()?;
                return Some(library::subquery::read_rows(
                    Expr::ScalarSubquery(subquery(plan)),
                    int(0),
                    int(1),
                    probe,
                ));
            }
        }
        let value_field = if probe.is_none() {
            value
                .to_field(plan.schema())
                .ok()
                .map(|(_, f)| f)
                .filter(|f| types::has_extension(f))
        } else {
            None
        };
        let agg_value = match &value_field {
            Some(vf) => {
                library::structure::positional(value, strip_list_item_metadata(vf.data_type()))
            }
            None => value,
        };
        if probe.is_none() && !matches!(plan, LogicalPlan::Limit(_)) {
            // Keep constant state per key. Check cardinality only after the
            // join: duplicates on keys no outer row uses must not fail.
            use datafusion::functions_aggregate::{count::count_all, first_last::first_value};
            let n = private_name(&plan, "$n");
            let first = private_name(&plan, "$value");
            let single = private_name(&plan, "$single");
            let plan = LogicalPlanBuilder::from(plan)
                .aggregate(
                    Vec::<Expr>::new(),
                    vec![
                        count_all().unalias().alias(&n),
                        first_value(agg_value, vec![]).alias(&first),
                    ],
                )
                .and_then(|b| {
                    b.project(vec![core::named_struct(vec![
                        self.string_literal("n"),
                        datafusion::logical_expr::col(&n),
                        self.string_literal("value"),
                        datafusion::logical_expr::col(&first),
                    ])
                    .alias(single)])
                })
                .and_then(|b| b.build())
                .map_err(|e| self.datafusion_error(range, e))
                .ok()?;
            let out = library::subquery::single(Expr::ScalarSubquery(subquery(plan)));
            return Some(match &value_field {
                Some(vf) => library::structure::positional_field(out, vf),
                None => out,
            });
        }
        // Keep an independent literal limit below collection so discarded
        // projections need not run. Parameters still need checked_bound after
        // binding, since a native LIMIT treats NULL as unbounded.
        let (plan, skip, fetch, order) = match &plan {
            LogicalPlan::Limit(limit)
                if limit
                    .skip
                    .iter()
                    .chain(&limit.fetch)
                    .all(|n| matches!(n.as_ref(), Expr::Literal(..)))
                    && !correlated(&limit.input) =>
            {
                (plan, int(0), int(i64::MAX), Vec::new())
            }
            _ => split_limit(plan),
        };
        let values = Expr::AggregateFunction(AggregateFunction::new_udf(
            datafusion::functions_aggregate::array_agg::array_agg_udaf(),
            vec![agg_value],
            false,
            None,
            order,
            None,
        ));
        let name = private_name(&plan, "$matches");
        let result = LogicalPlanBuilder::from(plan)
            .aggregate(Vec::<Expr>::new(), vec![values.alias(name)])
            .and_then(|b| b.build());
        let plan = result.map_err(|e| self.datafusion_error(range, e)).ok()?;
        let list = Expr::ScalarSubquery(subquery(plan));
        let out = library::subquery::read_rows(list, skip, fetch, probe);
        Some(match &value_field {
            Some(vf) => library::structure::positional_field(out, vf),
            None => out,
        })
    }

    /// `ARRAY(query)`: the array of the values of the query's one column, in its order, and an
    /// empty array for no rows.
    fn array_subquery(&mut self, rows: Rows, scope: Scope, range: TextRange) -> Option<Expr> {
        let (plan, list) = self.array_values(rows, range)?;
        // ARRAY lowers to a scalar aggregate. It needs equality keys and
        // cannot apply a per-key limit after the join as matching_rows does.
        self.check_correlation(&plan, scope, range)?;
        if has_correlated_limit(&plan, false) {
            self.report(
                range,
                "A correlated ARRAY subquery cannot apply LIMIT per outer row",
            )
            .help("rank the rows per key and filter them before collecting the array");
            return None;
        }
        let plain_list = match &list {
            DataType::List(item) => DataType::List(Arc::new(Field::new_list_field(
                item.data_type().clone(),
                true,
            ))),
            other => other.clone(),
        };
        let empty = cast(make_array(Vec::new()), plain_list);
        Some(library::structure::positional(
            core::coalesce(vec![Expr::ScalarSubquery(subquery(plan)), empty]),
            list,
        ))
    }

    /// The plan of the array of the values of the one column of `rows`, in their order, of one
    /// row whose value is `NULL` for no rows, and the type of the array.
    pub(crate) fn array_values(
        &mut self,
        rows: Rows,
        range: TextRange,
    ) -> Option<(LogicalPlan, DataType)> {
        if rows.columns.len() != 1 {
            self.error(
                range,
                "ARRAY subquery cannot have more than one column unless using SELECT AS STRUCT to build STRUCT values",
            );
            return None;
        }
        let element = rows.sql_type(&rows.columns[0])?;
        if matches!(element, Ty::Array(_)) {
            self.error(range, "Cannot use array subquery with column of type ARRAY because nested arrays are not supported");
            return None;
        }
        let plan = rows.plan.clone()?;
        let col = Expr::Column(rows.columns[0].column.clone());
        let element_field = element.field("item");
        // DataFusion's array_agg copies the input field's extension metadata into its logical
        // return field while its runtime accumulator builds a plain ListArray without item
        // metadata. Strip top-level extension metadata before array_agg; callers restore
        // `list`'s full item field via `structure::positional`.
        let agg_input = if crate::types::has_extension(&element_field) {
            library::structure::positional(col, strip_list_item_metadata(element_field.data_type()))
        } else {
            col
        };
        let values = Expr::AggregateFunction(AggregateFunction::new_udf(
            datafusion::functions_aggregate::array_agg::array_agg_udaf(),
            vec![agg_input],
            false,
            None,
            rows.order.clone(),
            None,
        ));
        let list = Ty::Array(Box::new(element)).arrow();
        let plan = LogicalPlanBuilder::from(plan)
            .aggregate(Vec::<Expr>::new(), vec![values.alias("$array")])
            .and_then(|b| b.build());
        match plan {
            Ok(plan) => Some((plan, list)),
            Err(error) => {
                self.datafusion_error(range, error);
                None
            }
        }
    }

    /// An inlined argument can carry an outer column inside a subquery.
    /// GROUP ROWS keys are resolved by join_keys in the group's own plan.
    fn captures_outer_column(&self, expr: &Expr) -> bool {
        use datafusion::common::tree_node::TreeNode;
        expr.exists(|e| {
            Ok(match e {
                Expr::OuterReferenceColumn(_, column) => !self.is_group_key(column),
                Expr::ScalarSubquery(s)
                | Expr::Exists(Exists { subquery: s, .. })
                | Expr::InSubquery(InSubquery { subquery: s, .. }) => correlated(&s.subquery),
                _ => false,
            })
        })
        .unwrap_or(true)
    }

    /// The plan of a path: a range variable and its column, a column, a field of a value table,
    /// and the fields of a struct. A name that the scope lacks resolves in the scopes of the
    /// queries that enclose it, innermost first, as a correlated reference.
    pub(crate) fn path(&mut self, path: &ast::Path, scope: Scope) -> Option<Expr> {
        let refs: Vec<ast::NameRef> = path.name_refs().collect();
        let names: Vec<String> = refs.iter().map(|name| name.text()).collect::<Option<_>>()?;
        self.path_with_narrowings(&names, &refs, path.syntax().text_range(), scope)
    }

    pub(super) fn path_with_narrowings(
        &mut self,
        names: &[String],
        refs: &[ast::NameRef],
        path_range: TextRange,
        scope: Scope,
    ) -> Option<Expr> {
        if let Some(effective) = self.effective_narrowings(scope) {
            if let Some(full_path) = super::narrow::NarrowPath::from_names(names) {
                if let Some((prefix, narrowing)) = effective.longest_prefix(&full_path) {
                    let prefix_len = prefix.len();
                    let base_expr = self.with_narrowings_below(
                        &effective,
                        prefix,
                        scope,
                        |pass, reduced_scope| {
                            pass.path_with_narrowings(
                                &names[..prefix_len],
                                &refs[..prefix_len],
                                path_range,
                                reduced_scope,
                            )
                        },
                    )?;
                    let narrowed_field = narrowing.narrowed_ty.field("");
                    if let Some(last_ref) = refs.get(prefix_len - 1) {
                        let last_range = last_ref.syntax().text_range();
                        if let Some(use_entry) = self
                            .model
                            .names
                            .iter_mut()
                            .rev()
                            .find(|u| u.range == last_range)
                        {
                            match &mut use_entry.definition {
                                Definition::Column(col) => col.ty = Some(narrowed_field.clone()),
                                Definition::Variable { ty, .. }
                                | Definition::Field { ty, .. }
                                | Definition::Constant { ty, .. } => {
                                    *ty = Some(narrowed_field.clone())
                                }
                                _ => {}
                            }
                        }
                        self.model.field_bases.push(FieldBase {
                            range: TextRange::new(
                                refs[0].syntax().text_range().start(),
                                last_range.end(),
                            ),
                            ty: narrowed_field,
                        });
                    }
                    let rest_names = &names[prefix_len..];
                    let rest_refs = &refs[prefix_len..];
                    let in_join_on = scope.clause == "JOIN ON clause";
                    if narrowing.variants.len() >= 2
                        && narrowing.origin_ty.is_tagged_union()
                        && !rest_names.is_empty()
                    {
                        let expr = self.union_shared_field(
                            base_expr,
                            &narrowing.origin_ty,
                            Some(&narrowing.variants),
                            &rest_names[0],
                            rest_refs[0].syntax().text_range(),
                        )?;
                        return self.field_path(
                            expr,
                            None,
                            &rest_names[1..],
                            &rest_refs[1..],
                            path_range,
                            scope,
                        );
                    }
                    let narrowed = super::narrow::apply_narrowing(base_expr, narrowing, in_join_on);
                    return self
                        .field_path(narrowed, None, rest_names, rest_refs, path_range, scope);
                }
            }
        }
        self.path_parts(names, refs, path_range, scope)
    }

    /// Resolve a `NarrowPath` to its live `Expr` in `scope` (respecting any active narrowings).
    pub(super) fn resolve_narrow_path_expr(
        &mut self,
        path: &super::narrow::NarrowPath,
        scope: Scope,
    ) -> Option<Expr> {
        let mut names = Vec::with_capacity(1 + path.fields.len());
        names.push(path.root.clone());
        names.extend(path.fields.iter().cloned());
        if let Some(effective) = self.effective_narrowings(scope) {
            if let Some((prefix, narrowing)) = effective.longest_prefix(path) {
                let prefix_len = prefix.len();
                let base_expr = self.with_narrowings_below(
                    &effective,
                    prefix,
                    scope,
                    |pass, reduced_scope| pass.resolve_narrow_path_expr(prefix, reduced_scope),
                )?;
                let rest = &names[prefix_len..];
                let in_join_on = scope.clause == "JOIN ON clause";
                if narrowing.variants.len() >= 2
                    && narrowing.origin_ty.is_tagged_union()
                    && !rest.is_empty()
                {
                    let (mut expr, _, _) = library::union::shared_field_expr(
                        base_expr,
                        &narrowing.origin_ty,
                        Some(&narrowing.variants),
                        &rest[0],
                    )
                    .ok()?;
                    for f in &rest[1..] {
                        expr = self.field(expr, f, TextRange::default(), scope)?;
                    }
                    return Some(expr);
                }
                let mut expr = super::narrow::apply_narrowing(base_expr, narrowing, in_join_on);
                for f in rest {
                    expr = self.field(expr, f, TextRange::default(), scope)?;
                }
                return Some(expr);
            }
        }
        let first = &names[0];
        let mut found: Option<(Expr, usize)> = None;
        if let Some(expr) = self.local_expr_by_name(first, scope) {
            found = Some((expr, 1));
        }
        if found.is_none()
            && !(self.group_rows_param(first) || (self.bodies == 0 && self.instance.is_some()))
        {
            if let Some(arg) = self.param_arg(first) {
                found = Some((arg, 1));
            }
        }
        if found.is_none() && names.len() >= 2 && self.table_columns.lookup(first).is_some() {
            if let Some((expr, _)) =
                self.selected_column_by_name(first, TextRange::default(), scope)
            {
                found = Some((expr, 1));
            }
        }
        if found.is_none() {
            let outers = std::mem::take(&mut self.outers);
            let levels = std::iter::once((scope.columns, scope.vars, scope.schema)).chain(
                outers
                    .iter()
                    .rev()
                    .map(|o| (o.columns.as_slice(), o.vars.as_slice(), o.schema.as_ref())),
            );
            for (level_depth, (cols, vars, schema)) in levels.enumerate() {
                let mut hit: Option<(Expr, usize)> = None;
                if let Some(var) = vars
                    .iter()
                    .find(|v| !v.name.is_empty() && v.name.eq_ignore_ascii_case(first))
                {
                    if let Some(col_name) = names.get(1) {
                        let matching: Vec<&Col> =
                            var.columns.iter().filter(|c| c.named(col_name)).collect();
                        if let [col] = matching.as_slice() {
                            hit = Some((Expr::Column(col.column.clone()), 2));
                        } else if let Some(val) = &var.value {
                            hit = Some((Expr::Column(val.clone()), 1));
                        }
                    } else if let Some(val) = &var.value {
                        hit = Some((Expr::Column(val.clone()), 1));
                    }
                } else {
                    let matching: Vec<&Col> = cols
                        .iter()
                        .filter(|c| !c.name.is_empty() && c.named(first))
                        .collect();
                    let matching = if matching.is_empty() {
                        vars.iter()
                            .filter(|v| v.value.is_some())
                            .flat_map(|v| v.columns.iter())
                            .filter(|c| !c.name.is_empty() && c.named(first))
                            .collect()
                    } else {
                        matching
                    };
                    if let [col] = matching.as_slice() {
                        hit = Some((Expr::Column(col.column.clone()), 1));
                    }
                }
                if let Some((expr, consumed)) = hit {
                    let expr = if level_depth > 0 {
                        outer_reference(expr, schema)?
                    } else {
                        expr
                    };
                    found = Some((expr, consumed));
                    break;
                }
            }
            self.outers = outers;
        }
        if found.is_none()
            && names.len() > 2
            && names[..2]
                .iter()
                .zip(super::PREVIOUS)
                .all(|(name, part)| name.eq_ignore_ascii_case(part))
        {
            if let Some(value) = self
                .previous_component_param(&names[2], TextRange::default())
                .or_else(|| self.previous_variable(&names[2], TextRange::default()))
            {
                found = Some((value, 3));
            }
        }
        if found.is_none() {
            if self.bodies == 0 && self.instance.is_some() && !self.group_rows_param(first) {
                if let Some(arg) = self.param_arg(first) {
                    found = Some((arg, 1));
                }
            }
            if found.is_none() {
                if let Some(var) = self.variable(first, TextRange::default()) {
                    found = Some((var, 1));
                }
            }
        }
        let (mut expr, consumed) = found?;
        for f in &names[consumed..] {
            expr = self.field(expr, f, TextRange::default(), scope)?;
        }
        Some(expr)
    }

    fn path_parts(
        &mut self,
        names: &[String],
        refs: &[ast::NameRef],
        path_range: TextRange,
        scope: Scope,
    ) -> Option<Expr> {
        let first = names.first()?.clone();
        if let Some(value) = self.local_path(names, refs, scope) {
            return value;
        }
        // A parameter of the body of a function that the pass inlines. Inside a subquery over the
        // body's `GROUP ROWS`, an aggregate parameter is a column of the rows.
        // Inside a component body (`self.bodies == 0 && self.instance.is_some()`), a `NOT AGGREGATE`
        // parameter behaves like a script variable so table/stream columns hide it.
        let param = match self.group_rows_param(&first)
            || self.measure_param(&first).is_some()
            || (self.bodies == 0 && self.instance.is_some())
        {
            true => None,
            false => self.param_arg(&first),
        };
        if let Some(arg) = param {
            let mut expr = arg;
            // in_body isolates its outer scopes. Only references to columns
            // from the caller cross the first subquery in this body.
            if self.bodies > 0 && !self.outers.is_empty() && self.outers[0].group_rows.is_none() {
                use datafusion::common::tree_node::TreeNode;
                let aggregate = expr
                    .exists(|e| {
                        Ok(matches!(
                            e,
                            Expr::AggregateFunction(_) | Expr::WindowFunction(_)
                        ))
                    })
                    .unwrap_or(false);
                let caller_column = expr.any_column_refs();
                let too_deep =
                    (caller_column && self.outers.len() > 1) || self.captures_outer_column(&expr);
                if aggregate || too_deep || (caller_column && self.capture_clause.is_some()) {
                    let at = path_range;
                    if let Some((_, range)) = self
                        .captures
                        .iter()
                        .find(|(name, _)| name.eq_ignore_ascii_case(&first))
                    {
                        self.capture_error = Some((self.diagnostics.len(), *range));
                    }
                    if aggregate {
                        self.report(at,"A function subquery cannot read an aggregate or window argument")
                            .help("compute the argument in an earlier pipe and pass its column to the function");
                    } else if too_deep {
                        self.report(at, "A function subquery cannot read a column more than one query level out")
                            .help("pass a constant or move the column comparison into the first subquery");
                    } else {
                        self.error(
                            at,
                            "A function subquery cannot read the caller's MATCH_RECOGNIZE columns",
                        );
                    }
                    return None;
                }
                if caller_column {
                    expr = outer_reference(expr, self.outers[0].schema.as_ref()).or_else(|| {
                        self.error(
                            path_range,
                            "Cannot resolve the caller's columns in this function subquery",
                        );
                        None
                    })?;
                }
            }
            let bound = self.param_bound(&first);
            return self.field_path(expr, bound, &names[1..], &refs[1..], path_range, scope);
        }
        // A table-function column selector with dotted field access, such as `pos.x`.
        if names.len() >= 2 && self.table_columns.lookup(&first).is_some() {
            let (expr, bound) =
                self.selected_column_by_name(&first, refs[0].syntax().text_range(), scope)?;
            return self.field_path(expr, bound, &names[1..], &refs[1..], path_range, scope);
        }
        // A pattern variable of a `MATCH_RECOGNIZE`.
        if let Some(handled) = self.pattern_variable_path(names, refs, path_range, scope) {
            return handled;
        }
        // The scopes of the enclosing queries, which the lookups borrow from the pass.
        let outers = std::mem::take(&mut self.outers);
        let levels = std::iter::once(scope).chain(outers.iter().rev().map(|outer| Scope {
            columns: &outer.columns,
            vars: &outer.vars,
            schema: outer.schema.as_ref(),
            ..scope
        }));
        let (mut found, mut depth, mut correlated) = (Lookup::Missing, 0, None);
        for (level_depth, level) in levels.enumerate() {
            found = match self.lookup(names, refs, level) {
                Lookup::Found(expr, rest, bound) if level_depth > 0 => {
                    let outer = &outers[outers.len() - level_depth];
                    // A subquery over `GROUP ROWS` runs for each group, apart from the queries
                    // around its aggregate, and reads the keys of the group.
                    let crossed = (outers[outers.len() + 1 - level_depth..].iter())
                        .any(|outer| outer.group_rows.is_some());
                    if crossed {
                        self.error(path_range, super::group_rows::ENCLOSING);
                        Lookup::Failed
                    } else if let Some(read) = &outer.group_rows {
                        let at = path_range;
                        match self.group_key(expr, read, &names[..rest], at, scope.clause) {
                            Some(expr) => Lookup::Found(expr, rest, bound),
                            None => Lookup::Failed,
                        }
                    } else if level_depth > 1 && outer.match_recognize.is_none() {
                        self.report(
                            path_range,
                            "A subquery cannot read a column more than one query level out",
                        )
                        .help("join the column into the immediately enclosing query first");
                        Lookup::Failed
                    } else {
                        match outer_reference(expr, level.schema) {
                            Some(expr) => Lookup::Found(expr, rest, bound),
                            None => Lookup::Failed,
                        }
                    }
                }
                lookup => lookup,
            };
            if !matches!(found, Lookup::Missing) {
                depth = level_depth;
                correlated = (level_depth > 0)
                    .then(|| outers[outers.len() - level_depth].match_recognize)
                    .flatten();
                break;
            }
        }
        self.outers = outers;
        let mut found = match found {
            Lookup::Found(expr, rest, bound) => {
                // A column of `MATCH_RECOGNIZE`'s input in `MEASURES` is grouped or aggregated,
                // and a subquery of its clauses reads none of its columns.
                if depth == 0 {
                    if let Some(message) = self.mr_unaggregated(&expr, &names[..rest], scope) {
                        self.error(path_range, message);
                        return None;
                    }
                }
                if let Some(clause) = correlated {
                    let clause = match clause {
                        super::match_recognize::Clause::Define => "DEFINE",
                        _ => "MEASURES",
                    };
                    self.error(
                        path_range,
                        format!("Correlated access to MATCH_RECOGNIZE columns in the {clause} clause is not allowed"),
                    );
                    return None;
                }
                Some((expr, rest, bound))
            }
            Lookup::Failed => return None,
            Lookup::Missing => None,
        };
        // The value that a variable or NOT AGGREGATE parameter held when the latest tick began.
        let previous = super::PREVIOUS;
        if found.is_none()
            && names.len() > 2
            && names[..2]
                .iter()
                .zip(previous)
                .all(|(name, part)| name.eq_ignore_ascii_case(part))
        {
            let at = refs[2].syntax().text_range();
            let value = self
                .previous_component_param(&names[2], at)
                .or_else(|| self.previous_variable(&names[2], at));
            let Some(value) = value else {
                let name = &names[2];
                let table =
                    (self.scheduled.iter()).any(|table| table.name.eq_ignore_ascii_case(name));
                let message = match table {
                    true => format!(
                        "`{name}` is a table with a schedule: a FROM reads its rows of the \
                         tick before, as `FROM avenger.previous.{name}`"
                    ),
                    false => format!("Undeclared variable: {name}"),
                };
                self.error(at, message);
                return None;
            };
            let bound = self.param_bound(&names[2]);
            found = Some((value, 3, bound));
        }
        // A component NOT AGGREGATE parameter, script variable, or selection, which a column hides,
        // then a constant of a module.
        if found.is_none() {
            let at = refs[0].syntax().text_range();
            if self.bodies == 0 && self.instance.is_some() && !self.group_rows_param(&first) {
                if let Some(arg) = self.param_arg(&first) {
                    found = Some((arg, 1, self.param_bound(&first)));
                }
            }
            if found.is_none() {
                if let Some(variable) = self.variable(&first, at) {
                    found = Some((variable, 1, None));
                } else if let Some(selection) = self.use_selection(&first, at) {
                    found = Some((
                        self.read_selection(&selection, at, scope, None, Vec::new(), Vec::new())?,
                        1,
                        None,
                    ));
                }
            }
        }
        if found.is_none() {
            if !self.resolve_constant(names, refs[0].syntax().text_range()) {
                return None;
            }
            for count in (1..=names.len()).rev() {
                let at = TextRange::new(
                    refs[0].syntax().text_range().start(),
                    refs[count - 1].syntax().text_range().end(),
                );
                let Ok(constant) = self.scope_constant(&names[..count], at) else {
                    return None;
                };
                if let Some(constant) = constant {
                    let definition = self.constant_definition(&constant, &names[..count]);
                    self.use_name(at, definition);
                    found = Some((constant.expr, count, None));
                    break;
                }
            }
        }
        let Some((expr, rest, bound)) = found else {
            if self.ended_var(&first, &scope) {
                let at = refs[0].syntax().text_range();
                self.report(at, super::pipe_case::ENDED)
                    .help(format!("add `|> AS {first}` after the CASE"));
                return None;
            }
            if self.group_rows_param(&first) {
                let op = super::group_rows::dropping_operator(refs[0].syntax(), &first)
                    .map_or("an operator of the subquery".to_string(), |op| {
                        format!("the {op}")
                    });
                self.report(refs[0].syntax().text_range(), format!("Unrecognized name: {first}"))
                    .help(format!(
                        "inside a subquery over GROUP ROWS, `{first}` is a column of the rows of the call, which {op} before this place drops"
                    ));
                return None;
            }
            if self.measure_param(&first).is_some() {
                self.report(
                    refs[0].syntax().text_range(),
                    format!(
                        "`{first}` is a MEASURE parameter; evaluate it with `AGG({first})` inside `AGGREGATE` or `rasterize(...)`"
                    ),
                );
                return None;
            }
            if let Some((component, _)) = self.row_param(&first) {
                self.report(
                    refs[0].syntax().text_range(),
                    format!(
                        "`{first}` is a row parameter of {} {}, a column available through FROM GROUP ROWS", component.noun(), component.name
                    ),
                )
                .help(format!(
                    "read `{first}` in the view's `FROM GROUP ROWS`, or make it `NOT AGGREGATE`, a value of the call that every statement of the body reads"
                ));
                return None;
            }
            if scope
                .columns
                .iter()
                .any(|col| col.selector_only() && col.name.eq_ignore_ascii_case(&first))
            {
                self.error(
                    refs[0].range(),
                    "Use a COLUMN or COLUMNS selector to read a table argument",
                );
                return None;
            }
            let path = names.to_vec();
            let names = self.scope_names(scope, names.len() > 1);
            let names = names.iter().map(String::as_str);
            let message = format!("Unrecognized name: {first}");
            let message = match self.struct_column_help(&first) {
                Some(help) => message + &help,
                None => did_you_mean(message, closest_name(&first, names)),
            };
            self.hidden_error(
                refs[0].syntax().text_range(),
                message,
                &path,
                Item::Constant,
            );
            return None;
        };
        let expr = self.field_path(
            expr,
            bound,
            &names[rest..],
            &refs[rest..],
            path_range,
            scope,
        )?;
        scope.schema?;
        Some(expr)
    }

    /// Walk dotted field accesses from `expr`, enforcing any open-struct bound and coercing
    /// leaf fields to their declared bound types.
    fn field_path(
        &mut self,
        mut expr: Expr,
        mut bound: Option<Ty>,
        names: &[String],
        refs: &[ast::NameRef],
        path_range: TextRange,
        scope: Scope,
    ) -> Option<Expr> {
        for (name, name_ref) in names.iter().zip(refs) {
            let at = name_ref.syntax().text_range();
            if bound.is_some() {
                if let Some(ty) = self.field_of(&expr, scope) {
                    self.model.field_bases.push(FieldBase {
                        range: TextRange::new(path_range.start(), at.start()),
                        ty,
                    });
                }
            }
            let next_bound = self.check_open_bound_field(bound.as_ref(), name, at)?;
            expr = self.field(expr, name, at, scope)?;
            if let Some(want) = &next_bound {
                if !want.contains_open_struct() {
                    expr = self.value_of(expr, want, at, scope)?;
                }
            }
            bound = next_bound;
        }
        Some(expr)
    }

    /// The names that a name in `scope` can read, for the suggestion of a name that it lacks: the
    /// columns of the scope and of the enclosing queries, and with `with_vars`, for the first name
    /// of a longer path, their range variables.
    fn scope_names(&self, scope: Scope, with_vars: bool) -> Vec<String> {
        let outers = self.outers.iter().rev();
        let levels = std::iter::once((scope.columns, scope.vars))
            .chain(outers.map(|outer| (outer.columns.as_slice(), outer.vars.as_slice())));
        let mut names = Vec::new();
        for (columns, vars) in levels {
            names.extend(
                columns
                    .iter()
                    .filter(|col| !col.selector_only())
                    .map(|col| col.name.clone()),
            );
            for var in vars {
                if with_vars {
                    names.push(var.name.clone());
                }
                names.extend(
                    var.columns
                        .iter()
                        .filter(|col| !col.selector_only())
                        .map(|col| col.name.clone()),
                );
            }
        }
        names.retain(|name| !name.is_empty());
        names
    }

    /// The error `message` at `range` of an unknown name at `names`, with the help of why the
    /// scope does not read an item there of another scope.
    pub(super) fn hidden_error(
        &mut self,
        range: TextRange,
        message: String,
        names: &[String],
        what: Item,
    ) {
        let hidden = self.hidden(names, what);
        let error = self.report(range, message);
        if let Some(hidden) = hidden {
            error.help(hidden);
        }
    }

    /// The error of a call of `name`, which no function has, with the closest name of the
    /// library or of the script's temporary functions and its modules' functions.
    fn function_not_found(&self, name: &str) -> String {
        let others = self.function_paths();
        let others: Vec<&str> = others.iter().map(String::as_str).collect();
        let message = format!("Function not found: {name}");
        did_you_mean(message, self.library.closest(name, &others))
    }

    /// The lookup of the first names of a path in one scope: a range variable and its column, a
    /// column, or a field of a value table.
    fn lookup(&mut self, names: &[String], refs: &[ast::NameRef], scope: Scope) -> Lookup {
        let first = &names[0];
        let range = |index: usize| refs[index].syntax().text_range();
        if let Some(var) = (scope.vars.iter())
            .find(|var| !var.name.is_empty() && var.name.eq_ignore_ascii_case(first))
        {
            self.use_name(
                range(0),
                Definition::RangeVariable {
                    name: var.name.clone(),
                    definition: var.definition,
                },
            );
            let Some(name) = names.get(1) else {
                // The value of a value table, or the row of the range variable as a struct of
                // its columns.
                if var.columns.iter().any(Col::selector_only) {
                    self.error(range(0), "Use column selectors to read a table argument or a star to forward its columns");
                    return Lookup::Failed;
                }
                if let Some(value) = &var.value {
                    return Lookup::Found(Expr::Column(value.clone()), 1, None);
                }
                let args = (var.columns.iter())
                    .flat_map(|col| {
                        [
                            self.string_literal(&col.name),
                            Expr::Column(col.column.clone()),
                        ]
                    })
                    .collect();
                return Lookup::Found(core::named_struct(args), 1, None);
            };
            let found: Vec<&Col> = (var.columns.iter()).filter(|col| col.named(name)).collect();
            return match found.as_slice() {
                [col] => {
                    let info = Self::column_info(col, scope.vars, scope.schema);
                    self.use_name(range(1), Definition::Column(info));
                    Lookup::Found(Expr::Column(col.column.clone()), 2, col.open_bound.clone())
                }
                [] => {
                    if var.columns.iter().any(Col::selector_only) {
                        self.error(
                            range(1),
                            "Use a COLUMN or COLUMNS selector to read a table argument",
                        );
                        return Lookup::Failed;
                    }
                    let mut message = format!("Name {name} not found inside {}", var.name);
                    if let Some(help) = self.struct_column_help(name) {
                        message.push_str(&help);
                    }
                    self.error(range(1), message);
                    Lookup::Failed
                }
                _ => {
                    self.error(range(1), format!("Column name {name} is ambiguous"));
                    Lookup::Failed
                }
            };
        }
        let named = |col: &&Col| !col.name.is_empty() && col.named(first);
        let mut found: Vec<&Col> = scope.columns.iter().filter(named).collect();
        if found.is_empty() {
            // A field of a value table, which a name reads without its range variable.
            found = (scope.vars.iter())
                .filter(|var| var.value.is_some())
                .flat_map(|var| var.columns.iter())
                .filter(named)
                .collect();
        }
        match found.as_slice() {
            [col] => {
                let info = Self::column_info(col, scope.vars, scope.schema);
                self.use_name(range(0), Definition::Column(info));
                Lookup::Found(Expr::Column(col.column.clone()), 1, col.open_bound.clone())
            }
            [] => Lookup::Missing,
            _ => {
                self.error(range(0), format!("Column name {first} is ambiguous"));
                Lookup::Failed
            }
        }
    }

    /// Whether `name` resolves to an in-scope value binding (local, parameter, column,
    /// range variable, script variable, or constant), taking precedence over a generic type
    /// parameter of the same name in `expr IS Type`.
    fn is_value_name(&self, name: &str, scope: Scope) -> bool {
        if self.has_local(name) {
            return true;
        }
        if !self.group_rows_param(name) && self.param_arg(name).is_some() {
            return true;
        }
        if self.table_columns.lookup(name).is_some() {
            return true;
        }
        let in_level = |cols: &[Col], vars: &[super::rows::RangeVar]| {
            vars.iter().any(|v| v.name.eq_ignore_ascii_case(name))
                || cols.iter().any(|c| !c.name.is_empty() && c.named(name))
                || vars
                    .iter()
                    .filter(|v| v.value.is_some())
                    .flat_map(|v| v.columns.iter())
                    .any(|c| !c.name.is_empty() && c.named(name))
        };
        if in_level(scope.columns, scope.vars)
            || self.outers.iter().any(|o| in_level(&o.columns, &o.vars))
        {
            return true;
        }
        if self.bodies == 0
            && self
                .variables
                .iter()
                .any(|v| v.name.eq_ignore_ascii_case(name))
        {
            return true;
        }
        false
    }

    fn value_or_type_test(&mut self, test: &ast::TypeTestExpr, scope: Scope) -> Option<Expr> {
        if let Some(name) = super::generic::test_name(test) {
            if self.type_args.contains(&name) && !self.is_value_name(&name, scope) {
                return self.type_test(test);
            }
        }
        let range = test.syntax().text_range();
        let target_ast = test.ty()?;
        let target = self.body_type(&target_ast)?;
        if super::generic::has_chart(&target) {
            self.error(target_ast.range(), "A chart cannot be a type test target");
            return None;
        }
        let lhs_ast = test.expr()?;
        let lhs = self.expr(&lhs_ast, scope)?;
        let from_field = self.field_of(&lhs, scope)?;
        let Some(from_ty) = Ty::of_field(&from_field) else {
            self.error(
                range,
                format!(
                    "Cannot test type of value with type {}",
                    types::field_name(&from_field)
                ),
            );
            return None;
        };
        let target_uses_type_param = !self.type_args.is_empty()
            && target_ast
                .syntax()
                .descendants()
                .filter_map(ast::NamedType::cast)
                .filter_map(|n| n.name_ref()?.text())
                .any(|n| self.type_args.contains(&n));
        let lhs_is_path = matches!(
            unparen(lhs_ast),
            Some(ast::Expr::PathExpr(_) | ast::Expr::FieldExpr(_))
        );
        let allow_empty_overlap = !self.type_args.is_empty()
            && (target_uses_type_param || (lhs_is_path && self.type_args.has_bound_ty(&from_ty)));
        match library::union::type_test_expr(
            lhs,
            &from_ty,
            &target,
            test.not_kw().is_some(),
            allow_empty_overlap,
        ) {
            Ok(expr) => Some(expr),
            Err(message) => {
                self.error(range, message);
                None
            }
        }
    }

    fn enum_set_for_ty(
        ty: &Ty,
        expr: Option<&Expr>,
    ) -> (String, Option<std::collections::BTreeSet<String>>, bool) {
        match ty {
            Ty::StringLiteral(s) => (
                ty.to_string(),
                Some(std::collections::BTreeSet::from([s.clone()])),
                true,
            ),
            Ty::Union(vs) if ty.is_string_enum() => {
                let set = vs
                    .iter()
                    .filter_map(|v| match v {
                        Ty::StringLiteral(s) => Some(s.clone()),
                        _ => None,
                    })
                    .collect();
                (ty.to_string(), Some(set), true)
            }
            Ty::String => {
                if let Some(s) = expr.and_then(library::inference::extract_string_literal) {
                    (
                        types::format_string_literal(&s),
                        Some(std::collections::BTreeSet::from([s])),
                        false,
                    )
                } else {
                    (ty.to_string(), None, false)
                }
            }
            _ => (ty.to_string(), None, false),
        }
    }

    fn enum_string_set(
        &self,
        expr: &Expr,
        scope: Scope,
    ) -> Option<(String, Option<std::collections::BTreeSet<String>>, bool)> {
        let field = self.field_of(expr, scope)?;
        let ty = Ty::of_field(&field)?;
        Some(Self::enum_set_for_ty(&ty, Some(expr)))
    }

    fn check_disjoint_enum_sets(
        &mut self,
        lhs: (String, Option<std::collections::BTreeSet<String>>, bool),
        rhs: (String, Option<std::collections::BTreeSet<String>>, bool),
        range: TextRange,
    ) -> Option<()> {
        if (lhs.2 || rhs.2)
            && lhs
                .1
                .as_ref()
                .zip(rhs.1.as_ref())
                .is_some_and(|(a, b)| a.is_disjoint(b))
        {
            self.error(
                range,
                format!(
                    "Comparison between {} and {} has no overlapping values",
                    lhs.0, rhs.0
                ),
            );
            return None;
        }
        Some(())
    }

    fn check_enum_comparison(
        &mut self,
        lhs: &Expr,
        rhs: &Expr,
        range: TextRange,
        scope: Scope,
    ) -> Option<()> {
        let Some(lhs) = self.enum_string_set(lhs, scope) else {
            return Some(());
        };
        let Some(rhs) = self.enum_string_set(rhs, scope) else {
            return Some(());
        };
        self.check_disjoint_enum_sets(lhs, rhs, range)
    }

    fn check_enum_in_array(
        &mut self,
        probe: &Expr,
        array: &Expr,
        range: TextRange,
        scope: Scope,
    ) -> Option<()> {
        let inner = match array {
            Expr::ScalarFunction(f) if f.name() == "$positional_struct" && !f.args.is_empty() => {
                &f.args[0]
            }
            other => other,
        };
        if let Some(items) = library::inference::array_elements(inner) {
            for item in items {
                self.check_enum_comparison(probe, item, range, scope)?;
            }
            return Some(());
        }
        let Some(probe) = self.enum_string_set(probe, scope) else {
            return Some(());
        };
        let Some(arr_field) = self.field_of(array, scope) else {
            return Some(());
        };
        let Some(Ty::Array(el)) = Ty::of_field(&arr_field) else {
            return Some(());
        };
        let el_set = Self::enum_set_for_ty(&el, None);
        self.check_disjoint_enum_sets(probe, el_set, range)
    }

    pub(super) fn record_field_use(&mut self, range: TextRange, name: String, ty: &Ty) {
        let field = ty.field(&name);
        self.use_name(
            range,
            Definition::Field {
                name,
                ty: Some(field),
            },
        );
    }

    pub(super) fn union_shared_field(
        &mut self,
        base: Expr,
        union_ty: &Ty,
        active_indices: Option<&[usize]>,
        name: &str,
        range: TextRange,
    ) -> Option<Expr> {
        match library::union::shared_field_expr(base, union_ty, active_indices, name) {
            Ok((expr, res_ty, display_name)) => {
                self.record_field_use(range, display_name, &res_ty);
                Some(expr)
            }
            Err(message) => {
                self.error(range, message);
                None
            }
        }
    }

    /// The field `name` of the struct `base`, without regard to case.
    pub(crate) fn field(
        &mut self,
        base: Expr,
        name: &str,
        range: TextRange,
        scope: Scope,
    ) -> Option<Expr> {
        let base_field = self.field_of(&base, scope)?;
        if types::is_union(&base_field) {
            let Some(union_ty) = Ty::of_field(&base_field) else {
                self.error(
                    range,
                    format!(
                        "Cannot access field {name} on a value with type {}",
                        types::field_name(&base_field)
                    ),
                );
                return None;
            };
            return self.union_shared_field(base, &union_ty, None, name, range);
        }
        let ty = base_field.data_type().clone();
        let DataType::Struct(fields) = &ty else {
            self.error(
                range,
                format!(
                    "Cannot access field {name} on a value with type {}",
                    types::field_name(&base_field)
                ),
            );
            return None;
        };
        let found: Vec<&Arc<Field>> = (fields.iter())
            .filter(|field| field.name().eq_ignore_ascii_case(name))
            .collect();
        match found.as_slice() {
            [field] => {
                self.use_name(
                    range,
                    Definition::Field {
                        name: field.name().clone(),
                        ty: Some(field.as_ref().clone()),
                    },
                );
                let value = core::get_field(base, field.name().as_str());
                // The read of a field has the storage of the field, without its extension.
                Some(library::form::preserve_field(value, field))
            }
            [] => {
                self.error(
                    range,
                    format!(
                        "Field name {name} does not exist in {}",
                        types::googlesql_name(&ty)
                    ),
                );
                None
            }
            _ => {
                self.error(range, format!("Field name {name} is ambiguous"));
                None
            }
        }
    }

    /// `array[index]`, `array[OFFSET(i)]`, and the other subscripts of an array.
    fn subscript(&mut self, subscript: &ast::SubscriptExpr, scope: Scope) -> Option<Expr> {
        let base = self.child(subscript.base(), scope);
        let index = subscript.index()?;
        let (mode, index) = match &index {
            ast::Expr::CallExpr(call) => {
                let names = call.path().and_then(|path| path.names());
                let mode = match names.as_deref() {
                    Some([name]) => Subscript::parse(name),
                    _ => None,
                };
                match mode {
                    Some(mode) => {
                        let arg = call
                            .arg_list()
                            .and_then(|list| list.arguments().next())
                            .and_then(|argument| match argument {
                                ast::Argument::Arg(arg) => arg.expr(),
                                _ => None,
                            });
                        (mode, arg?)
                    }
                    None => (Subscript::Offset, index.clone()),
                }
            }
            _ => (Subscript::Offset, index.clone()),
        };
        let index_range = index.syntax().text_range();
        let planned = self.expr(&index, scope);
        let base = base?;
        let ty = self.type_of(&base, scope)?;
        if !matches!(Ty::of_arrow(&ty), Some(Ty::Array(_))) {
            self.error(
                subscript.syntax().text_range(),
                format!(
                    "Element access using [] is not supported on values of type {}",
                    types::googlesql_name(&ty)
                ),
            );
            return None;
        }
        let index = planned?;
        match Ty::of_arrow(&self.type_of(&index, scope)?) {
            Some(Ty::Int64 | Ty::Null) => {}
            _ => {
                let name = self.type_name(&index, scope);
                self.error(
                    index_range,
                    format!("An array index takes an INT64, not {name}"),
                );
                return None;
            }
        }
        let element = mode.element(base, index);
        // An element has the storage of the array's elements, without their extension.
        Some(match &ty {
            DataType::List(item)
            | DataType::LargeList(item)
            | DataType::ListView(item)
            | DataType::FixedSizeList(item, _) => library::form::preserve_field(element, item),
            _ => element,
        })
    }

    fn prefix(&mut self, prefix: &ast::PrefixExpr, scope: Scope) -> Option<Expr> {
        let range = prefix.syntax().text_range();
        let op = prefix.operator()?;
        let operand = prefix.expr()?;
        // A negated number is a literal, as `-9223372036854775808` is the least `INT64`.
        if op == PrefixOp::Neg {
            if let ast::Expr::Literal(literal) = &operand {
                match literal.kind() {
                    Some(LiteralKind::Int) => {
                        let value = literal.int_value().map(|value| -i128::from(value));
                        return match value.map(i64::try_from) {
                            Some(Ok(value)) => Some(int(value)),
                            _ => {
                                self.error(
                                    range,
                                    format!("Invalid integer literal: {}", prefix.syntax()),
                                );
                                None
                            }
                        };
                    }
                    Some(LiteralKind::Float) => {
                        let value = -literal.float_value()?;
                        return Some(Expr::Literal(ScalarValue::Float64(Some(value)), None));
                    }
                    _ => {}
                }
            }
        }
        let operand_range = operand.syntax().text_range();
        let value = self.expr(&operand, scope)?;
        match op {
            PrefixOp::Neg => {
                self.operator("$unary_minus", vec![(value, operand_range)], range, scope)
            }
            PrefixOp::Not => self.operator("$not", vec![(value, operand_range)], range, scope),
            PrefixOp::BitNot => {
                self.operator("$bitwise_not", vec![(value, operand_range)], range, scope)
            }
            PrefixOp::Plus => {
                match Ty::of_arrow(&self.type_of(&value, scope)?) {
                    Some(
                        Ty::Int64
                        | Ty::Float64
                        | Ty::Numeric
                        | Ty::BigNumeric
                        | Ty::Calendar
                        | Ty::Fixed
                        | Ty::Interval,
                    ) => Some(value),
                    _ => {
                        let name = self.type_name(&value, scope);
                        self.error(
                            range,
                            format!("No matching signature for operator unary + for argument types: {name}"),
                        );
                        None
                    }
                }
            }
        }
    }

    fn binary(&mut self, bin: &ast::BinExpr, scope: Scope) -> Option<Expr> {
        let range = bin.syntax().text_range();
        let op = bin.operator()?;
        if matches!(op, BinaryOp::Eq | BinaryOp::NotEq) {
            if let (Some(lhs_ast), Some(rhs_ast)) = (bin.lhs(), bin.rhs()) {
                if let Some(opt) = self.try_discriminant_eq_expr(
                    &lhs_ast,
                    &rhs_ast,
                    op == BinaryOp::NotEq,
                    range,
                    scope,
                ) {
                    return opt;
                }
            }
        }
        if matches!(op, BinaryOp::And | BinaryOp::Or) {
            let (lhs_ast, rhs_ast) = (bin.lhs()?, bin.rhs()?);
            let lhs_range = lhs_ast.syntax().text_range();
            let rhs_range = rhs_ast.syntax().text_range();
            let lhs = self.expr(&lhs_ast, scope)?;
            let (t_narrow, f_narrow) = self.extract_narrowings(&lhs_ast, scope);
            let rhs_delta = if op == BinaryOp::And {
                t_narrow
            } else {
                f_narrow
            };
            if !rhs_delta.is_empty() {
                let combined = match scope.narrowings {
                    Some(cur) => super::narrow::Narrowings::intersect(cur, &rhs_delta),
                    None => rhs_delta,
                };
                let rhs_scope = Scope {
                    narrowings: Some(&combined),
                    ..scope
                };
                let rhs = self.expr(&rhs_ast, rhs_scope)?;
                let name = if op == BinaryOp::And { "$and" } else { "$or" };
                if scope.clause == "JOIN ON clause"
                    || super::selection::is_read(&lhs)
                    || super::selection::is_read(&rhs)
                {
                    return self.operator(
                        name,
                        vec![(lhs, lhs_range), (rhs, rhs_range)],
                        range,
                        scope,
                    );
                }
                let lhs = self.boolean(lhs, lhs_range, "An operand of AND/OR", scope)?;
                let rhs = self.boolean(rhs, rhs_range, "An operand of AND/OR", scope)?;
                use datafusion::logical_expr::{case, lit};
                let null_bool = Expr::Literal(ScalarValue::Boolean(None), None);
                return if op == BinaryOp::And {
                    case(lhs)
                        .when(lit(true), rhs)
                        .when(lit(false), lit(false))
                        .otherwise(null_bool)
                        .ok()
                } else {
                    case(lhs)
                        .when(lit(true), lit(true))
                        .when(lit(false), rhs)
                        .otherwise(null_bool)
                        .ok()
                };
            }
            let rhs = self.expr(&rhs_ast, scope)?;
            let name = if op == BinaryOp::And { "$and" } else { "$or" };
            return self.operator(name, vec![(lhs, lhs_range), (rhs, rhs_range)], range, scope);
        }
        let mut operands = self.operands([bin.lhs(), bin.rhs()], scope)?;
        // Prefer the inner column's names so it remains a bare join key.
        if op == BinaryOp::Eq
            && operands[0].0.contains_outer()
            && matches!(
                self.type_of(&operands[1].0, scope),
                Some(DataType::Struct(_))
            )
        {
            operands.swap(0, 1);
        }
        let logical = matches!(op, BinaryOp::Or | BinaryOp::And);
        if !logical
            && operands
                .iter()
                .any(|(expr, _)| super::selection::is_read(expr))
        {
            self.error(
                range,
                "a selection tests rows, so it combines with AND, OR, and NOT, and can't be \
                 compared or computed with",
            );
            return None;
        }
        let name = match op {
            BinaryOp::Or => "$or",
            BinaryOp::And => "$and",
            BinaryOp::Eq => "$equal",
            BinaryOp::NotEq => "$not_equal",
            BinaryOp::Lt => "$less",
            BinaryOp::LtEq => "$less_or_equal",
            BinaryOp::Gt => "$greater",
            BinaryOp::GtEq => "$greater_or_equal",
            BinaryOp::BitOr => "$bitwise_or",
            BinaryOp::BitXor => "$bitwise_xor",
            BinaryOp::BitAnd => "$bitwise_and",
            BinaryOp::ShiftLeft => "$bitwise_left_shift",
            BinaryOp::ShiftRight => "$bitwise_right_shift",
            BinaryOp::Add => "$add",
            BinaryOp::Sub => "$subtract",
            BinaryOp::Mul => "$multiply",
            BinaryOp::Div => "$divide",
            BinaryOp::Concat => return self.concat(operands, range, scope),
        };
        self.operator(name, operands, range, scope)
    }

    /// `x || y`, which GoogleSQL resolves to `CONCAT`, or to `ARRAY_CONCAT` for arrays.
    fn concat(
        &mut self,
        operands: Vec<(Expr, TextRange)>,
        range: TextRange,
        scope: Scope,
    ) -> Option<Expr> {
        if operands.iter().any(|(expr, _)| is_null_literal(expr)) {
            self.error(range, "Operands of || cannot be literal NULL");
            return None;
        }
        let array = matches!(
            Ty::of_arrow(&self.type_of(&operands[0].0, scope)?),
            Some(Ty::Array(_))
        );
        let function = match array {
            true => "ARRAY_CONCAT",
            false => "CONCAT",
        };
        self.plan_function(function, operands, range, scope)
    }

    /// A call of the library's scalar function `name` of `operands`, for an operator that
    /// GoogleSQL resolves to a function.
    fn plan_function(
        &mut self,
        name: &str,
        operands: Vec<(Expr, TextRange)>,
        range: TextRange,
        scope: Scope,
    ) -> Option<Expr> {
        let library = self.library;
        let function = library.get(name).expect("a function of the library");
        self.resolve(function, operands, range, scope, |error| error.message)
    }

    /// The plan of the scalar `function` of `operands`, each with its range, at `range`, which
    /// records the form that resolution picked, or reports the error that `message` writes at
    /// its argument or at `range`.
    fn resolve(
        &mut self,
        function: &Function,
        operands: Vec<(Expr, TextRange)>,
        range: TextRange,
        scope: Scope,
        message: impl FnOnce(CallError) -> String,
    ) -> Option<Expr> {
        let schema = scope.schema?;
        let ranges: Vec<TextRange> = operands.iter().map(|(_, range)| *range).collect();
        let args = (operands.into_iter())
            .map(|(expr, _)| (None, Arg::Value(expr)))
            .collect();
        match function.plan_resolved(args, false, false, None, self.context(schema)) {
            Ok((Planned::Scalar(expr), resolved)) => {
                self.model.calls.push(CallForm {
                    range,
                    form: model::CallSignature::library(&function.name, &resolved, &ranges),
                    index: Some(resolved.form),
                });
                Some(expr)
            }
            Ok(_) => unreachable!("a scalar function"),
            Err(error) => {
                let at = error_range(&error, &ranges, range);
                self.error(at, message(error));
                None
            }
        }
    }

    /// Only syntax can distinguish an inferred array of literals from a cast,
    /// a parameter or a folded expression. Both operands have already been
    /// visited. Keep the normal signature matcher for every other case.
    fn membership_literals(
        &mut self,
        probe: ast::Expr,
        array: ast::Expr,
        operands: &mut [(Expr, TextRange)],
        scope: Scope,
    ) -> Option<()> {
        let [left, right] = operands else { return None };
        let left_type = Ty::of_arrow(&self.type_of(&left.0, scope)?)?;
        let Some(Ty::Array(element)) = Ty::of_arrow(&self.type_of(&right.0, scope)?) else {
            return Some(());
        };
        self.contextual_literal(probe, &left_type, &element, &mut left.0, left.1)?;
        self.array_literals(array, left_type, &element, right)
    }

    /// The surrounding type can give a literal a more precise reading
    /// than a runtime cast (notably the decimal digits of a float token).
    pub(super) fn contextual_literal(
        &mut self,
        probe: ast::Expr,
        actual: &Ty,
        target: &Ty,
        value: &mut Expr,
        at: TextRange,
    ) -> Option<()> {
        if let (Ty::Array(a), Ty::Array(b)) = (actual, target) {
            if a != b && inferred_list(&probe) {
                let mut list = (value.clone(), at);
                self.array_literals(probe, (**b).clone(), a, &mut list)?;
                *value = list.0;
            }
            return Some(());
        }
        if let (Ty::Struct(a), Ty::Struct(b), Some(fields)) =
            (actual, target, struct_arguments(&probe))
        {
            if let Expr::ScalarFunction(f) = value {
                let width = match f.name() {
                    "named_struct" => 2,
                    "struct" => 1,
                    _ => return Some(()),
                };
                for ((((_, a), (_, b)), field), args) in a
                    .iter()
                    .zip(b)
                    .zip(fields)
                    .zip(f.args.chunks_exact_mut(width))
                {
                    self.contextual_literal(
                        field.clone(),
                        a,
                        b,
                        &mut args[width - 1],
                        field.syntax().text_range(),
                    )?;
                }
            }
        }
        let temporal = |t: &Ty| matches!(t, Ty::Date | Ty::Time | Ty::Datetime | Ty::Timestamp);
        let decimal = |t: &Ty| matches!(t, Ty::Numeric | Ty::BigNumeric);
        if decimal(target) && *actual == Ty::Float64 {
            if let Some((literal, negative)) = number_token(probe.clone()) {
                if let Some(token) = literal.float() {
                    let Some(decimal_value) =
                        library::decimal::from_token(token.text(), negative, target)
                    else {
                        self.error(at, format!("Invalid {target} literal: {}", probe.syntax()));
                        return None;
                    };
                    *value = Expr::Literal(decimal_value, None);
                }
            }
        }
        if temporal(target) && *actual == Ty::String {
            if let ast::Expr::Literal(lit) = unparen(probe)? {
                *value = self.literal_as(
                    &lit.string_value()?,
                    &target.arrow(),
                    &target.to_string(),
                    at,
                    lit.syntax().to_string(),
                )?;
            }
        }
        Some(())
    }

    fn array_literals(
        &mut self,
        array: ast::Expr,
        left_type: Ty,
        element: &Ty,
        right: &mut (Expr, TextRange),
    ) -> Option<()> {
        let temporal = |t: &Ty| matches!(t, Ty::Date | Ty::Time | Ty::Datetime | Ty::Timestamp);
        let floats = matches!(left_type, Ty::Numeric | Ty::BigNumeric) && *element == Ty::Float64;
        if !(floats || temporal(&left_type) && *element == Ty::String) {
            return Some(());
        }
        let ast::Expr::ArrayExpr(array) = unparen(array)? else {
            return Some(());
        };
        if array.ty().is_some() {
            return Some(());
        }
        if floats {
            // Infer the array's own element type first. An explicit cast or a
            // nonliteral anywhere in the array fixes that type for the call.
            let values = array
                .exprs()
                .map(|e| {
                    let at = e.syntax().text_range();
                    if let ast::Expr::Literal(lit) = unparen(e.clone())? {
                        if lit.kind() == Some(LiteralKind::Null) {
                            return Some((None, at));
                        }
                    }
                    let (lit, neg) = number_token(e)?;
                    let value = lit
                        .float_value()
                        .or_else(|| lit.int_value().map(|i| i as f64))?;
                    Some((Some(if neg { -value } else { value }), at))
                })
                .collect::<Option<Vec<_>>>();
            if let Some(values) = values {
                let mut converted = Vec::new();
                for (x, at) in values {
                    let value = match x {
                        Some(x) => library::decimal::from_float(x, &left_type),
                        None => ScalarValue::try_from(&left_type.arrow()).ok(),
                    };
                    let Some(value) = value else {
                        self.error(at, format!("Invalid {left_type} literal in array"));
                        return None;
                    };
                    converted.push(value);
                }
                right.0 = Expr::Literal(
                    ScalarValue::List(ScalarValue::new_list_nullable(
                        &converted,
                        &left_type.arrow(),
                    )),
                    None,
                );
            }
            return Some(());
        }
        let literals = array
            .exprs()
            .map(|e| {
                let ast::Expr::Literal(lit) = unparen(e)? else {
                    return None;
                };
                matches!(lit.kind()?, LiteralKind::Null | LiteralKind::String).then_some(lit)
            })
            .collect::<Option<Vec<_>>>();
        let Some(literals) = literals else {
            return Some(());
        };
        let target = left_type.arrow();
        let values = literals
            .into_iter()
            .map(|lit| {
                if lit.kind() == Some(LiteralKind::Null) {
                    return Some(cast(Expr::Literal(ScalarValue::Null, None), target.clone()));
                }
                self.literal_as(
                    &lit.string_value()?,
                    &target,
                    &left_type.to_string(),
                    lit.syntax().text_range(),
                    lit.syntax().to_string(),
                )
            })
            .collect::<Option<Vec<_>>>()?;
        right.0 = cast(make_array(values), Ty::Array(Box::new(left_type)).arrow());
        Some(())
    }

    // The mode is a literal even when the second argument is a lambda.
    // The inner None represents an explicit NULL, distinct from omission.
    pub(super) fn find_mode(&mut self, mode: &ast::Expr) -> Option<Option<bool>> {
        if let ast::Expr::Literal(l) = literal_operand(mode.clone())? {
            if l.kind() == Some(LiteralKind::Null) {
                return Some(None);
            }
            match (l.int_value(), l.string_value().as_deref()) {
                (Some(1), _) | (_, Some("FIRST")) => return Some(Some(false)),
                (Some(2), _) | (_, Some("LAST")) => return Some(Some(true)),
                _ => {}
            }
        }
        self.error(
            mode.syntax().text_range(),
            "The find mode must be a literal 'FIRST' or 'LAST' (1 or 2)",
        );
        None
    }

    /// Array arguments that share an element type have stricter rules than
    /// generic T arguments. Only an inferred list of literals can widen.
    fn array_arguments(
        &mut self,
        op: library::array::Op,
        syntax: &[ast::Expr],
        args: &mut [(Option<String>, Arg)],
        scope: Scope,
    ) -> Option<()> {
        use library::array::Op::*;
        if matches!(op, Find | Offset) && args.len() == 3 {
            args[2].1 = Arg::Value(match self.find_mode(&syntax[2])? {
                Some(true) => self.string_literal("LAST"),
                Some(false) => self.string_literal("FIRST"),
                None => library::null(),
            });
        }
        let lists = match op {
            Bucket => [false, true],
            Any | All => [true, true],
            Find | Offset | FindAll | Offsets | Includes => [true, false],
            _ => return Some(()),
        };
        let [(_, Arg::Value(a)), (_, Arg::Value(b)), ..] = args else {
            return Some(());
        };
        let at = |i: usize| syntax[i].syntax().text_range();
        let mut operands = [(a.clone(), at(0)), (b.clone(), at(1))];
        if lists == [true, true] {
            for (i, j) in [(0, 1), (1, 0)] {
                let (Some(Ty::Array(target)), Some(Ty::Array(element))) = (
                    Ty::of_arrow(&self.type_of(&operands[j].0, scope)?),
                    Ty::of_arrow(&self.type_of(&operands[i].0, scope)?),
                ) else {
                    continue;
                };
                self.array_literals(syntax[i].clone(), *target, &element, &mut operands[i])?;
            }
        } else if op == Bucket {
            // Check chart metadata before coercion to the physical bytes type.
            let boundaries = self.type_of(b, scope)?;
            if is_chart_expr(a, scope.schema)
                || library::array::element_field(&boundaries)
                    .is_some_and(|f| crate::functions::composition::is_chart(f))
            {
                self.error(at(0), "RANGE_BUCKET requires orderable elements");
                return None;
            }
            if boundaries == DataType::Null {
                self.error(at(1),"The boundaries of RANGE_BUCKET must be an array. Give NULL an array type with CAST.");
                return None;
            }
            self.membership_literals(syntax[0].clone(), syntax[1].clone(), &mut operands, scope)?;
        } else {
            operands.swap(0, 1);
            self.membership_literals(syntax[1].clone(), syntax[0].clone(), &mut operands, scope)?;
            operands.swap(0, 1);
        }
        let mut types = Vec::new();
        for (i, (expr, _)) in operands.iter().enumerate() {
            let (ty, value) = self.observed(expr, scope)?;
            match (lists[i], ty) {
                (true, Ty::Array(t)) => types.push((*t, None)),
                (true, Ty::Null) => types.push((Ty::Null, None)),
                (true, _) => {
                    self.error(at(i), "Expected an array".to_string());
                    return None;
                }
                (false, Ty::Array(_)) => {
                    self.error(at(i), "Expected a single value, found an array".to_string());
                    return None;
                }
                (false, t) => types.push((t, value)),
            }
        }
        let Some(common) = positional_supertype(&types) else {
            self.error(
                at(1),
                format!("Cannot compare {} with {}", types[0].0, types[1].0),
            );
            return None;
        };
        self.interval_key(&common, at(1), op.name())?;
        for (i, (ty, _)) in types.iter().enumerate() {
            if lists[i]
                && *ty != Ty::Null
                && !same_fields(ty, &common)
                && !inferred_list(&syntax[i])
            {
                self.error(
                    at(i),
                    format!(
                        "Cannot coerce ARRAY<{ty}> to ARRAY<{common}>. Cast the array explicitly."
                    ),
                );
                return None;
            }
        }
        // Align physical layouts too (e.g. a host List<Utf8> and a Utf8View
        // target). Positional conversion keeps renamed struct fields in order.
        for (i, slot) in [a, b].into_iter().enumerate() {
            let ty = if lists[i] {
                Ty::Array(Box::new(common.clone()))
            } else {
                common.clone()
            };
            let expr = self.coerce_to(operands[i].0.clone(), &ty, scope)?;
            *slot = if self.type_of(&expr, scope)? == ty.arrow() {
                expr
            } else if ty.contains_struct() {
                library::structure::positional(expr, ty.arrow())
            } else {
                cast(expr, ty.arrow())
            };
        }
        Some(())
    }

    fn in_expr(&mut self, in_expr: &ast::InExpr, scope: Scope) -> Option<Expr> {
        let range = in_expr.syntax().text_range();
        let value = self.operands([in_expr.expr()], scope);
        let value = match in_expr.in_set()? {
            ast::InSet::InList(list) => {
                let values: Vec<Option<(Expr, TextRange)>> = list
                    .exprs()
                    .map(|expr| {
                        let range = expr.syntax().text_range();
                        Some((self.expr(&expr, scope)?, range))
                    })
                    .collect();
                let mut operands = value?;
                operands.extend(values.into_iter().collect::<Option<Vec<_>>>()?);
                self.operator("$in", operands, range, scope)?
            }
            ast::InSet::InUnnest(unnest) => {
                let array = self.operands([unnest.expr()], scope);
                let mut operands = value?;
                operands.extend(array?);
                self.membership_literals(in_expr.expr()?, unnest.expr()?, &mut operands, scope)?;
                self.operator("$in_array", operands, range, scope)?
            }
            ast::InSet::InQuery(query) => {
                let rows =
                    self.subquery_rows(query.paren_query()?, scope, SubqueryKind::Membership);
                let (value, value_range) = value?.pop()?;
                let rows = match rows? {
                    (_, Some(_)) => {
                        self.report(range, super::group_rows::IN).help(
                            "test whether the rows of the group hold the value with \
                             `EXISTS(FROM GROUP ROWS |> WHERE column = value)`",
                        );
                        return None;
                    }
                    (rows, None) => rows,
                };
                if rows.columns.len() != 1 {
                    self.error(
                        range,
                        "Subquery of type IN must have only one output column",
                    );
                    return None;
                }
                // The value and the column of the query take their common type.
                let column_ty = rows.ty(&rows.columns[0]).and_then(|ty| Ty::of_arrow(&ty));
                let value_ty = self.observed(&value, scope);
                let (Some(column_ty), Some(value_ty)) = (column_ty, value_ty) else {
                    return None;
                };
                let Some(ty) = positional_supertype(&[value_ty.clone(), (column_ty.clone(), None)])
                else {
                    self.error(
                        value_range,
                        format!(
                            "Cannot execute IN subquery with uncomparable types {} and {column_ty}",
                            value_ty.0
                        ),
                    );
                    return None;
                };
                self.interval_key(&ty, value_range, "IN subquery")?;
                let projected = match scope.clause {
                    "pipe SELECT" | "pipe EXTEND" | "pipe SET" => true,
                    // A function body is checked again in its caller's scope.
                    "pipe WHERE clause"
                    | super::pipe_case::CONDITION
                    | super::script::FUNCTION_BODY => false,
                    clause => {
                        self.report(range, format!("Unsupported IN or NOT IN subquery in {clause}"))
                            .help("compute membership in SELECT or EXTEND, or use IN UNNEST with an array of values");
                        return None;
                    }
                };
                let plan = rows.plan.as_ref()?;
                let correlated = !plan.all_out_ref_exprs().is_empty();
                if projected && correlated {
                    self.report(
                        range,
                        "An IN or NOT IN subquery in a projection cannot read an outer column",
                    )
                    .help("put the outer value on the left and return candidates from an independent query");
                    return None;
                }
                self.check_limit(plan, range)?;
                // A positive conjunct of WHERE can use a semi join. Under
                // NOT or OR the three-valued result must survive.
                let direct = in_expr
                    .syntax()
                    .ancestors()
                    .skip(1)
                    .find(|node| {
                        ast::ParenExpr::cast(node.clone()).is_none()
                            && ast::BinExpr::cast(node.clone()).and_then(|b| b.operator())
                                != Some(BinaryOp::And)
                    })
                    .and_then(ast::PipeWhere::cast)
                    .is_some();
                let grouped = (!direct
                    || in_expr.not_kw().is_some()
                    || matches!(plan, LogicalPlan::Limit(_))
                    || scalar_aggregate(plan).is_some())
                    && correlated
                    && scope.clause != super::pipe_case::CONDITION;
                let semi_join = direct && in_expr.not_kw().is_none() && native_key(&ty);
                // Projected membership must keep every outer row and distinguish
                // an empty set from a miss against a set containing NULL.
                let collect = projected
                    || grouped
                    || ((ty.contains_struct() || ty.is_interval() || matches!(ty, Ty::Array(_)))
                        && !semi_join);
                let value = if collect || ty.contains_struct() {
                    self.conform_to(value, &ty, &ty.arrow(), scope)?
                } else {
                    self.coerce_to(value, &ty, scope)?
                };
                if collect {
                    self.check_correlation(plan, scope, range)?;
                    let column = Expr::Column(rows.columns[0].column.clone());
                    let common = ty.arrow();
                    let current = rows.ty(&rows.columns[0])?;
                    let column = if current == common {
                        column
                    } else if ty.contains_struct() {
                        library::structure::positional(column, common.clone())
                    } else {
                        cast(column, common.clone())
                    };
                    let found = self.matching_rows(rows, column, Some(value), range)?;
                    return self.negated(found, in_expr.not_kw().is_some(), range, scope);
                }
                let mut subquery = self.subquery_of(rows, range, SubqueryKind::Membership)?;
                if ty.contains_struct() || column_ty != ty {
                    subquery = cast_subquery(subquery, &ty)?;
                }
                return Some(Expr::InSubquery(InSubquery::new(
                    Box::new(value),
                    subquery,
                    in_expr.not_kw().is_some(),
                )));
            }
        };
        self.negated(value, in_expr.not_kw().is_some(), range, scope)
    }

    fn like(&mut self, like: &ast::LikeExpr, scope: Scope) -> Option<Expr> {
        let range = like.syntax().text_range();
        let value = self.operands([like.value()], scope);
        let matched = match like.quantified_patterns() {
            None => {
                let pattern = self.operands([like.pattern()], scope);
                let mut operands = value?;
                operands.extend(pattern?);
                self.operator("$like", operands, range, scope)?
            }
            Some(quantified) => {
                let name = match (like.not_kw().is_some(), quantified.all_kw().is_some()) {
                    (false, false) => "$like_any",
                    (false, true) => "$like_all",
                    (true, false) => "$not_like_any",
                    (true, true) => "$not_like_all",
                };
                let list = match quantified.in_set()? {
                    ast::InSet::InList(list) => list,
                    // The patterns of an array.
                    ast::InSet::InUnnest(unnest) => {
                        let array = unnest.expr()?;
                        let at = array.syntax().text_range();
                        let patterns = self.expr(&array, scope)?;
                        let mut operands = value?;
                        operands.push((patterns, at));
                        let name = format!("{name}_unnest");
                        return self.operator(&name, operands, range, scope);
                    }
                    ast::InSet::InQuery(_) => {
                        self.error(
                            range,
                            "LIKE ANY and LIKE ALL take a list of patterns or UNNEST of an array, not a query",
                        );
                        return None;
                    }
                };
                let patterns: Vec<Option<(Expr, TextRange)>> = list
                    .exprs()
                    .map(|expr| {
                        let range = expr.syntax().text_range();
                        Some((self.expr(&expr, scope)?, range))
                    })
                    .collect();
                let mut operands = value?;
                operands.extend(patterns.into_iter().collect::<Option<Vec<_>>>()?);
                return self.operator(name, operands, range, scope);
            }
        };
        self.negated(matched, like.not_kw().is_some(), range, scope)
    }

    fn case(&mut self, case: &ast::CaseExpr, scope: Scope) -> Option<Expr> {
        self.case_typed(case, None, scope)
    }

    fn case_typed(
        &mut self,
        case: &ast::CaseExpr,
        expected: Option<Expected<'_>>,
        scope: Scope,
    ) -> Option<Expr> {
        let range = case.syntax().text_range();
        let operand_ast = case.operand();
        let operand = operand_ast
            .as_ref()
            .map(|operand| (self.expr(operand, scope), operand.syntax().text_range()));
        let mut else_narrow = scope.narrowings.cloned().unwrap_or_default();
        let initially_empty: std::collections::BTreeSet<super::narrow::NarrowPath> = self
            .effective_narrowings(scope)
            .into_iter()
            .flat_map(|n| {
                n.iter()
                    .filter(|(_, entry)| entry.variants.is_empty())
                    .map(|(p, _)| p.clone())
                    .collect::<Vec<_>>()
            })
            .collect();
        let mut origin_candidates: Vec<super::narrow::OriginShape> = Vec::new();
        let mut whens: Vec<(Option<Expr>, TextRange, Option<Expr>)> = Vec::new();
        for when in case.when_clauses() {
            let condition_ast = when.condition();
            let at = condition_ast
                .as_ref()
                .map_or(when.syntax().text_range(), |c| c.syntax().text_range());
            let cur_scope = Scope {
                narrowings: (!else_narrow.is_empty()).then_some(&else_narrow),
                ..scope
            };
            let condition = self.child(condition_ast.clone(), cur_scope);
            let (t_narrow, f_narrow) = match (&operand_ast, &condition_ast) {
                (Some(op_ast), Some(cond_ast)) => {
                    self.extract_simple_case_when_narrowings(op_ast, cond_ast, cur_scope)
                }
                (None, Some(cond_ast)) => self.extract_narrowings(cond_ast, cur_scope),
                _ => (
                    super::narrow::Narrowings::default(),
                    super::narrow::Narrowings::default(),
                ),
            };
            let then_narrow = super::narrow::Narrowings::intersect(&else_narrow, &t_narrow);
            if condition.is_some()
                && !t_narrow.is_empty()
                && then_narrow.iter().any(|(p, n)| {
                    n.variants.is_empty()
                        && t_narrow.get(p).is_some()
                        && else_narrow.get(p).is_some()
                        && !initially_empty.contains(p)
                })
            {
                self.warnings.push(super::Diagnostic::new(
                    when.syntax().text_range(),
                    "Unreachable WHEN branch: earlier clauses already cover all matching variants",
                ));
            }
            let then_scope = Scope {
                narrowings: (!then_narrow.is_empty()).then_some(&then_narrow),
                ..scope
            };
            if let Some(res_ast) = when.result() {
                if let Some(eff) = self.effective_narrowings(then_scope) {
                    if let Some(orig) = super::narrow::branch_origin_shape(&res_ast, &eff) {
                        origin_candidates.push(orig);
                    }
                }
            }
            let result = when
                .result()
                .and_then(|r| self.typed_child(&r, expected, then_scope));
            else_narrow = super::narrow::Narrowings::intersect(&else_narrow, &f_narrow);
            whens.push((condition, at, result));
        }
        let else_scope = Scope {
            narrowings: (!else_narrow.is_empty()).then_some(&else_narrow),
            ..scope
        };
        let otherwise = case.else_clause().map(|clause| {
            clause.expr().and_then(|e| {
                if let Some(eff) = self.effective_narrowings(else_scope) {
                    if let Some(orig) = super::narrow::branch_origin_shape(&e, &eff) {
                        origin_candidates.push(orig);
                    }
                }
                self.typed_child(&e, expected, else_scope)
            })
        });
        let mut conditions = Vec::new();
        let mut results = Vec::new();
        for (condition, at, result) in whens {
            conditions.push((condition?, at));
            results.push(result?);
        }
        let otherwise = match otherwise {
            Some(value) => Some(value?),
            None => None,
        };
        let operand = match operand {
            Some((operand, at)) => Some((operand?, at)),
            None => None,
        };
        let mut base = None;
        let conditions: Vec<Expr> = match operand {
            Some((operand, _)) => {
                for (condition, at) in &conditions {
                    self.check_enum_comparison(&operand, condition, *at, scope)?;
                }
                let mut values = vec![operand];
                values.extend(conditions.iter().map(|(condition, _)| condition.clone()));
                let (mut values, ty) = self.common(values, range, "The values of CASE", scope)?;
                self.interval_key(&ty, range, "CASE")?;
                let operand = values.remove(0);
                if ty.is_interval() {
                    base = Some(Box::new(operand));
                    values
                } else {
                    (values.into_iter())
                        .map(|value| {
                            if ty.contains_struct() {
                                library::subquery::struct_equal(operand.clone(), value)
                            } else {
                                operand.clone().eq(value)
                            }
                        })
                        .collect()
                }
            }
            None => (conditions.into_iter())
                .map(|(condition, at)| self.boolean(condition, at, "A WHEN condition", scope))
                .collect::<Option<_>>()?,
        };
        let mut values = results;
        values.extend(otherwise.clone());
        let (mut values, ty) = self.unify_branch_results(
            values,
            expected.map(|e| e.ty),
            &origin_candidates,
            range,
            "The results of CASE",
            scope,
        )?;
        let otherwise = match otherwise {
            Some(_) => values.pop().expect("the ELSE value"),
            // A NULL of the results' layout, such as a host's `Utf8`.
            None => {
                let arrow = (values.first()).and_then(|value| self.type_of(value, scope));
                cast(
                    Expr::Literal(ScalarValue::Null, None),
                    arrow.unwrap_or(ty.arrow()),
                )
            }
        };
        // Preserve branch evaluation for boolean results, as for IF.
        // DataFusion rewrites one or two boolean WHENs into eager AND/OR.
        // Longer cases can shrink to that size after constant folding.
        if ty == Ty::Bool && base.is_none() {
            use datafusion::logical_expr::{case, lit};
            let mut result = otherwise;
            for (condition, value) in conditions.into_iter().zip(values).rev() {
                result = case(condition)
                    .when(lit(true), value)
                    .otherwise(result)
                    .ok()?;
            }
            return Some(result);
        }
        let when_then = (conditions.into_iter().zip(values))
            .map(|(when, then)| (Box::new(when), Box::new(then)))
            .collect();
        let value = Expr::Case(Case::new(base, when_then, Some(Box::new(otherwise))));
        Some(match scope.schema {
            Some(schema) => library::conditional::preserve_case_field(value, &ty, schema),
            None => value,
        })
    }

    pub(super) fn check_key(
        &mut self,
        expr: &Expr,
        scope: Scope,
        at: TextRange,
        operation: &str,
    ) -> Option<()> {
        if let Some(ty) = self.type_of(expr, scope).and_then(|t| Ty::of_arrow(&t)) {
            self.interval_key(&ty, at, operation)?;
        }
        Some(())
    }

    pub(super) fn interval_key(&mut self, ty: &Ty, at: TextRange, operation: &str) -> Option<()> {
        if let Err(message) = ty.key(operation) {
            self.error(at, message);
            return None;
        }
        Some(())
    }

    pub(super) fn refine_interval(target: DataType, from: &DataType) -> DataType {
        if let (Some(ty), Some(actual)) = (Ty::of_arrow(&target), Ty::of_arrow(from)) {
            if ty.has_general() {
                return ty.join_intervals(&[&actual]).arrow();
            }
        }
        target
    }

    pub(super) fn cast_target(&mut self, target: &ast::Type) -> Option<Ty> {
        self.cast_target_with_defaults(target).map(|(ty, _)| ty)
    }

    pub(super) fn cast_target_with_defaults(
        &mut self,
        target: &ast::Type,
    ) -> Option<(Ty, crate::aliases::StructDefaults)> {
        let (ty, defaults) = self.body_type_with_defaults(target)?;
        if super::generic::has_chart(&ty) {
            self.error(target.range(), "A chart cannot be a cast target");
            return None;
        }
        self.validate_struct_defaults(&ty, &defaults);
        Some((ty, defaults))
    }

    fn cast(&mut self, cast_expr: &ast::CastExpr, scope: Scope) -> Option<Expr> {
        let range = cast_expr.syntax().text_range();

        let target = cast_expr.ty()?;
        if let Some(clause) = cast_expr.format_clause() {
            self.error(
                clause.syntax().text_range(),
                "avenger-sql doesn't take CAST ... FORMAT: format and parse dates and times with \
                 FORMAT_DATE, FORMAT_TIME, FORMAT_DATETIME, FORMAT_TIMESTAMP, PARSE_DATE, \
                 PARSE_TIME, PARSE_DATETIME and PARSE_TIMESTAMP, and format the numbers and dates of a chart in its guides",
            );
            return None;
        }
        let (ty, defaults) = self.cast_target_with_defaults(&target)?;
        let operand = cast_expr.expr()?;
        let is_braced = unparen(operand.clone()).is_some_and(|e| {
            matches!(e, ast::Expr::BracedExpr(_))
                || matches!(e, ast::Expr::StructExpr(s) if s.lt().is_none() && s.braced_fields().is_some())
        });
        let hint = (!matches!(ty, Ty::Union(_) | Ty::StringLiteral(_))
            || (matches!(ty, Ty::Union(_)) && is_braced))
            .then(|| Expected::new(&ty, &defaults));
        let value = self.typed_child(&operand, hint, scope)?;
        let from_field = self.field_of(&value, scope)?;
        let from = from_field.data_type().clone();
        // A geometry casts to no other type and from none: its functions read and write its
        // well-known binary.
        match (is_geometry_expr(&value, scope.schema), ty == Ty::Geometry) {
            (true, true) => return Some(value),
            (false, true) if from == DataType::Null => return Some(library::form::null_geometry()),
            (false, false) => {}
            (_, to) => {
                let (found, wanted) = match to {
                    true => (types::field_name(&from_field), "GEOMETRY".to_string()),
                    false => ("GEOMETRY".to_string(), ty.to_string()),
                };
                self.report(range, format!("Invalid cast from {found} to {wanted}"))
                    .help(
                        "a GEOMETRY casts to no other type: ST_GeomFromWKB reads a geometry from \
                         its well-known binary, and ST_AsBinary gives it",
                    );
                return None;
            }
        }
        let target = Self::refine_interval(ty.arrow(), &from);
        // Preserve extension metadata for literal, enum, union, and nested struct/array casts.
        let target_field = ty.field("").with_data_type(target.clone());
        let cast_out = |val: Expr| {
            if types::has_extension(&target_field) {
                library::form::cast_to_field(val, &target_field)
            } else {
                cast(val, target.clone())
            }
        };
        if from == DataType::Null && types::has_extension(&target_field) {
            return Some(cast_out(value));
        }
        let source_ty = Ty::of_field(&from_field);
        let is_castable = !is_chart_expr(&value, scope.schema)
            && source_ty
                .as_ref()
                .is_some_and(|source| !super::generic::has_chart(source) && castable(source, &ty));
        if !is_castable {
            self.error(
                range,
                format!(
                    "Invalid cast from {} to {}",
                    types::field_name(&from_field),
                    types::field_name(&target_field)
                ),
            );
            return None;
        }
        let safe = cast_expr.safe_cast_kw().is_some();
        if let Some(source) = &source_ty {
            if let Some(lowered) = library::union::cast_expr(value.clone(), source, &ty, safe) {
                return Some(lowered);
            }
        }
        let value = if source_ty.as_ref().is_some_and(|s| s.is_narrow_string()) {
            cast(value, DataType::Utf8View)
        } else {
            value
        };
        if from.is_decimal() && target == DataType::Float64 {
            return Some(library::decimal::to_float(value));
        }
        if from.is_floating() && target.is_decimal() {
            return Some(library::decimal::to_decimal(
                value,
                &target,
                cast_expr.safe_cast_kw().is_some(),
            ));
        }
        // GoogleSQL writes floats, decimals, and dates and times in its own way.
        if Ty::of_arrow(&target) == Some(Ty::String) {
            let written = (Ty::of_arrow(&from)).and_then(|from| {
                library::cast_to_string(value.clone(), &from, &self.options.time_zone)
            });
            if let Some(written) = written {
                return Some(cast(written, target));
            }
        }
        // GoogleSQL rounds a float or a decimal to an integer half away from zero, where Arrow's
        // cast truncates.
        let value = match (from.is_floating() || from.is_decimal(), target.is_integer()) {
            (true, true) => datafusion::functions::math::expr_fn::round(vec![value]),
            _ => value,
        };
        Some(match cast_expr.safe_cast_kw() {
            Some(_) if types::has_extension(&target_field) => {
                cast_out(Expr::TryCast(TryCast::new(Box::new(value), target.clone())))
            }
            Some(_) => Expr::TryCast(TryCast::new(Box::new(value), target)),
            None => cast_out(value),
        })
    }

    fn extract(&mut self, extract: &ast::ExtractExpr, scope: Scope) -> Option<Expr> {
        let range = extract.syntax().text_range();
        let value = self.child(extract.value(), scope);
        let zone = match extract.time_zone() {
            Some(zone) => {
                let zone = self.child(zone.expr(), scope)?;
                match &zone {
                    Expr::Literal(value, _) => match value.try_as_str() {
                        Some(Some(zone)) => Some(zone.to_string()),
                        _ => None,
                    },
                    _ => None,
                }
                .or_else(|| {
                    self.error(
                        range,
                        "avenger-sql takes the time zone of EXTRACT as a string literal",
                    );
                    None
                })?
                .into()
            }
            None => None,
        };
        let part_expr = extract.part()?;
        let Some(part) = date_part(&part_expr) else {
            self.error(
                part_expr.syntax().text_range(),
                format!(
                    "A valid date part name is required but found {}",
                    part_expr.syntax()
                ),
            );
            return None;
        };
        let value = value?;
        let ty = Ty::of_arrow(&self.type_of(&value, scope)?);
        let zone = zone.unwrap_or_else(|| self.options.time_zone.clone());
        match ty.and_then(|ty| library::extract(part, value, &ty, &zone)) {
            Some(expr) => Some(expr),
            None => {
                self.error(
                    range,
                    format!("EXTRACT doesn't take {} from this value", part.name()),
                );
                None
            }
        }
    }

    // Check the SQL types before coercion can turn a chart into bytes
    // or attach a chart field to an arbitrary binary value.
    fn compatible_chart_fields(source: &Ty, target: &Ty) -> bool {
        if !super::generic::has_chart(source) && !super::generic::has_chart(target) {
            return true;
        }
        if matches!(source, Ty::Array(t) if **t == Ty::Null) && matches!(target, Ty::Array(_)) {
            return true;
        }
        library::form::coercion(source, false, target).is_some()
    }

    fn array(&mut self, array: &ast::ArrayExpr, scope: Scope) -> Option<Expr> {
        self.array_typed(array, None, scope)
    }

    fn array_typed(
        &mut self,
        array: &ast::ArrayExpr,
        expected: Option<Expected<'_>>,
        scope: Scope,
    ) -> Option<Expr> {
        let range = array.syntax().text_range();

        let declared: Option<(Ty, crate::aliases::StructDefaults)> = match array.ty() {
            Some(ty) => {
                let (t, d) = self.body_type_with_defaults(&ty)?;
                self.validate_struct_defaults(&t, &d);
                Some((t, d))
            }
            None => match expected {
                Some(exp) => match exp.ty {
                    Ty::Array(el)
                        if matches!(
                            el.as_ref(),
                            Ty::Struct(_) | Ty::Union(_) | Ty::StringLiteral(_)
                        ) || !exp.defaults.array_element().is_none() =>
                    {
                        Some(((**el).clone(), exp.defaults.array_element().clone()))
                    }
                    _ => None,
                },
                None => None,
            },
        };
        let elements: Vec<Expr> = array
            .exprs()
            .map(|e| {
                self.typed_child(
                    &e,
                    declared.as_ref().map(|(t, d)| Expected::new(t, d)),
                    scope,
                )
            })
            .collect::<Option<_>>()?;
        scope.schema?;
        let (elements, ty) = match declared.map(|(t, _)| t) {
            Some(ty) => {
                let ty = if ty.has_general() {
                    let actual = elements
                        .iter()
                        .map(|e| Ty::of_field(&self.field_of(e, scope)?))
                        .collect::<Option<Vec<_>>>()?;
                    ty.join_intervals(&actual.iter().collect::<Vec<_>>())
                } else {
                    ty
                };
                let elements = (elements.into_iter())
                    .map(|element| {
                        let input = self.call_input(&element, None, scope)?;
                        let source = input.ty.clone();
                        if !Self::compatible_chart_fields(&source, &ty) || input.cost(&ty).is_none()
                        {
                            self.error(range, format!("Array element expects {ty}, got {source}"));
                            return None;
                        }
                        self.coerce_to(element, &ty, scope)
                    })
                    .collect::<Option<_>>()?;
                (elements, ty)
            }
            // `[]` coerces to an array of any type.
            None if elements.is_empty() => return Some(library::empty_array()),
            None => self.common(elements, range, "The elements of an array", scope)?,
        };
        if matches!(ty, Ty::Array(_)) {
            self.error(
                range,
                format!("Cannot construct array with element type {ty} because nested arrays are not supported"),
            );
            return None;
        }
        let list_ty = Ty::Array(Box::new(ty));
        let list_field = list_ty.field("");
        Some(if types::has_extension(&list_field) {
            library::structure::positional_field(make_array(elements), &list_field)
        } else {
            cast(make_array(elements), list_field.data_type().clone())
        })
    }
}

const NO_DEFAULTS: crate::aliases::StructDefaults = crate::aliases::StructDefaults::None;

/// Expected contextual type paired with any compile-time struct field defaults/metadata.
#[derive(Clone, Copy)]
pub(super) struct Expected<'a> {
    pub ty: &'a Ty,
    pub defaults: &'a crate::aliases::StructDefaults,
}

impl<'a> Expected<'a> {
    pub(super) fn new(ty: &'a Ty, defaults: &'a crate::aliases::StructDefaults) -> Self {
        Self { ty, defaults }
    }

    pub(super) fn ty(ty: &'a Ty) -> Self {
        Self {
            ty,
            defaults: &NO_DEFAULTS,
        }
    }
}

/// Whether `expr` is a compile-time literal default value (reused by `param_default` and
/// struct field defaults).
pub(super) fn is_literal_default(expr: &Expr) -> bool {
    match expr {
        Expr::Literal(..) => true,
        Expr::Cast(cast) => is_literal_default(&cast.expr),
        Expr::TryCast(cast) => is_literal_default(&cast.expr),
        Expr::Negative(expr) => is_literal_default(expr),
        Expr::ScalarFunction(function) => {
            matches!(
                function.name(),
                "make_array" | "struct" | "named_struct" | "$positional_struct" | "$pack_union"
            ) && function.args.iter().all(is_literal_default)
        }
        _ => false,
    }
}

impl Pass<'_> {
    /// Contextually type expressions when an expected type is known from an enclosing
    /// declaration, assignment, struct field, array literal, `CASE`, `MATCH`, `REPLACE_FIELDS`,
    /// or `CAST`.
    pub(super) fn typed_child(
        &mut self,
        expr: &ast::Expr,
        target: Option<Expected<'_>>,
        scope: Scope,
    ) -> Option<Expr> {
        match unparen(expr.clone())? {
            ast::Expr::BracedExpr(b) => self.constructor(&b, target, scope),
            ast::Expr::StructExpr(s) if s.lt().is_none() => match s.braced_fields() {
                Some(fields) => self.braced(&fields, target, scope),
                None => self.expr(expr, scope),
            },
            ast::Expr::ArrayExpr(a) => self.array_typed(&a, target, scope),
            ast::Expr::CaseExpr(c) => self.case_typed(&c, target, scope),
            ast::Expr::MatchExpr(m) => self.match_expr_typed(&m, target, scope),
            ast::Expr::WithExpr(w) => self.with_expr_typed(&w, target, scope),
            ast::Expr::CallExpr(c) => self.call_typed(&c, target, scope),
            _ => self.expr(expr, scope),
        }
    }

    fn constructor(
        &mut self,
        b: &ast::BracedExpr,
        expected: Option<Expected<'_>>,
        scope: Scope,
    ) -> Option<Expr> {
        let fields = b.braced_fields()?;
        if let Some(named) = b.named_type() {
            let (target, defaults) = self.body_type_with_defaults(&ast::Type::NamedType(named))?;
            self.validate_struct_defaults(&target, &defaults);
            self.braced(&fields, Some(Expected::new(&target, &defaults)), scope)
        } else if let Some(exp) = expected {
            self.braced(&fields, Some(exp), scope)
        } else {
            self.error(b.range(),"Unable to infer a type for braced constructor. Use NEW with a struct alias or STRUCT");
            None
        }
    }

    fn eval_field_default(
        &mut self,
        field_name: &str,
        target: &Ty,
        field_defaults: &crate::aliases::StructDefaults,
        meta: &crate::aliases::FieldMeta,
        call_range: TextRange,
    ) -> Option<Expr> {
        let default_ast = meta.default.as_ref()?;
        let empty = DFSchema::empty();
        let const_scope = Scope::constant(&empty, "a struct field default");
        let foreign = meta.module.is_some();
        let diag_before = self.diagnostics.len();
        let braced_shapes_before = self.model.braced_shapes.len();
        let err_at = if foreign {
            call_range
        } else {
            default_ast.syntax().text_range()
        };
        let result = (|| -> Option<Expr> {
            let value = self.typed_child(
                default_ast,
                Some(Expected::new(target, field_defaults)),
                const_scope,
            )?;
            if !is_literal_default(&value) {
                self.error(
                    err_at,
                    format!("Default value for field {field_name} must be a literal"),
                );
                return None;
            }
            let found = self
                .type_of(&value, const_scope)
                .and_then(|ty| library::observed_type(&value, &ty))?;
            if (matches!(target, Ty::StringLiteral(_)) && found == Ty::Null)
                || self
                    .call_input(&value, Some(default_ast), const_scope)?
                    .cost(target)
                    .is_none()
            {
                self.error(
                    err_at,
                    format!("Default value for field {field_name} expects {target}, got {found}"),
                );
                return None;
            }
            let mut value = value;
            self.contextual_literal(default_ast.clone(), &found, target, &mut value, err_at)?;
            self.coerce_to(value, target, const_scope)
        })();
        if foreign {
            self.model.braced_shapes.truncate(braced_shapes_before);
        }
        if result.is_none() && foreign {
            self.diagnostics.truncate(diag_before);
            self.error(
                call_range,
                format!("Invalid default value for field {field_name}"),
            );
        }
        result
    }

    pub(super) fn validate_struct_defaults(
        &mut self,
        ty: &Ty,
        defaults: &crate::aliases::StructDefaults,
    ) {
        if defaults.is_none() {
            return;
        }
        match (ty, defaults) {
            (Ty::Array(el), crate::aliases::StructDefaults::Array(el_defs)) => {
                self.validate_struct_defaults(el, el_defs);
            }
            (Ty::Union(vs), crate::aliases::StructDefaults::Union(ds)) => {
                for (v, d) in vs.iter().zip(ds) {
                    self.validate_struct_defaults(v, d);
                }
            }
            (Ty::Struct(fs), crate::aliases::StructDefaults::Struct(ds)) => {
                for ((fname, fty), (_, meta_opt, child_defs)) in fs.iter().zip(ds) {
                    if let Some(meta) = meta_opt {
                        if meta.module.is_some() {
                            continue;
                        }
                        if let Some(opts) = &meta.options {
                            if self
                                .validated_default_ranges
                                .insert(opts.syntax().text_range())
                            {
                                crate::data::description(
                                    Some(opts),
                                    "a struct field",
                                    &mut self.diagnostics,
                                );
                            }
                        }
                        if let Some(default_ast) = &meta.default {
                            if matches!(fty, Ty::StringLiteral(_)) {
                                self.error(
                                    default_ast.syntax().text_range(),
                                    format!(
                                        "Singleton literal struct field {fname} cannot have a DEFAULT value"
                                    ),
                                );
                                self.validate_struct_defaults(fty, child_defs);
                                continue;
                            }
                            if !self
                                .validated_default_ranges
                                .insert(default_ast.syntax().text_range())
                            {
                                self.validate_struct_defaults(fty, child_defs);
                                continue;
                            }
                            if super::generic::symbolic(fty) {
                                let empty = DFSchema::empty();
                                let const_scope = Scope::constant(&empty, "a struct field default");
                                if let Some(val) = self.expr(default_ast, const_scope) {
                                    if !matches!(val, Expr::Literal(ScalarValue::Null, None)) {
                                        self.error(
                                            default_ast.syntax().text_range(),
                                            format!(
                                                "Generic struct field {fname} only accepts DEFAULT NULL"
                                            ),
                                        );
                                    }
                                }
                            } else {
                                let _ = self.eval_field_default(
                                    fname,
                                    fty,
                                    child_defs,
                                    meta,
                                    default_ast.syntax().text_range(),
                                );
                            }
                        }
                    }
                    self.validate_struct_defaults(fty, child_defs);
                }
            }
            _ => {}
        }
    }

    fn braced(
        &mut self,
        fields: &ast::BracedFields,
        expected: Option<Expected<'_>>,
        scope: Scope,
    ) -> Option<Expr> {
        if let Some(exp) = expected {
            if matches!(exp.ty, Ty::Struct(_) | Ty::Union(_)) {
                self.model.braced_shapes.push(super::model::BracedShape {
                    range: fields.range(),
                    ty: exp.ty.clone(),
                    defaults: exp.defaults.to_braced_defaults(),
                });
            }
        }
        let mut seen = std::collections::HashSet::new();
        let mut inputs = Vec::new();
        for field in fields.braced_fields() {
            let key = field.name()?;
            let name = key.text()?;
            if !seen.insert(name.to_ascii_lowercase()) {
                self.error(key.range(), format!("Duplicate field {name}"));
                return None;
            }
            inputs.push((name, key.range(), field.expr()?));
        }
        match expected {
            Some(exp) => match exp.ty {
                Ty::Struct(shape) => {
                    self.braced_struct(fields, shape, exp.ty, exp.defaults, inputs, scope, true)
                }
                Ty::Union(variants) => {
                    self.braced_union(fields, exp.ty, variants, exp.defaults, inputs, scope)
                }
                other => {
                    self.error(
                        fields.range(),
                        format!("Braces require a struct, got {other}"),
                    );
                    None
                }
            },
            None => {
                let mut args = Vec::new();
                for (name, _, expr) in inputs {
                    args.extend([self.string_literal(&name), self.expr(&expr, scope)?]);
                }
                if args.is_empty() {
                    self.error(
                        fields.range(),
                        "A struct constructor needs at least one field",
                    );
                    return None;
                }
                Some(self.tagged_struct(Self::constructed_struct(args, Vec::new()), scope))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn braced_struct(
        &mut self,
        fields: &ast::BracedFields,
        shape: &[(String, Ty)],
        display_ty: &Ty,
        defaults: &crate::aliases::StructDefaults,
        inputs: Vec<(String, TextRange, ast::Expr)>,
        scope: Scope,
        allow_autofill: bool,
    ) -> Option<Expr> {
        let mut positions = std::collections::HashMap::new();
        for (i, (name, _)) in shape.iter().enumerate() {
            if name.is_empty() || positions.insert(name.to_ascii_lowercase(), i).is_some() {
                self.error(
                    fields.range(),
                    "A braced constructor requires unique named fields",
                );
                return None;
            }
        }
        let mut values = vec![None; shape.len()];
        for (name, at, expr) in inputs {
            let Some(&i) = positions.get(&name.to_ascii_lowercase()) else {
                self.error(at, format!("Unknown field {name} in {display_ty}"));
                return None;
            };
            values[i] = Some(expr);
        }
        let mut args = Vec::new();
        let mut declared = Vec::new();
        let field_defs = defaults.struct_fields();
        for (i, ((name, target), expr)) in shape.iter().zip(values).enumerate() {
            let (meta, child_defs) = match field_defs.and_then(|fs| fs.get(i)) {
                Some((_, m, cd)) => (m.as_ref(), cd),
                None => (None, &NO_DEFAULTS),
            };
            match (target, expr) {
                (Ty::StringLiteral(expected_lit), None) if allow_autofill => {
                    // Auto-fill omitted singleton string literal fields (e.g. `NEW Idle {}`).
                    let lit_field = types::literal_field("", expected_lit);
                    let value = library::form::cast_to_field(
                        Expr::Literal(ScalarValue::Utf8View(Some(expected_lit.clone())), None),
                        &lit_field,
                    );
                    args.extend([self.string_literal(name), value]);
                    declared.push((name.clone(), target.clone()));
                }
                (_, None) => {
                    if let Some(meta) = meta.filter(|m| m.default.is_some()) {
                        let value = self.eval_field_default(
                            name,
                            target,
                            child_defs,
                            meta,
                            fields.range(),
                        )?;
                        args.extend([self.string_literal(name), value]);
                        declared.push((name.clone(), target.clone()));
                    } else {
                        self.error(
                            fields
                                .syntax()
                                .last_token()
                                .map_or(fields.range(), |t| t.text_range()),
                            format!("Missing field {name}"),
                        );
                        return None;
                    }
                }
                (_, Some(expr)) => {
                    let value =
                        self.typed_child(&expr, Some(Expected::new(target, child_defs)), scope)?;
                    let input = self.call_input(&value, None, scope)?;
                    let source = input.ty.clone();
                    let target = target.join_intervals(&[&source]);
                    if (matches!(target, Ty::StringLiteral(_)) && source == Ty::Null)
                        || input.cost(&target).is_none()
                    {
                        self.error(
                            expr.range(),
                            format!("Field {name} expects {target}, got {source}"),
                        );
                        return None;
                    }
                    args.extend([
                        self.string_literal(name),
                        self.coerce_to(value, &target, scope)?,
                    ]);
                    declared.push((name.clone(), target));
                }
            }
        }
        if args.is_empty() {
            self.error(
                fields.range(),
                "A struct constructor needs at least one field",
            );
            return None;
        }
        Some(self.tagged_struct(Self::constructed_struct(args, declared), scope))
    }

    #[allow(clippy::too_many_arguments)]
    fn braced_union(
        &mut self,
        fields: &ast::BracedFields,
        ty: &Ty,
        variants: &[Ty],
        defaults: &crate::aliases::StructDefaults,
        inputs: Vec<(String, TextRange, ast::Expr)>,
        scope: Scope,
    ) -> Option<Expr> {
        let struct_variants: Vec<(usize, &[(String, Ty)])> = variants
            .iter()
            .enumerate()
            .filter_map(|(i, v)| match v {
                Ty::Struct(shape) => Some((i, shape.as_slice())),
                _ => None,
            })
            .collect();
        if struct_variants.is_empty() {
            self.error(
                fields.range(),
                format!("Braces require a struct or a union with a struct variant, got {ty}"),
            );
            return None;
        }
        let valid_variants: Vec<(usize, &[(String, Ty)])> = struct_variants
            .into_iter()
            .filter(|(_, shape)| super::generic::has_unique_named_fields(shape))
            .collect();
        if valid_variants.is_empty() {
            self.error(
                fields.range(),
                "A braced constructor requires unique named fields",
            );
            return None;
        }

        let supplied: std::collections::HashMap<String, Option<String>> = inputs
            .iter()
            .map(|(name, _, expr)| {
                let lit = unparen(expr.clone()).and_then(|e| match e {
                    ast::Expr::Literal(l) => Some(l.decoded_string()?.text),
                    _ => None,
                });
                (name.to_ascii_lowercase(), lit)
            })
            .collect();

        // Union braced constructors require every singleton string-literal discriminant field to
        // be provided explicitly (no auto-fill), matching its expected value when literal.
        let literal_fields_match = |shape: &[(String, Ty)]| -> bool {
            shape.iter().all(|(fname, fty)| {
                let Ty::StringLiteral(expected_lit) = fty else {
                    return true;
                };
                match supplied.get(&fname.to_ascii_lowercase()) {
                    None => false,
                    Some(Some(actual)) => actual == expected_lit,
                    Some(None) => true,
                }
            })
        };
        let field_names_match = |tag_idx: usize, shape: &[(String, Ty)]| -> bool {
            let v_defs = defaults.union_variant(tag_idx);
            let all_supplied_exist = supplied
                .keys()
                .all(|k| shape.iter().any(|(fname, _)| fname.eq_ignore_ascii_case(k)));
            all_supplied_exist
                && shape.iter().enumerate().all(|(fi, (fname, _))| {
                    supplied.contains_key(&fname.to_ascii_lowercase())
                        || v_defs.has_field_default(fi)
                })
        };

        let mut exact: Vec<(usize, &[(String, Ty)])> = valid_variants
            .iter()
            .copied()
            .filter(|(tag_idx, shape)| {
                literal_fields_match(shape) && field_names_match(*tag_idx, shape)
            })
            .collect();

        if exact.len() == 1 {
            let (tag_idx, shape) = exact[0];
            let struct_ty = Ty::Struct(shape.to_vec());
            let built = self.braced_struct(
                fields,
                shape,
                &struct_ty,
                defaults.union_variant(tag_idx),
                inputs,
                scope,
                false,
            )?;
            return Some(library::union::pack(built, tag_idx, &ty.field("")));
        }

        if exact.len() > 1 {
            // Multiple variants share the same field names (e.g. untagged struct union or a
            // non-literal expression in a discriminant slot). Evaluate discriminant-literal fields
            // first so static types can narrow `exact` before contextually typing payload fields.
            fn shared_field_expected<'a>(
                candidates: &[(usize, &'a [(String, Ty)])],
                defaults: &'a crate::aliases::StructDefaults,
                lower: &str,
            ) -> Option<Expected<'a>> {
                let (first_tag, first_shape) = candidates[0];
                let (first_idx, (_, first_ty)) = first_shape
                    .iter()
                    .enumerate()
                    .find(|(_, (k, _))| k.eq_ignore_ascii_case(lower))?;
                let same_ty = candidates[1..].iter().all(|(_, shape)| {
                    shape
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case(lower))
                        .is_some_and(|(_, t)| library::form::same_type(first_ty, t))
                });
                if !same_ty {
                    return None;
                }
                let first_defs = defaults
                    .union_variant(first_tag)
                    .struct_fields()
                    .and_then(|fs| fs.get(first_idx))
                    .map(|(_, _, cd)| cd);
                let shared_defs = first_defs.filter(|cd| {
                    candidates[1..].iter().all(|(tag, shape)| {
                        let Some((idx, _)) = shape
                            .iter()
                            .enumerate()
                            .find(|(_, (k, _))| k.eq_ignore_ascii_case(lower))
                        else {
                            return false;
                        };
                        let other_cd = defaults
                            .union_variant(*tag)
                            .struct_fields()
                            .and_then(|fs| fs.get(idx))
                            .map(|(_, _, d)| d);
                        match (cd.is_none(), other_cd) {
                            (true, Some(od)) => od.is_none(),
                            (false, Some(od)) => !od.is_none(),
                            _ => false,
                        }
                    })
                });
                Some(match shared_defs {
                    Some(d) => Expected::new(first_ty, d),
                    None => Expected::ty(first_ty),
                })
            }
            let mut evaluated: Vec<Option<(Expr, library::inference::Input)>> =
                vec![None; inputs.len()];
            let mut narrowed_any = false;
            for (i, (name, _, expr)) in inputs.iter().enumerate() {
                let lower = name.to_ascii_lowercase();
                let is_discrim = exact.iter().any(|(_, shape)| {
                    shape.iter().any(|(k, t)| {
                        k.eq_ignore_ascii_case(&lower) && matches!(t, Ty::StringLiteral(_))
                    })
                });
                if !is_discrim {
                    continue;
                }
                let expected = shared_field_expected(&exact, defaults, &lower);
                let value = self.typed_child(expr, expected, scope)?;
                let input = self.call_input(&value, None, scope)?;
                evaluated[i] = Some((value, input));
                narrowed_any = true;
            }
            if narrowed_any {
                let narrowed: Vec<(usize, &[(String, Ty)])> = exact
                    .iter()
                    .copied()
                    .filter(|(_, shape)| {
                        inputs.iter().enumerate().all(|(i, (name, _, _))| {
                            let Some((_, input)) = &evaluated[i] else {
                                return true;
                            };
                            let Some((_, target)) =
                                shape.iter().find(|(k, _)| k.eq_ignore_ascii_case(name))
                            else {
                                return false;
                            };
                            !(matches!(target, Ty::StringLiteral(_)) && input.ty == Ty::Null)
                                && input.cost(target).is_some()
                        })
                    })
                    .collect();
                if !narrowed.is_empty() {
                    exact = narrowed;
                }
            }
            for (i, (name, _, expr)) in inputs.iter().enumerate() {
                if evaluated[i].is_some() {
                    continue;
                }
                let lower = name.to_ascii_lowercase();
                let expected = shared_field_expected(&exact, defaults, &lower);
                let value = self.typed_child(expr, expected, scope)?;
                let input = self.call_input(&value, None, scope)?;
                evaluated[i] = Some((value, input));
            }
            let by_name: std::collections::HashMap<String, usize> = inputs
                .iter()
                .enumerate()
                .map(|(i, (name, ..))| (name.to_ascii_lowercase(), i))
                .collect();
            let variant_cost = |tag_idx: usize, shape: &[(String, Ty)]| -> Option<u32> {
                let v_defs = defaults.union_variant(tag_idx);
                let mut total = 0u32;
                for (fi, (fname, target)) in shape.iter().enumerate() {
                    let Some(&idx) = by_name.get(&fname.to_ascii_lowercase()) else {
                        if v_defs.has_field_default(fi) {
                            continue;
                        }
                        return None;
                    };
                    let (_, input) = evaluated[idx].as_ref()?;
                    if matches!(target, Ty::StringLiteral(_)) && input.ty == Ty::Null {
                        return None;
                    }
                    total = total.checked_add(input.cost(target)?)?;
                }
                Some(total)
            };
            if let Some((winner_pos, _)) =
                library::form::unique_min_cost(&exact, |(tag_idx, shape)| {
                    variant_cost(*tag_idx, shape)
                })
            {
                let (tag_idx, shape) = exact[winner_pos];
                let v_defs = defaults.union_variant(tag_idx);
                let v_field_defs = v_defs.struct_fields();
                let mut args = Vec::with_capacity(shape.len() * 2);
                let mut declared = Vec::with_capacity(shape.len());
                let mut slots: Vec<Option<(Expr, Ty)>> = evaluated
                    .into_iter()
                    .map(|opt| opt.map(|(value, input)| (value, input.ty)))
                    .collect();
                for (fi, (fname, target)) in shape.iter().enumerate() {
                    if let Some(&idx) = by_name.get(&fname.to_ascii_lowercase()) {
                        let (value, source) = slots[idx].take()?;
                        let target = target.join_intervals(&[&source]);
                        args.extend([
                            self.string_literal(fname),
                            self.coerce_to(value, &target, scope)?,
                        ]);
                        declared.push((fname.clone(), target));
                    } else if let Some((_, Some(meta), child_defs)) = v_field_defs
                        .and_then(|fs| fs.get(fi))
                        .filter(|(_, m, _)| m.as_ref().is_some_and(|meta| meta.default.is_some()))
                    {
                        let value = self.eval_field_default(
                            fname,
                            target,
                            child_defs,
                            meta,
                            fields.range(),
                        )?;
                        args.extend([self.string_literal(fname), value]);
                        declared.push((fname.clone(), target.clone()));
                    } else {
                        return None;
                    }
                }
                let built = self.tagged_struct(Self::constructed_struct(args, declared), scope);
                return Some(library::union::pack(built, tag_idx, &ty.field("")));
            }
            let any_compatible = exact
                .iter()
                .any(|(tag_idx, shape)| variant_cost(*tag_idx, shape).is_some());
            if any_compatible {
                self.error(
                    fields.range(),
                    format!("Ambiguous braced constructor for {ty}: matches multiple variants"),
                );
            } else {
                self.error(
                    fields.range(),
                    format!("No variant of {ty} matches braced constructor"),
                );
            }
            return None;
        }

        // No exact match. If a literal discriminant uniquely identifies one variant, run
        // `braced_struct` on it to emit exact missing/unknown field diagnostics.
        let discriminant_only: Vec<(usize, &[(String, Ty)])> = valid_variants
            .iter()
            .copied()
            .filter(|(_, shape)| {
                shape.iter().any(|(_, t)| matches!(t, Ty::StringLiteral(_)))
                    && literal_fields_match(shape)
            })
            .collect();
        if discriminant_only.len() == 1 {
            let (tag_idx, shape) = discriminant_only[0];
            let struct_ty = Ty::Struct(shape.to_vec());
            let _ = self.braced_struct(
                fields,
                shape,
                &struct_ty,
                defaults.union_variant(tag_idx),
                inputs,
                scope,
                false,
            );
            return None;
        }

        // Check whether omitting a required discriminant field is the only reason no variant matched.
        let mut missing_discriminants: Vec<String> = Vec::new();
        for (tag_idx, shape) in &valid_variants {
            let v_defs = defaults.union_variant(*tag_idx);
            let all_supplied_exist = supplied
                .keys()
                .all(|k| shape.iter().any(|(fname, _)| fname.eq_ignore_ascii_case(k)));
            if !all_supplied_exist {
                continue;
            }
            let mut omitted_lits = Vec::new();
            let mut all_missing_are_lits = true;
            for (fi, (fname, fty)) in shape.iter().enumerate() {
                if !supplied.contains_key(&fname.to_ascii_lowercase()) {
                    if matches!(fty, Ty::StringLiteral(_)) {
                        omitted_lits.push(fname.clone());
                    } else if v_defs.has_field_default(fi) {
                        continue;
                    } else {
                        all_missing_are_lits = false;
                        break;
                    }
                }
            }
            if all_missing_are_lits && !omitted_lits.is_empty() {
                for name in omitted_lits {
                    if !missing_discriminants
                        .iter()
                        .any(|m| m.eq_ignore_ascii_case(&name))
                    {
                        missing_discriminants.push(name);
                    }
                }
            }
        }
        if !missing_discriminants.is_empty() {
            self.error(
                fields.range(),
                format!(
                    "Missing discriminant field {} in braced constructor for {ty}",
                    missing_discriminants.join(", ")
                ),
            );
        } else {
            self.error(
                fields.range(),
                format!("No variant of {ty} matches braced constructor"),
            );
        }
        None
    }

    // DataFusion's named_struct keeps physical types but drops extension
    // metadata on fields. Restore the checked schema when any field carries one.
    pub(super) fn constructed_struct(args: Vec<Expr>, fields: Vec<(String, Ty)>) -> Expr {
        let expr = core::named_struct(args);
        let struct_field = Ty::Struct(fields).field("");
        if types::has_extension(&struct_field) {
            library::structure::positional_field(expr, &struct_field)
        } else {
            expr
        }
    }

    fn structure(&mut self, structure: &ast::StructExpr, scope: Scope) -> Option<Expr> {
        let range = structure.syntax().text_range();
        if let Some(rest) = structure
            .syntax()
            .children()
            .find_map(ast::StructRest::cast)
        {
            self.error(
                rest.range(),
                "Open STRUCT<..., ...> bounds are only valid in SQL input parameters",
            );
            return None;
        }
        let (mut declared, struct_defaults) = if structure.lt().is_some() {
            let (fields, defs) = self
                .type_args
                .resolve_struct_expr_with_defaults(&self.aliases, structure)
                .map_err(|e| self.error(e.range, e.message))
                .ok()?;
            self.validate_struct_defaults(&Ty::Struct(fields.clone()), &defs);
            (fields, defs)
        } else {
            (Vec::new(), crate::aliases::StructDefaults::None)
        };
        if let Some(fields) = structure.braced_fields() {
            let target = structure.lt().map(|_| Ty::Struct(declared));
            let expected = target.as_ref().map(|t| Expected::new(t, &struct_defaults));
            return self.braced(&fields, expected, scope);
        }
        let field_defs = struct_defaults.struct_fields();
        let values: Vec<(Option<Expr>, String)> = structure
            .aliased_exprs()
            .enumerate()
            .map(|(index, aliased)| {
                let name = match aliased.alias().and_then(|alias| alias.name()) {
                    Some(name) => name.text().unwrap_or_default(),
                    None => aliased
                        .expr()
                        .map(|expr| inferred_name(&expr))
                        .unwrap_or_default(),
                };
                let expected = declared.get(index).map(|(_, ty)| {
                    let child_defs = field_defs
                        .and_then(|fs| fs.get(index))
                        .map_or(&NO_DEFAULTS, |(_, _, cd)| cd);
                    Expected::new(ty, child_defs)
                });
                (
                    aliased
                        .expr()
                        .and_then(|e| self.typed_child(&e, expected, scope)),
                    name,
                )
            })
            .collect();
        if !declared.is_empty() && declared.len() != values.len() {
            self.error(
                range,
                format!(
                    "STRUCT type has {} fields but constructor call has {} fields",
                    declared.len(),
                    values.len()
                ),
            );
            return None;
        }
        let mut args = Vec::new();
        for (index, (value, name)) in values.into_iter().enumerate() {
            let mut value = value?;
            let mut name = name;
            if name.is_empty() {
                name = format!("_field_{}", index + 1);
            }
            if let Some((declared_name, ty)) = declared.get_mut(index) {
                if declared_name.is_empty() {
                    declared_name.clone_from(&name);
                } else {
                    name.clone_from(declared_name);
                }
                let source = self.call_input(&value, None, scope)?.ty;
                if !Self::compatible_chart_fields(&source, ty) {
                    self.error(range, format!("Field {name} expects {ty}, got {source}"));
                    return None;
                }
                *ty = ty.join_intervals(&[&source]);
                value = self.coerce_to(value, ty, scope)?;
            }
            args.extend([self.string_literal(&name), value]);
        }
        Some(self.tagged_struct(Self::constructed_struct(args, declared), scope))
    }

    /// Renames anonymous `_field_N` fields of a tuple struct expression passed to a mark channel
    /// using each element's inferred column or field name, without altering explicitly declared
    /// struct field names or general SQL tuple semantics.
    pub(super) fn name_channel_tuple(
        &self,
        ast_node: &ast::Expr,
        channel: Option<&str>,
        planned: Expr,
    ) -> Expr {
        let ch = channel
            .or_else(|| crate::functions::kind::channel_function(&planned).map(|f| f.name))
            .unwrap_or("");
        let Some(ast::Expr::TupleExpr(tuple)) = unparen(lifting::channel_node(ast_node, ch)) else {
            return planned;
        };
        let raw_names: Vec<Option<String>> = tuple
            .exprs()
            .map(|elem| {
                let name = inferred_name(&elem);
                (!name.is_empty()).then_some(name)
            })
            .collect();
        let mut counts = std::collections::HashMap::<String, usize>::new();
        for name in raw_names.iter().flatten() {
            *counts.entry(name.to_ascii_lowercase()).or_insert(0) += 1;
        }
        let names: Vec<Option<String>> = raw_names
            .into_iter()
            .map(|name| name.filter(|n| counts.get(&n.to_ascii_lowercase()).copied() == Some(1)))
            .collect();
        if names.iter().all(Option::is_none) {
            return planned;
        }
        self.rewrite_tuple_struct_names(planned, &names)
    }

    fn rewrite_tuple_struct_names(&self, expr: Expr, names: &[Option<String>]) -> Expr {
        if crate::functions::kind::channel_function(&expr).is_some()
            || crate::functions::kind::marker(&expr).is_some()
        {
            if let Expr::ScalarFunction(mut call) = expr {
                if !call.args.is_empty() {
                    let inner = std::mem::replace(
                        &mut call.args[0],
                        Expr::Literal(ScalarValue::Null, None),
                    );
                    call.args[0] = self.rewrite_tuple_struct_names(inner, names);
                }
                return Expr::ScalarFunction(call);
            }
            return expr;
        }
        match expr {
            Expr::Cast(mut cast_expr) => {
                if let DataType::Struct(fields) = cast_expr.field.data_type() {
                    if fields.len() == names.len() {
                        let mut changed = false;
                        let renamed: Vec<Field> = fields
                            .iter()
                            .enumerate()
                            .map(|(i, field)| {
                                let anon = format!("_field_{}", i + 1);
                                if field.name() == &anon {
                                    if let Some(name) = &names[i] {
                                        changed = true;
                                        return field.as_ref().clone().with_name(name.clone());
                                    }
                                }
                                field.as_ref().clone()
                            })
                            .collect();
                        if changed {
                            cast_expr.field = cast_expr
                                .field
                                .as_ref()
                                .clone()
                                .with_data_type(DataType::Struct(renamed.into()))
                                .into();
                        }
                    }
                }
                let inner = *cast_expr.expr;
                cast_expr.expr = Box::new(self.rewrite_tuple_struct_names(inner, names));
                Expr::Cast(cast_expr)
            }
            Expr::ScalarFunction(mut call)
                if call.name() == "named_struct" && call.args.len() == 2 * names.len() =>
            {
                for (i, name) in names.iter().enumerate() {
                    let Some(name) = name else {
                        continue;
                    };
                    let anon = format!("_field_{}", i + 1);
                    let is_anon = matches!(
                        &call.args[2 * i],
                        Expr::Literal(
                            ScalarValue::Utf8(Some(existing))
                                | ScalarValue::Utf8View(Some(existing)),
                            _,
                        ) if existing == &anon
                    );
                    if is_anon {
                        call.args[2 * i] = self.string_literal(name);
                    }
                }
                Expr::ScalarFunction(call)
            }
            other => other,
        }
    }

    /// Resolves a forwarded selection-restyle `NOT AGGREGATE` parameter used directly on a mark
    /// channel (`opacity => opacity`) or wrapped in `COALESCE(opacity, fallback)`.
    fn resolve_restyle_channel_arg(
        &self,
        value: &ast::Expr,
    ) -> Option<(Expr, TextRange, Option<usize>)> {
        let mut inner = unparen(value.clone())?;
        // Unwrap an optional outer single-argument `value(...)` marker (e.g.
        // `opacity => value(COALESCE(opacity, 0.75))` on scatter `mark_symbol`).
        if let ast::Expr::CallExpr(call) = &inner {
            if let Some(names) = call.path().and_then(|p| p.names()) {
                if names.len() == 1 && names[0].eq_ignore_ascii_case("value") {
                    if let Some(list) = call.arg_list() {
                        let mut args = list.arguments();
                        if let (Some(ast::Argument::Arg(first)), None) = (args.next(), args.next())
                        {
                            if let Some(arg_expr) = first.expr() {
                                inner = unparen(arg_expr)?;
                            }
                        }
                    }
                }
            }
        }
        let lookup = |expr: &ast::Expr| -> Option<(Expr, TextRange, Option<usize>)> {
            let ast::Expr::PathExpr(path) = unparen(expr.clone())? else {
                return None;
            };
            let names = path.path()?.names()?;
            let [name] = names.as_slice() else {
                return None;
            };
            let (_, bound) = self
                .restyle_params
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(name))?;
            Some((
                bound.expr.clone(),
                bound.caller_range,
                bound.caller_instance,
            ))
        };
        if let Some(hit) = lookup(&inner) {
            return Some(hit);
        }
        if let ast::Expr::CallExpr(call) = inner {
            let names = call.path()?.names()?;
            if names.len() == 1 && names[0].eq_ignore_ascii_case("COALESCE") {
                let mut args = call.arg_list()?.arguments();
                let first = match args.next()? {
                    ast::Argument::Arg(a) => a.expr()?,
                    _ => return None,
                };
                let Some(ast::Argument::Arg(_)) = args.next() else {
                    return None;
                };
                if args.next().is_some() {
                    return None;
                }
                return lookup(&first);
            }
        }
        None
    }

    /// Resolves `detail => col` or `detail => [col1, col2]` on a built-in mark call into an
    /// internal `__detail_columns(...)` carrier holding real `Expr::Column` references plus
    /// `(external_field, optional_title)` metadata.
    fn resolve_mark_detail(&mut self, value: &ast::Expr, scope: Scope) -> Option<Expr> {
        let mut evidence = super::generic::Evidence::default();
        let (binding, _) = self.bind_group_columns_param(
            "detail",
            0,
            None,
            Some(&[]),
            Some(value),
            scope,
            &mut evidence,
            false,
            value.range(),
        )?;
        let super::script::table::Binding::GroupColumns { fields } = binding else {
            return None;
        };
        if fields.is_empty() {
            return Some(crate::library::null());
        }
        let entries = fields
            .into_iter()
            .filter_map(|field| {
                let super::script::table::GroupColumnSource::Direct(expr) = field.source else {
                    return None;
                };
                let title = field
                    .record
                    .and_then(|r| self.records.get(r))
                    .and_then(|r| r.title_value())
                    .and_then(|t| super::records::title_text(&t));
                Some((expr, field.name, title))
            })
            .collect();
        Some(crate::functions::kind::detail_columns_expr(entries))
    }

    /// The sort keys of an `ORDER BY` in `scope`.
    pub(crate) fn sort_keys(
        &mut self,
        order: &ast::OrderBy,
        scope: Scope,
    ) -> Option<Vec<SortExpr>> {
        let mut keys = Vec::new();
        for key in order.order_keys() {
            let e = key.expr()?;
            let (asc, nulls_first) = direction(&key);
            let values = if self.plural(&e) {
                self.selected_items(&e, scope)?
                    .into_iter()
                    .map(|item| item.expr)
                    .collect()
            } else {
                vec![self.expr(&e, scope)?]
            };
            for expr in values {
                self.check_key(&expr, scope, key.range(), "ORDER BY")?;
                keys.push(SortExpr::new(expr, asc, nulls_first));
            }
        }
        Some(keys)
    }

    fn having_filter(
        &mut self,
        having: library::Having,
        filter: Option<Expr>,
        scope: Scope,
        lod_having: bool,
        range: TextRange,
    ) -> Option<Expr> {
        use datafusion::functions_aggregate::min_max::{max_udaf, min_udaf};
        use datafusion::logical_expr::lit;

        let Some(groups) = scope.groups else {
            self.error(
                range,
                format!(
                    "{} does not support HAVING MAX, HAVING MIN, MAX_BY or MIN_BY",
                    scope.clause
                ),
            );
            return None;
        };
        let ty = self.type_of(&having.key, scope)?;
        self.check_key(&having.key, scope, range, "HAVING MIN/MAX")?;
        let key = having.key;
        // The partition window and its equality filter must see the same draw.
        let mut once = |value: Expr| {
            if !value.is_volatile() {
                return Some(value);
            }
            let Some(inputs) = scope.having_inputs.filter(|_| !scope.marked && !lod_having) else {
                self.error(range, format!("In {}, compute the volatile key or filter in a preceding |> EXTEND so each row uses one value", scope.clause));
                return None;
            };
            let qualifier = self.qualifiers.fresh("__having");
            inputs
                .borrow_mut()
                .push(value.alias_qualified(Some(qualifier.clone()), "value"));
            Some(Expr::Column(datafusion::common::Column::new(
                Some(qualifier),
                "value",
            )))
        };
        let key = once(key)?;
        let filter = match filter {
            Some(condition) => Some(once(condition)?),
            None => None,
        };
        let partition = if lod_having {
            vec![lifting::mark_window(super::lod::LOD_HAVING)]
        } else if scope.marked {
            vec![lifting::mark_window(lifting::HAVING)]
        } else {
            groups.to_vec()
        };
        let window = |arg, max| {
            let func = if max { max_udaf() } else { min_udaf() };
            let mut w =
                WindowFunction::new(WindowFunctionDefinition::AggregateUDF(func), vec![arg]);
            w.params.partition_by = partition.clone();
            w.params.window_frame = WindowFrame::new(None);
            w.params.filter = filter.clone().map(Box::new);
            Expr::from(w)
        };
        let winning = if ty.is_floating() {
            // A NaN anywhere in the eligible rows invalidates both extrema.
            // Adding zero gives both signs of zero the same Arrow comparison key.
            let key = cast(key, DataType::Float64) + lit(0.0_f64);
            let nan = datafusion::functions::expr_fn::isnan(key.clone());
            let clean = window(nan, true).eq(lit(false));
            clean.and(key.clone().eq(window(key, having.max)))
        } else {
            key.clone().eq(window(key, having.max))
        };
        Some(match filter {
            Some(condition) => condition.and(winning),
            None => winning,
        })
    }

    /// A call of the library through its function's forms, with its clauses and its `OVER`.
    /// Intercept `IF(condition, true_result, else_result)` so `true_result` and `else_result`
    /// see flow-narrowed scopes derived from `condition` and support origin-union re-unification.
    /// Returns `None` to fall back to ordinary call planning on unusual syntax/clauses or arity errors.
    fn try_if_expr(
        &mut self,
        call: &ast::CallExpr,
        function: &Function,
        expected: Option<Expected<'_>>,
        scope: Scope,
    ) -> Option<Option<Expr>> {
        if call.over_clause().is_some() {
            return None;
        }
        let list = call.arg_list()?;
        if list.star_arg().is_some()
            || list.distinct_kw().is_some()
            || list.null_treatment().is_some()
            || list.call_where().is_some()
            || list.order_by().is_some()
            || list.having_clause().is_some()
            || list.call_group_by().is_some()
            || list.call_limit().is_some()
        {
            return None;
        }
        let mut slots: [Option<ast::Expr>; 3] = [None, None, None];
        let mut pos = 0usize;
        if let Some(recv) = call.receiver() {
            if recv.amp().is_some() || recv.replacement_path().is_some() {
                return None;
            }
            slots[0] = Some(recv.expr()?);
            pos = 1;
        }
        for arg in list.arguments() {
            match arg {
                ast::Argument::Arg(a) if a.amp().is_none() && a.replacement_path().is_none() => {
                    if pos >= 3 || slots[pos].is_some() {
                        return None;
                    }
                    slots[pos] = Some(a.expr()?);
                    pos += 1;
                }
                ast::Argument::NamedArg(a) if a.amp().is_none() => {
                    let name = a.name_ref()?.text()?;
                    let idx = if name.eq_ignore_ascii_case("condition") {
                        0
                    } else if name.eq_ignore_ascii_case("true_result") {
                        1
                    } else if name.eq_ignore_ascii_case("else_result") {
                        2
                    } else {
                        return None;
                    };
                    if slots[idx].is_some() {
                        return None;
                    }
                    slots[idx] = Some(a.expr()?);
                }
                _ => return None,
            }
        }
        let [Some(cond_ast), Some(then_ast), Some(else_ast)] = slots else {
            return None;
        };
        let (t_narrow, f_narrow) = self.extract_narrowings(&cond_ast, scope);
        let expects_union_or_struct = matches!(
            expected,
            Some(exp)
                if matches!(exp.ty, Ty::Union(_) | Ty::StringLiteral(_))
                    || !exp.defaults.is_none()
        );
        if t_narrow.is_empty() && f_narrow.is_empty() && !expects_union_or_struct {
            return None;
        }
        Some(self.plan_if_narrowed(
            call, function, cond_ast, then_ast, else_ast, t_narrow, f_narrow, expected, scope,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    fn plan_if_narrowed(
        &mut self,
        call: &ast::CallExpr,
        function: &Function,
        cond_ast: ast::Expr,
        then_ast: ast::Expr,
        else_ast: ast::Expr,
        t_narrow: super::narrow::Narrowings,
        f_narrow: super::narrow::Narrowings,
        expected: Option<Expected<'_>>,
        scope: Scope,
    ) -> Option<Expr> {
        let range = call.syntax().text_range();
        let cond_range = cond_ast.syntax().text_range();
        let cond = self.expr(&cond_ast, scope)?;
        let cond = self.boolean(cond, cond_range, "IF condition", scope)?;
        let then_narrow = match scope.narrowings {
            Some(cur) => super::narrow::Narrowings::intersect(cur, &t_narrow),
            None => t_narrow,
        };
        let else_narrow = match scope.narrowings {
            Some(cur) => super::narrow::Narrowings::intersect(cur, &f_narrow),
            None => f_narrow,
        };
        let then_scope = Scope {
            narrowings: (!then_narrow.is_empty()).then_some(&then_narrow),
            ..scope
        };
        let else_scope = Scope {
            narrowings: (!else_narrow.is_empty()).then_some(&else_narrow),
            ..scope
        };
        let mut origin_candidates = Vec::new();
        if let Some(eff) = self.effective_narrowings(then_scope) {
            if let Some(orig) = super::narrow::branch_origin_shape(&then_ast, &eff) {
                origin_candidates.push(orig);
            }
        }
        if let Some(eff) = self.effective_narrowings(else_scope) {
            if let Some(orig) = super::narrow::branch_origin_shape(&else_ast, &eff) {
                origin_candidates.push(orig);
            }
        }
        let then_val = self.typed_child(&then_ast, expected, then_scope)?;
        let else_val = self.typed_child(&else_ast, expected, else_scope)?;
        let (mut values, ty) = self.unify_branch_results(
            vec![then_val, else_val],
            expected.map(|e| e.ty),
            &origin_candidates,
            range,
            "The results of IF",
            scope,
        )?;
        let else_val = values.pop().expect("else value");
        let then_val = values.pop().expect("then value");
        self.model.calls.push(CallForm {
            range,
            index: Some(0),
            form: function.signatures()[0].text.clone().into(),
        });
        use datafusion::logical_expr::{case, lit, when};
        if ty == Ty::Bool {
            return case(cond)
                .when(lit(true), then_val)
                .otherwise(else_val)
                .ok();
        }
        let value = when(cond, then_val).otherwise(else_val).ok()?;
        Some(match scope.schema {
            Some(schema) => library::conditional::preserve_case_field(value, &ty, schema),
            None => value,
        })
    }

    fn call(&mut self, call: &ast::CallExpr, scope: Scope) -> Option<Expr> {
        self.call_typed(call, None, scope)
    }

    fn call_typed(
        &mut self,
        call: &ast::CallExpr,
        expected: Option<Expected<'_>>,
        scope: Scope,
    ) -> Option<Expr> {
        let range = call.syntax().text_range();
        let path = call.path()?;
        let refs: Vec<ast::NameRef> = path.name_refs().collect();
        let names = path.names()?;
        let library = self.library;
        let path_range = path.syntax().text_range();
        // A constructor of a chart's option, by the name that the parameter of its argument gives
        // it, before a temporary function and the library's functions. Standard-module tools
        // (`avenger.tools`: `tooltip`, `navigate`, `select`) are not resolved contextually without
        // an `IMPORT MODULE`.
        let argument = context::argument_with(library, call.syntax(), &|call_names| {
            let builtin = self.imported_builtin(call_names)?;
            library.constructor(builtin.name)
        });
        let contextual = match names.as_slice() {
            [name] => (argument.as_ref())
                .and_then(|argument| context::contextual(library, argument, name))
                .filter(|called| {
                    called.fills.as_ref().is_none_or(|fills| {
                        library::standard::builtin_module(&fills.builds.constructor).is_none()
                    })
                }),
            _ => None,
        };
        // In an argument of a function outside the library, a function of the script hides a
        // channel function of its name.
        let outside =
            (argument.as_ref()).is_some_and(|argument| library.is_outside(argument.owner.function));
        // A temporary function, or a function of a module.
        if contextual.is_none() || outside {
            let Ok(function) = self.scope_function(&names, path_range) else {
                return None;
            };
            if let Some(function) = function {
                return self.call_temp(function, call, scope, path_range);
            }
        }
        // A call of a component or tool in scope: of the script, or of a module by its path or
        // by a name that an import binds. The call goes to its instance whatever the instances
        // are, so an id that names an instance of another component reports the clash. A call of
        // an instance by its path also goes there when the component is not in scope, as above its
        // definition, which the call reports.
        let instance_path = |instance: &super::component::Instance| {
            instance.path.len() == names.len()
                && (instance.path.iter().zip(&names)).all(|(a, b)| a.eq_ignore_ascii_case(b))
        };
        let component = matches!(
            self.in_scope(&self.components, &names),
            super::script::Found::One(_)
        ) || self.instances.iter().any(instance_path);
        if names.len() > 1 && component {
            if self.tooltip_ctx.is_some() {
                return self.inline_tooltip_component(&names, call, scope);
            }
            return self.component_call(&names.join("."), call, scope);
        }
        // A Rust-implemented tool (`avenger.tools`) or widget control (`avenger.controls`) that
        // was imported into the current scope.
        let imported_builtin = if contextual.is_none() && !component {
            match self.scope_builtin(&names, path_range) {
                Ok(found) => found,
                Err(()) => return None,
            }
        } else {
            None
        };
        // The constructor of a place, an imported standard-module built-in, or a global library
        // function.
        let constructed: Function;
        let (safe, name_range, function, fills, builtin_used) = if let Some(builtin) =
            imported_builtin
        {
            if self.tooltip_ctx.is_some() && super::tooltip::is_forbidden_in_tooltip(builtin.name) {
                self.error(
                    range,
                    format!(
                        "`{}` cannot be used inside a tooltip content expression",
                        names.join(".")
                    ),
                );
                return None;
            }
            if builtin.is_widget() {
                let module: Vec<String> = builtin.module.iter().map(|s| (*s).to_string()).collect();
                let function = library.standard_builtin(&module, builtin.name)?;
                (false, path_range, function, None, Some(builtin))
            } else {
                let display = names.join(".");
                match (argument.as_ref())
                    .and_then(|argument| context::contextual(library, argument, builtin.name))
                {
                    Some(called) => {
                        let fills = called.fills.expect("a constructor fills a place");
                        if fills.builds.array != fills.element {
                            let param = &argument.as_ref().expect("an argument").param.name;
                            let message = match fills.builds.array {
                                true => format!(
                                    "`{param}` takes an array of its elements, as `{param} => [{display}(...)]`"
                                ),
                                false => format!(
                                    "`{param}` takes one `{display}(...)`, not an array of them"
                                ),
                            };
                            self.error(range, message);
                            return None;
                        }
                        self.model.constructors.push(model::ConstructorUse {
                            range: path_range,
                            constructor: fills.builds.constructor.clone(),
                            place: fills.describe(),
                        });
                        constructed = called.function.clone();
                        (false, path_range, &constructed, Some(fills), Some(builtin))
                    }
                    None => {
                        if self.in_tools_array_element(call) {
                            if let Some(ctor) = library.constructor(builtin.name) {
                                constructed = ctor.clone();
                                (false, path_range, &constructed, None, Some(builtin))
                            } else {
                                self.error(
                                    range,
                                    format!("`{display}(...)` is not a valid plot tool"),
                                );
                                return None;
                            }
                        } else if let Some(message) = (argument.as_ref()).and_then(|argument| {
                            self.misplaced_builtin_tool(argument, call, builtin.name)
                        }) {
                            self.error(range, message);
                            return None;
                        } else {
                            self.report(
                                range,
                                format!(
                                    "`{display}(...)` is a plot tool, so it only goes in `tools => [...]`"
                                ),
                            )
                            .help(format!("pass it in `tools => [{display}(...)]`"));
                            return None;
                        }
                    }
                }
            }
        } else {
            let (safe, name, name_range) = match names.as_slice() {
                [name] => (false, name.clone(), refs[0].syntax().text_range()),
                [safe, name] if safe.eq_ignore_ascii_case("SAFE") => {
                    (true, name.clone(), refs[1].syntax().text_range())
                }
                [prefix, item] => {
                    if let Some((module, _)) = library.unique_module_export(Some(prefix), item) {
                        self.report_unimported_module(call, path_range, &names.join("."), module);
                        return None;
                    }
                    let message = self.function_not_found(&names.join("."));
                    if call.receiver().is_none()
                        && library.get(item).is_some_and(|f| f.chainable(None))
                        && (scope.columns.iter().any(|c| c.named(prefix))
                            || scope
                                .vars
                                .iter()
                                .any(|v| v.name.eq_ignore_ascii_case(prefix)))
                    {
                        self.report(path_range, message)
                            .help(format!("put parentheses around the input of a chained call, as in ({}).{}(...)", refs[0].syntax(), refs[1].syntax()));
                        return None;
                    }
                    self.hidden_error(path_range, message, &names, Item::Function);
                    return None;
                }
                _ => {
                    let message = self.function_not_found(&names.join("."));
                    self.hidden_error(path_range, message, &names, Item::Function);
                    return None;
                }
            };
            let (function, fills) = match contextual {
                Some(called) => {
                    let fills = called.fills.expect("a constructor fills a place");
                    if fills.builds.array != fills.element {
                        let param = &argument.as_ref().expect("an argument").param.name;
                        let message = match fills.builds.array {
                            true => format!(
                                "`{param}` takes an array of its elements, as `{param} => [{name}(...)]`"
                            ),
                            false => format!(
                                "`{param}` takes one `{name}(...)`, not an array of them"
                            ),
                        };
                        self.error(range, message);
                        return None;
                    }
                    self.model.constructors.push(model::ConstructorUse {
                        range: name_range,
                        constructor: fills.builds.constructor.clone(),
                        place: fills.describe(),
                    });
                    let mut renamed = called.function.clone();
                    renamed.name = called.name.clone();
                    constructed = renamed;
                    (&constructed, Some(fills))
                }
                None => {
                    // Component and tool calls inside `tools => [...]` or `controls => [...]` are
                    // checked by the host argument handler rather than `misplaced` (which only
                    // knows built-in constructor functions).
                    let in_host_array =
                        super::component::in_host_array(call, library::avenger::TOOLS, library)
                            || self.in_tools_array_element(call)
                            || super::component::in_host_array(
                                call,
                                library::avenger::CONTROLS,
                                library,
                            );
                    if !(in_host_array && self.is_component_call(call))
                        && library::standard::builtin_module(&name).is_none()
                    {
                        if let Some(message) = (argument.as_ref())
                            .and_then(|argument| self.misplaced(argument, call, &name))
                        {
                            self.error(range, message);
                            return None;
                        }
                    }
                    match library.get(&name) {
                        Some(function) => {
                            if self.tooltip_ctx.is_some()
                                && super::tooltip::is_forbidden_in_tooltip(&function.name)
                            {
                                self.error(
                                    range,
                                    format!(
                                        "`{}` cannot be used inside a tooltip content expression",
                                        function.name
                                    ),
                                );
                                return None;
                            }
                            (function, None)
                        }
                        None if component => {
                            if self.tooltip_ctx.is_some() {
                                return self.inline_tooltip_component(&names, call, scope);
                            }
                            return self.component_call(&name, call, scope);
                        }
                        None => {
                            if let Some((module, canonical)) =
                                library.unique_module_export(None, &name)
                            {
                                self.report_unimported_item(
                                    call, name_range, &name, module, canonical,
                                );
                                return None;
                            }
                            // An unknown outer function should not hide an earlier
                            // error in its input. Only visit it on this failure path.
                            if let Some(receiver) = call.receiver() {
                                self.child(receiver.expr(), scope)?;
                            }
                            let places = library.constructor_places(&name);
                            let channel = avenger_chart::functions::channel_function(&name);
                            let message = match places.is_empty() {
                                true => self.function_not_found(&name),
                                false if channel.is_some() => format!(
                                    "`{name}(...)` sets the channel `{name}` of a mark, so only the \
                                     value of that channel holds it, as {}",
                                    places.join(" or ")
                                ),
                                false => format!(
                                    "`{name}(...)` builds an option of a chart, so only a chart \
                                     function's options hold it, as {}",
                                    places.join(" or ")
                                ),
                            };
                            if places.is_empty() && name.eq_ignore_ascii_case("text_field") {
                                self.report(name_range, message).help(
                                    "`text_field` is internal to the standard library. Use `avenger.controls.text_input`.",
                                );
                                return None;
                            }
                            self.hidden_error(name_range, message, &names, Item::Function);
                            return None;
                        }
                    }
                }
            };
            (safe, name_range, function, fills, None)
        };
        if let Some(builtin) = builtin_used {
            self.use_name(name_range, self.builtin_definition(builtin));
        } else {
            self.use_name(
                name_range,
                Definition::Function {
                    name: function.name.clone(),
                    role: function.role(),
                    definition: None,
                    description: None,
                    mark_window: None,
                    mark_title: None,
                    item: None,
                },
            );
        }
        let lambda = call.arg_list().and_then(|list| {
            list.arguments().find_map(|arg| {
                if let ast::Argument::LambdaArg(arg) = arg {
                    Some(arg)
                } else {
                    None
                }
            })
        });
        let custom_lambda = matches!(
            function.name.as_str(),
            "ARRAY_ZIP" | "ARRAY_REDUCE" | "STREAM_REDUCE" | "APPLY"
        );
        if let Some(arg) = &lambda {
            if function.name == "ARRAY_SORT" {
                self.error(
                    arg.range(),
                    "Use ARRAY_SORT(xs AS x ORDER BY x) instead of a comparator lambda",
                );
                return None;
            }
            if !custom_lambda && !function.forms.iter().any(|form| form.lambda().is_some()) {
                self.unexpected_lambda(arg);
                return None;
            }
        }
        if call.receiver().is_some() && !function.chainable(None) {
            self.report(
                path_range,
                format!("{} does not support chained calls", function.name),
            )
            .help(format!("use the ordinary {}(...) syntax", function.name));
            return None;
        }
        if function.name == "IF" {
            if let Some(res) = self.try_if_expr(call, function, expected, scope) {
                return res;
            }
        }
        if function.name == "REPLACE_FIELDS" {
            if safe {
                let prefix = TextRange::new(path_range.start(), name_range.start());
                self.report(prefix, "SAFE. doesn't apply to REPLACE_FIELDS")
                    .help("guard a nullable parent with IF(s.b IS NULL, s, REPLACE_FIELDS(s, 'y' AS b.d))");
                return None;
            }
            return self.replace_fields(call, scope);
        }
        if function.name == "lump" {
            return self.lump(call, scope, range);
        }
        if function.name == "AGG" {
            if safe {
                let prefix = TextRange::new(path_range.start(), name_range.start());
                self.error(prefix, "SAFE. is not supported on AGG");
                return None;
            }
            return self.eval_measure_call(call, scope, range);
        }
        if function.name == "rasterize" {
            if safe {
                let prefix = TextRange::new(path_range.start(), name_range.start());
                self.error(prefix, "SAFE. is not supported on rasterize");
                return None;
            }
            return self.rasterize(call, scope, range);
        }
        if function.name == "geo_rasterize" {
            if safe {
                let prefix = TextRange::new(path_range.start(), name_range.start());
                self.error(prefix, "SAFE. is not supported on geo_rasterize");
                return None;
            }
            return self.geo_rasterize(call, scope, range);
        }
        if function.name == "STREAM_CHANGES" {
            self.report(
                range,
                "STREAM_CHANGES produces a stream, not a scalar value",
            )
            .help("use STREAM_CHANGES(...) inside STREAM_NEW(...), STREAM_REDUCE(...), STREAM_MERGE(...), STREAM_DEBOUNCE(...), CREATE STREAM ... AS (...), or an IN stream argument");
            return None;
        }
        if function.name == "STREAM_DEBOUNCE" {
            self.report(
                range,
                "STREAM_DEBOUNCE produces a stream, not a scalar value",
            )
            .help("use STREAM_DEBOUNCE(...) inside STREAM_NEW(...), STREAM_REDUCE(...), STREAM_MERGE(...), CREATE STREAM ... AS (...), or an IN stream argument");
            return None;
        }
        if function.name == "ARGUMENT_TITLE" {
            self.model.calls.push(CallForm {
                range,
                index: Some(0),
                form: function.signatures()[0].text.clone().into(),
            });
            return self.argument_title(call);
        }
        if matches!(function.name.as_str(), "plot_tools" | "layer_tools") {
            self.error(
                range,
                format!(
                    "`{}(...)` can only be used in `tools => ...` of a mark, `layer`, or component",
                    function.name
                ),
            );
            return None;
        }
        if function.name == "selected" {
            return self.selected_call(call, scope, range);
        }
        if function.kind == library::FunctionKind::Table {
            self.error(
                range,
                format!("Table-valued function {} goes in FROM", function.name),
            );
            return None;
        }
        let (fname, clauses) = (&function.name, function.clauses);
        let concat_arrays = fname == "ARRAY_CONCAT_AGG";
        if !self.mr_call_allowed(fname, call, scope, safe) {
            return None;
        }
        let list = call.arg_list();
        let over = call.over_clause();
        let aggregate = matches!(function.kind, library::FunctionKind::Aggregate);
        let window = over.is_some() || matches!(function.kind, library::FunctionKind::Window);
        // In the `keep` of a lump, a window runs over the categories, so its arguments and its
        // keys read the aggregates of each category's rows.
        // A window in a mark's channel reads the aggregates of the call's keys too.
        let defaulted = scope.marked && over.is_none() && function.default_window.is_some();
        let window_scope = match (self.categories.is_some() || (scope.marked && scope.aggregates))
            && (over.is_some() || defaulted)
        {
            true => scope.arguments().aggregates(),
            false => scope.arguments(),
        };
        // A mark in an item of a pipe `AGGREGATE` takes aggregates in its channels, which the
        // operator plans as a branch.
        let marked = function.family == library::Family::Mark
            && scope.aggregates
            && scope.clause == AGGREGATE_ITEMS
            && over.is_none();
        let arg_scope = match (aggregate || window, over.is_some()) {
            _ if marked => Scope {
                clause: MARK_CHANNEL,
                aggregates: true,
                windows: true,
                marked: true,
                ..scope
            },
            (true, true) => window_scope,
            (true, false) if defaulted => window_scope,
            (true, false) => scope.arguments(),
            (false, _) => scope,
        };
        if let (true, Some(list)) = (aggregate || window, &list) {
            if let Some(receiver) = call.receiver() {
                self.place(receiver.range(), PlaceKind::Argument, &arg_scope, None);
            }
            self.place(
                list.syntax().text_range(),
                PlaceKind::Argument,
                &arg_scope,
                None,
            );
        }
        let star = list.as_ref().is_some_and(|list| list.star_arg().is_some());
        let distinct = list
            .as_ref()
            .is_some_and(|list| list.distinct_kw().is_some());
        let mut ok = true;
        if distinct && !clauses.distinct {
            self.error(range, format!("{fname} does not support DISTINCT"));
            ok = false;
        }
        let null_treatment = list
            .as_ref()
            .and_then(|list| list.null_treatment())
            .map(|nulls| match nulls.ignore_kw() {
                Some(_) => NullTreatment::IgnoreNulls,
                None => NullTreatment::RespectNulls,
            });
        if function.kind == library::FunctionKind::Aggregate
            && self.mr_frame().is_some_and(|frame| {
                frame.stream && frame.clause == super::match_recognize::Clause::Measures
            })
            && (distinct
                || null_treatment.is_some()
                || list.as_ref().is_some_and(|list| {
                    list.call_where().is_some()
                        || list.order_by().is_some()
                        || list.having_clause().is_some()
                        || list.call_group_by().is_some()
                        || list.call_limit().is_some()
                }))
        {
            self.error(
                range,
                "Use FIRST, LAST, COUNT, COUNTIF, MIN, MAX, SUM or AVG without modifiers in stream measures.",
            );
            return None;
        }
        if null_treatment.is_some() && !clauses.null_treatment {
            self.error(
                range,
                format!("IGNORE NULLS and RESPECT NULLS are not supported on {fname}"),
            );
            ok = false;
        }
        if let Some(list) = &list {
            match &over {
                // The order of a window is in its `OVER`, and a frame takes no limit and no
                // `HAVING`.
                Some(_) => {
                    if let Some(order) = list.order_by() {
                        self.report(
                            order.range(),
                            "ORDER BY in arguments is not supported on analytic functions",
                        )
                        .help("write the order in the window, as `OVER (ORDER BY ...)`");
                        ok = false;
                    }
                    if let Some(limit) = list.call_limit() {
                        self.error(
                            limit.range(),
                            "LIMIT in arguments is not supported on analytic functions",
                        );
                        ok = false;
                    }
                    if let Some(having) = list.having_clause() {
                        self.error(
                            having.syntax().text_range(),
                            "HAVING modifier is not supported on analytic functions",
                        );
                        ok = false;
                    }
                    if let Some(gb) = list.call_group_by() {
                        self.error(
                            gb.syntax().text_range(),
                            "GROUP BY in arguments cannot be combined with an OVER clause",
                        );
                        ok = false;
                    }
                }
                None => {
                    if list.order_by().is_some() && !clauses.order_by {
                        self.error(
                            range,
                            format!("{fname} does not support ORDER BY in arguments"),
                        );
                        ok = false;
                    }
                    if list.having_clause().is_some() && !clauses.having {
                        self.error(
                            range,
                            format!("{fname} does not support HAVING MAX or HAVING MIN"),
                        );
                        ok = false;
                    }
                    if let Some(gb) = list.call_group_by() {
                        if !clauses.group_by {
                            let message = match function.kind {
                                library::FunctionKind::Scalar => {
                                    "GROUP BY in arguments is not supported on scalar functions"
                                        .to_string()
                                }
                                library::FunctionKind::Aggregate => {
                                    format!("{fname} does not support GROUP BY in arguments")
                                }
                                library::FunctionKind::Window | library::FunctionKind::Table => {
                                    "GROUP BY in arguments is not supported for non-aggregate function calls"
                                        .to_string()
                                }
                            };
                            self.error(gb.syntax().text_range(), message);
                            ok = false;
                        } else if !self.match_recognize.is_empty() {
                            self.error(
                                gb.syntax().text_range(),
                                "GROUP BY in arguments is not supported in MATCH_RECOGNIZE",
                            );
                            ok = false;
                        }
                    }
                    if list.call_limit().is_some() && !clauses.limit {
                        self.error(
                            range,
                            if function.kind == library::FunctionKind::Scalar {
                                format!("{fname} does not support LIMIT in arguments")
                            } else {
                                format!(
                                    "Aggregate function {fname} does not support LIMIT in arguments"
                                )
                            },
                        );
                        ok = false;
                    }
                }
            }
            if let (Some(condition), false) = (list.call_where(), clauses.where_modifier) {
                let message = match function.kind {
                    library::FunctionKind::Scalar => {
                        "WHERE in arguments is not supported on scalar functions".to_string()
                    }
                    library::FunctionKind::Aggregate => {
                        format!("{fname} Function does not support WHERE modifier")
                    }
                    library::FunctionKind::Window | library::FunctionKind::Table => {
                        "WHERE modifier is not supported for non-aggregate function calls"
                            .to_string()
                    }
                };
                self.error(condition.syntax().text_range(), message);
                ok = false;
            }
        }
        // The `WHERE` modifier, a condition on the rows of the input, which calls no aggregate and
        // no window.
        let condition = (list.as_ref().and_then(|list| list.call_where()))
            .filter(|_| clauses.where_modifier)
            .map(|condition| {
                let where_scope = Scope {
                    clause: WHERE_MODIFIER,
                    aggregates: false,
                    windows: false,
                    marked: false,
                    ..scope
                };
                let expr = condition.expr()?;
                self.condition(&expr, where_scope, WHERE_MODIFIER)
            });
        // `HAVING MAX x` or `HAVING MIN x`, and `LIMIT n`.
        let having = (list.as_ref().and_then(|list| list.having_clause())).map(|having| {
            let value = having
                .expr()
                .and_then(|expr| self.expr(&expr, scope.arguments()));
            (having.max_kw().is_some(), value)
        });
        let limit = (list.as_ref().and_then(|list| list.call_limit()))
            .map(|limit| limit.expr().and_then(|expr| self.constant(&expr)));
        match (clauses.over, &over) {
            (Over::Forbidden, Some(over)) => {
                self.error(
                    over.syntax().text_range(),
                    format!("{fname} does not support an OVER clause"),
                );
                ok = false;
            }
            (Over::Required { .. }, None)
                if !(scope.marked && function.default_window.is_some()) =>
            {
                self.error(
                    range,
                    format!("Analytic function {fname} cannot be called without an OVER clause"),
                );
                ok = false;
            }
            _ => {}
        }
        if matches!(
            fname.as_str(),
            "GENERATE_DATE_ARRAY" | "GENERATE_TIMESTAMP_ARRAY"
        ) {
            if !ok {
                return None;
            }
            return self.generate_temporal(call, function, safe, arg_scope);
        }
        if matches!(
            fname.as_str(),
            "DATE_BUCKET" | "DATETIME_BUCKET" | "TIMESTAMP_BUCKET"
        ) {
            if !ok {
                return None;
            }
            return self.temporal_bucket(call, function, safe, arg_scope);
        }
        if fname == "ARRAY_SORT" {
            if !ok {
                return None;
            }
            return self.array_sort(call, function, safe, arg_scope);
        }
        if custom_lambda
            || lambda.is_some()
            || (!function.forms.is_empty() && function.forms.iter().all(|f| f.lambda().is_some()))
        {
            if star {
                self.error(range, format!("{fname} takes no `*`"));
                return None;
            }
            if !ok {
                return None;
            }
            if function.name == "APPLY" {
                return self.apply_lambda(call, safe, scope);
            }
            if function.name == "ARRAY_ZIP" {
                return self.array_zip(call, function, safe, scope);
            }
            if function.name == "ARRAY_REDUCE" {
                return self.array_reduce(call, function, safe, scope);
            }
            if function.name == "STREAM_REDUCE" {
                return self.stream_reduce(call, safe, expected, scope);
            }
            return self.array_lambda(call, function, safe, scope);
        }
        // The arguments, each by the kind of its parameter.
        let mut args = Vec::new();
        let mut ranges = Vec::new();
        // The range of each argument of `args` that is a string literal.
        let mut strings = Vec::new();
        // The channel values of a mark, as the user wrote them, and the count of its positional
        // arguments so far, which name their channels in the order of the form.
        let mut written = Vec::new();
        let mut positional = 0;
        // The count of the positional arguments before each, which names their parameters.
        let mut before = 0;
        // The string literals of the arguments that take Typst markup, and whether a `syntax`
        // argument of a constructor, such as that of `title(...)`, reads them as plain text.
        let mut markup = Vec::new();
        let mut plain = false;
        // The literal format patterns of the arguments of a chart's function, which take the
        // check of a chart's patterns, and the value that they format: the type of a text mark's
        // `text` or of a widget's column, or the name of a tooltip's `column`.
        let mut patterns = Vec::new();
        let mut text_type = None;
        let mut column = None;
        let editor_scope: Option<(avenger_chart::proto::Scope, Option<String>)> = None;
        // Tools and controls attached to a mark or a layer.
        let is_layer = function.family == library::Family::Composition && function.name == "layer";
        let is_plot_host = function.family == library::Family::Mark || is_layer;
        let mut attached: Vec<(Expr, TextRange)> = Vec::new();
        let mut controls_printed: Option<super::print::PrintedControls> = None;
        let mut tools_printed: Option<super::print::PrintedTools> = None;
        let mut seen_tools = false;
        let mut seen_controls = false;
        let mut has_detail = false;
        let mut layer_positional = 0usize;
        let mut pending_tooltips: Vec<(ast::CallExpr, TextRange)> = Vec::new();
        let mut pending_tools_arg: Option<(Option<String>, TextRange, TextRange, Vec<Expr>)> = None;
        let mut forwarded_selects: Vec<super::component::ForwardedSelect> = Vec::new();
        let mut forwarded_restyles: Vec<(TextRange, Option<usize>)> = Vec::new();
        let mut tooltip_extras: Vec<String> = Vec::new();
        let single_call_name = |expr: &ast::Expr| -> Option<String> {
            let ast::Expr::CallExpr(call) = expr else {
                return None;
            };
            let names = call.path()?.names()?;
            let [name] = names.as_slice() else {
                return None;
            };
            Some(name.clone())
        };
        let call_names = |expr: &ast::Expr| -> Option<Vec<String>> {
            let ast::Expr::CallExpr(call) = expr else {
                return None;
            };
            call.path()?.names()
        };
        let widget_call_name = |pass: &Self, expr: &ast::Expr| -> Option<String> {
            let names = call_names(expr)?;
            pass.imported_builtin(&names)
                .filter(|builtin| builtin.is_widget())
                .map(|_| names.join("."))
        };
        let chart_call_name = |expr: &ast::Expr| -> Option<String> {
            let name = single_call_name(expr)?;
            library
                .get(&name)
                .filter(|called| {
                    matches!(
                        called.family,
                        library::Family::Mark | library::Family::Composition
                    )
                })
                .map(|called| called.name.clone())
        };
        let tool_constructor_name = |pass: &Self, expr: &ast::Expr| -> Option<String> {
            let names = call_names(expr)?;
            pass.imported_builtin(&names)
                .filter(|builtin| builtin.is_tool())
                .map(|_| names.join("."))
        };
        let call_group_by = list.as_ref().and_then(|list| list.call_group_by());
        let bit_aggregate = matches!(fname.as_str(), "BIT_AND" | "BIT_OR" | "BIT_XOR");
        let (mut mark_panel_names, mut mark_panel_exprs, mut mark_panel_cols) = self
            .lod_frame
            .as_ref()
            .filter(|_| marked)
            .map(|f| {
                (
                    f.outer_group_names.clone(),
                    f.outer_group_exprs.clone(),
                    f.outer_group_cols.clone(),
                )
            })
            .unwrap_or_default();
        let mut mark_outer_grain: Option<(
            super::lod::ResolvedGrain,
            super::lod::LodSpec,
            TextRange,
        )> = None;
        if marked && ok {
            if let Some(gb) = &call_group_by {
                if scope.groups.is_none() {
                    self.error(
                        gb.syntax().text_range(),
                        "Inline GROUP BY in aggregate calls cannot be combined with GROUPING SETS, ROLLUP, or CUBE",
                    );
                    ok = false;
                } else if !self.check_lod_allowed(gb.syntax().text_range(), scope) {
                    ok = false;
                } else {
                    let outer_names = mark_panel_names.clone();
                    let outer_exprs = mark_panel_exprs.clone();
                    let outer_cols = mark_panel_cols.clone();
                    let mark_lod_scope = Scope {
                        marked: false,
                        ..scope
                    };
                    match self.parse_lod_spec(gb, mark_lod_scope).and_then(|spec| {
                        let grain = self.resolve_spec_against(&spec, &outer_names, &outer_exprs)?;
                        Some((grain, spec))
                    }) {
                        Some((grain, spec)) => {
                            if let super::lod::ResolvedGrain::Coarser(ref indices) = grain {
                                mark_panel_names =
                                    indices.iter().map(|&i| outer_names[i].clone()).collect();
                                mark_panel_exprs =
                                    indices.iter().map(|&i| outer_exprs[i].clone()).collect();
                                mark_panel_cols =
                                    indices.iter().map(|&i| outer_cols[i].clone()).collect();
                            }
                            mark_outer_grain = Some((grain, spec, gb.syntax().text_range()));
                        }
                        None => ok = false,
                    }
                }
            }
        }
        let arg_scope = Scope {
            groups: if marked && scope.groups.is_some() && mark_outer_grain.is_some() {
                Some(mark_panel_exprs.as_slice())
            } else {
                arg_scope.groups
            },
            ..arg_scope
        };
        let saved_mark_lods = marked.then(|| {
            self.begin_mark_lod_with(
                mark_panel_names.clone(),
                mark_panel_exprs.clone(),
                mark_panel_cols,
            )
        });
        for (position, argument) in list.iter().flat_map(|list| list.arguments()).enumerate() {
            // An error of a target is at the target, without its marker.
            let arg_range = match &argument {
                ast::Argument::Arg(arg) if arg.amp().is_some() => (arg.expr())
                    .map_or(argument.syntax().text_range(), |expr| {
                        expr.syntax().text_range()
                    }),
                _ => argument.syntax().text_range(),
            };
            let (named, value, marker) = match &argument {
                ast::Argument::Arg(arg) => (None, arg.expr(), arg.amp()),
                ast::Argument::NamedArg(arg) => (
                    arg.name_ref().and_then(|name| name.text()),
                    arg.expr(),
                    arg.amp(),
                ),
                ast::Argument::LambdaArg(arg) => {
                    self.unexpected_lambda(arg);
                    ok = false;
                    continue;
                }
                ast::Argument::TableArg(_) | ast::Argument::NamedTableArg(_) => {
                    self.error(
                        argument.syntax().text_range(),
                        format!("{fname} takes no TABLE argument"),
                    );
                    ok = false;
                    continue;
                }
            };
            let param = match &named {
                Some(name) => Some(name.clone()),
                None => {
                    before += 1;
                    function.positional_param(before - 1)
                }
            };
            let Some(value) = value else {
                ok = false;
                continue;
            };
            let takes = param
                .as_deref()
                .and_then(|param| function.param_named(param));
            if takes.is_some_and(|param| param.takes.markup) {
                markup.extend(string_literals(&value));
            }
            if takes.is_some_and(|param| param.takes.regex) {
                self.model.regexes.extend(string_literals(&value));
            }
            if takes.is_some_and(|param| param.takes.format_pattern) {
                self.model.formats.extend(string_literals(&value));
                if function.family != library::Family::GoogleSql {
                    if let Some(pattern) = literal_string(&value) {
                        patterns.push((value.syntax().text_range(), pattern));
                    }
                }
            }
            let param_is = |name: &str| {
                param
                    .as_deref()
                    .is_some_and(|p| p.eq_ignore_ascii_case(name))
            };
            if param_is("column") {
                column = literal_string(&value);
            }
            let formatted = param_is("text");
            let syntax = named
                .as_deref()
                .is_some_and(|name| name.eq_ignore_ascii_case(library::TEXT_SYNTAX.param));
            if syntax && function.family == library::Family::Constructor {
                plain = !is_typst_syntax(&value);
            }
            // A name that no parameter of a chart function has, before its value, which would
            // resolve against no parameter.
            if let (true, Some(name)) = (function.family.is_chart(), &named) {
                if function.param_named(name).is_none() {
                    let range = argument.syntax().text_range();
                    let params: Vec<String> = (function.params.iter())
                        .map(|param| format!("`{}`", param.name))
                        .collect();
                    let mut message = function.unknown_parameter(name);
                    match params.as_slice() {
                        [only] => message.push_str(&format!(", only {only}")),
                        [first, last] => {
                            message.push_str(&format!(": its parameters are {first} and {last}"))
                        }
                        [rest @ .., last] if params.len() <= 8 => message.push_str(&format!(
                            ": its parameters are {}, and {last}",
                            rest.join(", ")
                        )),
                        _ => {}
                    }
                    self.error(range, message);
                    ok = false;
                    continue;
                }
            }
            // A literal that a parameter of a chart function does not take.
            let unaccepted = (param.as_deref())
                .and_then(|param| function.param_named(param))
                .and_then(|param| self.unaccepted(param, &value));
            if let Some(message) = unaccepted {
                self.error(value.syntax().text_range(), message);
                ok = false;
                continue;
            }
            // `tools => [...]` on a mark or a `layer` accepts both built-in plot tools
            // (`navigate`, `tooltip`, `select`) and SQL `CREATE TOOL` calls.
            if is_plot_host && param_is(library::avenger::TOOLS) {
                if self.tooltip_ctx.is_some() {
                    self.error(
                        arg_range,
                        "A tooltip content expression cannot attach nested `tools => [...]`",
                    );
                    ok = false;
                    continue;
                }
                if seen_tools {
                    self.error(arg_range, "Duplicate named argument: tools");
                    ok = false;
                    continue;
                }
                seen_tools = true;
                if let Some(forwarded) = self.resolve_bound_tools_expr(&value) {
                    match forwarded {
                        Some(bound) => {
                            let builtin_tools = bound.all_builtin();
                            if !builtin_tools.is_empty() {
                                match self.common(
                                    builtin_tools,
                                    value.syntax().text_range(),
                                    "The elements of an array",
                                    arg_scope,
                                ) {
                                    Some((elements, ty)) => {
                                        let list_ty = Ty::Array(Box::new(ty)).arrow();
                                        args.push((
                                            named,
                                            Arg::Value(cast(make_array(elements), list_ty)),
                                        ));
                                        ranges.push(arg_range);
                                        strings.push(None);
                                    }
                                    None => ok = false,
                                }
                            } else if bound.attached.is_empty() {
                                args.push((named, Arg::Value(library::empty_array())));
                                ranges.push(arg_range);
                                strings.push(None);
                            }
                            forwarded_selects.extend(bound.all_select_calls());
                            attached.extend(bound.attached);
                        }
                        None => ok = false,
                    }
                    continue;
                }
                match &value {
                    ast::Expr::Literal(lit) if lit.kind() == Some(LiteralKind::Null) => {
                        args.push((named, Arg::Value(Expr::Literal(ScalarValue::Null, None))));
                        ranges.push(arg_range);
                        strings.push(None);
                        continue;
                    }
                    ast::Expr::ArrayExpr(array) => {
                        let mut builtin_tools = Vec::new();
                        let mut builtin_ranges = Vec::new();
                        let mut sql_ranges = Vec::new();
                        let mut needs_rows = false;
                        for elem in array.exprs() {
                            let elem_range = elem.syntax().text_range();
                            if let Some(forwarded) = self.resolve_bound_tools_expr(&elem) {
                                match forwarded {
                                    Some(bound) => {
                                        for expr in bound.all_builtin() {
                                            builtin_tools.push(expr);
                                            builtin_ranges.push(elem_range);
                                        }
                                        forwarded_selects.extend(bound.all_select_calls());
                                        attached.extend(bound.attached);
                                    }
                                    None => ok = false,
                                }
                                continue;
                            }
                            let tool = match &elem {
                                ast::Expr::CallExpr(call) if self.is_component_call(call) => {
                                    Some(call)
                                }
                                _ => None,
                            };
                            if let Some(call) = tool {
                                needs_rows |= self
                                    .call_instance(call)
                                    .and_then(|i| self.bindings[i].as_ref())
                                    .is_some_and(|b| b.uses_rows);
                                sql_ranges.push(elem_range);
                                match self.expr(&elem, scope) {
                                    Some(expr) => attached.push((expr, elem_range)),
                                    None => ok = false,
                                }
                                continue;
                            }
                            if let ast::Expr::CallExpr(elem_call) = &elem {
                                if super::tooltip::is_tooltip_call_syntax(elem_call)
                                    && super::tooltip::has_content_arg(elem_call)
                                {
                                    let is_builtin_tooltip = call_names(&elem)
                                        .and_then(|ns| self.imported_builtin(&ns))
                                        .is_some_and(|b| b.is_tool() && b.name == "tooltip");
                                    if is_builtin_tooltip {
                                        if is_layer {
                                            self.error(
                                                elem_range,
                                                "`tooltip(content => ...)` attaches to a mark, not `layer(...)`",
                                            );
                                            ok = false;
                                        } else {
                                            pending_tooltips.push((elem_call.clone(), elem_range));
                                        }
                                        continue;
                                    }
                                }
                            }
                            if let Some(wname) = widget_call_name(self, &elem) {
                                self.report(
                                    elem_range,
                                    format!(
                                        "`{wname}(...)` is a control, not a tool, so it does not \
                                         go in `tools => [...]`"
                                    ),
                                )
                                .help(format!(
                                    "pass it in `controls => [{wname}(...)]` to draw it beside \
                                     the plot"
                                ));
                                ok = false;
                                continue;
                            }
                            if let Some(mname) = chart_call_name(&elem) {
                                self.report(
                                    elem_range,
                                    format!(
                                        "`{mname}(...)` is a mark or composition, not a tool, so \
                                         it does not go in `tools => [...]`"
                                    ),
                                )
                                .help("layer marks together with `layer(...)` instead");
                                ok = false;
                                continue;
                            }
                            match self.expr(&elem, arg_scope) {
                                Some(expr) if is_chart_expr(&expr, arg_scope.schema) => {
                                    self.report(
                                        elem_range,
                                        "`tools` takes built-in tools (such as `navigate`, \
                                         `tooltip`, or `select`) and `CREATE TOOL` calls, not \
                                         charts",
                                    )
                                    .help("layer marks with `layer(...)` or pass controls in `controls => [...]`");
                                    ok = false;
                                }
                                Some(expr) => {
                                    builtin_tools.push(expr);
                                    builtin_ranges.push(elem_range);
                                }
                                None => ok = false,
                            }
                        }
                        if !sql_ranges.is_empty() {
                            tools_printed = Some(super::print::PrintedTools {
                                needs_rows,
                                arg: argument.syntax().text_range(),
                                array: array.syntax().text_range(),
                                builtin: builtin_ranges,
                                sql: sql_ranges,
                            });
                        }
                        if !pending_tooltips.is_empty() {
                            pending_tools_arg = Some((
                                named,
                                arg_range,
                                array.syntax().text_range(),
                                builtin_tools,
                            ));
                        } else if !builtin_tools.is_empty() {
                            let array_range = array.syntax().text_range();
                            match self.common(
                                builtin_tools,
                                array_range,
                                "The elements of an array",
                                arg_scope,
                            ) {
                                Some((elements, ty)) => {
                                    let list_ty = Ty::Array(Box::new(ty)).arrow();
                                    args.push((
                                        named,
                                        Arg::Value(cast(make_array(elements), list_ty)),
                                    ));
                                    ranges.push(arg_range);
                                    strings.push(None);
                                }
                                None => ok = false,
                            }
                        } else if tools_printed.is_none() && attached.is_empty() {
                            args.push((named, Arg::Value(library::empty_array())));
                            ranges.push(arg_range);
                            strings.push(None);
                        }
                        continue;
                    }
                    ast::Expr::CallExpr(elem_call) if self.is_component_call(elem_call) => {
                        let tool_name = elem_call
                            .path()
                            .and_then(|p| p.names())
                            .map(|names| names.join("."))
                            .unwrap_or_default();
                        self.error(
                            value.syntax().text_range(),
                            format!(
                                "`tools` takes an array of its elements, as `tools => [{tool_name}(...)]`"
                            ),
                        );
                        ok = false;
                        continue;
                    }
                    _ => {}
                }
            }
            // Each direct control gets one slot. An arbitrary chart expression
            // could otherwise merge a plot into the host as a positional layer.
            if is_plot_host && param_is(library::avenger::CONTROLS) {
                if seen_controls {
                    self.error(arg_range, "Duplicate named argument: controls");
                    ok = false;
                    continue;
                }
                seen_controls = true;
                match &value {
                    ast::Expr::Literal(lit) if lit.kind() == Some(LiteralKind::Null) => {}
                    ast::Expr::ArrayExpr(array) => {
                        let mut elem_ranges = Vec::new();
                        for elem in array.exprs() {
                            let elem_range = elem.syntax().text_range();
                            let wrapped = single_call_name(&elem)
                                .is_some_and(|n| n.eq_ignore_ascii_case("item"));
                            let inner = if wrapped {
                                let ast::Expr::CallExpr(call) = &elem else {
                                    unreachable!()
                                };
                                let mut args =
                                    call.arg_list().into_iter().flat_map(|l| l.arguments());
                                let Some(ast::Argument::Arg(child)) = args.next() else {
                                    self.error(
                                        elem_range,
                                        "item() in controls needs a positional control",
                                    );
                                    ok = false;
                                    continue;
                                };
                                for arg in args {
                                    if let Some(name) = arg
                                        .label()
                                        .and_then(|n| n.text())
                                        .filter(|n| library::layout_only_option(n))
                                    {
                                        self.report(arg.syntax().text_range(), format!("`{name}` applies to a child of layout(), not an item in controls"))
                                            .help("Use width or height to size a hosted control");
                                        ok = false;
                                    }
                                }
                                let Some(child) = child.expr() else {
                                    ok = false;
                                    continue;
                                };
                                child
                            } else {
                                elem.clone()
                            };
                            let is_component = match &inner {
                                ast::Expr::CallExpr(elem_call) => self.is_component_call(elem_call),
                                _ => false,
                            };
                            if self.in_guide && !is_component {
                                self.error(
                                    elem_range,
                                    "A plot inside a hosted view cannot have controls of its own",
                                );
                                ok = false;
                                continue;
                            }
                            if let Some(cname) = tool_constructor_name(self, &inner) {
                                self.report(
                                    elem_range,
                                    format!(
                                        "`{cname}(...)` is a tool, not a control, so it does not \
                                         go in `controls => [...]`"
                                    ),
                                )
                                .help(format!(
                                    "pass it in `tools => [{cname}(...)]` to attach it to the plot"
                                ));
                                ok = false;
                                continue;
                            }
                            let chart_call = chart_call_name(&inner);
                            let inline = matches!(
                                chart_call.as_deref(),
                                Some(
                                    "layout"
                                        | "text_box"
                                        | "popup"
                                        | "button"
                                        | "listbox"
                                        | "text_field"
                                )
                            );
                            if let Some(name) = chart_call.filter(|_| !inline && !is_component) {
                                self.report(
                                    inner.syntax().text_range(),
                                    format!("`{name}(...)` cannot be a direct entry in `controls`"),
                                )
                                .help(
                                    "Wrap marks in `layout(...)` for a separate plot or use \
                                     `layer(...)` to share coordinates",
                                );
                                ok = false;
                                continue;
                            }
                            // Plan inner marks alongside the host aggregate. Resolve other
                            // calls here too, so missing imports still get a quick fix.
                            let saved = self.in_guide;
                            self.in_guide |= inline;
                            let value = self.expr(&elem, scope);
                            self.in_guide = saved;
                            let Some(expr) = value else {
                                ok = false;
                                continue;
                            };
                            // lift() projects widget aggregates into columns. Check
                            // the decoded root before attaching any such column.
                            let child = match &expr {
                                Expr::ScalarFunction(call) if wrapped => call.args.first(),
                                _ => Some(&expr),
                            };
                            let column =
                                matches!(&inner, ast::Expr::PathExpr(_) | ast::Expr::FieldExpr(_))
                                    && child.is_some_and(|e| is_chart_expr(e, scope.schema));
                            let control = if inline {
                                library::subquery::inline_control(expr)
                            } else if column {
                                library::subquery::projected_control(expr)
                            } else if is_component || widget_call_name(self, &inner).is_some() {
                                if wrapped {
                                    library::subquery::wrapped_control(expr)
                                } else {
                                    expr
                                }
                            } else {
                                self.error(
                                    elem_range,
                                    "`controls` takes direct calls to widgets, components, \
                                     `layout` or `text_box`",
                                );
                                ok = false;
                                continue;
                            };
                            attached.push((control, elem_range));
                            elem_ranges.push(elem_range);
                        }
                        if !elem_ranges.is_empty() {
                            controls_printed = Some(super::print::PrintedControls {
                                arg: argument.syntax().text_range(),
                                elements: elem_ranges,
                            });
                        }
                    }
                    _ => {
                        self.error(
                            value.syntax().text_range(),
                            "`controls` takes an array of controls, as `controls => [slider(...)]`",
                        );
                        ok = false;
                    }
                }
                continue;
            }
            // Positional arguments of `layer` are marks or layered charts, not widgets.
            if is_layer && named.is_none() {
                if let Some(wname) = widget_call_name(self, &value) {
                    self.report(
                        value.syntax().text_range(),
                        format!(
                            "`{wname}(...)` is a control, not a layer of a plot, so it does not \
                             go as a positional argument of `layer`"
                        ),
                    )
                    .help(format!(
                        "pass it in `controls => [{wname}(...)]` to draw it beside the plot, or \
                         place it in a cell of its own with `hconcat` or `vconcat`"
                    ));
                    ok = false;
                    continue;
                }
                layer_positional += 1;
            }
            if function.takes_date_part(position, named.as_deref()) {
                match date_part(&value) {
                    Some(part) => {
                        args.push((named, Arg::DatePart(part)));
                        ranges.push(arg_range);
                        strings.push(None);
                    }
                    None => {
                        self.error(
                            value.syntax().text_range(),
                            format!(
                                "A valid date part name is required but found {}",
                                value.syntax()
                            ),
                        );
                        ok = false;
                    }
                }
                continue;
            }
            // The selection that a select or navigate tool writes, by its name.
            let is_navigate = fills
                .as_ref()
                .is_some_and(|fills| fills.builds.constructor == "navigate")
                || builtin_used.is_some_and(|b| b.is_tool() && b.name == "navigate");
            let writes = is_navigate
                || fills
                    .as_ref()
                    .is_some_and(|fills| fills.builds.constructor == "select")
                || builtin_used.is_some_and(|b| b.is_tool() && b.name == "select");
            if writes && param_is("selection") {
                self.target_marker(marker.as_ref(), &value, fname);
                match self.written_selection(&value, is_navigate) {
                    Some(name) => {
                        args.push((
                            named,
                            Arg::Value(Expr::Literal(ScalarValue::from(name), None)),
                        ));
                        ranges.push(arg_range);
                        strings.push(None);
                    }
                    None => ok = false,
                }
                continue;
            }
            let mark = function.family == library::Family::Mark;
            if mark
                && avenger_chart::functions::mark(&function.name).is_some()
                && named
                    .as_deref()
                    .is_some_and(|n| n.eq_ignore_ascii_case(library::avenger::DETAIL))
            {
                match self.resolve_mark_detail(&value, arg_scope) {
                    Some(carrier) => {
                        has_detail = true;
                        args.push((named, Arg::Value(carrier)));
                        ranges.push(arg_range);
                        strings.push(None);
                    }
                    None => ok = false,
                }
                continue;
            }
            let channel = match (&named, mark) {
                (_, false) => String::new(),
                (Some(name), true) => name.to_ascii_lowercase(),
                (None, true) => {
                    positional += 1;
                    (function.forms.first())
                        .and_then(|form| form.signature.positional().nth(positional - 1))
                        .and_then(|index| function.forms[0].signature.args.get(index))
                        .map(|arg| arg.param.to_ascii_lowercase())
                        .unwrap_or_default()
                }
            };
            if mark {
                if let Some((expr, caller_range, caller_instance)) =
                    self.resolve_restyle_channel_arg(&value)
                {
                    forwarded_restyles.push((caller_range, caller_instance));
                    args.push((named, Arg::Value(expr)));
                    ranges.push(arg_range);
                    strings.push(None);
                    continue;
                }
            }
            let planned = self.expr(&value, arg_scope);
            let planned = match (planned, mark) {
                (Some(expr), true)
                    if avenger_chart::functions::channel_function(&channel).is_some() =>
                {
                    Some(self.name_channel_tuple(&value, Some(&channel), expr))
                }
                (planned, _) => planned,
            };
            // A mark's channel takes the title and the options of the record of its value, then
            // restyles by selections through a CASE or an IF of them.
            let mut worded = None;
            let mut field = None;
            let planned = match (planned, mark) {
                (Some(expr), true) => {
                    let (expr, title) = self.with_record(&value, &channel, expr, fname, arg_scope);
                    worded = title;
                    field = super::records::planned_selection_field(&expr);
                    self.restyle(expr, value.syntax().text_range())
                }
                (planned, _) => planned,
            };
            match planned {
                Some(mut expr) => {
                    if mark && over.is_none() {
                        let channel = channel.clone();
                        written.push(lifting::Written {
                            node: lifting::channel_node(&value, &channel),
                            value: lifting::channel_value(&expr).clone(),
                            range: value.syntax().text_range(),
                            text: lifting::channel_title(&value, &channel, &|call| {
                                self.titling_argument(call)
                            }),
                            full: lifting::channel_text(&value, &channel),
                            title: worded
                                .and_then(|title| lifting::printed_title(&value, &channel, title)),
                            selection_field: field.clone(),
                            channel,
                        });
                    }
                    if formatted {
                        text_type = self.type_of(&expr, arg_scope);
                    }
                    if position == 0 && (bit_aggregate || fname == "BIT_COUNT") {
                        if let Some(ast::Expr::Literal(lit)) = unparen(value.clone()) {
                            if let Some(s) = lit.string_value().filter(|s| s.is_ascii()) {
                                expr = Expr::Literal(
                                    ScalarValue::Binary(Some(s.as_bytes().to_vec())),
                                    None,
                                );
                            }
                        }
                        if bit_aggregate
                            && self
                                .type_of(&expr, arg_scope)
                                .and_then(|ty| Ty::of_arrow(&ty))
                                .is_some_and(|ty| matches!(ty, Ty::Bytes | Ty::Null))
                        {
                            // Keep parameter help available if a later argument is incomplete.
                            self.model.byte_masks.push(range);
                        }
                    }
                    args.push((named, Arg::Value(expr)));
                    ranges.push(arg_range);
                    strings.push(string_literal(&value));
                }
                None => ok = false,
            }
        }
        // A mark whose select tool writes clauses owns them by its id, which the call generates
        // when it writes none.
        if function.family == library::Family::Mark {
            if let Some((named, arg_range, array_range, mut builtin_tools)) =
                pending_tools_arg.take()
            {
                for (tip_call, tip_range) in pending_tooltips.drain(..) {
                    let slot_before = self.tooltips.len();
                    match self.tooltip_content_call(&tip_call, tip_range, &written, arg_scope) {
                        Some(expr) => {
                            for tip in &self.tooltips[slot_before..] {
                                for (col, _, _) in &tip.captures {
                                    if !tooltip_extras.contains(col) {
                                        tooltip_extras.push(col.clone());
                                    }
                                }
                            }
                            builtin_tools.push(expr);
                        }
                        None => ok = false,
                    }
                }
                if !builtin_tools.is_empty() {
                    match self.common(
                        builtin_tools,
                        array_range,
                        "The elements of an array",
                        arg_scope,
                    ) {
                        Some((elements, ty)) => {
                            let list_ty = Ty::Array(Box::new(ty)).arrow();
                            args.push((named, Arg::Value(cast(make_array(elements), list_ty))));
                            ranges.push(arg_range);
                            strings.push(None);
                        }
                        None => ok = false,
                    }
                }
            }
            let generated = self.generated_id(list.as_ref(), &forwarded_selects, fname, range);
            self.mark_keys(list.as_ref(), &written, arg_scope.schema);
            self.mark_selections(
                list.as_ref(),
                &forwarded_selects,
                &forwarded_restyles,
                &written,
                generated.as_deref(),
                range,
                arg_scope,
            );
            self.owner_id(list.as_ref(), generated.as_deref(), Owner::Mark, range);
            let id = generated.as_deref();
            self.event_mark(fname, list.as_ref(), id, &written, arg_scope, range);
            if let Some(id) = generated {
                args.push((
                    Some("id".to_string()),
                    Arg::Value(Expr::Literal(ScalarValue::from(id), None)),
                ));
                ranges.push(range);
                strings.push(None);
            }
        }
        // The id of a composition is the id of its plot, its concat, or its wrap.
        if function.family == library::Family::Composition {
            let owner = match function.name == "layer" {
                true => Owner::Layer,
                false => Owner::Composition,
            };
            let action = matches!(
                function.name.as_str(),
                "popup" | "button" | "listbox" | "text_field"
            );
            let generated = if function.name == "layer" {
                self.generated_id(list.as_ref(), &forwarded_selects, fname, range)
            } else {
                (action && super::selection::named(list.as_ref(), "id").is_none())
                    .then(|| self.next_id(fname, range))
            };
            if function.name == "layer" {
                self.layer_selections(
                    list.as_ref(),
                    &forwarded_selects,
                    generated.as_deref(),
                    range,
                    arg_scope,
                );
            }
            self.owner_id(list.as_ref(), generated.as_deref(), owner, range);
            if matches!(function.name.as_str(), "listbox" | "text_field") {
                self.event_mark(
                    &function.name,
                    list.as_ref(),
                    generated.as_deref(),
                    &[],
                    arg_scope,
                    range,
                );
            }
            if let Some(id) = generated {
                args.push((
                    Some("id".into()),
                    Arg::Value(Expr::Literal(ScalarValue::from(id), None)),
                ));
                ranges.push(range);
                strings.push(None);
            }
            if matches!(function.name.as_str(), "layout" | "layout_agg") {
                self.event_mark(fname, list.as_ref(), None, &[], arg_scope, range);
                if let Some(keys) = super::selection::named(list.as_ref(), "keys") {
                    let range = keys.syntax().text_range();
                    if function.name.ends_with("_agg") {
                        self.error(range, "put keys on a scalar layout inside the aggregate");
                        return None;
                    }
                    let ast::Expr::ArrayExpr(array) = keys else {
                        self.error(range, "layout keys must be an array of column names");
                        return None;
                    };
                    self.mark_keys(list.as_ref(), &[], arg_scope.schema);
                    // Bind before grouping so aggregate rebasing also sees each key column.
                    let mut names = Vec::new();
                    for key in array.exprs() {
                        let Some(name) = literal_string(&key) else {
                            self.error(
                                key.syntax().text_range(),
                                "a layout key must be a literal column name",
                            );
                            return None;
                        };
                        let (relation, field) = arg_scope
                            .schema?
                            .qualified_field_with_unqualified_name(&name)
                            .ok()?;
                        let column = datafusion::common::Column::new(
                            relation.cloned(),
                            field.name().clone(),
                        );
                        let at = names.len();
                        args.insert(at, (None, Arg::Value(Expr::Column(column))));
                        ranges.insert(at, key.syntax().text_range());
                        strings.insert(at, None);
                        names.push(ScalarValue::from(name));
                    }
                    // The count is needed by return-field checking before expression folding.
                    if let Some((_, arg)) = args.iter_mut().find(|(name, _)| {
                        name.as_deref()
                            .is_some_and(|n| n.eq_ignore_ascii_case("keys"))
                    }) {
                        *arg = Arg::Value(Expr::Literal(
                            ScalarValue::List(ScalarValue::new_list_nullable(
                                &names,
                                &DataType::Utf8,
                            )),
                            None,
                        ));
                    }
                }
            }
            if super::events::is_facet(fname) {
                // The key of a facet is its second argument, or the argument `key`.
                let key = (args.iter())
                    .find(|(name, _)| {
                        (name.as_deref()).is_some_and(|name| name.eq_ignore_ascii_case("key"))
                    })
                    .or_else(|| args.iter().filter(|(name, _)| name.is_none()).nth(1));
                let key = match key {
                    Some((_, Arg::Value(key))) => Some(key.clone()),
                    _ => None,
                };
                self.event_facet(list.as_ref(), key.as_ref(), arg_scope, range);
            }
        }
        // A `layer` appends its attached SQL tools and controls as extra chart arguments once it
        // has at least one layered plot chart of its own.
        if is_layer && (seen_tools || seen_controls || !attached.is_empty()) {
            if layer_positional == 0 {
                self.report(
                    range,
                    "a `layer` with only `tools` or `controls` has no plot that holds them",
                )
                .help(
                    "add a mark to the `layer`, or place controls in cells of their own with \
                     `hconcat` or `vconcat`",
                );
                ok = false;
            } else if !attached.is_empty() {
                let start = args
                    .iter()
                    .position(|(name, _)| name.is_some())
                    .unwrap_or(args.len());
                for (insert_at, (expr, elem_range)) in (start..).zip(attached.drain(..)) {
                    args.insert(insert_at, (None, Arg::Value(expr)));
                    ranges.insert(insert_at, elem_range);
                    strings.insert(insert_at, None);
                }
            }
        }
        // A plain syntax holds for the strings of the constructors in the call too, such as a
        // title's subtitle, whatever errors the call has.
        match plain {
            true => (self.model.markup).retain(|literal| !range.contains_range(*literal)),
            false => self.model.markup.extend(markup),
        }
        // A chart's pattern of a value that the analysis knows takes the check of the value's
        // type, and another the check of a pattern of numbers or of dates.
        let column_type = |name: String| {
            let fields = scope.schema?.fields();
            let field = fields
                .iter()
                .find(|field| field.name().eq_ignore_ascii_case(&name))?;
            Some(field.data_type().clone())
        };
        let ty = text_type.or_else(|| column.and_then(column_type));
        for (range, pattern) in patterns {
            if let Some(message) = super::formats::pattern_error(&pattern, ty.as_ref()) {
                self.error(range, message);
            }
        }
        let order_by = match list.as_ref().and_then(|list| list.order_by()) {
            Some(order) => self.sort_keys(&order, arg_scope),
            None => Some(Vec::new()),
        };
        let mark_lods = saved_mark_lods
            .map(|saved| self.end_lod(saved))
            .unwrap_or_default();
        let over = match &over {
            Some(over) => {
                // Check the resolved window before applying the implicit frame.
                let allowed = if (concat_arrays || bit_aggregate) && distinct {
                    Over::Optional {
                        // Let the shared DISTINCT guard issue its specific
                        // ORDER BY diagnostic for bitwise aggregates.
                        order_by: if bit_aggregate {
                            Need::Allowed
                        } else {
                            Need::Forbidden
                        },
                        frame: false,
                    }
                } else {
                    clauses.over
                };
                self.over(over, fname, allowed, window_scope).map(Some)
            }
            None => Some(None),
        };
        let (mut order_by, over) = (order_by?, over?);
        if !ok {
            return None;
        }
        let condition = match condition {
            Some(condition) => Some(condition?),
            None => None,
        };
        if let Some(condition) = &condition {
            self.mr_modifier(condition);
        }
        let schema = scope.schema?;
        if let Some(op) = library::array::Op::named(fname) {
            let labels = args.iter().map(|(n, _)| n.as_deref()).collect::<Vec<_>>();
            let syntax: Vec<_> = list
                .iter()
                .flat_map(|l| l.arguments())
                .filter_map(|a| match a {
                    ast::Argument::Arg(a) => a.expr(),
                    ast::Argument::NamedArg(a) => a.expr(),
                    _ => None,
                })
                .collect();
            // Domain checks use declaration order. Preserve source order for
            // diagnostics and for recording the winning form.
            if let Some(binding) = function.forms.iter().find_map(|f| {
                library::binding::bind(&f.signature.slots(fname), &labels, false).ok()
            }) {
                let order = binding.arguments.into_iter().flatten().collect::<Vec<_>>();
                if syntax.len() == args.len() && order.len() == args.len() {
                    let syntax = order.iter().map(|&i| syntax[i].clone()).collect::<Vec<_>>();
                    let mut ordered = order.iter().map(|&i| args[i].clone()).collect::<Vec<_>>();
                    self.array_arguments(op, &syntax, &mut ordered, arg_scope)?;
                    for (i, arg) in order.into_iter().zip(ordered) {
                        args[i] = arg;
                    }
                }
            }
        }
        if concat_arrays || fname == "ARRAY_CONCAT" {
            for ((_, arg), &at) in args.iter().zip(&ranges) {
                let Arg::Value(value) = arg else { continue };
                if self.type_of(value, arg_scope)? == DataType::Null {
                    self.error(
                        at,
                        format!("{fname} requires an array. Use CAST(NULL AS ARRAY<INT64>) for a null array"),
                    );
                    return None;
                }
            }
        }
        if concat_arrays {
            if let [(_, Arg::Value(value))] = args.as_slice() {
                if let Some(order) = list.as_ref().and_then(|list| list.order_by()) {
                    for (syntax, key) in order.order_keys().zip(&mut order_by) {
                        if distinct && key.expr != *value {
                            self.error(
                                syntax.range(),
                                "ARRAY_CONCAT_AGG with DISTINCT can order only by the input array",
                            );
                            return None;
                        }
                        let raw = self.type_of(&key.expr, arg_scope)?;
                        if is_chart_expr(&key.expr, arg_scope.schema)
                            || library::array::element_field(&raw)
                                .is_some_and(|f| library::array::contains_chart(f))
                        {
                            self.error(
                                syntax.range(),
                                "ARRAY_CONCAT_AGG cannot order by chart values",
                            );
                            return None;
                        }
                        let mut ty = &raw;
                        while let Some(item) = library::array::element_field(ty) {
                            ty = item.data_type();
                        }
                        if matches!(Ty::of_arrow(ty), Some(Ty::Struct(_))) {
                            self.error(
                                syntax.range(),
                                "ARRAY_CONCAT_AGG cannot order by STRUCT values",
                            );
                            return None;
                        }
                        if ty != &raw || Ty::of_arrow(ty) == Some(Ty::Float64) {
                            key.expr =
                                library::array::concat::SORT_KEY.call(vec![key.expr.clone()]);
                        }
                    }
                }
            }
        }
        // ArgList::arguments includes the receiver of a chained call.
        if matches!(
            fname.as_str(),
            "CORR" | "COVAR_POP" | "COVAR_SAMP" | "SAFE_ADD" | "SAFE_SUBTRACT" | "SAFE_MULTIPLY"
        ) {
            if let [(None, Arg::Value(x)), (None, Arg::Value(y))] = args.as_mut_slice() {
                let (tx, _) = self.observed(x, arg_scope)?;
                let (ty, _) = self.observed(y, arg_scope)?;
                let mut syntax =
                    list.iter()
                        .flat_map(|l| l.arguments())
                        .filter_map(|arg| match arg {
                            ast::Argument::Arg(a) => a.expr(),
                            _ => None,
                        });
                if let (Some(a), Some(b)) = (syntax.next(), syntax.next()) {
                    self.contextual_literal(a, &tx, &ty, x, ranges[0])?;
                    self.contextual_literal(b, &ty, &tx, y, ranges[1])?;
                }
            }
        }
        if fname == "NTH_VALUE" {
            if let [(_, _), (None, Arg::Value(position))] = args.as_mut_slice() {
                use datafusion::optimizer::simplify_expressions::{
                    ExprSimplifier, SimplifyContext,
                };
                let ast::Argument::Arg(arg) = list.as_ref()?.arguments().nth(1)? else {
                    return None;
                };
                let mut syntax = unparen(arg.expr()?)?;
                while let ast::Expr::CastExpr(cast) = syntax {
                    syntax = unparen(cast.expr()?)?;
                }
                // Check the source before folding. CAST of a float introduces
                // an implicit round, but a user-written ROUND is not a literal.
                if matches!(syntax, ast::Expr::Literal(_) | ast::Expr::TypedLiteral(_))
                    || number_token(syntax.clone()).is_some()
                {
                    if let Ok(folded @ Expr::Literal(..)) =
                        ExprSimplifier::new(SimplifyContext::default()).simplify(position.clone())
                    {
                        *position = folded;
                    }
                } else if !(matches!(position, Expr::Literal(..))
                    || (matches!(syntax, ast::Expr::ParamExpr(_) | ast::Expr::PathExpr(_))
                        && nth_parameter(position)))
                {
                    self.error(
                        ranges[1],
                        "Argument 2 to NTH_VALUE must be a literal or a bound parameter",
                    );
                    return None;
                }
                if matches!(position, Expr::Literal(ScalarValue::Null, _)) {
                    self.error(ranges[1], "Argument 2 to NTH_VALUE must be non-NULL");
                    return None;
                }
            }
        }
        // The byte mode is an enum option of the output projection. Bind
        // it separately so integer enum aliases do not add a public overload
        // and DISTINCT always sees only the mask.
        let mut mask_mode = None;
        if bit_aggregate {
            if let [(None, Arg::Value(mask)), (Some(key), Arg::Value(mode))] = args.as_mut_slice() {
                if key.eq_ignore_ascii_case("mode") {
                    let syntax = list
                        .as_ref()
                        .and_then(|l| l.arguments().nth(1))
                        .and_then(|a| match a {
                            ast::Argument::NamedArg(a) => a.expr().and_then(literal_operand),
                            _ => None,
                        });
                    if !matches!(
                        syntax,
                        Some(
                            ast::Expr::Literal(_)
                                | ast::Expr::ParamExpr(_)
                                | ast::Expr::PathExpr(_)
                        )
                    ) {
                        self.error(
                            ranges[1],
                            "Bitwise mode must be a literal or a bound parameter",
                        );
                        return None;
                    }
                    let ty = self.type_of(mode, arg_scope)?;
                    match library::bitwise::bytes::mode(mode, &ty) {
                        Some(expr) => mask_mode = Some(expr),
                        None => {
                            self.error(ranges[1],"Bitwise mode takes 'STRICT' or 'PAD' as a literal or bound parameter");
                            return None;
                        }
                    }
                    match Ty::of_arrow(&self.type_of(mask, arg_scope)?) {
                        Some(Ty::Null) => *mask = Expr::Literal(ScalarValue::Binary(None), None),
                        Some(Ty::Bytes) => (),
                        _ => {
                            self.error(
                                ranges[1],
                                format!("{fname} takes a mode only for BYTES masks"),
                            );
                            return None;
                        }
                    }
                    if let Some(range) = strings[1] {
                        self.model.enum_values.push(EnumValue {
                            range,
                            param: "mode".into(),
                        });
                    }
                    args.pop();
                }
            }
        }
        let syntax = list
            .iter()
            .flat_map(|list| list.arguments())
            .map(|arg| match arg {
                ast::Argument::Arg(a) => a.expr(),
                ast::Argument::NamedArg(a) => a.expr(),
                _ => None,
            })
            .collect::<Vec<_>>();
        let mut inputs = Vec::with_capacity(args.len());
        for (i, (name, arg)) in args.iter().enumerate() {
            inputs.push(match arg {
                Arg::Value(value) if !is_chart_expr(value, arg_scope.schema) => {
                    let is_find_mode = matches!(
                        library::array::Op::named(fname),
                        Some(library::array::Op::Find | library::array::Op::Offset)
                    ) && (name
                        .as_deref()
                        .is_some_and(|n| n.eq_ignore_ascii_case("find_mode"))
                        || (name.is_none() && i == 2));
                    let arg_syntax = if is_find_mode {
                        None
                    } else {
                        syntax.get(i).and_then(Option::as_ref)
                    };
                    self.call_input(value, arg_syntax, arg_scope)
                }
                _ => None,
            });
        }
        let selected = match function.select(&args, star, safe, schema, &inputs) {
            Ok(s) => s,
            Err(error) => {
                self.error(error_range(&error, &ranges, name_range), error.message);
                return None;
            }
        };
        for (i, (_, arg)) in args.iter_mut().enumerate() {
            if let (Arg::Value(value), Some(input), Some(Some(s)), Some(target)) =
                (arg, &inputs[i], syntax.get(i), selected.target(function, i))
            {
                self.contextual_literal(s.clone(), &input.ty, &target, value, ranges[i])?;
            }
        }
        let (planned, resolved) =
            match function.finish(args, selected, null_treatment, self.context(schema)) {
                Ok(planned) => planned,
                Err(error) => {
                    self.error(error_range(&error, &ranges, name_range), error.message);
                    return None;
                }
            };
        self.model.calls.push(CallForm {
            range,
            form: model::CallSignature::library(fname, &resolved, &ranges),
            index: Some(resolved.form),
        });
        for (at, param) in &resolved.enums {
            if let Some(range) = strings[*at] {
                self.model.enum_values.push(EnumValue {
                    range,
                    param: param.clone(),
                });
            }
        }
        let byte_mask = bit_aggregate && resolved.result == Ty::Bytes;
        let typed = |expr: Expr, result: Option<Field>| match result {
            _ if byte_mask => library::bitwise::bytes::finish(expr, mask_mode.clone(), safe),
            Some(field) if types::has_extension(&field) => {
                library::form::cast_to_field(expr, &field)
            }
            Some(field) => cast(expr, field.data_type().clone()),
            None => expr,
        };
        if distinct {
            if let Planned::Aggregate { args, .. } = &planned {
                for arg in args {
                    self.check_key(arg, scope, range, "DISTINCT")?;
                }
            }
        }
        // A call that plans no aggregate takes no `WHERE` modifier.
        if condition.is_some() && !matches!(planned, Planned::Aggregate { .. }) {
            self.error(
                range,
                "WHERE modifier is not supported for non-aggregate function calls",
            );
            return None;
        }
        if let Some(gb) = &call_group_by {
            if !matches!(planned, Planned::Aggregate { .. }) {
                self.error(
                    gb.syntax().text_range(),
                    "GROUP BY in arguments is not supported for non-aggregate function calls",
                );
                return None;
            }
        }
        // The rows that the aggregate reads: those of its own filter, as of `COUNTIF`, that the
        // `WHERE` modifier selects.
        let selected = |filter: Option<Expr>| match (filter, condition.clone()) {
            (Some(filter), Some(condition)) => Some(filter.and(condition)),
            (filter, condition) => filter.or(condition),
        };
        match planned {
            Planned::Scalar(expr) if editor_scope.is_some() => {
                let (scope, guide) = editor_scope?;
                Some(library::subquery::component(
                    expr,
                    scope,
                    avenger_chart::proto::ScopeKind::Component,
                    guide.as_deref(),
                    &[],
                ))
            }
            Planned::Scalar(expr) => match fills {
                // A constructor one level down, in the parameter's own constructor.
                Some(fills) => self.wrap(expr, &fills, argument.as_ref(), range, schema),
                None if builtin_used.is_some_and(|b| b.is_tool()) => {
                    let part = builtin_used.unwrap().name.to_string();
                    let tool = self.library.constructor("tool")?.clone();
                    let args = vec![(Some(part), Arg::Value(expr))];
                    match tool.plan(args, false, false, self.context(schema)) {
                        Ok(Planned::Scalar(wrapped)) => Some(wrapped),
                        Ok(_) => None,
                        Err(error) => {
                            self.error(range, error.message);
                            None
                        }
                    }
                }
                None => Some(expr),
            },
            Planned::Aggregate {
                func,
                args,
                filter,
                having: implicit,
                result,
            } => match over {
                Some(over) => {
                    if !scope.windows {
                        self.error(
                            range,
                            format!("Analytic function {fname} not allowed in {}", scope.clause),
                        );
                        return None;
                    }
                    // DataFusion's windows take an aggregate's `DISTINCT` and its filter, as of
                    // `COUNTIF`.
                    let mut window = over.window(
                        WindowFunctionDefinition::AggregateUDF(func),
                        args,
                        null_treatment,
                    );
                    if let Expr::WindowFunction(function) = &mut window {
                        if distinct && !function.params.order_by.is_empty() {
                            self.error(
                                range,
                                "Window ORDER BY is not allowed if DISTINCT is specified",
                            );
                            return None;
                        }
                        function.params.distinct = distinct && !concat_arrays;
                        function.params.filter = selected(filter).map(Box::new);
                    }
                    if concat_arrays {
                        window = library::array::concat::finish(window, distinct, None);
                    }
                    Some(typed(window, result))
                }
                None => {
                    let builtin_mark = function.family == library::Family::Mark
                        && avenger_chart::functions::mark(fname).is_some();
                    if !scope.aggregates {
                        let has_keys = super::selection::named(list.as_ref(), "keys")
                            .is_some_and(|expr| {
                                !matches!(expr, ast::Expr::Literal(lit) if lit.kind() == Some(LiteralKind::Null))
                            });
                        let mark_uses_rows = !builtin_mark
                            || condition.is_some()
                            || call_group_by.is_some()
                            || !order_by.is_empty()
                            || has_detail
                            || has_keys
                            || !tooltip_extras.is_empty()
                            || args.iter().any(expr_reads_rows);
                        if mark_uses_rows {
                            match scope.clause {
                                ARGUMENT => {
                                    self.error(
                                        range,
                                        "Aggregations of aggregations are not allowed",
                                    );
                                }
                                clause => {
                                    let diag = self.report(
                                        range,
                                        format!(
                                            "Aggregate function {fname} not allowed in {clause}"
                                        ),
                                    );
                                    if builtin_mark {
                                        diag.help("row expressions, WHERE, GROUP BY, ORDER BY, detail, keys, and tooltip captures on marks require |> AGGREGATE");
                                    }
                                }
                            }
                            return None;
                        }
                        let mut args = args;
                        if !self.selections.is_empty() {
                            let count = func
                                .signature()
                                .parameter_names
                                .as_ref()
                                .map_or(function.forms[0].signature.args.len(), Vec::len);
                            args.resize(count, Expr::Literal(ScalarValue::Null, None));
                            args.push(crate::functions::declaration::selections_argument(
                                &self.selections,
                            ));
                        }
                        let aggregate = Expr::AggregateFunction(AggregateFunction::new_udf(
                            func,
                            args,
                            false,
                            None,
                            Vec::new(),
                            None,
                        ));
                        let plan = match LogicalPlanBuilder::empty(true)
                            .aggregate(Vec::<Expr>::new(), vec![aggregate])
                            .and_then(|b| b.build())
                        {
                            Ok(plan) => plan,
                            Err(error) => {
                                self.datafusion_error(range, error);
                                return None;
                            }
                        };
                        let chart = library::subquery::chart(Expr::ScalarSubquery(subquery(plan)));
                        return if !attached.is_empty() {
                            let overlays: Vec<Expr> =
                                attached.into_iter().map(|(expr, _)| expr).collect();
                            Some(library::avenger::layer_call(chart, overlays))
                        } else {
                            Some(chart)
                        };
                    }
                    let having = match (implicit, having) {
                        (Some(having), None) => Some(having),
                        (None, Some((max, key))) => Some(library::Having { max, key: key? }),
                        (None, None) => None,
                        (Some(_), Some(_)) => {
                            self.error(range, format!("{fname} already selects an extreme key"));
                            return None;
                        }
                    };
                    let (func, filter, order_by) = match having {
                        Some(having)
                            if scope.raster_cell
                                && matches!(fname.as_str(), "MIN_BY" | "MAX_BY" | "ANY_VALUE") =>
                        {
                            let key = having.key;
                            let key_ty = self.type_of(&key, scope)?;
                            self.check_key(&key, scope, range, "HAVING MIN/MAX")?;
                            let key_valid = if key_ty.is_floating() {
                                key.clone().is_not_null().and(datafusion::logical_expr::not(
                                    datafusion::functions::expr_fn::isnan(cast(
                                        key.clone(),
                                        DataType::Float64,
                                    )),
                                ))
                            } else {
                                key.clone().is_not_null()
                            };
                            let filter = match selected(filter) {
                                Some(existing) => Some(existing.and(key_valid)),
                                None => Some(key_valid),
                            };
                            let order_by = vec![SortExpr::new(key, !having.max, false)];
                            (
                                datafusion::functions_aggregate::first_last::first_value_udaf(),
                                filter,
                                order_by,
                            )
                        }
                        Some(having) => (
                            func,
                            Some(self.having_filter(
                                having,
                                selected(filter),
                                scope,
                                call_group_by.is_some(),
                                range,
                            )?),
                            order_by,
                        ),
                        None => (func, selected(filter), order_by),
                    };
                    let (order_by, null_treatment) = self.mr_aggregate_order(
                        fname,
                        clauses.order_by,
                        distinct,
                        order_by,
                        null_treatment,
                    );
                    // Only marks need the selection declarations for tools and encodings.
                    let mut args = args;
                    if function.family == library::Family::Mark && !self.selections.is_empty() {
                        let count = func
                            .signature()
                            .parameter_names
                            .as_ref()
                            .map_or(function.forms[0].signature.args.len(), Vec::len);
                        args.resize(count, Expr::Literal(ScalarValue::Null, None));
                        args.push(crate::functions::declaration::selections_argument(
                            &self.selections,
                        ));
                    }
                    let aggregate = AggregateFunction::new_udf(
                        func,
                        args,
                        distinct && !concat_arrays,
                        filter.map(Box::new),
                        order_by,
                        null_treatment,
                    );
                    let aggregate = if concat_arrays {
                        let limit = match limit {
                            Some(n) => Some(n?),
                            None => None,
                        };
                        library::array::concat::finish(
                            Expr::AggregateFunction(aggregate),
                            distinct,
                            limit,
                        )
                    } else {
                        match limit {
                            Some(limit) => limited(fname, aggregate, limit?),
                            None => Expr::AggregateFunction(aggregate),
                        }
                    };
                    let mut chart = typed(aggregate, result);
                    if marked {
                        let order: Vec<SortExpr> = match &chart {
                            Expr::AggregateFunction(call) => call.params.order_by.clone(),
                            _ => Vec::new(),
                        };
                        let order_by = list.as_ref().and_then(|list| list.order_by());
                        let order_range =
                            order_by.as_ref().map(|order| order.syntax().text_range());
                        let order_nodes: Vec<ast::Expr> = (order_by.iter())
                            .flat_map(|order| order.order_keys())
                            .filter_map(|key| key.expr())
                            .collect();
                        let lifted_before = self.liftings.len();
                        if !self.lift(
                            fname,
                            &chart,
                            &written,
                            &order,
                            &order_nodes,
                            order_range,
                            list.as_ref().and_then(|list| list.call_where()).as_ref(),
                            arg_scope.groups,
                            &mark_panel_names,
                            mark_lods,
                            range,
                        ) {
                            return None;
                        }
                        if self.liftings.len() > lifted_before {
                            let outer_gb_range =
                                call_group_by.as_ref().map(|gb| gb.syntax().text_range());
                            let placeholder =
                                if let Some((super::lod::ResolvedGrain::Coarser(_), _, _)) =
                                    &mark_outer_grain
                                {
                                    let field = match chart.to_field(schema) {
                                        Ok((_, field)) => field,
                                        Err(err) => {
                                            self.datafusion_error(range, err);
                                            return None;
                                        }
                                    };
                                    let id = self.next_lod_id;
                                    self.next_lod_id += 1;
                                    let placeholder_id = format!("$__lifting_lod_{id}");
                                    let placeholder_field = Arc::new(
                                        Field::new(
                                            &placeholder_id,
                                            field.data_type().clone(),
                                            true,
                                        )
                                        .with_metadata(field.metadata().clone()),
                                    );
                                    Some(Expr::Placeholder(
                                        datafusion::logical_expr::expr::Placeholder::new_with_field(
                                            placeholder_id,
                                            Some(placeholder_field),
                                        ),
                                    ))
                                } else {
                                    None
                                };
                            if let Some(lifting) = self.liftings.last_mut() {
                                lifting.extras = tooltip_extras;
                                lifting.printed.controls = controls_printed;
                                lifting.printed.tools = tools_printed;
                                lifting.printed.outer_group_by_range = outer_gb_range;
                                if let Some((super::lod::ResolvedGrain::Coarser(indices), _, _)) =
                                    &mark_outer_grain
                                {
                                    lifting.outer_grain = Some(indices.clone());
                                    lifting.printed.outer_grain = Some(indices.clone());
                                    lifting.placeholder = placeholder.clone();
                                }
                            }
                            if let Some(placeholder) = placeholder {
                                chart = placeholder;
                            }
                        } else if let Some((
                            super::lod::ResolvedGrain::Coarser(indices),
                            spec,
                            gb_range,
                        )) = mark_outer_grain
                        {
                            chart = self.hoist_resolved_lod_expr(
                                chart,
                                spec,
                                gb_range,
                                super::lod::ResolvedGrain::Coarser(indices),
                                scope,
                            )?;
                        }
                    } else if let Some(gb) = call_group_by {
                        let gb_range = gb.syntax().text_range();
                        if !self.check_lod_allowed(gb_range, scope) {
                            return None;
                        }
                        let spec = self.parse_lod_spec(&gb, scope)?;
                        return self.hoist_lod_expr(chart, spec, gb_range, scope);
                    }
                    if function.family == library::Family::Mark && !attached.is_empty() {
                        let overlays: Vec<Expr> =
                            attached.into_iter().map(|(expr, _)| expr).collect();
                        Some(library::avenger::layer_call(chart, overlays))
                    } else {
                        Some(chart)
                    }
                }
            },
            Planned::Window { func, args, result } => {
                if !scope.windows {
                    self.error(
                        range,
                        format!("Analytic function {fname} not allowed in {}", scope.clause),
                    );
                    return None;
                }
                // A window without `OVER` in a mark's channel takes its function's default.
                let over = over.unwrap_or_else(|| Window {
                    partition: match function.default_window {
                        Some(DefaultWindow::Position) => vec![lifting::mark_window("position")],
                        Some(DefaultWindow::Whole) | None => Vec::new(),
                    },
                    order: Vec::new(),
                    interval_order: false,
                    frame: WindowFrame::new(None),
                });
                Some(typed(over.window(func, args, null_treatment), result))
            }
        }
    }

    /// `expr`, the fragment of a constructor that `fills` one level down from its parameter, in the
    /// call of the parameter's own constructor that it fills, as `scale => pin(...)` is
    /// `scale => scale(pin => pin(...))`. A constructor of the parameter itself is `expr`.
    fn wrap(
        &mut self,
        expr: Expr,
        fills: &context::Fills,
        argument: Option<&context::Argument>,
        range: TextRange,
        schema: &DFSchema,
    ) -> Option<Expr> {
        let (Some(part), Some(target)) = (&fills.builds.part, fills.target) else {
            return Some(expr);
        };
        let library = self.library;
        let mut function = library.constructor(target)?.clone();
        // The wrapper's errors name it as the parameter does.
        let own = (argument.into_iter())
            .flat_map(|argument| &argument.param.takes.constructors)
            .find(|builds| builds.part.is_none());
        if let Some(own) = own {
            function.name = own.name.clone();
        }
        let args = vec![(Some(part.clone()), Arg::Value(expr))];
        match function.plan(args, false, false, self.context(schema)) {
            Ok(Planned::Scalar(expr)) => Some(expr),
            Ok(_) => None,
            Err(error) => {
                self.error(range, error.message);
                None
            }
        }
    }

    /// The error for an imported standard-module tool (such as `tools.tooltip(...)`) passed to a
    /// chart parameter other than `tools => [...]`.
    fn misplaced_builtin_tool(
        &self,
        argument: &context::Argument,
        call: &ast::CallExpr,
        name: &str,
    ) -> Option<String> {
        self.misplaced(argument, call, name)
    }

    /// Suggest an import for an unqualified call to a public standard library item.
    /// The quick fix goes after any leading `DECLARE` statements.
    fn report_unimported_item(
        &mut self,
        call: &ast::CallExpr,
        range: TextRange,
        written: &str,
        module: &str,
        canonical: &str,
    ) {
        let alias = module.rsplit('.').next().unwrap_or(module);
        let is_script = self.module_context.is_empty();
        let report = self
            .report(range, format!("`{written}` is in module `{module}`"))
            .help(format!(
                "import it with `IMPORT MODULE {module}.{canonical};` or `IMPORT MODULE {module};` \
                 and call `{alias}.{canonical}(...)`"
            ));
        if is_script {
            let edit = import_fix_edit(
                call.syntax(),
                &format!("IMPORT MODULE {module}.{canonical};"),
            );
            report.fix(format!("Import {module}.{canonical}"), vec![edit]);
        }
    }

    /// Reports that a qualified call like `tools.tooltip(...)` or `controls.slider(...)` needs
    /// `IMPORT MODULE avenger.tools;` or `IMPORT MODULE avenger.controls;`.
    fn report_unimported_module(
        &mut self,
        call: &ast::CallExpr,
        range: TextRange,
        written: &str,
        module: &str,
    ) {
        let is_script = self.module_context.is_empty();
        let report = self
            .report(
                range,
                format!("`{written}` requires importing module `{module}`"),
            )
            .help(format!("add `IMPORT MODULE {module};`"));
        if is_script {
            let edit = import_fix_edit(call.syntax(), &format!("IMPORT MODULE {module};"));
            report.fix(format!("Import {module}"), vec![edit]);
        }
    }

    /// The error of a call of a constructor named `name` in `argument`, whose parameter does not
    /// take it: what the parameter takes, and a parameter that takes the constructor, or where
    /// the constructor belongs. `None` for a name that no constructor has, and for a function of
    /// the library that no parameter near the argument takes as a constructor, as `LOG(x)`.
    fn misplaced(
        &self,
        argument: &context::Argument,
        call: &ast::CallExpr,
        name: &str,
    ) -> Option<String> {
        let library = self.library;
        let places = library.constructor_places(name);
        if places.is_empty() {
            return None;
        }
        // A call that the library's function of the name takes is that function's, as
        // `POW(10, 6)` in an explicit domain.
        let names: Vec<Option<String>> = (call.arg_list().iter())
            .flat_map(|list| list.arguments())
            .map(|argument| argument.label()?.text())
            .collect();
        if library
            .get(name)
            .is_some_and(|function| function.binds(&names))
        {
            return None;
        }
        // An argument of a function of GoogleSQL, as `CONCAT`, is outside the chart functions.
        if !argument.owner.function.family.is_chart() {
            return None;
        }
        let suggestion = context::suggestion(argument, name, library);
        if suggestion.is_none() && library.get(name).is_some() {
            return None;
        }
        let param = &argument.param;
        let takes = match param.forms(Some(3)) {
            Some(forms) => format!("`{}` takes {}", param.name, forms.sentence()),
            None => format!("`{}` takes no constructor", param.name),
        };
        Some(match suggestion {
            Some(suggestion) => {
                format!("{takes}, not `{name}(...)`. Did you mean {suggestion}?")
            }
            None => format!(
                "{takes}, not `{name}(...)`, which belongs in {}",
                places.join(" or ")
            ),
        })
    }

    /// The error of a literal `value` of `param`, a parameter of a chart function that takes
    /// constructors, when the parameter does not take its kind of value: what the parameter takes,
    /// and a constructor one level down whose first parameter takes the value, as
    /// `axis => title('Bill length')` for `axis => 'Bill length'`.
    pub(super) fn unaccepted(&self, param: &library::Param, value: &ast::Expr) -> Option<String> {
        let takes = &param.takes;
        if takes.constructors.is_empty() {
            return None;
        }
        let ast::Expr::Literal(literal) = value else {
            return None;
        };
        let text = literal.syntax().to_string();
        let string = literal.string_value();
        let kind = literal.kind()?;
        // Whether a type of a value takes the literal.
        let fits = |ty: &Ty| match kind {
            ast::LiteralKind::String => matches!(ty, Ty::String | Ty::Any),
            ast::LiteralKind::True | ast::LiteralKind::False => matches!(ty, Ty::Bool | Ty::Any),
            ast::LiteralKind::Int | ast::LiteralKind::Float => {
                matches!(ty, Ty::Int64 | Ty::Float64 | Ty::Any)
            }
            _ => true,
        };
        let found = match kind {
            ast::LiteralKind::String => text.clone(),
            ast::LiteralKind::True | ast::LiteralKind::False => "a Boolean".to_string(),
            ast::LiteralKind::Int | ast::LiteralKind::Float => "a number".to_string(),
            _ => return None,
        };
        let named = string
            .as_ref()
            .is_some_and(|string| takes.strings.iter().any(|value| value == string));
        if named || takes.values.iter().any(fits) {
            return None;
        }
        let forms = param.forms(Some(3))?;
        let mut message = format!("`{}` takes {}, not {found}", param.name, forms.sentence());
        // A constructor one level down whose first parameter takes the literal.
        let library = self.library;
        let hint = (takes.constructors.iter())
            .filter(|builds| builds.part.is_some() && !builds.array)
            .find(|builds| {
                let first = (library.constructor(&builds.constructor))
                    .and_then(|constructor| constructor.forms.first())
                    .and_then(|form| form.signature.args.first())
                    .filter(|first| !first.named_only);
                match first.map(|first| &first.accept) {
                    Some(accept) if accept.is_string_enum() => {
                        accept.string_enum_values().is_some_and(|values| {
                            string
                                .as_deref()
                                .is_some_and(|string| values.contains(&string))
                        })
                    }
                    Some(library::Accept::Value(ty)) => fits(ty),
                    _ => false,
                }
            });
        if let Some(builds) = hint {
            message.push_str(&format!(
                ". Did you mean `{} => {}({text})`?",
                param.name, builds.name
            ));
        }
        Some(message)
    }

    /// The `OVER` clause of a call of the function `name`.
    pub(super) fn over(
        &mut self,
        over: &ast::OverClause,
        name: &str,
        clause: Over,
        scope: Scope,
    ) -> Option<Window> {
        let range = over.syntax().text_range();
        // A window's keys take no aggregate and no window function.
        let keys = Scope {
            aggregates: false,
            windows: false,
            ..scope
        };
        self.place(range, PlaceKind::OrderKey, &keys, None);
        if let Some(caller) = self.caller_window.clone() {
            return self.caller_over(over, name, clause, scope, &caller);
        }
        // A window in a mark's channel can add to `panel`, `position`, or `series`, the windows of
        // the call, which the branch of the call resolves.
        let mut named: Option<String> = None;
        let (spec, ranked) = match self.categories.clone() {
            Some(ranked) => {
                let (spec, named) = self.category_window(over)?;
                (spec, named.then_some(ranked))
            }
            None if scope.marked => {
                let (spec, name) = self.mark_window(over)?;
                named = name;
                (spec, None)
            }
            None => (self.window_syntax(over)?, None),
        };
        if self.categories.is_some() && spec.partition.is_some() {
            self.error(
                range,
                "A window in the keep of lump runs over the categories of the lump's partition, \
                 so it takes no PARTITION BY",
            );
            return None;
        }
        let mut partition = Vec::new();
        for expr in spec.partition.iter().flat_map(|p| p.exprs()) {
            if self.plural(&expr) {
                partition.extend(
                    self.selected_items(&expr, scope)?
                        .into_iter()
                        .map(|item| Some(item.expr)),
                );
            } else {
                partition.push(self.expr(&expr, scope));
            }
        }
        let order = match (&spec.order, ranked) {
            (_, Some(ranked)) => Some(ranked),
            (Some(order), None) => self.sort_keys(order, scope),
            (None, None) => Some(Vec::new()),
        };
        let (order_need, frame_allowed) = match clause {
            Over::Required { order_by, frame } | Over::Optional { order_by, frame } => {
                (order_by, frame)
            }
            Over::Forbidden => (Need::Allowed, true),
        };
        let frame = match &spec.frame {
            Some(frame) if !frame_allowed => {
                self.error(
                    frame.syntax().text_range(),
                    if matches!(name,"BIT_AND"|"BIT_OR"|"BIT_XOR") {
                        format!("Window framing clause is not allowed if DISTINCT is specified for {name}")
                    } else {
                        format!("Window framing clause is not allowed for analytic function {name}")
                    },
                );
                return None;
            }
            Some(frame) => Some(self.frame(frame, scope)?),
            None => None,
        };
        let mut partition: Vec<Expr> = partition.into_iter().collect::<Option<_>>()?;
        for key in &partition {
            self.check_key(key, scope, range, "PARTITION BY")?;
        }
        if let Some(name) = &named {
            partition = vec![lifting::mark_window(name)];
        }
        let mut order = order?;
        // DataFusion requires numeric keys for its ordered window frames.
        // Keep the SQL constraint when a caller supplies a frame later.
        let mut interval_order = false;
        for key in &mut order {
            key.expr = match self.type_of(&key.expr, scope) {
                Some(DataType::Duration(_)) => cast(key.expr.clone(), DataType::Int64),
                Some(DataType::Interval(datafusion::arrow::datatypes::IntervalUnit::YearMonth)) => {
                    library::interval::MONTH_COUNT.call(vec![key.expr.clone()])
                }
                _ => continue,
            };
            interval_order = true;
        }
        match order_need {
            // A window over a window of a mark call takes its default order.
            Need::Required if order.is_empty() && named.is_none() => {
                self.error(
                    range,
                    format!("Window ORDER BY is required for analytic function {name}"),
                );
                return None;
            }
            Need::Forbidden if !order.is_empty() => {
                self.error(
                    range,
                    format!("Window ORDER BY is not allowed for analytic function {name}"),
                );
                return None;
            }
            _ => {}
        }
        // A mark supplies the order later, when it lifts the channel.
        let ordered = !order.is_empty() || (named.is_some() && name == "NTH_VALUE");
        let frame = frame.unwrap_or_else(|| WindowFrame::new(ordered.then_some(false)));
        self.check_frame(&frame, interval_order, range)?;
        Some(Window {
            interval_order,
            partition,
            order,
            frame,
        })
    }

    fn check_frame(
        &mut self,
        frame: &WindowFrame,
        interval_order: bool,
        range: TextRange,
    ) -> Option<()> {
        let offset = |bound: &WindowFrameBound| matches!(bound, WindowFrameBound::Preceding(v) | WindowFrameBound::Following(v) if !v.is_null());
        if interval_order
            && frame.units == WindowFrameUnits::Range
            && (offset(&frame.start_bound) || offset(&frame.end_bound))
        {
            self.error(
                range,
                "An offset RANGE frame requires a numeric ORDER BY key",
            );
            return None;
        }
        Some(())
    }

    /// The window of an `OVER` clause in the body of a window function, which reads the window of
    /// the function's call, `caller`, by its name, and adds a frame to it. A call of a function
    /// that takes a frame gives one, since the call's `ORDER BY` would otherwise end its default
    /// frame at each row.
    fn caller_over(
        &mut self,
        over: &ast::OverClause,
        name: &str,
        clause: Over,
        scope: Scope,
        caller: &CallerWindow,
    ) -> Option<Window> {
        let range = over.syntax().text_range();
        let window = &caller.name;
        let spec = over.window_spec();
        let named = match &spec {
            Some(spec) => spec.name_ref(),
            None => over.name_ref(),
        };
        let reads_caller = (named.and_then(|named| named.text()))
            .is_some_and(|text| text.eq_ignore_ascii_case(window));
        if !reads_caller {
            self.report(
                range,
                format!(
                    "A window call in the body of a window function reads the window of its call, {window}"
                ),
            )
            .help(format!(
                "write `OVER {window}`, or `OVER ({window} ROWS BETWEEN ...)` to add a frame"
            ));
            return None;
        }
        if let Some(spec) = &spec {
            if spec.partition_by().is_some() || spec.order_by().is_some() {
                self.report(
                    spec.syntax().text_range(),
                    format!(
                        "A window in the body of a window function adds only a frame to {window}"
                    ),
                )
                .help("the call of a window function gives its PARTITION BY and ORDER BY");
                return None;
            }
        }
        let (order_need, frame_allowed) = match clause {
            Over::Required { order_by, frame } | Over::Optional { order_by, frame } => {
                (order_by, frame)
            }
            Over::Forbidden => (Need::Allowed, true),
        };
        let frame = match spec.as_ref().and_then(|spec| spec.frame()) {
            Some(frame) if !frame_allowed => {
                self.error(
                    frame.syntax().text_range(),
                    if matches!(name,"BIT_AND"|"BIT_OR"|"BIT_XOR") {
                        format!("Window framing clause is not allowed if DISTINCT is specified for {name}")
                    } else {
                        format!("Window framing clause is not allowed for analytic function {name}")
                    },
                );
                return None;
            }
            Some(frame) => self.frame(&frame, scope)?,
            None if frame_allowed => {
                self.report(
                    range,
                    format!("{name} over the window of a window function's call takes a frame"),
                )
                .help(format!(
                    "an ORDER BY of the call would end its default frame at each row: write `OVER ({window} ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING)` for the whole partition, or `OVER ({window} ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW)` for the rows up to each row"
                ));
                return None;
            }
            None => WindowFrame::new((!caller.order.is_empty()).then_some(false)),
        };
        match order_need {
            Need::Required if caller.order.is_empty() => {
                self.error(
                    range,
                    format!("Window ORDER BY is required for analytic function {name}"),
                );
                return None;
            }
            Need::Forbidden if !caller.order.is_empty() && !caller.at_create => {
                self.error(
                    range,
                    format!("Window ORDER BY is not allowed for analytic function {name}"),
                );
                return None;
            }
            _ => {}
        }
        self.check_frame(&frame, caller.interval_order, range)?;
        Some(Window {
            interval_order: caller.interval_order,
            partition: caller.partition.clone(),
            order: caller.order.clone(),
            frame,
        })
    }

    /// The window of an `OVER` clause in the `keep` of a lump, and whether it is or adds to the
    /// window `ranked`, the only named window there.
    fn category_window(&mut self, over: &ast::OverClause) -> Option<(WindowSyntax, bool)> {
        let unknown = |pass: &mut Self, name: &ast::NameRef| {
            let text = name.text().unwrap_or_default();
            pass.error(
                name.syntax().text_range(),
                format!("Unrecognized window alias {text}; the keep of lump has the window ranked"),
            );
        };
        let ranked = |name: &ast::NameRef| {
            name.text()
                .is_some_and(|t| t.eq_ignore_ascii_case("ranked"))
        };
        if let Some(name) = over.name_ref() {
            if !ranked(&name) {
                unknown(self, &name);
                return None;
            }
            let none = WindowSyntax {
                partition: None,
                order: None,
                frame: None,
            };
            return Some((none, true));
        }
        let spec = over.window_spec()?;
        let own = WindowSyntax {
            partition: spec.partition_by(),
            order: spec.order_by(),
            frame: spec.frame(),
        };
        match spec.name_ref() {
            Some(name) if ranked(&name) => {
                if own.order.is_some() {
                    self.error(
                        spec.syntax().text_range(),
                        "ORDER BY cannot be specified when the named window ranked has one",
                    );
                    return None;
                }
                Some((own, true))
            }
            Some(name) => {
                unknown(self, &name);
                None
            }
            None => Some((own, false)),
        }
    }

    /// The window of an `OVER` clause in a mark's channel, and the window of the call, `panel`,
    /// `position`, or `series`, that it is or adds to.
    fn mark_window(&mut self, over: &ast::OverClause) -> Option<(WindowSyntax, Option<String>)> {
        let call_window = |name: &ast::NameRef| {
            name.text()
                .map(|text| text.to_ascii_lowercase())
                .filter(|text| matches!(text.as_str(), "panel" | "position" | "series"))
        };
        if let Some(name) = over.name_ref() {
            let Some(window) = call_window(&name) else {
                return self.named_window(&name).map(|spec| (spec, None));
            };
            let none = WindowSyntax {
                partition: None,
                order: None,
                frame: None,
            };
            return Some((none, Some(window)));
        }
        let spec = over.window_spec()?;
        match spec.name_ref().as_ref().and_then(call_window) {
            Some(window) => {
                if spec.partition_by().is_some() {
                    self.error(
                        spec.syntax().text_range(),
                        "If a window has a PARTITION BY, it cannot reference a named window",
                    );
                    return None;
                }
                let own = WindowSyntax {
                    partition: None,
                    order: spec.order_by(),
                    frame: spec.frame(),
                };
                Some((own, Some(window)))
            }
            None => {
                let range = spec.syntax().text_range();
                self.extend_window(&spec, range).map(|spec| (spec, None))
            }
        }
    }

    /// The window of an `OVER` clause: its own specification, a named window of the `WINDOW`
    /// clause, or a named window that the specification adds to.
    fn window_syntax(&mut self, over: &ast::OverClause) -> Option<WindowSyntax> {
        if let Some(name) = over.name_ref() {
            return self.named_window(&name);
        }
        let spec = over.window_spec()?;
        let range = spec.syntax().text_range();
        self.extend_window(&spec, range)
    }

    /// The window `spec`, after the named window that it names, which it adds to.
    pub(crate) fn extend_window(
        &mut self,
        spec: &ast::WindowSpec,
        range: TextRange,
    ) -> Option<WindowSyntax> {
        let own = WindowSyntax {
            partition: spec.partition_by(),
            order: spec.order_by(),
            frame: spec.frame(),
        };
        let Some(name) = spec.name_ref() else {
            return Some(own);
        };
        let base = self.named_window(&name)?;
        let text = name.text().unwrap_or_default();
        if own.partition.is_some() {
            self.error(
                range,
                "If a window has a PARTITION BY, it cannot reference a named window",
            );
            return None;
        }
        if base.frame.is_some() {
            self.error(
                range,
                format!("The window {text} has a frame, so no window can add to it"),
            );
            return None;
        }
        if base.order.is_some() && own.order.is_some() {
            self.error(
                range,
                format!("ORDER BY cannot be specified when the named window {text} has one"),
            );
            return None;
        }
        Some(WindowSyntax {
            partition: base.partition,
            order: own.order.or(base.order),
            frame: own.frame,
        })
    }

    /// The named window `name` of the `WINDOW` clause of the operator.
    pub(crate) fn named_window(&mut self, name: &ast::NameRef) -> Option<WindowSyntax> {
        let text = name.text()?;
        let found = (self.windows.iter().rev())
            .find(|(window, _)| window.eq_ignore_ascii_case(&text))
            .map(|(_, syntax)| syntax.clone());
        if found.is_none() {
            self.error(
                name.syntax().text_range(),
                format!("Unrecognized window alias {text}"),
            );
        }
        found
    }

    fn frame(&mut self, frame: &ast::Frame, scope: Scope) -> Option<WindowFrame> {
        let units = match frame.rows_kw() {
            Some(_) => WindowFrameUnits::Rows,
            None => WindowFrameUnits::Range,
        };
        let start = self.frame_bound(frame.start()?, scope, units)?;
        let end = match frame.end() {
            Some(end) => self.frame_bound(end, scope, units)?,
            None => WindowFrameBound::CurrentRow,
        };
        Some(WindowFrame::new_bounds(units, start, end))
    }

    fn frame_bound(
        &mut self,
        bound: ast::FrameBound,
        scope: Scope,
        units: WindowFrameUnits,
    ) -> Option<WindowFrameBound> {
        let preceding = bound.preceding_kw().is_some();
        if bound.current_kw().is_some() {
            return Some(WindowFrameBound::CurrentRow);
        }
        if bound.unbounded_kw().is_some() {
            return Some(match preceding {
                true => WindowFrameBound::Preceding(ScalarValue::UInt64(None)),
                false => WindowFrameBound::Following(ScalarValue::UInt64(None)),
            });
        }
        let expr = bound.expr()?;
        let range = expr.syntax().text_range();
        let value = self.expr(&expr, scope)?;
        let n = match value {
            Expr::Literal(ScalarValue::Int64(Some(n)), _) => n,
            // A `NOT AGGREGATE` parameter of a window function, whose call gives the literal.
            Expr::Placeholder(_) if self.caller_window.as_ref().is_some_and(|c| c.at_create) => 0,
            _ => {
                let in_window_function = self.caller_window.is_some();
                let diagnostic = self.report(
                    range,
                    "avenger-sql takes the bounds of a window frame as integer literals",
                );
                if in_window_function {
                    diagnostic.help("a NOT AGGREGATE parameter of a window function in a frame bound takes an integer literal");
                }
                return None;
            }
        };
        if n < 0 {
            self.error(range, "Window frame offset must be non-negative");
            return None;
        }
        // DataFusion coerces string bounds to the ORDER BY key's type. A
        // UInt64 RANGE offset against a signed key looks like overflow
        // and silently makes the frame unbounded.
        let value = if units == WindowFrameUnits::Range {
            ScalarValue::Utf8(Some(n.to_string()))
        } else {
            ScalarValue::UInt64(Some(n as u64))
        };
        Some(match preceding {
            true => WindowFrameBound::Preceding(value),
            false => WindowFrameBound::Following(value),
        })
    }
}

/// The syntax of a window: its `PARTITION BY`, its `ORDER BY` and its frame, which the pass plans
/// in the scope of each call that reads it.
#[derive(Clone, Debug)]
pub(crate) struct WindowSyntax {
    pub partition: Option<ast::PartitionBy>,
    pub order: Option<ast::OrderBy>,
    pub frame: Option<ast::Frame>,
}

/// The aggregate `aggregate` of `ARRAY_AGG` or `STRING_AGG` with `LIMIT n`: the first `n`
/// values in its order, as a slice of the array of its values.
fn limited(name: &str, aggregate: AggregateFunction, n: Expr) -> Expr {
    use datafusion::functions_nested::expr_fn::{array_slice, array_to_string};
    let one = int(1);
    if !name.eq_ignore_ascii_case("STRING_AGG") {
        return array_slice(Expr::AggregateFunction(aggregate), one, n, None);
    }
    // STRING_AGG leaves out `NULL` values, which the array of its values doesn't count.
    let params = aggregate.params;
    let value = params.args[0].clone();
    let delimiter = params.args[1].clone();
    let kept = value.clone().is_not_null();
    let filter = match params.filter {
        Some(filter) => filter.and(kept),
        None => kept,
    };
    let values = Expr::AggregateFunction(AggregateFunction::new_udf(
        datafusion::functions_aggregate::array_agg::array_agg_udaf(),
        vec![value],
        params.distinct,
        Some(Box::new(filter)),
        params.order_by,
        None,
    ));
    array_to_string(array_slice(values, one, n, None), delimiter)
}

/// Arrow keys distinguish signed zeros, even inside a nested struct.
fn native_key(ty: &Ty) -> bool {
    match ty {
        Ty::Float64 => false,
        Ty::Array(element) => native_key(element),
        Ty::Struct(fields) => fields.iter().all(|(_, field)| native_key(field)),
        _ => true,
    }
}

/// In a positive filter, expose an equality key to join planning. A
/// struct with a null field can never compare true, even to itself. Check
/// that on the local column alone so decorrelation can push the filter
/// below the join. Under NOT or OR we need the full three-valued result.
fn struct_join_keys(predicate: Expr, schema: &DFSchema) -> Expr {
    use datafusion::logical_expr::Operator;
    match predicate {
        Expr::BinaryExpr(b) if b.op == Operator::And => {
            struct_join_keys(*b.left, schema).and(struct_join_keys(*b.right, schema))
        }
        Expr::ScalarFunction(f) if f.name() == "$struct_equal" => {
            let [left, right] = f.args.as_slice() else {
                return Expr::ScalarFunction(f);
            };
            let column = match (left, right) {
                (c @ Expr::Column(_), _) | (_, c @ Expr::Column(_)) => c,
                _ => return Expr::ScalarFunction(f),
            };
            let ty = column
                .get_type(schema)
                .ok()
                .and_then(|ty| Ty::of_arrow(&ty));
            if !ty.as_ref().is_some_and(native_key) {
                return Expr::ScalarFunction(f);
            }
            left.clone()
                .eq(right.clone())
                .and(library::subquery::struct_equal(
                    column.clone(),
                    column.clone(),
                ))
        }
        other => other,
    }
}

/// `subquery` with its one column cast to `ty`.
fn cast_subquery(subquery: Subquery, ty: &Ty) -> Option<Subquery> {
    let plan = subquery.subquery.as_ref().clone();
    let column = plan.schema().columns().into_iter().next()?;
    let name = column.name.clone();
    let mut builder = LogicalPlanBuilder::from(plan);
    let column = Expr::Column(column);
    if ty.contains_struct() {
        // A semi join must discard candidates that cannot compare true.
        builder = builder
            .filter(library::subquery::struct_equal(
                column.clone(),
                column.clone(),
            ))
            .ok()?;
    }
    let target = ty.arrow();
    let value = if column.get_type(builder.schema()).ok()? == target {
        column
    } else if ty.contains_struct() {
        library::structure::positional(column, target)
    } else {
        cast(column, target)
    };
    let plan = builder
        .project(vec![value.alias(name)])
        .and_then(|b| b.build())
        .ok()?;
    Some(build::subquery(plan))
}

/// The outcome of a lookup of a name in one scope.
enum Lookup {
    /// The expression of the names, the number of names that it reads, and any open-struct bound.
    Found(Expr, usize, Option<Ty>),
    /// The scope has no such name.
    Missing,
    /// An error, which the lookup reported.
    Failed,
}

/// The columns of an enclosing query in the scope of a nested one.
#[derive(Clone, Debug)]
pub(crate) struct Outer {
    pub columns: Vec<Col>,
    pub vars: Vec<RangeVar>,
    pub schema: Option<DFSchema>,
    /// The clause of a `MATCH_RECOGNIZE` whose expression holds the subquery, `DEFINE` or
    /// `MEASURES`, whose columns the subquery can't read.
    pub match_recognize: Option<super::match_recognize::Clause>,
    /// The clause whose expression holds the subquery, such as `pipe WHERE clause`.
    pub clause: &'static str,
    /// The `GROUP ROWS` that the subquery reads, when it reads the rows of the group of the
    /// pipe `AGGREGATE` whose item holds it.
    pub group_rows: Option<super::group_rows::Read>,
}

impl Outer {
    pub(crate) fn of(scope: Scope) -> Self {
        Self {
            columns: scope.columns.to_vec(),
            vars: scope.vars.to_vec(),
            schema: scope.schema.cloned(),
            match_recognize: None,
            clause: scope.clause,
            group_rows: None,
        }
    }
}

/// `expr`, of the columns of an enclosing query of the schema `schema`, as the outer references of
/// a nested query.
fn outer_reference(expr: Expr, schema: Option<&DFSchema>) -> Option<Expr> {
    use datafusion::common::tree_node::{Transformed, TreeNode};
    let schema = schema?;
    expr.transform_up(|e| match e {
        Expr::Column(column) => {
            let field = schema.field_from_column(&column)?.clone();
            Ok(Transformed::yes(Expr::OuterReferenceColumn(field, column)))
        }
        other => Ok(Transformed::no(other)),
    })
    .ok()
    .map(|t| t.data)
}

/// The `OVER` clause of a window call.
pub(crate) struct Window {
    pub partition: Vec<Expr>,
    pub order: Vec<SortExpr>,
    pub interval_order: bool,
    frame: WindowFrame,
}

impl Window {
    fn window(
        self,
        func: WindowFunctionDefinition,
        args: Vec<Expr>,
        null_treatment: Option<NullTreatment>,
    ) -> Expr {
        let mut window = WindowFunction::new(func, args);
        window.params.partition_by = self.partition;
        window.params.order_by = self.order;
        window.params.window_frame = self.frame;
        window.params.null_treatment = null_treatment;
        Expr::from(window)
    }
}

/// The text of a `TIMESTAMP` literal as Arrow parses it, and whether it has a time zone: a `T`
/// between the date and the time, an offset `+HH` as `+HH:00`, and `UTC` as `+00:00`.
fn timestamp_text(text: &str) -> (String, bool) {
    let text = text.trim();
    let (civil, offset) = match text.strip_suffix("UTC") {
        Some(civil) => (civil.trim_end(), Some("+00:00".to_string())),
        None => {
            // An offset after the date: `+HH`, `+HH:MM`, `-HH`, `-HH:MM` or `Z`.
            let split = (text.char_indices().skip(10))
                .find(|(_, c)| matches!(c, '+' | '-' | 'Z'))
                .map(|(at, _)| at);
            match split {
                Some(at) => {
                    let offset = &text[at..];
                    let offset = match offset.len() {
                        3 => format!("{offset}:00"),
                        _ => offset.to_string(),
                    };
                    (text[..at].trim_end(), Some(offset))
                }
                None => (text, None),
            }
        }
    };
    let mut civil = civil.replacen(' ', "T", 1);
    if !civil.contains('T') {
        civil.push_str("T00:00:00");
    }
    match offset {
        Some(offset) => (format!("{civil}{offset}"), true),
        None => (civil, false),
    }
}

/// Whether the key `key` of an `ORDER BY` sorts ascending, and whether its `NULL`s come first,
/// which they do in an ascending order unless it says `NULLS LAST`.
pub(crate) fn direction(key: &ast::OrderKey) -> (bool, bool) {
    let asc = key.desc_kw().is_none();
    let nulls_first = match (key.first_kw(), key.last_kw()) {
        (Some(_), _) => true,
        (_, Some(_)) => false,
        _ => asc,
    };
    (asc, nulls_first)
}

/// The name of a select item without an alias: the last name of a path, the name of a field, or
/// the empty string.
pub(crate) fn inferred_name(expr: &ast::Expr) -> String {
    match expr {
        ast::Expr::PathExpr(path) => path
            .path()
            .and_then(|path| path.names())
            .and_then(|names| names.last().cloned())
            .unwrap_or_default(),
        ast::Expr::FieldExpr(field) => field
            .name_ref()
            .and_then(|name| name.text())
            .unwrap_or_default(),
        // As in GoogleSQL, `(x)` is named after `x`.
        ast::Expr::ParenExpr(paren) => paren.expr().map(|e| inferred_name(&e)).unwrap_or_default(),
        _ => String::new(),
    }
}

/// The date part that `expr` writes, as in `MONTH` or `WEEK(MONDAY)`.
pub(crate) fn date_part(expr: &ast::Expr) -> Option<DatePart> {
    match expr {
        ast::Expr::PathExpr(path) => {
            let names = path.path()?.names()?;
            match names.as_slice() {
                [name] => DatePart::parse(name, None),
                _ => None,
            }
        }
        ast::Expr::CallExpr(call) => {
            let names = call.path()?.names()?;
            let [name] = names.as_slice() else {
                return None;
            };
            let mut arguments = call.arg_list()?.arguments();
            let day = arguments.next()?.syntax().text().to_string();
            if arguments.next().is_some() {
                return None;
            }
            DatePart::parse(name, Some(day.trim()))
        }
        _ => None,
    }
}

/// Whether GoogleSQL casts a value of `from` to `to`.
fn castable(from: &Ty, to: &Ty) -> bool {
    if let Some(allowed) = library::union::union_castable(from, to) {
        return allowed;
    }
    let from = if from.is_narrow_string() {
        &Ty::String
    } else {
        from
    };
    use Ty::*;
    let numeric = |ty: &Ty| matches!(ty, Int64 | Float64 | Numeric | BigNumeric);
    match (from, to) {
        (Null, _) => true,
        (a, b) if a == b => true,
        (Calendar | Fixed, Interval) => true,
        (a, b) if numeric(a) && numeric(b) => true,
        (Bool, Int64) | (Int64, Bool) => true,
        (String, Array(_) | Struct(_)) | (Array(_) | Struct(_), String) => false,
        (String, _) | (_, String) => true,
        (Date, Datetime | Timestamp) | (Datetime, Date | Time | Timestamp) => true,
        (Timestamp, Date | Datetime | Time) => true,
        (Array(a), Array(b)) => castable(a, b),
        (Struct(a), Struct(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|((_, a), (_, b))| castable(a, b))
        }
        _ => false,
    }
}

/// The ranges of the string literals of `expr`: itself, or the items of an array.
fn string_literals(expr: &ast::Expr) -> Vec<TextRange> {
    match expr {
        ast::Expr::ArrayExpr(array) => array
            .exprs()
            .filter_map(|item| string_literal(&item))
            .collect(),
        expr => string_literal(expr).into_iter().collect(),
    }
}

// The source check in the caller excludes an explicit ROUND. The cast
// planner inserts a round before converting floating parameters to INT64.
fn nth_parameter(expr: &Expr) -> bool {
    match expr {
        Expr::Placeholder(_) => true,
        Expr::Cast(c) => nth_parameter(&c.expr),
        Expr::TryCast(c) => nth_parameter(&c.expr),
        Expr::ScalarFunction(f) if f.name() == "round" && f.args.len() == 1 => {
            nth_parameter(&f.args[0])
        }
        _ => false,
    }
}

// Unary plus preserves a numeric literal, just like parentheses.
pub(super) fn literal_operand(mut expr: ast::Expr) -> Option<ast::Expr> {
    loop {
        match unparen(expr)? {
            ast::Expr::PrefixExpr(p) if p.operator()? == PrefixOp::Plus => expr = p.expr()?,
            other => return Some(other),
        }
    }
}

pub(super) fn number_token(expr: ast::Expr) -> Option<(ast::Literal, bool)> {
    let (expr, negative) = match literal_operand(expr)? {
        // A minus belongs to the token only when applied directly to a number.
        ast::Expr::PrefixExpr(p) if p.operator()? == PrefixOp::Neg => (p.expr()?, true),
        e => (e, false),
    };
    let ast::Expr::Literal(lit) = expr else {
        return None;
    };
    matches!(lit.kind()?, LiteralKind::Float | LiteralKind::Int).then_some((lit, negative))
}

fn struct_arguments(s: &ast::Expr) -> Option<Vec<ast::Expr>> {
    match unparen(s.clone())? {
        ast::Expr::StructExpr(e) if e.struct_entries().next().is_none() => {
            e.aliased_exprs().map(|a| a.expr()).collect()
        }
        ast::Expr::TupleExpr(e) => Some(e.exprs().collect()),
        _ => None,
    }
}

pub(super) fn inferred_list(expr: &ast::Expr) -> bool {
    fn literal(expr: ast::Expr) -> bool {
        match unparen(expr) {
            // Typed literals fix the element type even without ARRAY<T>.
            Some(ast::Expr::Literal(_)) => true,
            Some(ast::Expr::TupleExpr(t)) => t.exprs().all(literal),
            Some(ast::Expr::ArrayExpr(a)) => a.ty().is_none() && a.exprs().all(literal),
            Some(ast::Expr::StructExpr(s)) => {
                s.struct_entries().next().is_none()
                    && s.braced_fields()
                        .is_none_or(|b| b.braced_fields().all(|f| f.expr().is_some_and(literal)))
                    && s.aliased_exprs().all(|e| e.expr().is_some_and(literal))
            }
            Some(expr) => number_token(expr).is_some(),
            None => false,
        }
    }
    matches!(unparen(expr.clone()),Some(ast::Expr::ArrayExpr(a)) if a.ty().is_none() && a.exprs().all(literal))
}

fn same_fields(a: &Ty, b: &Ty) -> bool {
    match (a, b) {
        (Ty::Struct(a), Ty::Struct(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|((_, x), (_, y))| same_fields(x, y))
        }
        (Ty::Array(a), Ty::Array(b)) => same_fields(a, b),
        _ => a == b,
    }
}

pub(super) fn unparen(mut expr: ast::Expr) -> Option<ast::Expr> {
    while let ast::Expr::ParenExpr(p) = expr {
        expr = p.expr()?;
    }
    Some(expr)
}

/// The value of `expr` when it is a string literal.
pub(super) fn literal_string(expr: &ast::Expr) -> Option<String> {
    match expr {
        ast::Expr::Literal(literal) => literal.string_value().map(|value| value.to_string()),
        _ => None,
    }
}

fn is_typst_syntax(expr: &ast::Expr) -> bool {
    match expr {
        ast::Expr::Literal(literal) => (literal.string_value())
            .is_some_and(|value| value.eq_ignore_ascii_case(library::TEXT_SYNTAX.typst)),
        _ => false,
    }
}

/// The range of `expr` when it is a string literal, as `'normalize'` or `'a' 'b'`.
pub(super) fn string_literal(expr: &ast::Expr) -> Option<TextRange> {
    match expr {
        ast::Expr::Literal(literal) if literal.kind() == Some(ast::LiteralKind::String) => {
            Some(literal.syntax().text_range())
        }
        _ => None,
    }
}

/// The Arrow type of values of the common type `ty` and the Arrow types `arrows`, such as the
/// columns of the inputs of a set operation or the results of a `CASE`: theirs when they all
/// have one of `ty`, such as a host's `Utf8`, and else the Arrow type of `ty`, so values of two
/// layouts of one type meet in one.
pub(crate) fn common_arrow(ty: &Ty, arrows: &[DataType]) -> DataType {
    let compatible = |dt: &DataType| match ty {
        Ty::String | Ty::StringLiteral(_) => {
            matches!(
                dt,
                DataType::Utf8 | DataType::Utf8View | DataType::LargeUtf8
            )
        }
        Ty::Union(_) if ty.is_string_enum() => {
            matches!(
                dt,
                DataType::Utf8 | DataType::Utf8View | DataType::LargeUtf8
            )
        }
        Ty::Bytes | Ty::Chart | Ty::Geometry => {
            matches!(
                dt,
                DataType::Binary | DataType::BinaryView | DataType::LargeBinary
            )
        }
        _ => library::exact_field(&types::plain(dt.clone()), ty),
    };
    match arrows.split_first() {
        Some((first, rest)) if compatible(first) && rest.iter().all(|arrow| arrow == first) => {
            first.clone()
        }
        _ => ty.arrow(),
    }
}

/// Builds a [`TextEdit`](avenger_sql_syntax::TextEdit) that inserts `import_stmt` into the
/// script containing `node`, placed after any leading `DECLARE` statements so the edit keeps
/// GoogleSQL's `DECLARE`-first statement order intact.
fn import_fix_edit(
    node: &avenger_sql_syntax::SyntaxNode,
    import_stmt: &str,
) -> avenger_sql_syntax::TextEdit {
    let Some(root) = node.ancestors().last() else {
        return avenger_sql_syntax::TextEdit::new(
            TextRange::empty(0.into()),
            format!("{import_stmt}\n"),
        );
    };
    let mut last_declare: Option<avenger_sql_syntax::SyntaxNode> = None;
    for stmt in root.children().filter_map(ast::Stmt::cast) {
        if let ast::Stmt::DeclareStmt(decl) = stmt {
            last_declare = Some(decl.syntax().clone());
        } else {
            break;
        }
    }
    let Some(decl) = last_declare else {
        return avenger_sql_syntax::TextEdit::new(
            TextRange::empty(0.into()),
            format!("{import_stmt}\n"),
        );
    };
    let mut end = decl.text_range().end();
    let mut cursor = decl.next_sibling_or_token();
    while let Some(elem) = cursor {
        match elem.kind() {
            avenger_sql_syntax::SyntaxKind::WHITESPACE
            | avenger_sql_syntax::SyntaxKind::COMMENT => {
                cursor = elem.next_sibling_or_token();
            }
            avenger_sql_syntax::SyntaxKind::SEMICOLON => {
                end = elem.text_range().end();
                break;
            }
            _ => break,
        }
    }
    avenger_sql_syntax::TextEdit::new(TextRange::empty(end), format!("\n{import_stmt}"))
}

/// Strip `Field` metadata from `List` item fields (recursively inside structs/lists) so
/// DataFusion's `first_value` / `array_agg` accumulators match their logical return schemas
/// before `structure::positional_field` restores the full target `Field`.
fn strip_list_item_metadata(dt: &DataType) -> DataType {
    match dt {
        DataType::List(f) => DataType::List(Arc::new(Field::new(
            f.name(),
            strip_list_item_metadata(f.data_type()),
            f.is_nullable(),
        ))),
        DataType::Struct(fields) => DataType::Struct(
            fields
                .iter()
                .map(|f| {
                    Arc::new(
                        f.as_ref()
                            .clone()
                            .with_data_type(strip_list_item_metadata(f.data_type())),
                    )
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Whether `expr` reads any row of the caller's input (columns or correlated subqueries).
/// `DECLARE` variables are `Expr::Placeholder` and do not read rows.
fn expr_reads_rows(expr: &Expr) -> bool {
    use datafusion::common::tree_node::{TreeNode, TreeNodeRecursion};
    let mut reads = false;
    let _ = expr.apply(|node| match node {
        Expr::Column(_) | Expr::OuterReferenceColumn(_, _) => {
            reads = true;
            Ok(TreeNodeRecursion::Stop)
        }
        Expr::ScalarSubquery(sub) | Expr::Exists(Exists { subquery: sub, .. }) => {
            if !sub.subquery.all_out_ref_exprs().is_empty() {
                reads = true;
                return Ok(TreeNodeRecursion::Stop);
            }
            Ok(TreeNodeRecursion::Continue)
        }
        Expr::InSubquery(in_sub) => {
            if !in_sub.subquery.subquery.all_out_ref_exprs().is_empty() {
                reads = true;
                return Ok(TreeNodeRecursion::Stop);
            }
            Ok(TreeNodeRecursion::Continue)
        }
        _ => Ok(TreeNodeRecursion::Continue),
    });
    reads
}

#[cfg(test)]
mod tests {
    use super::timestamp_text;

    #[test]
    fn timestamp_literals_take_an_offset() {
        let text = |text: &str| timestamp_text(text);
        assert_eq!(
            text("2024-01-30 10:00:00+00"),
            ("2024-01-30T10:00:00+00:00".into(), true)
        );
        assert_eq!(
            text("2024-01-30 10:00:00-07:30"),
            ("2024-01-30T10:00:00-07:30".into(), true)
        );
        assert_eq!(
            text("2024-01-30 10:00:00 UTC"),
            ("2024-01-30T10:00:00+00:00".into(), true)
        );
        assert_eq!(
            text("2024-01-30 10:00:00"),
            ("2024-01-30T10:00:00".into(), false)
        );
        assert_eq!(text("2024-01-30"), ("2024-01-30T00:00:00".into(), false));
    }
}
