//! The value of a scalar subquery, which is `NULL` when its query gives no row.
//!
//! DataFusion takes the nullability of a scalar subquery from its column, so the subquery of an
//! expression that is never `NULL`, such as a literal, is declared as never `NULL`, and its run
//! over no row fails. An internal function returns its argument and declares a result that can
//! be `NULL`. The subquery is not a constant, so the optimizer keeps the call.
//!
//! DataFusion's physical plan of a scalar subquery declares its type and its nullability, and no
//! metadata, so the subquery of a chart loses the extension name that marks a chart. Another
//! internal function returns its argument and declares the field of a chart, which can be `NULL`.

use std::sync::{Arc, LazyLock};

use datafusion::{
    arrow::datatypes::{DataType, FieldRef},
    common::Result,
    logical_expr::{
        ColumnarValue, Expr, ReturnFieldArgs, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl,
        Signature, Volatility,
    },
};

/// `value`, declared as a value that can be `NULL`.
pub(crate) fn nullable(value: Expr) -> Expr {
    NULLABLE.call(vec![value])
}

pub(super) static NULLABLE: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
    Arc::new(ScalarUDF::new_from_impl(Nullable {
        signature: Signature::any(1, Volatility::Immutable),
    }))
});

#[derive(Debug, PartialEq, Eq, Hash)]
struct Nullable {
    signature: Signature,
}

impl ScalarUDFImpl for Nullable {
    fn name(&self) -> &str {
        "$nullable"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    // The field of this type that DataFusion builds can be `NULL`.
    fn return_type(&self, arg_types: &[DataType]) -> Result<DataType> {
        Ok(arg_types[0].clone())
    }

    fn return_field_from_args(&self, args: ReturnFieldArgs) -> Result<FieldRef> {
        Ok(Arc::new(
            args.arg_fields[0].as_ref().clone().with_nullable(true),
        ))
    }

    fn invoke_with_args(&self, mut args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        Ok(args.args.swap_remove(0))
    }
}

/// `value`, a chart, declared as a chart that can be `NULL`.
pub(crate) fn chart(value: Expr) -> Expr {
    avenger_chart_datafusion::functions::CHART.call(vec![value])
}

/// A scalar layout or text box gets placement without a component scope.
pub(crate) fn inline_control(value: Expr) -> Expr {
    COMPONENT.call(vec![value, datafusion::logical_expr::lit("inline")])
}

/// An item around an already hosted component or a native widget.
pub(crate) fn wrapped_control(value: Expr) -> Expr {
    COMPONENT.call(vec![value, datafusion::logical_expr::lit("wrapped")])
}

/// Lifting can project a widget into a column. A projected value must
/// already be a control, with its original side and inherited channels.
pub(crate) fn projected_control(value: Expr) -> Expr {
    COMPONENT.call(vec![value, datafusion::logical_expr::lit("projected")])
}

/// Qualify the view's event scope independently of its placement. Only a
/// component call inside `controls` supplies a guide side.
pub(crate) fn component(
    value: Expr,
    scope: avenger_chart::proto::Scope,
    kind: avenger_chart::proto::ScopeKind,
    guide: Option<&str>,
    inherit: &[avenger_chart::proto::Channel],
) -> Expr {
    use avenger_chart::proto::ScopeKind;
    use datafusion::logical_expr::lit;
    use prost::Message;
    let kind_name = match kind {
        ScopeKind::Component => "component",
        ScopeKind::Tool => "tool",
        ScopeKind::Mark => "mark",
    };
    COMPONENT.call(vec![
        value,
        lit(scope.encode_to_vec()),
        lit(guide.unwrap_or("")),
        lit(inherit
            .iter()
            .map(|c| c.field_name())
            .collect::<Vec<_>>()
            .join(",")),
        lit(kind_name),
    ])
}

/// The string literal of the argument `index` of a call of `$component`, or an error that names
/// `what` the argument gives.
fn literal_str<'a>(args: &'a ScalarFunctionArgs, index: usize, what: &str) -> Result<&'a str> {
    use datafusion::{common::exec_datafusion_err, scalar::ScalarValue};
    let Some(value) = args.args.get(index) else {
        return Err(exec_datafusion_err!("missing {what} of a component"));
    };
    match value {
        ColumnarValue::Scalar(
            ScalarValue::Utf8(Some(text))
            | ScalarValue::Utf8View(Some(text))
            | ScalarValue::LargeUtf8(Some(text)),
        ) => Ok(text),
        _ => Err(exec_datafusion_err!(
            "the {what} of a component is a literal"
        )),
    }
}

