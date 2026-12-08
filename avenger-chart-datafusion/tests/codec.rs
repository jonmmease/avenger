//! A logical plan that builds a chart travels through the codec: the plan of a mark's or a
//! widget's aggregate over a table decodes to an equal plan in another session, natively and,
//! under `wasm-pack test`, in a browser, and builds the chart of the plan that was sent, with the
//! variable that a widget sets.

use std::sync::Arc;

use arrow::{
    array::{ArrayRef, AsArray, Float64Array, RecordBatch, StringArray},
    datatypes::{DataType, Field},
};
use avenger_chart::{
    functions::{mark, widget, Arg, ChannelArg},
    proto, Chart,
};
use avenger_chart_datafusion::{
    codec::{Hosts, PlanCodec},
    functions::{MarkInstance, WidgetInstance, FORMAT_SYNTAXES},
};
use datafusion::{
    catalog::TableProvider,
    dataframe::DataFrame,
    datasource::{provider_as_source, MemTable},
    functions_aggregate::sum::sum,
    logical_expr::{col, lit, AggregateUDF, Expr, LogicalPlan, LogicalPlanBuilder},
    prelude::{SessionConfig, SessionContext},
};

#[cfg(target_arch = "wasm32")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

/// A table of a key of three categories and a value.
fn table() -> Arc<dyn TableProvider> {
    let keys = StringArray::from(vec!["a", "b", "c", "a", "b", "c", "a"]);
    let values = Float64Array::from(vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0]);
    let batch = RecordBatch::try_from_iter([
        ("k", Arc::new(keys) as ArrayRef),
        ("v", Arc::new(values) as ArrayRef),
    ])
    .unwrap();
    Arc::new(MemTable::try_new(batch.schema(), vec![vec![batch]]).unwrap())
}

/// The plan of the chart of the bars of the sums of `v` by `k` over `table`.
fn bars(table: &Arc<dyn TableProvider>) -> LogicalPlan {
    let mut call = mark("mark_bar").unwrap().call();
    call.channel("x", ChannelArg::Field("k".into()), None, None, &[], &[])
        .unwrap();
    call.channel("y", ChannelArg::Field("total".into()), None, None, &[], &[])
        .unwrap();
    let fields = vec![
        Arc::new(Field::new("k", DataType::Utf8, true)),
        Arc::new(Field::new("total", DataType::Float64, true)),
    ];
    let instance = MarkInstance::new(call.bind().unwrap(), fields, &[]);
    let mark_bar = AggregateUDF::new_from_impl(instance).call(vec![col("k"), col("total")]);
    LogicalPlanBuilder::scan("t", provider_as_source(table.clone()), None)
        .unwrap()
        .aggregate(vec![col("k")], vec![sum(col("v")).alias("total")])
        .unwrap()
        .aggregate(Vec::<Expr>::new(), vec![mark_bar.alias("chart")])
        .unwrap()
        .build()
        .unwrap()
}

/// The sums of the bars of the chart that `plan` builds in `ctx`, by key.
async fn sums(ctx: &SessionContext, plan: LogicalPlan) -> Vec<(String, f64)> {
    let batches = DataFrame::new(ctx.state(), plan).collect().await.unwrap();
    let bytes = batches[0].column(0).as_binary_view().value(0).to_vec();
    let chart = Chart::from_bytes(bytes).unwrap();
    let table = &chart.tables()[0];
    let keys = arrow::compute::cast(table.column_by_name("k").unwrap(), &DataType::Utf8).unwrap();
    let keys = keys.as_string::<i32>();
    let totals = table.column_by_name("total").unwrap();
    let totals = totals.as_primitive::<arrow::datatypes::Float64Type>();
    let mut sums: Vec<(String, f64)> = (0..table.num_rows())
        .map(|row| (keys.value(row).to_string(), totals.value(row)))
        .collect();
    sums.sort_by(|a, b| a.0.cmp(&b.0));
    sums
}

/// The plan of the bars decodes in another session to the plan that was sent, and builds its
/// chart there.
async fn travels() {
    let table = table();
    let plan = bars(&table);
    let codec = PlanCodec::new(Hosts::default(), vec![table]);
    let bytes = codec.encode(&plan).unwrap();
    let reader = SessionContext::new_with_config(SessionConfig::new().with_target_partitions(1));
    let decoded = codec.decode(&bytes, &reader.task_ctx()).unwrap();
    assert_eq!(decoded, plan);
    let expected = vec![("a".into(), 12.0), ("b".into(), 7.0), ("c".into(), 9.0)];
    assert_eq!(sums(&reader, decoded).await, expected);
}

