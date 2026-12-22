//! The node of avenger-datafusion-group-rows in a graph, over a plan built by hand, in a session
//! with avenger-sql's planner and codec: the graph cuts the node's input as any input, and only
//! the scans of sources inside its subqueries, which read the leaves that the node fills for each
//! group. The forms of `GROUP ROWS`, as the analysis builds them, are in avenger-sql's
//! `tests/group_rows.rs`.

mod common;

use std::collections::BTreeMap;

use avenger_datafusion_group_rows::{
    group_rows, leaf_provider, leaf_schema, GroupSubquery, SubqueryKind,
};
use avenger_query_graph::{chart_graph::ChartGraph, SourceOptions};
use common::{context, input_batch, input_values, inputs, plan, rows, store, uncut};
use datafusion::{
    arrow::datatypes::SchemaRef,
    common::ParamValues,
    logical_expr::{col, Expr, LogicalPlan},
    prelude::SessionContext,
    scalar::ScalarValue,
};

/// The session of the tests, with avenger-sql's planner, rules, and codec.
fn session() -> SessionContext {
    let ctx = context();
    avenger_sql::register(&ctx).unwrap();
    ctx
}

/// The plan of `sql`, which reads the leaf `name` with the rows `data` as the table `name`.
async fn over_leaf(ctx: &SessionContext, name: &str, data: SchemaRef, sql: &str) -> LogicalPlan {
    ctx.register_table(name, leaf_provider(name, data)).unwrap();
    let plan = plan(ctx, sql).await;
    ctx.deregister_table(name).unwrap();
    plan
}

/// The flights of 2023 grouped by carrier, with the late flights of each carrier, by `$least`,
/// the longest distance of a carrier other than `AA`, which reads the key, and whether the
/// carrier has a flight that a scan of `carriers` names, which a cut can read as a node.
async fn grouped(ctx: &SessionContext) -> LogicalPlan {
    let input = plan(
        ctx,
        "SELECT carrier, delay, distance FROM flights WHERE year = $year",
    )
    .await;
    let keys = vec![col("carrier")];
    let keys_data = leaf_schema(input.schema(), &keys).unwrap();
    let columns: Vec<Expr> = vec![col("delay").alias("d"), col("distance").alias("m")];
    let data = leaf_schema(input.schema(), &columns).unwrap();
    let late = over_leaf(
        ctx,
        "rows_1",
        data.clone(),
        "SELECT count(*) AS n FROM rows_1 WHERE d >= $least",
    )
    .await;
    ctx.register_table("keys_1", leaf_provider("keys_1", keys_data))
        .unwrap();
    let far = over_leaf(
        ctx,
        "rows_2",
        data.clone(),
        "SELECT max(m) AS m FROM rows_2 CROSS JOIN keys_1 WHERE keys_1.carrier <> 'AA'",
    )
    .await;
    ctx.deregister_table("keys_1").unwrap();
    let named = over_leaf(
        ctx,
        "rows_3",
        data,
        "SELECT 1 FROM rows_3 WHERE d IN (SELECT length(name) FROM carriers)",
    )
    .await;
    let subquery = |name: &str, kind, leaf: &str, plan| GroupSubquery {
        name: name.to_string(),
        kind,
        leaf: leaf.to_string(),
        columns: columns.clone(),
        plan,
    };
    let subqueries = vec![
        subquery("late", SubqueryKind::Scalar, "rows_1", late),
        subquery("far", SubqueryKind::Scalar, "rows_2", far),
        subquery("named", SubqueryKind::Exists, "rows_3", named),
    ];
    group_rows(input, keys, "keys_1", subqueries).unwrap()
}

#[tokio::test]
async fn the_graph_cuts_the_input_and_the_scans_of_sources_in_the_subqueries() {
    let ctx = session();
    let store = store();
    let materialize = SourceOptions {
        materialize: true,
        ttl: None,
    };
    store.set_source_options("carriers", materialize);
    let graph = store
        .compile(&ctx.state(), vec![grouped(&ctx).await])
        .unwrap();
    let nodes = graph.nodes(None).unwrap();
    let shapes: Vec<(Vec<String>, Vec<usize>, usize)> = (nodes.iter())
        .map(|node| {
            let params = node.params().to_vec();
            (params, node.inputs().to_vec(), node.tables().len())
        })
        .collect();
    // The filter of the input, the scan of `carriers` in a subquery, and the node, which reads
    // the variable of a subquery and the four leaves, and scans no source.
    let year = vec!["$year".to_string()];
    let least = vec!["$least".to_string()];
    assert_eq!(
        shapes,
        [
            (year, vec![], 1),
            (vec![], vec![], 1),
            (least, vec![0, 1], 4)
        ]
    );
}

#[tokio::test]
async fn a_graph_with_group_rows_follows_a_variable_live_baked_and_from_its_file() {
    let ctx = session();
    let plans = vec![grouped(&ctx).await];
    let (log, values) = input_values(&ctx, &[("least", ScalarValue::from(0.0_f64))]).await;
    let year = ParamValues::from(vec![("year", ScalarValue::from(2023_i64))]);
    let live = ChartGraph::new(
        &store(),
        &ctx.state(),
        plans.clone(),
        year,
        vec![],
        Some(&log),
    )
    .unwrap()
    .with_values(values)
    .unwrap();
    let runner = avenger_sql::bake::baked_session().unwrap();
    let baked = live.bake(&runner.state()).await.unwrap();
    let encoded = baked.encode().await.unwrap();
    assert_eq!(encoded.warnings, Vec::<String>::new());
    let decoded = ChartGraph::decode(&encoded.bytes, &runner.state()).unwrap();
    for (kind, graph) in [("live", &live), ("baked", &baked), ("file", &decoded)] {
        for least in [0.0, 40.0, 0.0] {
            let params = [
                ("year", ScalarValue::from(2023_i64)),
                ("least", ScalarValue::from(least)),
            ];
            let expected = uncut(&ctx, &plans[0], &inputs(&params, &[])).await;
            assert!(!expected.is_empty());
            let batch = input_batch(&[("least", ScalarValue::from(least))]);
            graph
                .update(vec![batch], None, true, &BTreeMap::new())
                .await
                .unwrap();
            let ran = graph.run(&BTreeMap::new(), None).await.unwrap();
            assert_eq!(rows(&ran[0]), expected, "{kind} for {least}");
        }
        assert!(graph.fallbacks().is_empty(), "{kind}");
    }
}