pub(super) static COMPONENT: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
    Arc::new(ScalarUDF::new_from_impl(Component {
        signature: Signature::variadic_any(Volatility::Immutable),
    }))
});

#[derive(Debug, PartialEq, Eq, Hash)]
struct Component {
    signature: Signature,
}

impl ScalarUDFImpl for Component {
    fn name(&self) -> &str {
        "$component"
    }

    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(avenger_chart::chart_field("chart", true)
            .data_type()
            .clone())
    }

    fn return_field_from_args(&self, _args: ReturnFieldArgs) -> Result<FieldRef> {
        Ok(Arc::new(avenger_chart::chart_field("chart", true)))
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        use datafusion::common::exec_datafusion_err;
        if args.args.len() == 2 {
            return match literal_str(&args, 1, "control kind")? {
                "inline" => map_views(&args, true, |chart| {
                    chart
                        .as_guide(avenger_chart::proto::Side::Unspecified)
                        .map_err(|e| exec_datafusion_err!("{e}"))
                }),
                "wrapped" => map_views(&args, true, Ok),
                "projected" => map_views(&args, true, projected),
                _ => Err(exec_datafusion_err!("invalid control kind")),
            };
        }
        use prost::Message;
        let Some(ColumnarValue::Scalar(datafusion::scalar::ScalarValue::Binary(Some(bytes)))) =
            args.args.get(1)
        else {
            return Err(exec_datafusion_err!("missing component scope"));
        };
        let scope = avenger_chart::proto::Scope::decode(bytes.as_slice())
            .map_err(|e| exec_datafusion_err!("invalid component scope: {e}"))?;
        let id = &scope.id;
        let side = match literal_str(&args, 2, "guide side")? {
            "" => None,
            "auto" => Some(avenger_chart::proto::Side::Unspecified),
            "top" => Some(avenger_chart::proto::Side::Top),
            "left" => Some(avenger_chart::proto::Side::Left),
            "right" => Some(avenger_chart::proto::Side::Right),
            _ => Some(avenger_chart::proto::Side::Bottom),
        };
        use avenger_chart::proto::ScopeKind;
        let kind = match literal_str(&args, 4, "component kind")? {
            "component" => ScopeKind::Component,
            "tool" => ScopeKind::Tool,
            "mark" => ScopeKind::Mark,
            _ => return Err(exec_datafusion_err!("invalid component scope")),
        };
        let inherit = literal_str(&args, 3, "inherited channels")?
            .split_terminator(',')
            .map(|name| {
                avenger_chart::resolve::inheritable_channels()
                    .find(|c| c.field_name() == name)
                    .ok_or_else(|| exec_datafusion_err!("invalid inherited channel {name}"))
            })
            .collect::<Result<Vec<_>>>()?;
        map_views(&args, side.is_some(), |chart| {
            match kind {
                ScopeKind::Tool => match &chart.root().node {
                    Some(avenger_chart::proto::node::Node::Plot(plot))
                        if plot.controls.is_empty() =>
                    {
                        // Overlays promote plot tools to the host, outside this scope.
                        if !plot.tools.is_empty() {
                            return Err(exec_datafusion_err!(
                                "declare plot-level tools such as navigate() on the host plot"
                            ));
                        }
                    }
                    _ => {
                        return Err(exec_datafusion_err!(
                            "a tool must return a plot without controls"
                        ))
                    }
                },
                ScopeKind::Mark => match &chart.root().node {
                    Some(avenger_chart::proto::node::Node::Plot(plot))
                        if plot.controls.is_empty() => {}
                    _ => {
                        return Err(exec_datafusion_err!(
                            "a mark must return a plot without controls"
                        ))
                    }
                },
                ScopeKind::Component => {}
            }
            let chart = chart.with_instance_scope(kind, &scope);
            let chart = match (kind, side) {
                (ScopeKind::Tool, _) => chart.fitting_no_scale(),
                (ScopeKind::Mark, _) => chart,
                (_, Some(side)) => chart
                    .as_control(side, &inherit)
                    .map_err(|e| exec_datafusion_err!("component `{id}`: {e}"))?,
                _ => chart,
            };
            Ok(chart)
        })
    }
}

