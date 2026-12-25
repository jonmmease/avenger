//! Option C `TooltipPlan` tests: live execution, bake/encode/decode round-trip, column pruning,
//! and concurrent read-only `RwLock` execution with cancellation.

use std::{collections::BTreeMap, sync::Arc};

use avenger_query_graph::{
    chart_graph::{ChartGraph, ChartTooltip},
    proto::ChartGraphFile,
    ResultStore, StoreConfig,
};
use datafusion::{
    arrow::{
        array::{Float64Array, Int64Array, StringArray},
        datatypes::{DataType, Field, Schema},
        record_batch::RecordBatch,
    },
    common::{Column, ParamValues, ScalarValue},
    datasource::MemTable,
    logical_expr::{col, expr::Placeholder, Expr, LogicalPlanBuilder},
    prelude::SessionContext,
};

fn wide_table() -> Arc<MemTable> {
    let schema = Arc::new(Schema::new(vec![
        Field::new("product", DataType::Utf8, false),
        Field::new("value", DataType::Float64, false),
        Field::new("unused_a", DataType::Int64, false),
        Field::new("unused_b", DataType::Int64, false),
        Field::new("unused_c", DataType::Utf8, false),
        Field::new("unused_d", DataType::Float64, false),
    ]));
    let batch = RecordBatch::try_new(
        schema.clone(),
        vec![
            Arc::new(StringArray::from(vec!["Atlas", "Atlas", "Cedar", "Cedar"])),
            Arc::new(Float64Array::from(vec![5.0, 8.0, 3.0, 9.0])),
            Arc::new(Int64Array::from(vec![1, 2, 3, 4])),
            Arc::new(Int64Array::from(vec![10, 20, 30, 40])),
            Arc::new(StringArray::from(vec!["x", "y", "z", "w"])),
            Arc::new(Float64Array::from(vec![0.1, 0.2, 0.3, 0.4])),
        ],
    )
    .unwrap();
    Arc::new(MemTable::try_new(schema, vec![vec![batch]]).unwrap())
}

fn build_graph() -> (SessionContext, ChartGraph) {
    let ctx = SessionContext::new();
    ctx.register_table("history", wide_table()).unwrap();
    let state = ctx.state();
    let store = ResultStore::new(StoreConfig {
        budget: 0,
        max_result: 0,
    });

    // Main chart reads only `product` count (no selection, no variable => static chart plan).
    let chart_plan = LogicalPlanBuilder::from(
        datafusion::logical_expr::LogicalPlanBuilder::scan(
            "history",
            datafusion::datasource::provider_as_source(wide_table()),
            None,
        )
        .unwrap()
        .build()
        .unwrap(),
    )
    .aggregate(vec![col("product")], Vec::<Expr>::new())
    .unwrap()
    .build()
    .unwrap();

    // Deferred tooltip filters `history` by `$__tooltip_0_0` and projects `value` (2 of 6 cols).
    let placeholder = Expr::Placeholder(Placeholder::new_with_field(
        "$__tooltip_0_0".to_string(),
        Some(Arc::new(Field::new("$__tooltip_0_0", DataType::Utf8, true))),
    ));
    let tip_plan = LogicalPlanBuilder::scan(
        "history",
        datafusion::datasource::provider_as_source(wide_table()),
        None,
    )
    .unwrap()
    .filter(Expr::Column(Column::from_name("product")).eq(placeholder))
    .unwrap()
    .project(vec![col("value")])
    .unwrap()
    .build()
    .unwrap();

    let graph = ChartGraph::new(
        &store,
        &state,
        vec![chart_plan],
        ParamValues::Map(Default::default()),
        vec![],
        None,
    )
    .unwrap()
    .with_tooltips(vec![ChartTooltip {
        chart: 0,
        slot: 0,
        plan: tip_plan,
        params: vec!["__tooltip_0_0".to_string()],
    }])
    .unwrap();

    (ctx, graph)
}

fn hit_params(product: &str) -> ParamValues {
    ParamValues::from(vec![(
        "__tooltip_0_0".to_string(),
        ScalarValue::Utf8(Some(product.to_string())),
    )])
}

fn values_of(batches: &[RecordBatch]) -> Vec<f64> {
    let mut out = Vec::new();
    for b in batches {
        let arr = b.column(0).as_any().downcast_ref::<Float64Array>().unwrap();
        for i in 0..arr.len() {
            out.push(arr.value(i));
        }
    }
    out.sort_by(|a, b| a.total_cmp(b));
    out
}

#[tokio::test]
async fn live_and_baked_tooltip_runs_and_prunes_unused_columns() {
    let (ctx, graph) = build_graph();
    assert!(graph.has_tooltips());

    let empty = BTreeMap::new();
    let atlas = graph
        .run_tooltip(0, 0, hit_params("Atlas"), &empty)
        .await
        .unwrap();
    let cedar = graph
        .run_tooltip(0, 0, hit_params("Cedar"), &empty)
        .await
        .unwrap();
    assert_eq!(values_of(&atlas), vec![5.0, 8.0]);
    assert_eq!(values_of(&cedar), vec![3.0, 9.0]);

    // Bake, encode, and decode.
    let baked = graph.bake(&ctx.state()).await.unwrap();
    let encoded = baked.encode().await.unwrap();
    assert_eq!(encoded.tooltips, 1);

    let file = ChartGraphFile::from_bytes(&encoded.bytes).unwrap();
    assert_eq!(file.tooltips.len(), 1);
    assert_eq!(file.tables.len(), 1);
    let kept_cols = &file.tables[0].result.as_ref().unwrap().columns;
    assert_eq!(
        kept_cols.len(),
        2,
        "expected bake_live to prune 4 of 6 unused columns, kept indices: {kept_cols:?}"
    );

    let decoded = ChartGraph::decode(&encoded.bytes, &ctx.state()).unwrap();
    assert!(decoded.has_tooltips());
    let d_atlas = decoded
        .run_tooltip(0, 0, hit_params("Atlas"), &empty)
        .await
        .unwrap();
    let d_cedar = decoded
        .run_tooltip(0, 0, hit_params("Cedar"), &empty)
        .await
        .unwrap();
    assert_eq!(values_of(&d_atlas), vec![5.0, 8.0]);
    assert_eq!(values_of(&d_cedar), vec![3.0, 9.0]);
}

#[tokio::test]
async fn concurrent_run_tooltip_reads_and_cancellation_do_not_block() {
    let (_ctx, graph) = build_graph();
    let empty = BTreeMap::new();

    // Start and immediately drop a tooltip future to confirm cancellation is safe.
    let fut = graph.run_tooltip(0, 0, hit_params("Atlas"), &empty);
    drop(fut);

    let g1 = graph.clone();
    let g2 = graph.clone();
    let (r1, r2) = tokio::join!(
        g1.run_tooltip(0, 0, hit_params("Atlas"), &empty),
        g2.run_tooltip(0, 0, hit_params("Cedar"), &empty),
    );
    assert_eq!(values_of(&r1.unwrap()), vec![5.0, 8.0]);
    assert_eq!(values_of(&r2.unwrap()), vec![3.0, 9.0]);
}