/// The plan of the chart of a symbol at a constant position over `table`, whose call reads no
/// column: its one argument is a constant whose rows count the instances.
fn constants(table: &Arc<dyn TableProvider>) -> LogicalPlan {
    let mut call = mark("mark_symbol").unwrap().call();
    for channel in ["x", "y"] {
        let value: ArrayRef = Arc::new(Float64Array::from(vec![1.0]));
        call.channel(channel, ChannelArg::Value(value), None, None, &[], &[])
            .unwrap();
    }
    let instance = MarkInstance::new(call.bind().unwrap(), Vec::new(), &[]);
    let mark_symbol = AggregateUDF::new_from_impl(instance).call(vec![lit(true)]);
    LogicalPlanBuilder::scan("t", provider_as_source(table.clone()), None)
        .unwrap()
        .aggregate(Vec::<Expr>::new(), vec![mark_symbol.alias("chart")])
        .unwrap()
        .build()
        .unwrap()
}

/// The plan of a mark that reads no column decodes to the plan that was sent, and draws an
/// instance for each row of the table, in a table without columns.
#[cfg(not(target_arch = "wasm32"))]
#[tokio::test]
async fn the_plan_of_a_mark_of_constants_travels() {
    let table = table();
    let plan = constants(&table);
    let codec = PlanCodec::new(Hosts::default(), vec![table]);
    let bytes = codec.encode(&plan).unwrap();
    let reader = SessionContext::new_with_config(SessionConfig::new().with_target_partitions(1));
    let decoded = codec.decode(&bytes, &reader.task_ctx()).unwrap();
    assert_eq!(decoded, plan);
    let batches = DataFrame::new(reader.state(), decoded)
        .collect()
        .await
        .unwrap();
    let bytes = batches[0].column(0).as_binary_view().value(0).to_vec();
    let chart = Chart::from_bytes(bytes).unwrap();
    let table = &chart.tables()[0];
    assert_eq!((table.num_columns(), table.num_rows()), (0, 7));
}

/// The plan of the chart of the widget `name` over the column `column` of `table`, which writes
/// the selection `f`, with the options `named`.
fn widget_plan(
    table: &Arc<dyn TableProvider>,
    name: &str,
    column: &str,
    named: Vec<(&str, Arg)>,
) -> LogicalPlan {
    let function = widget(name).unwrap();
    let field = table.schema().field_with_name(column).unwrap().clone();
    let mut call = function.call();
    call.selections([("f".to_string(), proto::SelectionResolution::Intersect)]);
    call.selection("f", Some(column), field.data_type());
    let mut args: Vec<Option<Arg>> = vec![None; function.params.len()];
    for (param, arg) in named {
        let index = (function.params.iter())
            .position(|known| known.name == param)
            .unwrap();
        args[index] = Some(arg);
    }
    call.options(&args).unwrap();
    let instance = WidgetInstance::new(call.bind(FORMAT_SYNTAXES).unwrap(), Arc::new(field));
    let aggregate = AggregateUDF::new_from_impl(instance).call(vec![col(column)]);
    LogicalPlanBuilder::scan("t", provider_as_source(table.clone()), None)
        .unwrap()
        .aggregate(Vec::<Expr>::new(), vec![aggregate.alias("chart")])
        .unwrap()
        .build()
        .unwrap()
}

/// The values of the summary of the domain of the widget of the chart that `plan` builds in
/// `ctx`, as text.
async fn summary(ctx: &SessionContext, plan: LogicalPlan) -> Vec<String> {
    let batches = DataFrame::new(ctx.state(), plan).collect().await.unwrap();
    let bytes = batches[0].column(0).as_binary_view().value(0).to_vec();
    let chart = Chart::from_bytes(bytes).unwrap();
    let Some(proto::node::Node::Widget(leaf)) = &chart.root().node else {
        panic!("the root is a widget leaf")
    };
    let domain = match leaf.widget.as_ref().unwrap().kind.as_ref().unwrap() {
        proto::widget::Kind::RangeSlider(slider) => slider.domain.as_ref(),
        proto::widget::Kind::Checkboxes(checkboxes) => checkboxes.domain.as_ref(),
        other => panic!("a range slider or a check box list, not {other:?}"),
    };
    let Some(proto::widget_domain::Domain::Summary(summary)) = &domain.unwrap().domain else {
        panic!("a summary domain")
    };
    let values = chart.list_elements(summary.values.as_ref().unwrap());
    (0..values.len())
        .map(|row| arrow::util::display::array_value_to_string(&values, row).unwrap())
        .collect()
}