fn projected(chart: avenger_chart::Chart) -> Result<avenger_chart::Chart> {
    use datafusion::common::exec_datafusion_err;
    let root = chart.root();
    if root.guide.is_some() {
        return Ok(chart);
    }
    Err(exec_datafusion_err!(
        "A chart column in `controls` must already contain a control. \
         Pass `layout(...)` or `text_box(...)` directly, or wrap a plot in `layout(...)`"
    ))
}

fn map_views(
    args: &ScalarFunctionArgs,
    hosted: bool,
    map: impl Fn(avenger_chart::Chart) -> Result<avenger_chart::Chart>,
) -> Result<ColumnarValue> {
    use datafusion::common::exec_datafusion_err;
    let error = |error: avenger_chart::ChartError| exec_datafusion_err!("{error}");
    let array = args.args[0].to_array(args.number_rows)?;
    let charts = avenger_chart_datafusion::functions::control_children(&array)?
        .into_iter()
        .map(|child| {
            let chart = child
                .chart
                // Like a NULL child of layer(), an empty control takes no slot.
                // A childless layout() is still a real box.
                .filter(|chart| {
                    !hosted
                        || !matches!(
                            chart.root().node,
                            Some(avenger_chart::proto::node::Node::Empty(_))
                        )
                })
                .map(&map)
                .transpose()?;
            match (chart, child.item) {
                (Some(chart), Some(item)) => chart.with_control_item(item).map(Some).map_err(error),
                (chart, _) => Ok(chart),
            }
        })
        .collect::<Result<Vec<_>>>()?;
    let array = avenger_chart::charts_to_arrow(charts.iter().map(Option::as_ref)).map_err(error)?;
    Ok(ColumnarValue::Array(Arc::new(array)))
}

/// Read a correlated group after the join. A missing group is an empty
/// relation, while a null element is a real row. The distinction matters
/// for both NOT IN and scalar cardinality.
pub(crate) fn read_rows(list: Expr, skip: Expr, fetch: Expr, probe: Option<Expr>) -> Expr {
    let mut args = vec![list, skip, fetch];
    args.extend(probe);
    READ_ROWS.call(args)
}

pub(super) static READ_ROWS: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
    Arc::new(ScalarUDF::new_from_impl(ReadRows {
        signature: Signature::variadic_any(Volatility::Immutable),
    }))
});

#[derive(Debug, PartialEq, Eq, Hash)]
struct ReadRows {
    signature: Signature,
}

