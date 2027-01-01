//! The registered function of a mark, and the binding of its calls.

use std::{
    hash::{Hash, Hasher},
    sync::Arc,
};

use datafusion::{
    arrow::datatypes::{DataType, Field, FieldRef},
    common::{
        internal_err, plan_datafusion_err, plan_err,
        tree_node::{Transformed, TreeNode, TreeNodeRecursion},
        Column, DFSchema, Result,
    },
    logical_expr::{
        expr::{AggregateFunction, AggregateFunctionParams, ScalarFunction},
        function::{AccumulatorArgs, AggregateFunctionSimplification},
        simplify::SimplifyContext,
        utils::AggregateOrderSensitivity,
        Accumulator, AggregateUDF, AggregateUDFImpl, DocSection, Documentation,
        DocumentationBuilder, Expr, ExprSchemable, Signature, Volatility,
    },
};

use avenger_chart::functions::{
    Arg, ArgError, Channel, ChannelArg, Conditional, Kind, Mark, Reason, COORD,
};
use avenger_chart::{chart_field, CoordKind};
use avenger_chart_datafusion::functions::{simple_filter, MarkInstance};
use prost::Message;

/// The documentation section of the mark functions.
const SECTION: DocSection = DocSection {
    include: true,
    label: "Chart Functions",
    description: Some("Functions that build avenger charts."),
};

/// The registered function of a mark: its signature, its parameter names, its documentation,
/// and its return field. Its `simplify` hook binds each call to a [`MarkInstance`], so the
/// declaration itself never runs.
pub(crate) struct MarkDeclaration {
    spec: &'static Mark,
    signature: Signature,
    documentation: Documentation,
}

impl MarkDeclaration {
    pub(crate) fn new(spec: &'static Mark) -> Self {
        let names: Vec<&str> = (spec.channels.iter().map(|channel| channel.name))
            .chain(spec.properties.iter().map(|property| property.name))
            .chain(spec.options.iter().map(|option| option.name))
            .chain([crate::library::avenger::DETAIL, COORD])
            .collect();
        let signature = Signature::user_defined(Volatility::Immutable)
            .with_parameter_names(names.clone())
            .expect("the parameter names of a mark are distinct");
        let syntax: Vec<String> = (names.iter())
            .map(|name| format!("{name} => expression"))
            .collect();
        let mut documentation = DocumentationBuilder::new_with_details(
            SECTION,
            spec.doc,
            format!("{}({})", spec.name, syntax.join(", ")),
        );
        for channel in spec.channels {
            documentation = documentation.with_argument(channel.name, channel.doc);
        }
        for param in spec.properties.iter().chain(spec.options) {
            documentation = documentation.with_argument(param.name, param.doc);
        }
        documentation = documentation.with_argument(
            crate::library::avenger::DETAIL,
            crate::library::avenger::DETAIL_DOC,
        );
        documentation = documentation.with_argument(
            COORD,
            "The options of the plot's coordinate system, such as `polar(inner_radius => 0.5)`.",
        );
        Self {
            spec,
            signature,
            documentation: documentation.build(),
        }
    }
}

impl std::fmt::Debug for MarkDeclaration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MarkDeclaration")
            .field("name", &self.spec.name)
            .finish_non_exhaustive()
    }
}

impl PartialEq for MarkDeclaration {
    fn eq(&self, other: &Self) -> bool {
        self.spec.name == other.spec.name
    }
}

impl Eq for MarkDeclaration {}

impl Hash for MarkDeclaration {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.spec.name.hash(state);
    }
}

