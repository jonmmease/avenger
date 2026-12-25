#![cfg(not(target_arch = "wasm32"))]

use std::{collections::HashMap, sync::Arc};

use arrow::{
    array::{Array, ArrayRef, StringArray},
    datatypes::{DataType, Field, Schema},
    record_batch::RecordBatch,
};
use avenger_chart::{charts_to_arrow, proto::TextBox, Chart, EXTENSION_NAME};
use avenger_query_graph::{
    chart_graph::{ChartGraph, ChartTooltip},
    ResultStore, StoreConfig,
};
use avenger_query_web::{GraphSession, RunError};
use datafusion::{
    common::{Column, ParamValues},
    datasource::{provider_as_source, MemTable},
    logical_expr::{col, expr::Placeholder, Expr, LogicalPlanBuilder},
};

fn details_table() -> Arc<MemTable> {
    let atlas = Chart::builder(TextBox::new("Atlas details"))
        .build()
        .unwrap();
    let cedar = Chart::builder(TextBox::new("Cedar details"))
        .build()
        .unwrap();
    let chart_col = charts_to_arrow([Some(&atlas), Some(&cedar)]).unwrap();
    let chart_field =
        Field::new("chart", chart_col.data_type().clone(), true).with_metadata(HashMap::from([(
            "ARROW:extension:name".to_string(),
            EXTENSION_NAME.to_string(),
        )]));
    let schema = Arc::new(Schema::new(vec![
        Field::new("product", DataType::Utf8, false),
        chart_field,
    ]));
    let batch = RecordBatch::try_new(
        schema.clone(),
        vec![
            Arc::new(StringArray::from(vec!["Atlas", "Cedar"])),
            Arc::new(chart_col),
        ],
    )
    .unwrap();
    Arc::new(MemTable::try_new(schema, vec![vec![batch]]).unwrap())
}

#[tokio::test]
async fn graph_session_runs_deferred_tooltip_and_recovers_from_unknown_slot() {
    let ctx = avenger_sql::bake::baked_session().unwrap();
    let table = details_table();
    ctx.register_table("details", table.clone()).unwrap();
    let state = ctx.state();
    let store = ResultStore::new(StoreConfig {
        budget: 0,
        max_result: 0,
    });

    // Static host chart plan (reads no selections or variables).
    let chart_plan = LogicalPlanBuilder::scan("details", provider_as_source(table.clone()), None)
        .unwrap()
        .project(vec![col("product")])
        .unwrap()
        .build()
        .unwrap();

    // Deferred tooltip filters `details` by `$__tooltip_0_0` and projects `chart`.
    let placeholder = Expr::Placeholder(Placeholder::new_with_field(
        "$__tooltip_0_0".to_string(),
        Some(Arc::new(Field::new("$__tooltip_0_0", DataType::Utf8, true))),
    ));
    let tip_plan = LogicalPlanBuilder::scan("details", provider_as_source(table), None)
        .unwrap()
        .filter(Expr::Column(Column::from_name("product")).eq(placeholder))
        .unwrap()
        .project(vec![col("chart")])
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

    let baked = graph.bake(&state).await.unwrap();
    let encoded = baked.encode().await.unwrap();
    let session = GraphSession::new(&encoded.bytes).unwrap();
    assert!(session.has_tooltips());

    let encode_param = |product: &str| {
        let params: Vec<(String, ArrayRef)> = vec![(
            "__tooltip_0_0".to_string(),
            Arc::new(StringArray::from(vec![product])),
        )];
        avenger_chart_web::tooltip::params_bytes(&params)
            .unwrap()
            .unwrap()
    };

    let atlas_params = encode_param("Atlas");
    let atlas_bytes = session
        .tooltip(0, 0, Some(&atlas_params))
        .unwrap()
        .run()
        .await
        .unwrap()
        .expect("expected Atlas tooltip chart bytes");
    let atlas_chart = Chart::from_bytes(atlas_bytes).unwrap();
    let atlas_debug = format!("{atlas_chart:#?}");
    assert!(atlas_debug.contains("Atlas details"), "{atlas_debug}");
    assert!(!atlas_debug.contains("Cedar details"), "{atlas_debug}");

    let cedar_params = encode_param("Cedar");
    let cedar_bytes = session
        .tooltip(0, 0, Some(&cedar_params))
        .unwrap()
        .run()
        .await
        .unwrap()
        .expect("expected Cedar tooltip chart bytes");
    let cedar_chart = Chart::from_bytes(cedar_bytes).unwrap();
    let cedar_debug = format!("{cedar_chart:#?}");
    assert!(cedar_debug.contains("Cedar details"), "{cedar_debug}");

    // Unknown tooltip slot fails recoverably without breaking subsequent calls.
    let err = session
        .tooltip(0, 99, None)
        .unwrap()
        .run()
        .await
        .unwrap_err();
    assert!(
        matches!(err, RunError::Graph(_)),
        "unexpected error: {err:?}"
    );

    let retry_bytes = session
        .tooltip(0, 0, Some(&atlas_params))
        .unwrap()
        .run()
        .await
        .unwrap()
        .expect("expected subsequent tooltip call to succeed");
    let retry_chart = Chart::from_bytes(retry_bytes).unwrap();
    assert!(format!("{retry_chart:#?}").contains("Atlas details"));
}