impl ScalarUDFImpl for ReadRows {
    fn name(&self) -> &str {
        "$read_rows"
    }
    fn signature(&self) -> &Signature {
        &self.signature
    }
    fn return_type(&self, types: &[DataType]) -> Result<DataType> {
        match types {
            [DataType::List(f), _, _] => Ok(f.data_type().clone()),
            [DataType::List(_), _, _, _] => Ok(DataType::Boolean),
            _ => datafusion::common::plan_err!("expected an array of subquery rows"),
        }
    }
    fn return_field_from_args(&self, args: ReturnFieldArgs) -> Result<FieldRef> {
        match args.arg_fields {
            [list, _, _] => match list.data_type() {
                DataType::List(f) => Ok(Arc::new(f.as_ref().clone().with_nullable(true))),
                _ => datafusion::common::plan_err!("expected an array of subquery rows"),
            },
            [list, _, _, _] if matches!(list.data_type(), DataType::List(_)) => Ok(Arc::new(
                datafusion::arrow::datatypes::Field::new("", DataType::Boolean, true),
            )),
            _ => datafusion::common::plan_err!("expected an array of subquery rows"),
        }
    }
    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        use datafusion::arrow::{
            array::{Array, AsArray, BooleanArray, UInt32Array},
            compute::take,
            datatypes::Int64Type,
        };
        if args.number_rows == 0 {
            return Ok(ColumnarValue::Array(
                datafusion::arrow::array::new_empty_array(args.return_field.data_type()),
            ));
        }
        // Keep scalar arguments in a single row. In particular, avoid
        // copying a constant IN UNNEST list for every value of a column.
        let rows = if args
            .args
            .iter()
            .all(|a| matches!(a, ColumnarValue::Scalar(_)))
        {
            1
        } else {
            args.number_rows
        };
        let row = |arg: usize, i: usize| match &args.args[arg] {
            ColumnarValue::Scalar(_) => 0,
            ColumnarValue::Array(_) => i,
        };
        let lists = args.args[0].to_array(1)?;
        let groups = lists.as_list::<i32>();
        let skip = args.args[1].to_array(1)?;
        let fetch = args.args[2].to_array(1)?;
        let skip = skip.as_primitive::<Int64Type>();
        let fetch = fetch.as_primitive::<Int64Type>();
        let bounds = |i: usize| {
            let group = row(0, i);
            let end = groups.value_offsets()[group + 1] as usize;
            let start = if groups.is_null(group) {
                end
            } else {
                groups.value_offsets()[group] as usize
            };
            let skip = usize::try_from(skip.value(row(1, i))).unwrap_or(usize::MAX);
            let fetch = usize::try_from(fetch.value(row(2, i))).unwrap_or(usize::MAX);
            let start = start.saturating_add(skip).min(end);
            start..start.saturating_add(fetch).min(end)
        };
        if let Some(probes) = args.args.get(3) {
            let probes = probes.to_array(1)?;
            let equal = sql_equal(probes.as_ref(), groups.values().as_ref(), false)?;
            let result = BooleanArray::from_iter((0..rows).map(|i| {
                // A match wins over an unknown comparison. No rows, even
                // with a null probe, gives false.
                let mut found = Some(false);
                let probe = row(3, i);
                let candidates = bounds(i);
                if probes.is_null(probe) {
                    return candidates.is_empty().then_some(false);
                }
                for j in candidates {
                    match equal(probe, j) {
                        Some(true) => return Some(true),
                        None => found = None,
                        Some(false) => {}
                    }
                }
                found
            }));
            return super::columnar(Arc::new(result), &args.args);
        }
        let mut indices = UInt32Array::builder(rows);
        for i in 0..rows {
            let rows = bounds(i);
            match rows.len() {
                0 => indices.append_null(),
                1 => indices.append_value(rows.start as u32),
                _ => {
                    return datafusion::common::exec_err!(
                        "Scalar subquery produced more than one row"
                    )
                }
            }
        }
        super::columnar(take(groups.values(), &indices.finish(), None)?, &args.args)
    }
}

pub(crate) fn single(group: Expr) -> Expr {
    SINGLE.call(vec![group])
}

pub(super) static SINGLE: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
    Arc::new(ScalarUDF::new_from_impl(Single {
        signature: Signature::any(1, Volatility::Immutable),
    }))
});

#[derive(Debug, PartialEq, Eq, Hash)]
struct Single {
    signature: Signature,
}