/// The plans of the widgets decode in another session to the plans that were sent, and summarize
/// their columns there: the extent of a slider's column, and the distinct values of a check box
/// list's, in ascending order.
async fn widgets_travel() {
    let table = table();
    let codec = PlanCodec::new(Hosts::default(), vec![table.clone()]);
    let reader = SessionContext::new_with_config(SessionConfig::new().with_target_partitions(1));
    let cases = [
        ("range_slider", "v", vec!["1.0", "7.0"]),
        ("checkboxes", "k", vec!["a", "b", "c"]),
    ];
    for (name, column, expected) in cases {
        let plan = widget_plan(&table, name, column, vec![("id", Arg::Str("w".into()))]);
        let bytes = codec.encode(&plan).unwrap();
        let decoded = codec.decode(&bytes, &reader.task_ctx()).unwrap();
        assert_eq!(decoded, plan);
        assert_eq!(summary(&reader, decoded).await, expected, "{name}");
        // The partial states of several partitions merge into one summary.
        let partitioned =
            SessionContext::new_with_config(SessionConfig::new().with_target_partitions(4));
        assert_eq!(summary(&partitioned, plan).await, expected, "{name}");
    }
}

/// The plan of the chart of a slider that sets the variable `v`, whose value is `initial`, over
/// `table`: a slider that fits its domain to the column `column`, or a slider of the explicit
/// domain from 0 to 9, which takes a null of the type of its values in the place of a column.
fn variable_plan(
    table: &Arc<dyn TableProvider>,
    initial: ArrayRef,
    column: Option<&str>,
) -> LogicalPlan {
    let function = widget("slider").unwrap();
    let mut call = function.call();
    call.variable("v", initial.clone(), column.is_some());
    let mut args: Vec<Option<Arg>> = vec![None; function.params.len()];
    if column.is_none() {
        let domain = (function.params.iter()).position(|known| known.name == "domain");
        args[domain.unwrap()] = Some(Arg::List(vec![Some(Arg::Int(0)), Some(Arg::Int(9))]));
    }
    call.options(&args).unwrap();
    let template = call.bind(FORMAT_SYNTAXES).unwrap();
    // The summary of the column has the type of the variable, to which the aggregate casts.
    let field = Field::new(column.unwrap_or("v"), initial.data_type().clone(), true);
    let argument = match column {
        Some(column) => col(column),
        None => Expr::Literal(
            datafusion::common::ScalarValue::try_from(initial.data_type()).unwrap(),
            None,
        ),
    };
    let instance = WidgetInstance::new(template, Arc::new(field));
    let aggregate = AggregateUDF::new_from_impl(instance).call(vec![argument]);
    LogicalPlanBuilder::scan("t", provider_as_source(table.clone()), None)
        .unwrap()
        .aggregate(Vec::<Expr>::new(), vec![aggregate.alias("chart")])
        .unwrap()
        .build()
        .unwrap()
}

