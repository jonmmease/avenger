//! Integration tests for writable streams, `INSERT INTO` provenance ordering,
//! `STREAM_CHANGES`, unified DAG steps, protobuf v1 bake/encode/decode round-trip,
//! and live-reload `tick_id` / sequence preservation.

mod common;

use std::{collections::BTreeMap, sync::Arc, time::Duration};

use avenger_query_graph::chart_graph::{
    ChartChanges, ChartGraph, ChartInsert, ChartSchedule, ChartTable, ChartValue, DagStep,
    NewEvents, Period, TableRows,
};
use avenger_selection::Clause;
use avenger_streaming::{declaration::Stream, producer::Producers, EventQueue, ORIGIN, SEQ};
use common::{context, rows, store};
use datafusion::{
    arrow::{
        array::{Int64Array, RecordBatch},
        datatypes::{DataType, Field, Schema},
    },
    common::ParamValues,
    logical_expr::LogicalPlan,
    prelude::{SessionConfig, SessionContext},
    scalar::ScalarValue,
};

fn baked_session() -> SessionContext {
    let config = SessionConfig::new().with_target_partitions(1);
    let mut ctx = SessionContext::new_with_config(config);
    avenger_selection_datafusion::register(&mut ctx).unwrap();
    ctx
}

fn raw_event_schema() -> Arc<Schema> {
    Arc::new(Schema::new(vec![Field::new("id", DataType::Int64, false)]))
}

fn stream_schema(fields: Vec<Field>) -> Arc<Schema> {
    let mut all = Vec::with_capacity(fields.len() + 1);
    all.push(Field::new(SEQ, DataType::Int64, false));
    all.extend(fields);
    Arc::new(Schema::new(all))
}

fn event_batch(ids: &[i64]) -> RecordBatch {
    RecordBatch::try_new(
        raw_event_schema(),
        vec![Arc::new(Int64Array::from(ids.to_vec()))],
    )
    .unwrap()
}

async fn plan_sql(ctx: &SessionContext, sql: &str) -> LogicalPlan {
    ctx.state().create_logical_plan(sql).await.unwrap()
}

async fn deliver_and_run(
    graph: &ChartGraph,
    frames: Vec<RecordBatch>,
    at: Duration,
) -> Vec<Vec<RecordBatch>> {
    let clauses: BTreeMap<String, Vec<Clause>> = BTreeMap::new();
    let vars: BTreeMap<String, ScalarValue> = BTreeMap::new();
    graph
        .update(frames, Some(at), true, &clauses, &vars)
        .await
        .unwrap();
    graph.run(&clauses, &vars, None).await.unwrap()
}