impl ScalarUDFImpl for Single {
    fn name(&self) -> &str {
        "$single_row"
    }
    fn signature(&self) -> &Signature {
        &self.signature
    }
    fn return_type(&self, types: &[DataType]) -> Result<DataType> {
        match &types[0] {
            DataType::Struct(fields) if fields.len() == 2 => Ok(fields[1].data_type().clone()),
            _ => datafusion::common::plan_err!("expected the count and value of a scalar subquery"),
        }
    }
    fn return_field_from_args(&self, args: ReturnFieldArgs) -> Result<FieldRef> {
        match args.arg_fields[0].data_type() {
            DataType::Struct(fields) if fields.len() == 2 => {
                Ok(Arc::new(fields[1].as_ref().clone().with_nullable(true)))
            }
            _ => datafusion::common::plan_err!("expected the count and value of a scalar subquery"),
        }
    }
    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        use datafusion::arrow::{
            array::{Array, AsArray, UInt32Array},
            compute::take,
            datatypes::Int64Type,
        };
        let input = args.args[0].clone().into_array(args.number_rows)?;
        let groups = input.as_struct();
        let counts = groups.column(0).as_primitive::<Int64Type>();
        let mut indices = UInt32Array::builder(groups.len());
        for i in 0..groups.len() {
            if groups.is_null(i) || counts.is_null(i) || counts.value(i) == 0 {
                indices.append_null();
            } else if counts.value(i) == 1 {
                indices.append_value(i as u32);
            } else {
                return datafusion::common::exec_err!("Scalar subquery produced more than one row");
            }
        }
        super::columnar(take(groups.column(1), &indices.finish(), None)?, &args.args)
    }
}

/// Compare two whole columns without materializing an array of one
/// candidate for each row. A constant operand has just one physical row.
pub(crate) fn struct_equal(left: Expr, right: Expr) -> Expr {
    STRUCT_EQUAL.call(vec![left, right])
}

pub(super) static STRUCT_EQUAL: LazyLock<Arc<ScalarUDF>> =
    LazyLock::new(|| struct_comparison(false));
pub(super) static STRUCT_SAME: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| struct_comparison(true));

fn struct_comparison(null_safe: bool) -> Arc<ScalarUDF> {
    Arc::new(ScalarUDF::new_from_impl(StructEqual {
        signature: Signature::any(2, Volatility::Immutable),
        null_safe,
    }))
}

#[derive(Debug, PartialEq, Eq, Hash)]
struct StructEqual {
    signature: Signature,
    null_safe: bool,
}

impl ScalarUDFImpl for StructEqual {
    fn name(&self) -> &str {
        if self.null_safe {
            "$struct_same"
        } else {
            "$struct_equal"
        }
    }
    fn signature(&self) -> &Signature {
        &self.signature
    }
    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(DataType::Boolean)
    }
    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        use datafusion::arrow::array::BooleanArray;
        let a = args.args[0].to_array(1)?;
        let b = args.args[1].to_array(1)?;
        let equal = sql_equal(a.as_ref(), b.as_ref(), self.null_safe)?;
        let rows = if a.len() == 1 && b.len() == 1 {
            1
        } else {
            args.number_rows
        };
        let result = BooleanArray::from_iter((0..rows).map(|i| {
            equal(
                if a.len() == 1 { 0 } else { i },
                if b.len() == 1 { 0 } else { i },
            )
        }));
        super::columnar(Arc::new(result), &args.args)
    }
}

type Equality<'a> = Box<dyn Fn(usize, usize) -> Option<bool> + 'a>;