impl AggregateUDFImpl for MarkDeclaration {
    fn name(&self) -> &str {
        self.spec.name
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn coerce_types(&self, arg_types: &[DataType]) -> Result<Vec<DataType>> {
        let spec = self.spec;
        // The parameters (`detail`, `coord`), and the script's selections after them, which the pass appends.
        let count = spec.channels.len() + spec.properties.len() + spec.options.len() + 3;
        let name = spec.name;
        if arg_types.len() > count {
            return plan_err!(
                "{name}() takes {count} arguments at most, not {}",
                arg_types.len()
            );
        }
        Ok(arg_types.to_vec())
    }

    fn return_type(&self, _arg_types: &[DataType]) -> Result<DataType> {
        Ok(DataType::BinaryView)
    }

    fn return_field(&self, _arg_fields: &[FieldRef]) -> Result<FieldRef> {
        Ok(Arc::new(chart_field(self.spec.name, true)))
    }

    fn accumulator(&self, _acc_args: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
        internal_err!(
            "{}() runs only after the simplifier binds its call, which a session that skips \
             failed optimizer rules can leave unbound",
            self.spec.name
        )
    }

    fn order_sensitivity(&self) -> AggregateOrderSensitivity {
        AggregateOrderSensitivity::Beneficial
    }

    fn simplify(&self) -> Option<AggregateFunctionSimplification> {
        let spec = self.spec;
        Some(Box::new(move |call, context| bind(spec, call, context)))
    }

    fn documentation(&self) -> Option<&Documentation> {
        Some(&self.documentation)
    }
}

/// Whether a mark call must wait for runtime variable values before binding into a
/// [`MarkInstance`]. Plan-time configuration (properties, options, `coord`, channel options,
/// `datum(...)`, `ORDER BY`, and non-simple filters) still waits for variables; eligible channel
/// data expressions bind immediately as `ChannelArg::Field` so `QueryGraph` reuses the plan.
fn unbound_mark(spec: &'static Mark, params: &AggregateFunctionParams, schema: &DFSchema) -> bool {
    if params
        .order_by
        .iter()
        .any(|sort| super::holds_variable(&sort.expr))
    {
        return true;
    }
    if params
        .filter
        .as_deref()
        .is_some_and(|filter| super::holds_variable(filter) && !simple_filter(filter, schema))
    {
        return true;
    }
    let mut args = params.args.iter();
    for (declared, arg) in spec
        .channels
        .iter()
        .zip(args.by_ref().take(spec.channels.len()))
    {
        if unbound_channel(declared, arg) {
            return true;
        }
    }
    // Remaining arguments are properties, options, `detail` (column refs only), `coord`, and
    // selections — none of which hold variables in a bound `__detail_columns` carrier.
    args.any(super::holds_variable)
}

fn unbound_channel(declared: &Channel, argument: &Expr) -> bool {
    if !super::holds_variable(argument) {
        return false;
    }
    let wrapped = super::kind::unwrap(argument);
    // Channel options (e.g. `title => k`, `legend => show`) require plan-time constants.
    if wrapped
        .function
        .is_some_and(|(_, opts)| opts.iter().any(super::holds_variable))
    {
        return true;
    }
    let (base, restyles) = match super::kind::restyled(wrapped.value) {
        Some((default, conditions)) => (default, conditions),
        None => (wrapped.value, Vec::new()),
    };
    for (_, value) in &restyles {
        let inner = super::kind::unwrap(value);
        if unbound_channel_value(declared, inner.value, inner.kind) {
            return true;
        }
    }
    let (value, explicit) = match restyles.is_empty() {
        true => (base, wrapped.kind),
        false => {
            let inner = super::kind::unwrap(base);
            (inner.value, inner.kind.or(wrapped.kind))
        }
    };
    unbound_channel_value(declared, value, explicit)
}

fn unbound_channel_value(declared: &Channel, value: &Expr, explicit: Option<Kind>) -> bool {
    if !super::holds_variable(value) {
        return false;
    }
    // `datum(...)` (`Kind::Scaled`) explicitly requires a constant `ChannelArg::Value`.
    if explicit == Some(Kind::Scaled) {
        return true;
    }
    // Safe to bind as `ChannelArg::Field` when:
    // - `value` already reads table columns (always a field),
    // - `value(...)` explicitly requests direct encoding, or
    // - it is an unscaled canvas channel (`field_kind() == value_kind()`, e.g. `x`, `y`, `width`,
    //   `height`, `text`, `geometry`; bare `fill`/`stroke` without `value(...)` have
    //   `field_kind() == Scaled != value_kind() == Direct` and must stay early-bound).
    let can_bind_late = !value.column_refs().is_empty()
        || explicit == Some(Kind::Direct)
        || (declared.coord == CoordKind::Canvas && declared.field_kind() == declared.value_kind());
    !can_bind_late
}

/// Bind the template as soon as its configuration is known. Simple row
/// filters and eligible channel data expressions can still read variables when
/// the bound aggregate runs.
fn bind(spec: &'static Mark, call: AggregateFunction, context: &SimplifyContext) -> Result<Expr> {
    let name = spec.name;
    if unbound_mark(spec, &call.params, context.schema()) {
        return Ok(Expr::AggregateFunction(call));
    }
    let params = call.params;
    if params.distinct {
        return plan_err!("{name}() takes no DISTINCT");
    }
    if params.null_treatment.is_some() {
        return plan_err!("{name}() takes no IGNORE NULLS or RESPECT NULLS");
    }
    let schema = context.schema();
    let failed = |error: ArgError| match error.reason {
        Reason::Mark(_) => plan_datafusion_err!("{error}"),
        _ => plan_datafusion_err!("{name}(): {error}"),
    };
    let mut mark = spec.call();
    let mut data: Vec<Expr> = Vec::new();
    let mut fields: Vec<FieldRef> = Vec::new();
    let mut args = params.args.into_iter();
    let channels: Vec<Expr> = args.by_ref().take(spec.channels.len()).collect();
    let properties: Vec<Expr> = args.by_ref().take(spec.properties.len()).collect();
    let options: Vec<Expr> = args.by_ref().take(spec.options.len()).collect();
    let detail_arg = args.next();
    let coord = args.next();
    if let Some(selections) = args.next() {
        mark.selections(declared_selections(&selections)?);
    }
    for (declared, argument) in spec.channels.iter().zip(channels) {
        let wrapped = super::kind::unwrap(&argument);
        let (function, explicit) = (wrapped.function, wrapped.kind);
        let what = format!("an option of `{}`", declared.name);
        let options = constants(
            name,
            &what,
            function.map_or(Vec::new(), |(_, o)| o.to_vec()),
        )?;
        // A restyle by selections: the value of the rows that no predicate selects, and the
        // conditional values.
        let (value, restyles) = match super::kind::restyled(wrapped.value) {
            Some((default, conditions)) => (default, conditions),
            None => (wrapped.value, Vec::new()),
        };
        let mut conditions = Vec::with_capacity(restyles.len());
        for (predicate, value) in restyles {
            let predicate = avenger_chart::proto::Predicate::decode(predicate)
                .map_err(|error| plan_datafusion_err!("{name}(): {error}"))?;
            let inner = super::kind::unwrap(value);
            let Some(arg) = channel_arg(
                inner.value,
                inner.kind,
                declared.name,
                name,
                &mut data,
                &mut fields,
                schema,
            )?
            else {
                return plan_err!(
                    "a restyle of `{}` of {name}() draws a value, not NULL, for the rows that a \
                     selection selects",
                    declared.name
                );
            };
            conditions.push(Conditional {
                predicate,
                arg,
                kind: inner.kind,
            });
        }
        // The value of a restyle takes its own kind, inside the channel function's.
        let (value, explicit) = match conditions.is_empty() {
            true => (value, explicit),
            false => {
                let inner = super::kind::unwrap(value);
                (inner.value, inner.kind.or(explicit))
            }
        };
        let Some(argument) = channel_arg(
            value,
            explicit,
            declared.name,
            name,
            &mut data,
            &mut fields,
            schema,
        )?
        else {
            continue;
        };
        let function = function.map(|(function, _)| function);
        mark.channel(
            declared.name,
            argument,
            explicit,
            function,
            &options,
            &conditions,
        )
        .map_err(failed)?;
        if let Some(field) = wrapped.selection_field {
            mark.set_channel_selection_field(declared.name, field);
        }
    }
    let properties = constants(name, "a property", properties)?;
    mark.properties(&properties).map_err(failed)?;
    let options = constants(name, "an option of its plot or its layer", options)?;
    mark.options(&options).map_err(failed)?;
    let mut detail_fields = Vec::new();
    if let Some(detail_expr) = detail_arg.as_ref() {
        if let Some(entries) = super::kind::unwrap_detail_columns(detail_expr) {
            for (col_expr, external_field, title) in entries {
                // Deduplicate Arrow table columns when an encoded channel already carries the
                // exact same expression, while always keeping the `DetailField` entry so path
                // marks still split by it.
                let arrow_col = match data.iter().position(|known| known == col_expr) {
                    Some(index) => fields[index].name().clone(),
                    None => {
                        let candidate =
                            if !fields.iter().any(|field| field.name() == &external_field) {
                                external_field.clone()
                            } else {
                                let mut name = format!("__detail_{external_field}");
                                let mut suffix = 2usize;
                                while fields.iter().any(|field| field.name() == &name) {
                                    name = format!("__detail_{external_field}_{suffix}");
                                    suffix += 1;
                                }
                                name
                            };
                        fields.push(data_field(col_expr, &candidate, schema)?);
                        data.push(col_expr.clone());
                        candidate
                    }
                };
                if !detail_fields
                    .iter()
                    .any(|existing: &avenger_chart::proto::DetailField| {
                        existing.column == arrow_col
                    })
                {
                    let field = if arrow_col != external_field {
                        external_field
                    } else {
                        String::new()
                    };
                    detail_fields.push(avenger_chart::proto::DetailField {
                        column: arrow_col,
                        field,
                        title,
                    });
                }
            }
        }
    }
    mark.detail(detail_fields);
    // The keys of the mark are columns of its rows, which its table holds beside the columns of
    // its channels. The analysis reports a key that is no column at its place.
    for key in mark.keys() {
        if fields.iter().any(|field| *field.name() == key) {
            continue;
        }
        let Ok((qualifier, field)) = schema.qualified_field_with_unqualified_name(&key) else {
            return plan_err!(
                "{name}(): `{key}` of `keys` is not a column of the rows of the mark"
            );
        };
        let column = Expr::Column(Column::new(qualifier.cloned(), field.name()));
        fields.push(data_field(&column, &key, schema)?);
        data.push(column);
    }
    // Deferred tooltip captures are also carried on the mark table. Columns added solely for
    // tooltip capture are marked `internal = true` so default tooltip inference excludes them.
    let mut added_internal = Vec::new();
    for capture in mark.tooltip_captures() {
        if fields.iter().any(|field| *field.name() == capture) || mark.has_column_alias(&capture) {
            continue;
        }
        let Ok((qualifier, field)) = schema.qualified_field_with_unqualified_name(&capture) else {
            return plan_err!(
                "{name}(): `{capture}` captured by tooltip content is not a column of the rows of the mark"
            );
        };
        let column = Expr::Column(Column::new(qualifier.cloned(), field.name()));
        fields.push(data_field(&column, &capture, schema)?);
        data.push(column);
        added_internal.push(capture);
    }
    mark.set_internal_tooltip_captures(&added_internal);
    // A mark whose channels read no column takes a constant, whose rows count its instances.
    if fields.is_empty() {
        data.push(datafusion::logical_expr::lit(true));
    }
    let coord = constants(name, "`coord`", coord.into_iter().collect())?;
    if let Some(coord) = coord.into_iter().next().flatten() {
        mark.coord(&coord).map_err(failed)?;
    }
    let template = mark.bind().map_err(failed)?;
    let instance = MarkInstance::new(template, fields, &params.order_by);
    Ok(Expr::AggregateFunction(AggregateFunction::new_udf(
        Arc::new(AggregateUDF::new_from_impl(instance)),
        data,
        false,
        params.filter,
        params.order_by,
        None,
    )))
}

/// The argument of a mark call that declares the script's selections
/// `selections` in its chart, which the pass appends after the function's parameters: a list of
/// each selection's name and its resolution, by the name of its value of the format's
/// `SelectionResolution`.
pub(crate) fn selections_argument(selections: &[crate::analysis::Selection]) -> Expr {
    use avenger_chart::proto::SelectionResolution;
    use avenger_selection::Resolution;
    use datafusion::common::ScalarValue;
    let values: Vec<ScalarValue> = (selections.iter())
        .flat_map(|selection| {
            let resolution = match selection.resolution {
                Resolution::Global => SelectionResolution::Global,
                Resolution::Union => SelectionResolution::Union,
                Resolution::Intersect => SelectionResolution::Intersect,
            };
            [
                ScalarValue::from(selection.name.as_str()),
                ScalarValue::from(resolution.as_str_name()),
            ]
        })
        .collect();
    Expr::Literal(
        ScalarValue::List(ScalarValue::new_list_nullable(&values, &DataType::Utf8)),
        None,
    )
}

/// The selections of the argument that [`selections_argument`] builds.
pub(super) fn declared_selections(
    expr: &Expr,
) -> Result<Vec<(String, avenger_chart::proto::SelectionResolution)>> {
    use avenger_chart::proto::SelectionResolution;
    use datafusion::{
        arrow::array::{Array, AsArray},
        common::ScalarValue,
    };
    let Expr::Literal(ScalarValue::List(list), _) = expr else {
        return internal_err!("the selections of a mark are a list of their names, not {expr}");
    };
    let values = list.value(0);
    let values = values.as_string::<i32>();
    (0..values.len() / 2)
        .map(|index| {
            let (name, resolution) = (values.value(2 * index), values.value(2 * index + 1));
            match SelectionResolution::from_str_name(resolution) {
                Some(resolution) => Ok((name.to_string(), resolution)),
                None => internal_err!("no resolution `{resolution}`"),
            }
        })
        .collect()
}

fn fold_constant(value: &Expr, schema: &DFSchema) -> Expr {
    if matches!(value, Expr::Literal(..))
        || !value.column_refs().is_empty()
        || super::holds_variable(value)
    {
        return value.clone();
    }
    use datafusion::optimizer::simplify_expressions::{ExprSimplifier, SimplifyContext};
    let ctx = SimplifyContext::builder()
        .with_schema(Arc::new(schema.clone()))
        .build();
    ExprSimplifier::new(ctx)
        .simplify(value.clone())
        .unwrap_or_else(|_| value.clone())
}

/// The argument of the channel `channel` of the mark `name` that `value` gives, of the kind
/// `explicit` when a call gives one: a value for a constant, or a field of a column of `data`,
/// which `fields` names, for another expression. `None` for a bare `NULL`, which leaves the
/// channel unset.
#[allow(clippy::too_many_arguments)]
fn channel_arg(
    value: &Expr,
    explicit: Option<Kind>,
    channel: &str,
    name: &str,
    data: &mut Vec<Expr>,
    fields: &mut Vec<FieldRef>,
    schema: &DFSchema,
) -> Result<Option<ChannelArg>> {
    if let Some(inner) = contained_wrapper(value) {
        return plan_err!(
            "{inner}() is the whole value of a channel of {name}(), or the value of its channel \
             function, and `{channel}` holds one inside an expression"
        );
    }
    let folded = fold_constant(value, schema);
    // A bare value takes the default kind of its channel, which the mark call gives it.
    Ok(Some(match &folded {
        // A `NULL` in a channel function means what it means bare.
        Expr::Literal(value, _) if value.is_null() && explicit.is_none() => return Ok(None),
        Expr::Literal(value, _) if value.data_type() == DataType::Null => {
            let kind = explicit
                .expect("a bare NULL leaves its channel unset")
                .name();
            return plan_err!(
                "{kind}(NULL) of `{channel}` has no type: cast the NULL, or leave out the channel"
            );
        }
        // A constant geometry is a column of the data, which keeps the extension of its field: a
        // value of a channel has none.
        Expr::Literal(value, metadata)
            if !metadata.as_ref().is_some_and(|metadata| {
                (metadata.inner().get("ARROW:extension:name"))
                    .is_some_and(|name| name.starts_with("geoarrow."))
            }) =>
        {
            ChannelArg::Value(value.to_array_of_size(1)?)
        }
        argument => {
            let column = match data.iter().position(|known| known == argument) {
                Some(index) => fields[index].name().clone(),
                None => {
                    let column = column_name(argument);
                    fields.push(data_field(argument, &column, schema)?);
                    data.push(argument.clone());
                    column
                }
            };
            ChannelArg::Field(column)
        }
    }))
}

/// The arguments of `exprs`, which are literals after folding, as the options of `what` of the
/// mark or the widget `name`: `None` for a `NULL`, which leaves its parameter unset.
pub(super) fn constants(name: &str, what: &str, exprs: Vec<Expr>) -> Result<Vec<Option<Arg>>> {
    (exprs.into_iter())
        .map(|expr| match expr {
            Expr::Literal(value, _) => super::arg(&value),
            other => plan_err!(
                "{name}() needs a plan-time constant for {what}, not `{}`",
                other.human_display()
            ),
        })
        .collect()
}

/// The name of the first call of a channel function, `datum`, or `value` in `expr`.
fn contained_wrapper(expr: &Expr) -> Option<String> {
    let mut found = None;
    expr.apply(|expr| {
        if let Expr::ScalarFunction(ScalarFunction { func, .. }) = expr {
            if super::kind::wraps(expr) {
                found = Some(func.name().to_string());
                return Ok(TreeNodeRecursion::Stop);
            }
        }
        Ok(TreeNodeRecursion::Continue)
    })
    .expect("the walk does not fail");
    found
}

/// The name of the layer table's column of the data argument `argument`: the name of a column
/// reference, or the display of another expression without the qualifiers of its columns, such as
/// `body_mass * 2`, which axis and legend titles show.
pub(crate) fn column_name(argument: &Expr) -> String {
    if let Expr::Column(column) = argument {
        return column.name.clone();
    }
    let unqualified = argument
        .clone()
        .transform(|expr| match expr {
            Expr::Column(column) if column.relation.is_some() => Ok(Transformed::yes(
                Expr::Column(Column::new_unqualified(column.name)),
            )),
            expr => Ok(Transformed::no(expr)),
        })
        .expect("the rewrite does not fail")
        .data;
    let name = unqualified.human_display().to_string();
    name
}

/// The field of the layer table's column `column`, of the data argument `argument`: its type,
/// its nullability, and its metadata.
fn data_field(argument: &Expr, column: &str, schema: &DFSchema) -> Result<FieldRef> {
    let (_, field) = argument.to_field(schema)?;
    Ok(Arc::new(
        Field::new(column, field.data_type().clone(), field.is_nullable())
            .with_metadata(field.metadata().clone()),
    ))
}