/// Multiple `INSERT INTO` writers reading `STREAM_NEW(avenger.events)` with `__avenger_origin`
/// merge into one writable stream in global `(tick_id, pos)` provenance order, while an idle
/// tick (where all writers emit 0 rows) does NOT advance the stream or wake unscheduled consumers.
#[tokio::test]
async fn multi_writer_provenance_ordering_and_idle_tick_no_op() {
    let ctx = context();
    let log = EventQueue::new(raw_event_schema()).unwrap();

    let mut producers = Producers::default();
    let actions_spec = Arc::new(Stream::writable(
        "actions",
        stream_schema(vec![Field::new("val", DataType::Int64, true)]),
    ));
    let actions = producers.resolve(&actions_spec).unwrap();

    // Two writers reading raw host events with hidden __avenger_origin.
    let writer_odd_ev = NewEvents::new_with_origin(&log, true).unwrap();
    let writer_even_ev = NewEvents::new_with_origin(&log, true).unwrap();
    ctx.register_table("raw_odd", writer_odd_ev.table())
        .unwrap();
    ctx.register_table("raw_even", writer_even_ev.table())
        .unwrap();

    // Writer A emits odd positive ids; Writer B emits even positive ids.
    let ins_odd_plan = plan_sql(
        &ctx,
        &format!("SELECT id AS val, {ORIGIN} FROM raw_odd WHERE id > 0 AND id % 2 = 1"),
    )
    .await;
    let ins_even_plan = plan_sql(
        &ctx,
        &format!("SELECT id AS val, {ORIGIN} FROM raw_even WHERE id > 0 AND id % 2 = 0"),
    )
    .await;

    // Consumer 1: history table reading unread actions.
    let hist_schema = Arc::new(Schema::new(vec![
        Field::new("seq", DataType::Int64, false),
        Field::new("val", DataType::Int64, true),
    ]));
    let hist_rows = TableRows::new(hist_schema.clone()).unwrap();
    let hist_ev = NewEvents::derived(actions.clone()).unwrap();
    ctx.register_table("prev_hist", hist_rows.previous())
        .unwrap();
    ctx.register_table("now_hist", hist_rows.now()).unwrap();
    ctx.register_table("new_actions_t", hist_ev.table())
        .unwrap();
    let hist_plan = plan_sql(
        &ctx,
        "SELECT seq, val FROM prev_hist UNION ALL SELECT seq, val FROM new_actions_t ORDER BY seq",
    )
    .await;

    // Consumer 2: wake counter variable reading unread actions with skip_initial_if_empty.
    let wakes_ev = NewEvents::derived(actions.clone()).unwrap();
    ctx.register_table("new_actions_v", wakes_ev.table())
        .unwrap();
    let wakes_plan = plan_sql(
        &ctx,
        "SELECT CAST($prev_wakes AS BIGINT) + 1 + (SELECT COUNT(*) * 0 FROM new_actions_v) AS wakes",
    )
    .await;

    // Output charts: history table + wakes count.
    let chart_hist = plan_sql(&ctx, "SELECT seq, val FROM now_hist ORDER BY seq").await;
    let chart_wakes = plan_sql(&ctx, "SELECT CAST($wakes AS BIGINT) AS wakes").await;

    let graph = ChartGraph::new(
        &store(),
        &ctx.state(),
        vec![chart_hist, chart_wakes],
        ParamValues::Map(Default::default()),
        vec![],
        Some(&log),
    )
    .unwrap()
    .with_streams(vec![actions.clone()])
    .with_variables(
        vec![],
        vec![ChartValue {
            name: "wakes".into(),
            placeholder: "wakes".into(),
            plan: wakes_plan,
            schedule: Some(ChartSchedule {
                statement: 10,
                period: Period::Input,
                enabled: None,
                immediate: false,
                first: ScalarValue::Int64(Some(0)),
                events: false,
                previous: Some("prev_wakes".into()),
                new_events: Some(wakes_ev),
                skip_initial_if_empty: true,
            }),
        }],
    )
    .unwrap()
    .with_tables(vec![ChartTable {
        name: "hist".into(),
        rows: hist_rows,
        plan: hist_plan,
        statement: 11,
        period: Period::Input,
        enabled: None,
        immediate: false,
        values: 0,
        new_events: Some(hist_ev),
    }])
    .unwrap()
    .with_inserts(vec![
        ChartInsert {
            statement: 1,
            target: actions.clone(),
            plan: ins_odd_plan,
            has_origin_col: true,
            period: Period::Input,
            enabled: None,
            immediate: false,
            new_events: Some(writer_odd_ev),
            writer_order: 0,
            tick_origin_placeholder: None,
            skip_initial_if_empty: true,
        },
        ChartInsert {
            statement: 2,
            target: actions.clone(),
            plan: ins_even_plan,
            has_origin_col: true,
            period: Period::Input,
            enabled: None,
            immediate: false,
            new_events: Some(writer_even_ev),
            writer_order: 1,
            tick_origin_placeholder: None,
            skip_initial_if_empty: true,
        },
    ])
    .unwrap();

    let stream_idx = graph.stream_index(&actions).unwrap();
    let graph = graph
        .with_dag_steps(vec![
            DagStep::Insert(0),
            DagStep::Insert(1),
            DagStep::FlushStream(stream_idx),
            DagStep::Value(0),
            DagStep::Table(0),
        ])
        .unwrap();

    let clauses: BTreeMap<String, Vec<Clause>> = BTreeMap::new();
    let vars: BTreeMap<String, ScalarValue> = BTreeMap::new();
    // Tick 0: no events -> skip_initial_if_empty keeps wakes at 0 and hist empty.
    let out0 = graph.run(&clauses, &vars, None).await.unwrap();
    assert_eq!(rows(&out0[0]), Vec::<String>::new());
    assert_eq!(rows(&out0[1]), vec!["0"]);

    // Tick 1: interleaved odd/even events [1, 2, 3, 4] -> merged in exact provenance order!
    let out1 = deliver_and_run(
        &graph,
        vec![event_batch(&[1, 2, 3, 4])],
        Duration::from_millis(16),
    )
    .await;
    assert_eq!(rows(&out1[0]), vec!["1|1", "2|2", "3|3", "4|4"]);
    assert_eq!(rows(&out1[1]), vec!["1"]);

    // Tick 2: unmatched negative ids -> both writers emit 0 rows -> actions does NOT advance
    // and wakes stays 1 (idle-tick guarantee).
    let out2 = deliver_and_run(
        &graph,
        vec![event_batch(&[-10, -20])],
        Duration::from_millis(32),
    )
    .await;
    assert_eq!(rows(&out2[0]), vec!["1|1", "2|2", "3|3", "4|4"]);
    assert_eq!(rows(&out2[1]), vec!["1"]);

    // Tick 3: even then odd [6, 5] -> exact arrival order [6, 5] preserved!
    let out3 = deliver_and_run(
        &graph,
        vec![event_batch(&[6, 5])],
        Duration::from_millis(48),
    )
    .await;
    assert_eq!(
        rows(&out3[0]),
        vec!["1|1", "2|2", "3|3", "4|4", "5|6", "6|5"]
    );
    assert_eq!(rows(&out3[1]), vec!["2"]);
}

