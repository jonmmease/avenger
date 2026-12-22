//! A logical plan that builds a chart travels through the codec: the plan of a mark's
//! aggregate over a table decodes to an equal plan in another session, natively and,
//! under `wasm-pack test`, in a browser, and builds the chart of the plan that was sent.

use std::sync::Arc;

use arrow::{
    array::{ArrayRef, AsArray, Float64Array, RecordBatch, StringArray},
    datatypes::{DataType, Field},
};
use avenger_chart::{
    functions::{mark, ChannelArg},
    Chart,
};
use avenger_chart_datafusion::{
    codec::{Hosts, PlanCodec},
    functions::MarkInstance,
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