/// The plans of the widgets that set variables decode in another session to the plans that were
/// sent, and build charts there that declare the variable with its value: a slider that fits
/// its domain to a column of another Arrow type than its variable, whose summary takes the type
/// of the variable, and a slider of an explicit domain, which reads no column.
async fn variable_widgets_travel() {
    use arrow::array::Float32Array;
    let table = table();
    let codec = PlanCodec::new(Hosts::default(), vec![table.clone()]);
    let reader = SessionContext::new_with_config(SessionConfig::new().with_target_partitions(1));
    let initial: ArrayRef = Arc::new(Float32Array::from(vec![4.0]));
    for column in [Some("v"), None] {
        let plan = variable_plan(&table, initial.clone(), column);
        let bytes = codec.encode(&plan).unwrap();
        let decoded = codec.decode(&bytes, &reader.task_ctx()).unwrap();
        assert_eq!(decoded, plan);
        let batches = (DataFrame::new(reader.state(), decoded).collect().await).unwrap();
        let bytes = batches[0].column(0).as_binary_view().value(0).to_vec();
        let chart = Chart::from_bytes(bytes).unwrap();
        let [variable] = chart.variables() else {
            panic!("one variable: {:?}", chart.variables());
        };
        assert_eq!(variable.name, "v");
        assert_eq!(chart.value(variable.initial.as_ref().unwrap()), &initial);
        let Some(proto::node::Node::Widget(leaf)) = &chart.root().node else {
            panic!("the root is a widget leaf")
        };
        let Some(proto::widget::Kind::Slider(slider)) = &leaf.widget.as_ref().unwrap().kind else {
            panic!("a slider")
        };
        let domain = slider.domain.as_ref().unwrap().domain.as_ref().unwrap();
        let (values, expected) = match domain {
            proto::widget_domain::Domain::Summary(summary) => {
                (summary.values.as_ref().unwrap(), [1.0, 7.0])
            }
            proto::widget_domain::Domain::Explicit(values) => (values, [0.0, 9.0]),
        };
        let expected: ArrayRef = Arc::new(Float32Array::from(expected.to_vec()));
        assert_eq!(&chart.list_elements(values), &expected, "{column:?}");
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[tokio::test]
async fn the_plans_of_widgets_of_variables_travel_natively() {
    variable_widgets_travel().await;
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen_test::wasm_bindgen_test]
async fn the_plans_of_widgets_of_variables_travel_in_a_browser() {
    variable_widgets_travel().await;
}

/// A plan that scans a table outside the codec's tables does not encode.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn a_scan_of_another_table_does_not_encode() {
    let plan = bars(&table());
    let error = PlanCodec::new(Hosts::default(), Vec::new())
        .encode(&plan)
        .unwrap_err();
    assert!(
        error.to_string().contains("not one of its tables"),
        "{error}"
    );
}

#[cfg(not(target_arch = "wasm32"))]
/// A limit whose count and offset are placeholders, which DataFusion's message of a limit does
/// not hold, decodes to the limit that was sent, under another node and with one of the two
/// alone too. A limit of two literals travels as DataFusion's own message.
#[test]
fn a_limit_by_a_placeholder_travels() {
    use datafusion::logical_expr::{expr::Placeholder, lit, Limit};
    let table = table();
    let codec = PlanCodec::new(Hosts::default(), vec![table.clone()]);
    let ctx = SessionContext::new().task_ctx();
    let scan = LogicalPlanBuilder::scan("t", provider_as_source(table), None)
        .unwrap()
        .sort(vec![col("v").sort(true, false)])
        .unwrap()
        .build()
        .unwrap();
    let placeholder = |name: &str| {
        Some(Box::new(Expr::Placeholder(Placeholder::new_with_field(
            format!("${name}"),
            // DataFusion's message of a placeholder holds the type of its field, without a
            // name.
            Some(Arc::new(Field::new("", DataType::Int64, true))),
        ))))
    };
    let literal = |n: i64| Some(Box::new(lit(n)));
    for (skip, fetch) in [
        (placeholder("skip"), placeholder("count")),
        (None, placeholder("count")),
        (placeholder("skip"), None),
        (placeholder("skip"), literal(3)),
        (literal(1), literal(3)),
    ] {
        let limit = LogicalPlan::Limit(Limit {
            skip,
            fetch,
            input: Arc::new(scan.clone()),
        });
        let plan = LogicalPlanBuilder::from(limit)
            .project(vec![col("k")])
            .unwrap()
            .build()
            .unwrap();
        let decoded = codec.decode(&codec.encode(&plan).unwrap(), &ctx).unwrap();
        assert_eq!(decoded, plan);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[tokio::test]
async fn a_chart_plan_travels_natively() {
    travels().await;
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen_test::wasm_bindgen_test]
async fn a_chart_plan_travels_in_a_browser() {
    travels().await;
}

#[cfg(not(target_arch = "wasm32"))]
#[tokio::test]
async fn the_plans_of_widgets_travel_natively() {
    widgets_travel().await;
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen_test::wasm_bindgen_test]
async fn the_plans_of_widgets_travel_in_a_browser() {
    widgets_travel().await;
}