/// Interleaved DAG: host events -> INSERT INTO edits -> FlushStream -> SET level ->
/// STREAM_CHANGES(level) -> CREATE TABLE buf, all executing in a SINGLE tick with zero lag,
/// verified across live, baked, and protobuf v1 decoded graphs.
#[tokio::test]
async fn interleaved_dag_stream_changes_and_bake_roundtrip() {
    let ctx = context();
    let log = EventQueue::new(raw_event_schema()).unwrap();

    let mut producers = Producers::default();
    let edits_spec = Arc::new(Stream::writable(
        "edits",
        stream_schema(vec![Field::new("value", DataType::Int64, true)]),
    ));
    let edits = producers.resolve(&edits_spec).unwrap();
    let changes_spec = Arc::new(Stream::changes(
        "level_changes",
        stream_schema(vec![Field::new("value", DataType::Int64, true)]),
    ));
    let changes = producers.resolve(&changes_spec).unwrap();

    // Insert from raw events into edits.
    let raw_ev = NewEvents::new_with_origin(&log, true).unwrap();
    ctx.register_table("raw_in", raw_ev.table()).unwrap();
    let insert_plan = plan_sql(&ctx, &format!("SELECT id AS value, {ORIGIN} FROM raw_in")).await;

    // Value `level`: takes latest value from edits (first = 10, skip_initial_if_empty = true).
    let edits_ev = NewEvents::derived(edits.clone()).unwrap();
    ctx.register_table("new_edits", edits_ev.table()).unwrap();
    let level_plan = plan_sql(
        &ctx,
        "SELECT COALESCE((SELECT value FROM new_edits ORDER BY seq DESC LIMIT 1), CAST($prev_level AS BIGINT)) AS level",
    )
    .await;

    // STREAM_CHANGES(level): observes current-tick $level.
    let changes_plan = plan_sql(&ctx, "SELECT CAST($level AS BIGINT) AS value").await;

    // Table `buf`: appends unread rows from level_changes.
    let buf_schema = Arc::new(Schema::new(vec![
        Field::new("seq", DataType::Int64, false),
        Field::new("value", DataType::Int64, true),
    ]));
    let buf_rows = TableRows::new(buf_schema).unwrap();
    let changes_ev = NewEvents::derived(changes.clone()).unwrap();
    ctx.register_table("prev_buf", buf_rows.previous()).unwrap();
    ctx.register_table("now_buf", buf_rows.now()).unwrap();
    ctx.register_table("new_changes", changes_ev.table())
        .unwrap();
    let buf_plan = plan_sql(
        &ctx,
        "SELECT seq, value FROM prev_buf UNION ALL SELECT seq, value FROM new_changes ORDER BY seq",
    )
    .await;

    let chart_level = plan_sql(&ctx, "SELECT CAST($level AS BIGINT) AS level").await;
    let chart_buf = plan_sql(&ctx, "SELECT seq, value FROM now_buf ORDER BY seq").await;

    let live = ChartGraph::new(
        &store(),
        &ctx.state(),
        vec![chart_level, chart_buf],
        ParamValues::Map(Default::default()),
        vec![],
        Some(&log),
    )
    .unwrap()
    .with_streams(vec![edits.clone(), changes.clone()])
    .with_variables(
        vec![],
        vec![ChartValue {
            name: "level".into(),
            placeholder: "level".into(),
            plan: level_plan,
            schedule: Some(ChartSchedule {
                statement: 2,
                period: Period::Input,
                enabled: None,
                immediate: false,
                first: ScalarValue::Int64(Some(10)),
                events: false,
                previous: Some("prev_level".into()),
                new_events: Some(edits_ev),
                skip_initial_if_empty: true,
            }),
        }],
    )
    .unwrap()
    .with_tables(vec![ChartTable {
        name: "buf".into(),
        rows: buf_rows,
        plan: buf_plan,
        statement: 4,
        period: Period::Input,
        enabled: None,
        immediate: false,
        values: 0,
        new_events: Some(changes_ev),
    }])
    .unwrap()
    .with_inserts(vec![ChartInsert {
        statement: 1,
        target: edits.clone(),
        plan: insert_plan,
        has_origin_col: true,
        period: Period::Input,
        enabled: None,
        immediate: false,
        new_events: Some(raw_ev),
        writer_order: 0,
        tick_origin_placeholder: None,
        skip_initial_if_empty: true,
    }])
    .unwrap()
    .with_changes(vec![ChartChanges {
        statement: 3,
        target: changes.clone(),
        plan: changes_plan,
    }])
    .unwrap();

    let edits_idx = live.stream_index(&edits).unwrap();
    let live = live
        .with_dag_steps(vec![
            DagStep::Insert(0),
            DagStep::FlushStream(edits_idx),
            DagStep::Value(0),
            DagStep::Changes(0),
            DagStep::Table(0),
        ])
        .unwrap();

    let baked = live.bake(&baked_session().state()).await.unwrap();
    let encoded = baked.encode().await.unwrap();
    assert!(encoded.warnings.is_empty(), "{:?}", encoded.warnings);
    let decoded = ChartGraph::decode(&encoded.bytes, &baked_session().state()).unwrap();

    let clauses: BTreeMap<String, Vec<Clause>> = BTreeMap::new();
    let vars: BTreeMap<String, ScalarValue> = BTreeMap::new();
    for (label, graph) in [("live", &live), ("baked", &baked), ("decoded", &decoded)] {
        // Tick 0: level = 10, STREAM_CHANGES initializes prev=10 and emits 0 rows!
        let out0 = graph.run(&clauses, &vars, None).await.unwrap();
        assert_eq!(rows(&out0[0]), vec!["10"], "{label} tick 0 level");
        assert_eq!(rows(&out0[1]), Vec::<String>::new(), "{label} tick 0 buf");

        // Tick 1: event 25 -> level becomes 25 AND buf receives (1, 25) in the SAME tick!
        let out1 =
            deliver_and_run(graph, vec![event_batch(&[25])], Duration::from_millis(16)).await;
        assert_eq!(rows(&out1[0]), vec!["25"], "{label} tick 1 level");
        assert_eq!(rows(&out1[1]), vec!["1|25"], "{label} tick 1 buf");

        // Tick 2: event 25 again -> unchanged -> STREAM_CHANGES emits 0 rows!
        let out2 =
            deliver_and_run(graph, vec![event_batch(&[25])], Duration::from_millis(32)).await;
        assert_eq!(rows(&out2[0]), vec!["25"], "{label} tick 2 level");
        assert_eq!(rows(&out2[1]), vec!["1|25"], "{label} tick 2 buf");

        // Tick 3: event 42 -> buf receives (2, 42) in the SAME tick!
        let out3 =
            deliver_and_run(graph, vec![event_batch(&[42])], Duration::from_millis(48)).await;
        assert_eq!(rows(&out3[0]), vec!["42"], "{label} tick 3 level");
        assert_eq!(rows(&out3[1]), vec!["1|25", "2|42"], "{label} tick 3 buf");
    }
}