/// Prepare one comparison per batch. Comparing positions avoids allocating a
/// scalar for each candidate in each row, especially for strings and structs.
/// Arrow sort equality differs for nulls, NaNs, and signed zero.
/// IS NOT DISTINCT FROM treats two nulls or two NaNs as equal at any depth.
pub(super) fn sql_equal<'a>(
    left: &'a dyn datafusion::arrow::array::Array,
    right: &'a dyn datafusion::arrow::array::Array,
    null_safe: bool,
) -> Result<Equality<'a>> {
    use datafusion::arrow::{
        array::{make_comparator, AsArray},
        datatypes::{Float32Type, Float64Type, Int8Type},
    };
    use DataType::{Float32, Float64, List, Null, Struct};
    let compare: Equality<'a> = match (left.data_type(), right.data_type()) {
        (Null, _) | (_, Null) => {
            return Ok(Box::new(move |i, j| {
                null_safe.then(|| {
                    (left.data_type() == &Null || left.is_null(i))
                        && (right.data_type() == &Null || right.is_null(j))
                })
            }))
        }
        (Float32, Float32) => {
            let a = left.as_primitive::<Float32Type>();
            let b = right.as_primitive::<Float32Type>();
            Box::new(move |i, j| {
                let (x, y) = (a.value(i), b.value(j));
                Some(x == y || (null_safe && x.is_nan() && y.is_nan()))
            })
        }
        (Float64, Float64) => {
            let a = left.as_primitive::<Float64Type>();
            let b = right.as_primitive::<Float64Type>();
            Box::new(move |i, j| {
                let (x, y) = (a.value(i), b.value(j));
                Some(x == y || (null_safe && x.is_nan() && y.is_nan()))
            })
        }
        (List(_), List(_)) => {
            let a = left.as_list::<i32>();
            let b = right.as_list::<i32>();
            let equal = sql_equal(a.values().as_ref(), b.values().as_ref(), null_safe)?;
            Box::new(move |i, j| {
                if a.value_length(i) != b.value_length(j) {
                    return Some(false);
                }
                let start = a.value_offsets()[i] as usize;
                let other = b.value_offsets()[j] as usize;
                all_equal((0..a.value_length(i) as usize).map(|k| equal(start + k, other + k)))
            })
        }
        (Struct(af), Struct(bf))
            if af.len() == bf.len()
                && af.len() >= 3
                && (crate::types::is_union_data_type(left.data_type())
                    || crate::types::is_union_data_type(right.data_type())) =>
        {
            let la = left.as_struct();
            let rb = right.as_struct();
            let ltags = la.column(0).as_primitive::<Int8Type>();
            let rtags = rb.column(0).as_primitive::<Int8Type>();
            let variants = (1..af.len())
                .map(|k| sql_equal(la.column(k).as_ref(), rb.column(k).as_ref(), null_safe))
                .collect::<Result<Vec<_>>>()?;
            Box::new(move |i, j| {
                let lt = ltags.value(i);
                let rt = rtags.value(j);
                if lt != rt {
                    return Some(false);
                }
                let idx = usize::try_from(lt).ok()?;
                variants.get(idx)?(i, j)
            })
        }
        (Struct(af), Struct(bf)) if af.len() == bf.len() => {
            let fields = left
                .as_struct()
                .columns()
                .iter()
                .zip(right.as_struct().columns())
                .map(|(a, b)| sql_equal(a.as_ref(), b.as_ref(), null_safe))
                .collect::<Result<Vec<_>>>()?;
            Box::new(move |i, j| all_equal(fields.iter().map(|field| field(i, j))))
        }
        _ => {
            let cmp = make_comparator(left, right, Default::default())?;
            Box::new(move |i, j| Some(cmp(i, j).is_eq()))
        }
    };
    Ok(Box::new(move |i, j| {
        if left.is_null(i) || right.is_null(j) {
            null_safe.then(|| left.is_null(i) && right.is_null(j))
        } else {
            compare(i, j)
        }
    }))
}

/// One unequal field decides a compound comparison even if another is null.
fn all_equal(fields: impl Iterator<Item = Option<bool>>) -> Option<bool> {
    let mut same = Some(true);
    for field in fields {
        match field {
            Some(false) => return Some(false),
            None => same = None,
            Some(true) => {}
        }
    }
    same
}
