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
    let table = wide_table();
    ctx.register_table("history", table.clone()).unwrap();
    let source = datafusion::datasource::provider_as_source(table);
    let scan = || LogicalPlanBuilder::scan("history", source.clone(), None).unwrap();

    // Main chart reads only `product` (static); tooltip filters by param and projects `value` (2/6 cols).
    let chart_plan = scan()
        .aggregate(vec![col("product")], Vec::<Expr>::new())
        .unwrap()
        .build()
        .unwrap();
    let placeholder = Expr::Placeholder(Placeholder::new_with_field(
        "$__tooltip_0_0".into(),
        Some(Arc::new(Field::new("$__tooltip_0_0", DataType::Utf8, true))),
    ));
    let tip_plan = scan()
        .filter(Expr::Column(Column::from_name("product")).eq(placeholder))
        .unwrap()
        .project(vec![col("value")])
        .unwrap()
        .build()
        .unwrap();

    let store = ResultStore::new(StoreConfig {
        budget: 0,
        max_result: 0,
    });
    let graph = ChartGraph::new(
        &store,
        &ctx.state(),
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
        params: vec!["__tooltip_0_0".into()],
    }])
    .unwrap();
    (ctx, graph)
}

fn hit_params(product: &str) -> ParamValues {
    ParamValues::from(vec![(
        "__tooltip_0_0".to_string(),
        ScalarValue::Utf8(Some(product.into())),
    )])
}

fn values_of(batches: &[RecordBatch]) -> Vec<f64> {
    let mut out: Vec<f64> = batches
        .iter()
        .flat_map(|b| {
            b.column(0)
                .as_any()
                .downcast_ref::<Float64Array>()
                .unwrap()
                .values()
                .iter()
                .copied()
        })
        .collect();
    out.sort_by(f64::total_cmp);
    out
}

#[tokio::test]
async fn live_baked_concurrent_tooltip_runs_and_prunes_unused_columns() {
    let (ctx, graph) = build_graph();
    assert!(graph.has_tooltips());
    let empty = BTreeMap::new();

    drop(graph.run_tooltip(0, 0, hit_params("Atlas"), &empty));
    let (atlas, cedar) = tokio::join!(
        graph.run_tooltip(0, 0, hit_params("Atlas"), &empty),
        graph.run_tooltip(0, 0, hit_params("Cedar"), &empty),
    );
    assert_eq!(values_of(&atlas.unwrap()), vec![5.0, 8.0]);
    assert_eq!(values_of(&cedar.unwrap()), vec![3.0, 9.0]);

    let encoded = graph
        .bake(&ctx.state())
        .await
        .unwrap()
        .encode()
        .await
        .unwrap();
    assert_eq!(encoded.tooltips, 1);
    let file = ChartGraphFile::from_bytes(&encoded.bytes).unwrap();
    assert_eq!((file.tooltips.len(), file.tables.len()), (1, 1));
    let kept_cols = &file.tables[0].result.as_ref().unwrap().columns;
    assert_eq!(
        kept_cols.len(),
        2,
        "expected 4/6 unused columns pruned, kept: {kept_cols:?}"
    );

    let decoded = ChartGraph::decode(&encoded.bytes, &ctx.state()).unwrap();
    assert!(decoded.has_tooltips());
    for (product, expected) in [("Atlas", vec![5.0, 8.0]), ("Cedar", vec![3.0, 9.0])] {
        let got = decoded
            .run_tooltip(0, 0, hit_params(product), &empty)
            .await
            .unwrap();
        assert_eq!(values_of(&got), expected);
    }
}