/// Live reload via `scheduled()` / `set_scheduled()` preserves `tick_id` and named writable
/// stream `seq` monotonicity across edits.
#[tokio::test]
async fn live_reload_preserves_tick_id_and_named_sequences() {
    async fn build_graph() -> ChartGraph {
        let ctx = context();
        let log = EventQueue::new(raw_event_schema()).unwrap();
        let mut producers = Producers::default();
        let actions_spec = Arc::new(Stream::writable(
            "actions",
            stream_schema(vec![Field::new("val", DataType::Int64, true)]),
        ));
        let actions = producers.resolve(&actions_spec).unwrap();
        let raw_ev = NewEvents::new_with_origin(&log, true).unwrap();
        ctx.register_table("raw_in", raw_ev.table()).unwrap();
        let ins_plan = plan_sql(&ctx, &format!("SELECT id AS val, {ORIGIN} FROM raw_in")).await;

        let hist_schema = Arc::new(Schema::new(vec![
            Field::new("seq", DataType::Int64, false),
            Field::new("val", DataType::Int64, true),
        ]));
        let hist_rows = TableRows::new(hist_schema).unwrap();
        let hist_ev = NewEvents::derived(actions.clone()).unwrap();
        ctx.register_table("prev_hist", hist_rows.previous())
            .unwrap();
        ctx.register_table("now_hist", hist_rows.now()).unwrap();
        ctx.register_table("new_actions", hist_ev.table()).unwrap();
        let hist_plan = plan_sql(
            &ctx,
            "SELECT seq, val FROM prev_hist UNION ALL SELECT seq, val FROM new_actions ORDER BY seq",
        )
        .await;
        let chart = plan_sql(&ctx, "SELECT seq, val FROM now_hist ORDER BY seq").await;
        let g = ChartGraph::new(
            &store(),
            &ctx.state(),
            vec![chart],
            ParamValues::Map(Default::default()),
            vec![],
            Some(&log),
        )
        .unwrap()
        .with_streams(vec![actions.clone()])
        .with_tables(vec![ChartTable {
            name: "hist".into(),
            rows: hist_rows,
            plan: hist_plan,
            statement: 2,
            period: Period::Input,
            enabled: None,
            immediate: false,
            values: 0,
            new_events: Some(hist_ev),
        }])
        .unwrap()
        .with_inserts(vec![ChartInsert {
            statement: 1,
            target: actions.clone(),
            plan: ins_plan,
            has_origin_col: true,
            period: Period::Input,
            enabled: None,
            immediate: false,
            new_events: Some(raw_ev),
            writer_order: 0,
            tick_origin_placeholder: None,
            skip_initial_if_empty: true,
        }])
        .unwrap();
        let idx = g.stream_index(&actions).unwrap();
        g.with_dag_steps(vec![
            DagStep::Insert(0),
            DagStep::FlushStream(idx),
            DagStep::Table(0),
        ])
        .unwrap()
    }

    let clauses: BTreeMap<String, Vec<Clause>> = BTreeMap::new();
    let vars: BTreeMap<String, ScalarValue> = BTreeMap::new();
    let g1 = build_graph().await;
    g1.run(&clauses, &vars, None).await.unwrap();
    let out1 = deliver_and_run(
        &g1,
        vec![event_batch(&[100, 200])],
        Duration::from_millis(16),
    )
    .await;
    assert_eq!(rows(&out1[0]), vec!["1|100", "2|200"]);

    let saved = g1.scheduled().await;
    let g2 = build_graph().await;
    g2.set_scheduled(&saved).await;
    let out2 = deliver_and_run(&g2, vec![event_batch(&[300])], Duration::from_millis(32)).await;
    // Sequence continues monotonically at 3 (does not reset to 1)!
    assert_eq!(rows(&out2[0]), vec!["1|100", "2|200", "3|300"]);
}
