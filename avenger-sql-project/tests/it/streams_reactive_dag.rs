//! End-to-end integration tests for Avenger-Lang Streams and Reactive DAG
//! (syntax -> analysis -> DAG sort -> ChartGraph live + baked + protobuf v1 execution).

use std::{collections::BTreeMap, time::Duration};

use avenger_chart::events::{frame as event_frame, types as event_types, Event};
use avenger_query_graph::{chart_graph::ChartGraph, proto::ChartGraphFile};
use avenger_selection::Clause;
use avenger_sql_project::{LoadedProject, ProjectFiles};
use datafusion::{
    arrow::array::{Int64Array, RecordBatch},
    common::ScalarValue,
    prelude::SessionContext,
};

async fn empty_project() -> (tempfile::TempDir, LoadedProject) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("avenger.toml"), "").unwrap();
    let files = ProjectFiles::find(dir.path()).await.unwrap();
    let project = LoadedProject::load(files, SessionContext::new())
        .await
        .unwrap();
    (dir, project)
}

async fn run_graph(sql: &str) -> (tempfile::TempDir, ChartGraph) {
    let (dir, project) = empty_project().await;
    let query = project
        .run_chart("test.av.sql", sql)
        .await
        .unwrap_or_else(|e| panic!("failed to compile/plan:\n{sql}\nerror: {e}"));
    let graph = query
        .chart_graph()
        .unwrap_or_else(|e| panic!("failed to build chart graph:\n{sql}\nerror: {e}"));
    (dir, graph)
}

fn analyze_diagnostics(sql: &str) -> Vec<String> {
    let parsed = avenger_sql_syntax::parse(sql);
    let mut errors: Vec<String> = parsed
        .diagnostics()
        .iter()
        .map(|e| e.message.clone())
        .collect();
    let root = parsed.syntax();
    let catalog = avenger_sql::catalog::MemoryCatalog::default();
    let library = avenger_sql::library::Library::new();
    let options = avenger_sql::analysis::Options::default();
    let analysis = avenger_sql::analysis::analyze(&root, &catalog, &library, &options);
    for d in &analysis.diagnostics {
        let mut msg = d.message.clone();
        if let Some(help) = &d.help {
            msg.push_str(" | help: ");
            msg.push_str(help);
        }
        errors.push(msg);
    }
    errors
}

fn activate_event(mark_id: &str) -> Event {
    Event {
        ty: event_types::ACTIVATE.to_owned(),
        mark_id: Some(mark_id.to_owned()),
        ..Default::default()
    }
}

async fn step(graph: &ChartGraph, events: &[Event], tick: u64) -> Vec<Vec<RecordBatch>> {
    let clauses: BTreeMap<String, Vec<Clause>> = BTreeMap::new();
    let frames = if events.is_empty() {
        Vec::new()
    } else {
        vec![event_frame(events)]
    };
    graph
        .update(
            frames,
            Some(Duration::from_millis(tick * 16)),
            true,
            &clauses,
        )
        .await
        .unwrap();
    graph.run(&clauses, None).await.unwrap()
}

fn first_i64(batches: &[RecordBatch]) -> i64 {
    let b = batches.iter().find(|b| b.num_rows() > 0).expect("a row");
    b.column(0)
        .as_any()
        .downcast_ref::<Int64Array>()
        .expect("Int64Array")
        .value(0)
}

#[tokio::test]
async fn with_stream_default_and_custom_reducer_and_null_clear() {
    let sql = r#"
        DECLARE bins INT64 DEFAULT 20 WITH STREAM;
        DECLARE title STRING DEFAULT 'Orders'
          WITH STREAM REDUCE (cur, next) -> IF(TRIM(next) != '', TRIM(next), cur);

        INSERT INTO bins
        FROM STREAM_NEW(avenger.events)
        |> WHERE event.type = 'activate' AND event.mark_id = 'set_50'
        |> SELECT 50;

        INSERT INTO bins
        FROM STREAM_NEW(avenger.events)
        |> WHERE event.type = 'activate' AND event.mark_id = 'clear_bins'
        |> SELECT CAST(NULL AS INT64);

        INSERT INTO title
        FROM STREAM_NEW(avenger.events)
        |> WHERE event.type = 'activate' AND event.mark_id = 'blank'
        |> SELECT '   ';

        INSERT INTO title
        FROM STREAM_NEW(avenger.events)
        |> WHERE event.type = 'activate' AND event.mark_id = 'rename'
        |> SELECT '  Sales  ';

        FROM one_row
        |> SELECT bins, title;
    "#;
    let (_dir, graph) = run_graph(sql).await;

    // Tick 0: initial defaults.
    let mut run = step(&graph, &[], 0).await;
    assert_eq!(
        ScalarValue::try_from_array(run[0][0].column(0), 0).unwrap(),
        ScalarValue::Int64(Some(20))
    );
    assert_eq!(
        ScalarValue::try_from_array(run[0][0].column(1), 0)
            .unwrap()
            .try_as_str()
            .flatten(),
        Some("Orders")
    );

    // Tick 1: set_50 then blank (ignored by custom reducer) then rename ('Sales').
    run = step(
        &graph,
        &[
            activate_event("set_50"),
            activate_event("blank"),
            activate_event("rename"),
        ],
        1,
    )
    .await;
    assert_eq!(
        ScalarValue::try_from_array(run[0][0].column(0), 0).unwrap(),
        ScalarValue::Int64(Some(50))
    );
    assert_eq!(
        ScalarValue::try_from_array(run[0][0].column(1), 0)
            .unwrap()
            .try_as_str()
            .flatten(),
        Some("Sales")
    );

    // Tick 2: explicit NULL clears bins, while title stays 'Sales' on quiet stream.
    run = step(&graph, &[activate_event("clear_bins")], 2).await;
    assert_eq!(
        ScalarValue::try_from_array(run[0][0].column(0), 0).unwrap(),
        ScalarValue::Int64(None)
    );
    assert_eq!(
        ScalarValue::try_from_array(run[0][0].column(1), 0)
            .unwrap()
            .try_as_str()
            .flatten(),
        Some("Sales")
    );
}

#[tokio::test]
async fn section_10_2_shared_action_stream_out_params_and_bake_roundtrip() {
    // Section 10.2: multiple components writing to one shared multi-column stream
    // with contravariant subset-of-columns matching and chronological provenance ordering!
    let sql = r#"
        IMPORT MODULE avenger.controls.button;
        DECLARE count INT64 DEFAULT 0;
        CREATE STREAM actions (delta INT64, reset BOOL);

        CREATE COMPONENT click_button(
          count INT64 NOT AGGREGATE,
          OUT clicks STREAM (delta INT64)
        )
        BEGIN
          CREATE STREAM presses (value BOOL);
          INSERT INTO clicks
          FROM STREAM_NEW(presses)
          |> SELECT 1 AS delta;

          FROM one_row
          |> SELECT button(FORMAT('Clicks: %d', count), &presses, id => 'btn') AS chart;
        END;

        CREATE COMPONENT reset_button(
          OUT resets STREAM (reset BOOL)
        )
        BEGIN
          CREATE STREAM presses (value BOOL);
          INSERT INTO resets
          FROM STREAM_NEW(presses)
          |> SELECT TRUE AS reset;

          FROM one_row
          |> SELECT button('Reset', &presses, id => 'btn') AS chart;
        END;

        SET count = STREAM_REDUCE(
          actions,
          avenger.previous.count,
          (n, a) -> IF(IFNULL(a.reset, FALSE), 0, n + IFNULL(a.delta, 0))
        );

        FROM one_row
        |> SELECT layout(
             click_button(count, &actions, id => 'inc'),
             reset_button(&actions, id => 'reset'),
             text_box(FORMAT('Total: %d', count))
           ) AS chart,
           count;
    "#;

    let (_dir, live_graph) = run_graph(sql).await;

    // Bake and encode/decode through protobuf v1!
    let session = avenger_sql::bake::baked_session().unwrap();
    let baked = live_graph.bake(&session.state()).await.unwrap();
    let encoded = baked.encode().await.unwrap();
    assert!(encoded.warnings.is_empty(), "{:?}", encoded.warnings);
    let file = ChartGraphFile::from_bytes(&encoded.bytes).unwrap();
    assert_eq!(file.version, 1);
    let decoded = ChartGraph::decode(&encoded.bytes, &session.state()).unwrap();

    // Run identical multi-writer sequence on BOTH live and decoded v1 graphs:
    // Frame 1: inc.btn (+1), inc.btn (+1), reset.btn (=0), inc.btn (+1) -> total MUST be 1!
    for graph in [&live_graph, &decoded] {
        let r0 = step(graph, &[], 0).await;
        let c0 = ScalarValue::try_from_array(r0[0][0].column(1), 0).unwrap();
        assert_eq!(c0, ScalarValue::Int64(Some(0)));

        // Frame 1: inc.btn.btn (+1), inc.btn.btn (+1), reset.btn.btn (=0), inc.btn.btn (+1) -> total MUST be 1!
        let r1 = step(
            graph,
            &[
                activate_event("inc.btn.btn"),
                activate_event("inc.btn.btn"),
                activate_event("reset.btn.btn"),
                activate_event("inc.btn.btn"),
            ],
            1,
        )
        .await;
        let c1 = ScalarValue::try_from_array(r1[0][0].column(1), 0).unwrap();
        assert_eq!(c1, ScalarValue::Int64(Some(1)));

        // Frame 2: quiet frame (unrelated event) -> count stays 1 without resetting.
        let r2 = step(graph, &[activate_event("unrelated")], 2).await;
        let c2 = ScalarValue::try_from_array(r2[0][0].column(1), 0).unwrap();
        assert_eq!(c2, ScalarValue::Int64(Some(1)));
    }
}

#[tokio::test]
async fn section_10_5_in_stream_with_stream_changes_and_cross_component_dag_order() {
    let sql = r#"
        CREATE COMPONENT recorder(
          IN samples STREAM (value FLOAT64),
          max_points INT64 DEFAULT 10 NOT AGGREGATE
        )
        BEGIN
          CREATE TABLE buf (seq INT64, value FLOAT64) AS (
            FROM avenger.previous.buf
            |> UNION ALL (FROM STREAM_NEW(samples) |> SELECT seq, value)
            |> ORDER BY seq DESC
            |> LIMIT max_points
          );

          FROM one_row
          |> SELECT text_box(FORMAT(
               '%s:%d',
               IFNULL(ARGUMENT_TITLE(samples), 'none'),
               (FROM buf |> AGGREGATE COUNT(*))
             )) AS chart;
        END;

        DECLARE level FLOAT64 DEFAULT 50.0 WITH STREAM;

        INSERT INTO level
        FROM STREAM_NEW(avenger.events)
        |> WHERE event.type = 'activate' AND event.mark_id = 'set_75'
        |> SELECT 75.0;

        INSERT INTO level
        FROM STREAM_NEW(avenger.events)
        |> WHERE event.type = 'activate' AND event.mark_id = 'set_50'
        |> SELECT 50.0;

        CREATE TABLE hist (seq INT64, v FLOAT64) AS (
          FROM avenger.previous.hist
          |> UNION ALL (FROM STREAM_NEW(STREAM_CHANGES(level)) |> SELECT seq, value AS v)
        );

        FROM one_row
        |> SELECT
             recorder(STREAM_CHANGES(level)) AS chart,
             (FROM hist |> AGGREGATE COUNT(*)) AS n,
             level;
    "#;

    let (_dir, graph) = run_graph(sql).await;

    // Tick 0: STREAM_CHANGES emits 0 rows on script open!
    let r0 = step(&graph, &[], 0).await;
    assert_eq!(
        ScalarValue::try_from_array(r0[0][0].column(1), 0).unwrap(),
        ScalarValue::Int64(Some(0))
    );

    // Tick 1: level changes 50 -> 75. hist gets 1 row IN THE SAME TICK!
    let r1 = step(&graph, &[activate_event("set_75")], 1).await;
    assert_eq!(
        ScalarValue::try_from_array(r1[0][0].column(1), 0).unwrap(),
        ScalarValue::Int64(Some(1))
    );

    // Tick 2: set_75 again (same value 75 -> 75): STREAM_CHANGES emits 0 rows!
    let r2 = step(&graph, &[activate_event("set_75")], 2).await;
    assert_eq!(
        ScalarValue::try_from_array(r2[0][0].column(1), 0).unwrap(),
        ScalarValue::Int64(Some(1))
    );

    // Tick 3: set_50 (75 -> 50): STREAM_CHANGES emits 1 row (total 2)!
    let r3 = step(&graph, &[activate_event("set_50")], 3).await;
    assert_eq!(
        ScalarValue::try_from_array(r3[0][0].column(1), 0).unwrap(),
        ScalarValue::Int64(Some(2))
    );
}

#[tokio::test]
async fn section_10_6_reactive_intermediate_table_and_sparse_event_bus() {
    let sql = r#"
        DECLARE trigger_n INT64 DEFAULT 0 WITH STREAM;

        INSERT INTO trigger_n
        FROM STREAM_NEW(avenger.events)
        |> WHERE event.type = 'activate' AND event.mark_id = 'hit'
        |> SELECT avenger.previous.trigger_n + 1;

        CREATE TABLE brick_hits AS (
          FROM one_row
          |> WHERE trigger_n > 0
          |> SELECT trigger_n * 10 AS points
        );

        CREATE STREAM fx_events (points INT64);

        INSERT INTO fx_events
        FROM brick_hits
        |> SELECT points;

        DECLARE score INT64 DEFAULT 0;
        SET score = STREAM_REDUCE(
          fx_events,
          avenger.previous.score,
          (s, e) -> s + IFNULL(e.points, 0)
        );

        FROM one_row |> SELECT score;
    "#;

    let (_dir, graph) = run_graph(sql).await;

    let r0 = step(&graph, &[], 0).await;
    assert_eq!(first_i64(&r0[0]), 0);

    let r1 = step(&graph, &[activate_event("hit")], 1).await;
    assert_eq!(first_i64(&r1[0]), 10);

    let r2 = step(&graph, &[activate_event("noop")], 2).await;
    assert_eq!(first_i64(&r2[0]), 10);

    let r3 = step(&graph, &[activate_event("hit")], 3).await;
    assert_eq!(first_i64(&r3[0]), 30);
}

#[tokio::test]
async fn order_independent_declarations_and_not_aggregate_previous() {
    let sql = r#"
        SET doubled = base * 2;
        DECLARE doubled INT64;
        DECLARE base INT64 DEFAULT seed + 5;
        DECLARE seed INT64 DEFAULT 10;

        CREATE COMPONENT echo(
          label STRING NOT AGGREGATE
        )
        BEGIN
          FROM one_row
          |> SELECT text_box(CONCAT(IFNULL(avenger.previous.label, 'init'), '|', label)) AS chart;
        END;

        FROM one_row
        |> SELECT
             doubled,
             avenger.previous.seed AS prev_seed,
             echo(IF(doubled > 20, 'big', 'small')) AS chart;
    "#;

    let (_dir, graph) = run_graph(sql).await;
    let r = step(&graph, &[], 0).await;
    assert_eq!(first_i64(&r[0]), 30);
    assert_eq!(
        ScalarValue::try_from_array(r[0][0].column(1), 0).unwrap(),
        ScalarValue::Int64(Some(10))
    );
}

#[tokio::test]
async fn standalone_tick0_values_insert_into_and_stream_reduce() {
    let sql = r#"
        CREATE STREAM nums (v INT64);
        INSERT INTO nums VALUES (10), (20), (12);
        DECLARE total INT64 DEFAULT 0;
        SET total = STREAM_REDUCE(nums, avenger.previous.total, (s, e) -> s + e.v);
        FROM one_row |> SELECT total;
    "#;
    let (_dir, graph) = run_graph(sql).await;
    let r = step(&graph, &[], 0).await;
    assert_eq!(first_i64(&r[0]), 42);
}

#[tokio::test]
async fn array_type_with_stream_works() {
    let sql = r#"
        DECLARE tags ARRAY<STRING> DEFAULT [] WITH STREAM;
        INSERT INTO tags
        FROM STREAM_NEW(avenger.events)
        |> WHERE event.type = 'activate' AND event.mark_id = 'pick'
        |> SELECT ['a', 'b'];

        FROM one_row |> SELECT ARRAY_LENGTH(tags) AS n;
    "#;
    let (_dir, graph) = run_graph(sql).await;
    let r0 = step(&graph, &[], 0).await;
    assert_eq!(first_i64(&r0[0]), 0);

    let r1 = step(&graph, &[activate_event("pick")], 1).await;
    assert_eq!(first_i64(&r1[0]), 2);
}

#[test]
fn static_cycle_detection_and_diagnostics() {
    // 1. Direct variable self-cycle
    let errs = analyze_diagnostics("DECLARE count INT64 DEFAULT 0; SET count = count + 1;");
    assert!(
        errs.iter().any(|e| e.contains("avenger.previous.count")),
        "expected avenger.previous.count hint, got: {errs:?}"
    );

    // 2. Direct table self-cycle
    let errs = analyze_diagnostics("CREATE TABLE buf (x INT64) AS (FROM buf);");
    assert!(
        errs.iter().any(|e| e.contains("avenger.previous.buf")),
        "expected avenger.previous.buf hint, got: {errs:?}"
    );

    // 3. Component OUT stream reading current-tick value (checkbox cycle)
    let errs = analyze_diagnostics(
        r#"
        DECLARE flag BOOL DEFAULT FALSE WITH STREAM;
        CREATE COMPONENT bad_cb(
          value BOOL NOT AGGREGATE,
          OUT on_change STREAM (value BOOL)
        )
        BEGIN
          INSERT INTO on_change
          FROM STREAM_NEW(avenger.events)
          |> WHERE event.type = 'activate'
          |> SELECT NOT value AS value;
          FROM one_row |> SELECT text_box('cb') AS chart;
        END;
        FROM one_row |> SELECT bad_cb(flag, &flag) AS chart;
        "#,
    );
    assert!(
        errs.iter()
            .any(|e| e.contains("cycle") || e.contains("Cycle")),
        "expected reactive cycle error, got: {errs:?}"
    );

    // 4. OPTIONS (enabled = x < 10) self-cycle
    let errs = analyze_diagnostics(
        "DECLARE x INT64 DEFAULT 0; SET x = avenger.previous.x + 1 OPTIONS (every = 100, enabled = x < 10);",
    );
    assert!(
        errs.iter().any(|e| e.contains("avenger.previous.x")),
        "expected avenger.previous.x hint, got: {errs:?}"
    );

    // 5. STREAM_CHANGES cycle
    let errs = analyze_diagnostics(
        r#"
        DECLARE a INT64 DEFAULT 0;
        DECLARE b INT64 DEFAULT 1;
        SET a = STREAM_REDUCE(STREAM_CHANGES(a + b), avenger.previous.a, (s, e) -> s + e.value);
        "#,
    );
    assert!(
        errs.iter()
            .any(|e| e.contains("cycle") || e.contains("Cycle")),
        "expected cycle error for STREAM_CHANGES(a + b), got: {errs:?}"
    );

    // 6. Pure stream cycle (no avenger.previous suggestion)
    let errs = analyze_diagnostics(
        r#"
        CREATE STREAM a (x INT64);
        CREATE STREAM b (x INT64);
        INSERT INTO a FROM STREAM_NEW(b) |> SELECT x;
        INSERT INTO b FROM STREAM_NEW(a) |> SELECT x;
        "#,
    );
    assert!(
        errs.iter().any(|e| e.contains("Stream cycle")),
        "expected Stream cycle error, got: {errs:?}"
    );

    // 7. avenger.previous.<view> error
    let errs = analyze_diagnostics(
        "CREATE VIEW v AS (FROM one_row |> SELECT 1 AS x); FROM avenger.previous.v;",
    );
    assert!(
        errs.iter()
            .any(|e| e.contains("Views do not materialize snapshots")),
        "expected view snapshot error, got: {errs:?}"
    );

    // 8. Bare variable in STREAM_NEW / INSERT INTO
    let errs = analyze_diagnostics(
        "DECLARE v INT64 DEFAULT 0; SET v = (FROM STREAM_NEW(v) |> AGGREGATE COUNT(*));",
    );
    assert!(
        errs.iter().any(|e| e.contains("STREAM_CHANGES(v)")),
        "expected STREAM_CHANGES(v) hint, got: {errs:?}"
    );

    let errs = analyze_diagnostics("DECLARE v INT64 DEFAULT 0; INSERT INTO v VALUES (1);");
    assert!(
        errs.iter().any(|e| e.contains("WITH STREAM")),
        "expected WITH STREAM hint, got: {errs:?}"
    );

    // 9. Duplicate SET and SET on WITH STREAM variable
    let errs = analyze_diagnostics("DECLARE x INT64 DEFAULT 0; SET x = 1; SET x = 2;");
    assert!(
        errs.iter()
            .any(|e| e.contains("already has a defining SET")),
        "expected duplicate SET error, got: {errs:?}"
    );

    let errs = analyze_diagnostics("DECLARE x INT64 DEFAULT 0 WITH STREAM; SET x = 1;");
    assert!(
        errs.iter().any(|e| e.contains("WITH STREAM")),
        "expected WITH STREAM SET error, got: {errs:?}"
    );

    // 10. Two STREAM_NEW calls in one statement
    let errs = analyze_diagnostics(
        r#"
        CREATE STREAM s (x INT64);
        DECLARE n INT64 DEFAULT 0;
        SET n = (FROM STREAM_NEW(s) |> AGGREGATE COUNT(*)) + (FROM STREAM_NEW(s) |> AGGREGATE COUNT(*));
        "#,
    );
    assert!(
        errs.iter().any(|e| e.contains("at most one STREAM_NEW")),
        "expected single-source error, got: {errs:?}"
    );

    // 11. INSERT INTO with SELECT * carrying seq suggests DROP seq
    let errs = analyze_diagnostics(
        r#"
        CREATE STREAM a (x INT64, y INT64);
        CREATE STREAM b (x INT64, y INT64);
        INSERT INTO b FROM STREAM_NEW(a) |> SELECT *;
        "#,
    );
    assert!(
        errs.iter().any(|e| e.contains("DROP seq")),
        "expected DROP seq hint, got: {errs:?}"
    );

    // 12. DECLARE DEFAULT cycle and reactive dependency
    let errs = analyze_diagnostics("DECLARE a INT64 DEFAULT b; DECLARE b INT64 DEFAULT a;");
    assert!(
        errs.iter().any(|e| e.contains("Cycle in DECLARE DEFAULT")),
        "expected DEFAULT cycle error, got: {errs:?}"
    );
}

#[tokio::test]
async fn faceted_component_same_provenance_tiebreaks_by_sorted_facet_key() {
    // Section 7.4: grouped/faceted component writing into one shared caller OUT stream.
    // Both facets emit a row at tick 0 with identical provenance (tick 0, pos 0).
    // Even though input lists 'beta' before 'alpha', sorted facet domain key order
    // orders 'alpha' before 'beta'.
    let sql = r#"
        DECLARE order_log STRING DEFAULT '';
        CREATE STREAM emits (who STRING);

        CREATE COMPONENT facet_seed(
          label STRING,
          OUT out_emits STREAM (who STRING)
        )
        BEGIN
          INSERT INTO out_emits
          FROM GROUP ROWS
          |> AGGREGATE ANY_VALUE(label) AS who;

          FROM GROUP ROWS
          |> AGGREGATE text_box(ANY_VALUE(label)) AS chart;
        END;

        SET order_log = STREAM_REDUCE(
          emits,
          avenger.previous.order_log,
          (acc, e) -> IF(acc = '', e.who, CONCAT(acc, ',', e.who))
        );

        FROM UNNEST(['beta', 'alpha']) AS grp
        |> AGGREGATE facet_seed(grp, &emits, id => 'f') AS chart GROUP BY grp
        |> AGGREGATE facet_wrap(chart, grp) AS chart, ANY_VALUE(order_log) AS order_log;
    "#;

    let (_dir, graph) = run_graph(sql).await;
    let r0 = step(&graph, &[], 0).await;
    assert_eq!(
        ScalarValue::try_from_array(r0[0][0].column(1), 0)
            .unwrap()
            .try_as_str()
            .flatten(),
        Some("alpha,beta")
    );
}

#[tokio::test]
async fn scheduled_frame_stream_reduce_resets_edge_flag_on_quiet_frames() {
    // Section 5.2 / 10.6: STREAM_REDUCE inside a scheduled SET (OPTIONS (every = 'frame'))
    // runs on EVERY frame, so a quiet stream resets edge flags back to the initial value FALSE!
    let sql = r#"
        CREATE STREAM pings (ok BOOL);

        INSERT INTO pings
        FROM STREAM_NEW(avenger.events)
        |> WHERE event.type = 'activate' AND event.mark_id = 'ping'
        |> SELECT TRUE AS ok;

        DECLARE flashed BOOL DEFAULT FALSE;
        SET flashed = STREAM_REDUCE(pings, FALSE, (acc, e) -> acc OR e.ok)
          OPTIONS (every = 'frame');

        FROM one_row |> SELECT flashed;
    "#;

    let (_dir, graph) = run_graph(sql).await;
    let r0 = step(&graph, &[], 0).await;
    assert_eq!(
        ScalarValue::try_from_array(r0[0][0].column(0), 0).unwrap(),
        ScalarValue::Boolean(Some(false))
    );

    let r1 = step(&graph, &[activate_event("ping")], 1).await;
    assert_eq!(
        ScalarValue::try_from_array(r1[0][0].column(0), 0).unwrap(),
        ScalarValue::Boolean(Some(true))
    );

    // Quiet frame resets flashed back to FALSE!
    let r2 = step(&graph, &[], 2).await;
    assert_eq!(
        ScalarValue::try_from_array(r2[0][0].column(0), 0).unwrap(),
        ScalarValue::Boolean(Some(false))
    );
}

#[tokio::test]
async fn provenance_ordering_across_join_aggregate_and_cte_self_join() {
    // Statement-level `(tick_id, max_input_pos)` provenance:
    // - Writers reading distinct derived streams order by each stream's max_input_pos.
    // - Writers reading the same stream tie-break by `writer_order` (document order).
    // - Outer joins, aggregates, and CTE self-joins execute cleanly without plan rewriting.
    let sql = r#"
        CREATE STREAM ab_events AS (
          FROM avenger.events
          |> WHERE event.type = 'activate' AND event.mark_id IN ('a', 'b')
        );
        CREATE STREAM c_events AS (
          FROM avenger.events
          |> WHERE event.type = 'activate' AND event.mark_id = 'c'
        );

        CREATE STREAM out_s (tag STRING);

        -- Writer 1: LEFT OUTER JOIN against static lookup table over `ab_events`
        INSERT INTO out_s
        FROM STREAM_NEW(ab_events) AS e
        |> LEFT JOIN (FROM one_row |> SELECT 'a' AS k, 'A_hit' AS lbl) AS lut ON e.event.mark_id = lut.k
        |> SELECT IFNULL(lut.lbl, 'B_miss') AS tag;

        -- Writer 2: AGGREGATE over `ab_events` (same max_input_pos as Writer 1, higher writer_order)
        INSERT INTO out_s
        FROM STREAM_NEW(ab_events)
        |> AGGREGATE COUNT(*) AS n
        |> WHERE n > 0
        |> SELECT FORMAT('agg:%d', n) AS tag;

        -- Writer 3: CTE self-join over `c_events` (max_input_pos from 'c' alone)
        INSERT INTO out_s
        FROM one_row
        |> WITH ev AS (
             FROM STREAM_NEW(c_events)
           )
        |> JOIN ev AS l ON TRUE
        |> JOIN ev AS r ON l.event.mark_id = r.event.mark_id
        |> SELECT 'self_c' AS tag;

        DECLARE trace STRING DEFAULT '';
        SET trace = STREAM_REDUCE(
          out_s,
          avenger.previous.trace,
          (acc, r) -> IF(acc = '', r.tag, CONCAT(acc, '|', r.tag))
        );

        FROM one_row |> SELECT trace;
    "#;

    let (_dir, graph) = run_graph(sql).await;
    let r0 = step(&graph, &[], 0).await;
    assert_eq!(
        ScalarValue::try_from_array(r0[0][0].column(0), 0)
            .unwrap()
            .try_as_str()
            .flatten(),
        Some("")
    );

    // Events in chronological order: 'a' (pos 0), 'c' (pos 1), 'b' (pos 2).
    // - Writer 1 (LEFT JOIN over ab_events): 'A_hit' carries pos 0, 'B_miss' carries pos 2.
    // - Writer 3 (CTE self-join over c_events): 'self_c' carries GREATEST(1, 1) = pos 1.
    // - Writer 2 (AGGREGATE over ab_events): 'agg:2' carries MAX(0, 2) = pos 2 (after Writer 1).
    let r1 = step(
        &graph,
        &[
            activate_event("a"),
            activate_event("c"),
            activate_event("b"),
        ],
        1,
    )
    .await;
    assert_eq!(
        ScalarValue::try_from_array(r1[0][0].column(0), 0)
            .unwrap()
            .try_as_str()
            .flatten(),
        Some("A_hit|self_c|B_miss|agg:2")
    );
}

#[tokio::test]
async fn standard_controls_and_tools_compile_plan_and_bake() {
    let sql = r#"
        IMPORT MODULE avenger.controls.*;
        IMPORT MODULE avenger.tools.*;

        DECLARE flag BOOL DEFAULT FALSE WITH STREAM;
        DECLARE kind STRING DEFAULT 'a' WITH STREAM;
        DECLARE picked STRING DEFAULT 'a' WITH STREAM;
        DECLARE many ARRAY<STRING> DEFAULT [] WITH STREAM;
        DECLARE num INT64 DEFAULT 5 WITH STREAM;
        DECLARE span STRUCT<low INT64, high INT64> DEFAULT STRUCT(2, 8) WITH STREAM;
        DECLARE yr FLOAT64 DEFAULT 10.0 WITH STREAM;
        DECLARE ink STRING DEFAULT '#356ad4' WITH STREAM;
        DECLARE caption STRING DEFAULT 'Orders' WITH STREAM;
        DECLARE cx FLOAT64 WITH STREAM;
        DECLARE cy FLOAT64 WITH STREAM;

        FROM UNNEST([
          STRUCT('a' AS cat, 1 AS n, 10.0 AS y),
          STRUCT('b' AS cat, 10 AS n, 30.0 AS y)
        ])
        |> AGGREGATE layout(
             checkbox(flag, &flag, id => 'cb'),
             dropdown(kind, &kind, cat, id => 'dd'),
             radio(picked, &picked, cat, id => 'rd'),
             checkboxes(many, &many, cat, id => 'cbs'),
             slider(num, &num, n, id => 'sl'),
             range_slider(span, &span, n, id => 'rs'),
             playback(yr, &yr, y, step => 5.0, every => 200, id => 'pb'),
             fps(id => 'fps'),
             color_picker(ink, &ink, id => 'cp'),
             text_input(caption, &caption, id => 'ti'),
             mark_symbol(x => n, y => y, tools => [crosshair(&cx, &cy, id => 'ch')]),
             flex_direction => 'column', gap => 6
           ) AS chart;
    "#;

    let (_dir, graph) = run_graph(sql).await;
    let _r0 = step(&graph, &[], 0).await;

    // Also verify Section 10.3 title_editor pattern with text_input OUT on_input + OUT on_submit!
    let title_sql = r#"
        IMPORT MODULE avenger.controls.button;
        IMPORT MODULE avenger.controls.text_input;
        DECLARE caption STRING DEFAULT 'Orders' WITH STREAM;

        CREATE COMPONENT title_editor(
          value STRING NOT AGGREGATE,
          OUT on_commit STREAM (value STRING)
        )
        BEGIN
          DECLARE draft STRING DEFAULT '';
          DECLARE active STRING;
          DECLARE finished STRING;
          DECLARE committed STRING;
          DECLARE should_commit BOOL DEFAULT FALSE;

          CREATE STREAM field_edits (value STRING);
          CREATE STREAM field_submits (value STRING);
          CREATE STREAM button_actions (value STRING);

          CREATE STREAM actions AS (
            FROM STREAM_MERGE(
              (FROM field_edits |> SELECT 'input' AS cmd, value AS text, CAST(NULL AS STRING) AS ticket),
              (FROM field_submits |> SELECT 'submit' AS cmd, value AS text, CAST(NULL AS STRING) AS ticket),
              (FROM button_actions |> SELECT value AS cmd, CAST(NULL AS STRING) AS text, CAST(NULL AS STRING) AS ticket),
              (FROM avenger.events
               |> WHERE popup_session IS NOT NULL AND event.type IN ('popup_open', 'popup_close')
               |> SELECT event.type AS cmd, CAST(NULL AS STRING) AS text, popup_session AS ticket)
            )
          );

          CREATE STREAM updates (
            line STRING,
            opened STRING,
            receipt STRING,
            saved STRING,
            emit BOOL
          );

          INSERT INTO updates
          FROM STREAM_NEW(actions)
          |> AGGREGATE ARRAY_AGG(STRUCT(cmd, text, ticket) ORDER BY seq) AS batch
          |> WHERE ARRAY_LENGTH(batch) > 0
          |> EXTEND (batch).ARRAY_REDUCE(
               STRUCT(
                 avenger.previous.draft AS line,
                 avenger.previous.active AS opened,
                 avenger.previous.finished AS receipt,
                 avenger.previous.value AS saved,
                 FALSE AS emit
               ),
               (s, e) -> CASE
                 WHEN e.cmd = 'popup_open'
                   THEN STRUCT(IFNULL(s.saved, ''), e.ticket, NULL, s.saved, s.emit)
                 WHEN s.opened IS NULL THEN s
                 WHEN e.ticket IS NOT NULL AND e.ticket != s.opened THEN s
                 WHEN e.cmd = 'input' THEN REPLACE_FIELDS(s, e.text AS line)
                 WHEN e.cmd = 'reset' THEN REPLACE_FIELDS(s, 'Orders' AS line)
                 WHEN e.cmd = 'clear' THEN STRUCT('', NULL, s.opened, CAST(NULL AS STRING), TRUE)
                 WHEN e.cmd IN ('cancel', 'popup_close')
                   THEN STRUCT(IFNULL(s.saved, ''), NULL, s.opened, s.saved, s.emit)
                 WHEN e.cmd IN ('submit', 'apply') AND TRIM(s.line) != ''
                   THEN STRUCT(TRIM(s.line), NULL, s.opened, TRIM(s.line), TRUE)
                 ELSE s
               END
             ) AS res
          |> SELECT res.line, res.opened, res.receipt, res.saved, res.emit;

          SET (draft, active, finished, committed, should_commit) = STREAM_REDUCE(
            updates,
            STRUCT(
              avenger.previous.draft,
              avenger.previous.active,
              avenger.previous.finished,
              avenger.previous.committed,
              FALSE
            ),
            (_, u) -> STRUCT(u.line, u.opened, u.receipt, u.saved, u.emit)
          );

          INSERT INTO on_commit
          FROM STREAM_NEW(updates)
          |> WHERE emit
          |> SELECT saved AS value;

          FROM one_row
          |> SELECT popup(
               text_box('Edit title'),
               layout(
                 text_input(
                   value => IF(active IS NULL, IFNULL(value, ''), draft),
                   on_input => &field_edits,
                   on_submit => &field_submits,
                   id => 'field',
                   title => 'Chart title'
                 ),
                 text_box(IF(TRIM(draft) = '', 'Enter a title or choose Clear.', 'Press Enter to apply.')),
                 layout(
                   button('Apply', &button_actions, value => 'apply', id => 'apply'),
                   button('Reset', &button_actions, value => 'reset', id => 'reset'),
                   button('Clear', &button_actions, value => 'clear', id => 'clear'),
                   button('Cancel', &button_actions, value => 'cancel', id => 'cancel'),
                   gap => 6
                 ),
                 flex_direction => 'column', gap => 8, padding => 12
               ),
               close_session => finished, id => 'menu'
             ) AS chart;
        END;

        FROM one_row
        |> SELECT layout(
             title_editor(caption, &caption, id => 'editor'),
             text_box(IFNULL(caption, '(empty)')),
             gap => 8, align_items => 'center'
           ) AS chart;
    "#;
    let (_dir2, graph2) = run_graph(title_sql).await;
    let _r = step(&graph2, &[], 0).await;
}

#[tokio::test]
async fn insert_provenance_interleaves_across_all_sql_operators() {
    // Sibling writers with complex SQL operators (Join, outer Join, CTE self-join / SharedNode,
    // Aggregate, 0-row Aggregate, Window, Unnest, Union, mixed Union, Sort, Limit, Distinct)
    // must interleave causally with a plain sibling writer in the same event frame.
    let run_log = |writer_a: &str, events: &[Event]| {
        let sql = format!(
            r#"
            CREATE TABLE labels AS (
              FROM UNNEST([
                STRUCT('a1' AS id, 'A1' AS label),
                STRUCT('a2' AS id, 'A2' AS label),
                STRUCT('extra' AS id, 'EXTRA' AS label)
              ])
            );
            CREATE STREAM log (tag STRING);
            DECLARE trace STRING DEFAULT '';

            -- Writer A (complex operator under test)
            INSERT INTO log
            {writer_a};

            -- Writer B (plain sibling writer interleaved between a1 and a2)
            INSERT INTO log
            FROM STREAM_NEW(avenger.events)
            |> WHERE event.type = 'activate' AND event.mark_id = 'b'
            |> SELECT 'B' AS tag;

            SET trace = STREAM_REDUCE(
              log,
              avenger.previous.trace,
              (acc, row) -> IF(acc = '', row.tag, CONCAT(acc, ',', row.tag))
            );
            FROM one_row |> SELECT trace AS out;
            "#
        );
        let events = events.to_vec();
        async move {
            let (_dir, graph) = run_graph(&sql).await;
            let _ = step(&graph, &[], 0).await;
            let out = step(&graph, &events, 1).await;
            let batch = out[0].iter().find(|b| b.num_rows() > 0).unwrap();
            datafusion::arrow::util::display::array_value_to_string(batch.column(0).as_ref(), 0)
                .unwrap()
        }
    };

    let seq = [
        activate_event("a1"),
        activate_event("b"),
        activate_event("a2"),
    ];

    // 1. Inner JOIN against a lookup table
    assert_eq!(
        run_log(
            "FROM STREAM_NEW(avenger.events) AS e
             |> WHERE e.event.type = 'activate' AND e.event.mark_id IN ('a1', 'a2')
             |> JOIN labels AS l ON e.event.mark_id = l.id
             |> SELECT l.label AS tag",
            &seq,
        )
        .await,
        "A1,B,A2"
    );

    // 2. RIGHT OUTER JOIN: matched rows carry per-row origin (A1 < B < A2), unmatched row
    //    ('EXTRA') gets NULL origin -> runtime fills (tick_id, max_input_pos) and sorts after A2.
    assert_eq!(
        run_log(
            "FROM (FROM STREAM_NEW(avenger.events) |> WHERE event.type = 'activate' AND event.mark_id IN ('a1', 'a2')) AS e
             |> RIGHT JOIN labels AS l ON e.event.mark_id = l.id
             |> SELECT l.label AS tag",
            &seq,
        )
        .await,
        "A1,B,A2,EXTRA"
    );

    // 3. Window function + Sort + Limit
    assert_eq!(
        run_log(
            "FROM STREAM_NEW(avenger.events)
             |> WHERE event.type = 'activate' AND event.mark_id IN ('a1', 'a2')
             |> EXTEND ROW_NUMBER() OVER (ORDER BY seq) AS rn
             |> ORDER BY rn DESC
             |> LIMIT 2
             |> SELECT CONCAT(event.mark_id, ':', CAST(rn AS STRING)) AS tag",
            &seq,
        )
        .await,
        "a1:1,B,a2:2"
    );

    // 4. Unnest preserves parent event's origin on expanded rows
    assert_eq!(
        run_log(
            "FROM STREAM_NEW(avenger.events)
             |> WHERE event.type = 'activate' AND event.mark_id IN ('a1', 'a2')
             |> CROSS JOIN UNNEST([1, 2]) AS k
             |> SELECT CONCAT(event.mark_id, '-', CAST(k AS STRING)) AS tag",
            &seq,
        )
        .await,
        "a1-1,a1-2,B,a2-1,a2-2"
    );

    // 5. Grouped Aggregate (MAX origin per group)
    assert_eq!(
        run_log(
            "FROM STREAM_NEW(avenger.events)
             |> WHERE event.type = 'activate' AND event.mark_id IN ('a1', 'a2')
             |> AGGREGATE COUNT(*) AS n GROUP BY event.mark_id AS mark_id
             |> SELECT CONCAT(mark_id, '=', CAST(n AS STRING)) AS tag",
            &seq,
        )
        .await,
        "a1=1,B,a2=1"
    );

    // 6. Distinct (GROUP BY payload with MAX origin)
    assert_eq!(
        run_log(
            "FROM STREAM_NEW(avenger.events)
             |> WHERE event.type = 'activate' AND event.mark_id IN ('a1', 'a2')
             |> SELECT DISTINCT event.mark_id AS tag",
            &[
                activate_event("a1"),
                activate_event("a1"),
                activate_event("b"),
                activate_event("a2"),
            ],
        )
        .await,
        "a1,B,a2"
    );

    // 7. Mixed UNION ALL (STREAM_NEW branch + static row -> static row gets NULL origin -> max_input_pos)
    assert_eq!(
        run_log(
            "FROM STREAM_NEW(avenger.events)
             |> WHERE event.type = 'activate' AND event.mark_id IN ('a1', 'a2')
             |> SELECT event.mark_id AS tag
             |> UNION ALL (FROM one_row |> SELECT 'STATIC' AS tag)",
            &seq,
        )
        .await,
        "a1,B,a2,STATIC"
    );

    // 8. CTE self-join (SharedNode + two-sided Join taking GREATEST)
    assert_eq!(
        run_log(
            "FROM one_row
             |> WITH ev AS (
                  FROM STREAM_NEW(avenger.events)
                  |> WHERE event.type = 'activate' AND event.mark_id IN ('a1', 'a2')
                  |> SELECT event.mark_id, seq
                )
             |> JOIN ev AS l ON TRUE
             |> JOIN ev AS r ON l.mark_id = r.mark_id
             |> SELECT l.mark_id AS tag",
            &seq,
        )
        .await,
        "a1,B,a2"
    );

    // 9. 0-row ungrouped Aggregate (MAX(origin) is NULL -> runtime fills stmt_prov)
    assert_eq!(
        run_log(
            "FROM STREAM_NEW(avenger.events)
             |> WHERE event.type = 'activate' AND event.mark_id = 'none'
             |> AGGREGATE CONCAT('cnt=', CAST(COUNT(*) AS STRING)) AS tag",
            &[activate_event("b")],
        )
        .await,
        "cnt=0,B"
    );
}

#[tokio::test]
async fn previous_tick_controls_and_input_pruning_avoid_false_reactive_cycles() {
    // 1. Timer pattern: slider in same AGGREGATE as dead EXTEND model.elapsed AS elapsed.
    let timer_sql = r#"
        IMPORT MODULE avenger.controls.slider;
        CREATE STREAM duration_changes (value FLOAT64);
        DECLARE model STRUCT<duration FLOAT64, elapsed FLOAT64> DEFAULT STRUCT(5.0, 0.0);
        SET model = STREAM_REDUCE(
          duration_changes,
          avenger.previous.model,
          (m, e) -> REPLACE_FIELDS(m, e.value AS duration)
        );
        FROM one_row
        |> EXTEND model.elapsed AS elapsed
        |> AGGREGATE layout(
             text_box(FORMAT('%.1f', ANY_VALUE(elapsed))),
             slider(model.duration, &duration_changes, domain => [1.0, 30.0])
           ) AS chart;
    "#;
    let (_dir, g1) = run_graph(timer_sql).await;
    let _ = step(&g1, &[], 0).await;

    // 2. Filtered domain: slider's domain depends on the value it controls.
    let filtered_sql = r#"
        IMPORT MODULE avenger.controls.slider;
        CREATE STREAM threshold_changes (value FLOAT64);
        DECLARE model STRUCT<threshold FLOAT64> DEFAULT STRUCT(2.0);
        SET model = STREAM_REDUCE(
          threshold_changes,
          avenger.previous.model,
          (m, e) -> STRUCT(e.value AS threshold)
        );
        FROM UNNEST([1.0, 2.0, 3.0, 4.0, 5.0]) AS a
        |> WHERE a > model.threshold
        |> AGGREGATE slider(model.threshold, &threshold_changes, col => a) AS chart;
    "#;
    let (_dir, g2) = run_graph(filtered_sql).await;
    let _ = step(&g2, &[], 0).await;

    // 3. Disabled derived from model that on_change updates.
    let disabled_sql = r#"
        IMPORT MODULE avenger.controls.dropdown;
        CREATE STREAM changes (value STRING);
        DECLARE model STRUCT<kind STRING, locked BOOL> DEFAULT STRUCT('a', FALSE);
        SET model = STREAM_REDUCE(
          changes,
          avenger.previous.model,
          (m, e) -> REPLACE_FIELDS(m, e.value AS kind)
        );
        FROM one_row
        |> SELECT dropdown(
             model.kind,
             &changes,
             domain => ['a', 'b'],
             disabled => model.locked
           ) AS chart;
    "#;
    let (_dir, g3) = run_graph(disabled_sql).await;
    let _ = step(&g3, &[], 0).await;

    // 4. User component reading current-tick bounds compiles when caller has dead sibling column.
    let user_comp_sql = r#"
        CREATE COMPONENT custom_slider(
          val FLOAT64 NOT AGGREGATE,
          OUT on_change STREAM (value FLOAT64),
          lo FLOAT64 DEFAULT NULL,
        )
        BEGIN
          DECLARE bounds FLOAT64;
          SET bounds = (FROM GROUP ROWS |> AGGREGATE MIN(lo));
          INSERT INTO on_change
          FROM STREAM_NEW(avenger.events)
          |> WHERE event.type = 'click'
          |> SELECT bounds AS value;
          FROM one_row |> SELECT text_box(FORMAT('%.1f', val)) AS chart;
        END;
        CREATE STREAM updates (value FLOAT64);
        DECLARE model STRUCT<duration FLOAT64, elapsed FLOAT64> DEFAULT STRUCT(5.0, 0.0);
        SET model = STREAM_REDUCE(
          updates,
          avenger.previous.model,
          (m, e) -> REPLACE_FIELDS(m, e.value AS duration)
        );
        FROM one_row
        |> EXTEND model.elapsed AS elapsed, 1.0 AS lo
        |> AGGREGATE layout(
             text_box(FORMAT('%.1f', ANY_VALUE(elapsed))),
             custom_slider(model.duration, &updates, lo => lo)
           ) AS chart;
    "#;
    let (_dir, g4) = run_graph(user_comp_sql).await;
    let _ = step(&g4, &[], 0).await;

    // 5. Genuine self-referencing cycle still reports a cycle.
    let cycle_errors = analyze_diagnostics("DECLARE x INT64 DEFAULT 0; SET x = x + 1;");
    assert!(
        cycle_errors
            .iter()
            .any(|e| e.to_lowercase().contains("cycle")),
        "expected reactive cycle error, got: {cycle_errors:?}"
    );
}

#[tokio::test]
async fn union_streams_reduce_and_chart_graph_baking() {
    let sql = r#"
        CREATE TYPE Idle AS STRUCT<kind 'idle'>;
        CREATE TYPE Ready AS STRUCT<kind 'ready', n INT64>;
        CREATE TYPE Status AS Idle | Ready;

        CREATE STREAM intents (intent Status);
        INSERT INTO intents
        FROM STREAM_NEW(avenger.events)
        |> WHERE event.type = 'activate'
        |> SELECT NEW Ready { n: 7 } AS intent;

        DECLARE state Status DEFAULT NEW Idle {};
        SET state = STREAM_REDUCE(intents, avenger.previous.state, (s, e) -> e.intent);

        DECLARE via_variant Status DEFAULT NEW Idle {};
        SET via_variant = STREAM_REDUCE(intents, NEW Idle {}, (s, e) -> e.intent);

        DECLARE live Status DEFAULT NEW Idle {} WITH STREAM REDUCE (cur, next) -> next;
        INSERT INTO live
        FROM STREAM_NEW(intents)
        |> SELECT intent AS value;

        FROM one_row
        |> SELECT
            text_box(IF(state = NEW Ready { n: 7 } AND live = via_variant, 'ready', 'idle')) AS chart,
            IF(state = NEW Ready { n: 7 } AND live = via_variant, 1, 0) AS is_ready;
    "#;
    let (_dir, live_graph) = run_graph(sql).await;
    let session = avenger_sql::bake::baked_session().unwrap();
    let baked = live_graph.bake(&session.state()).await.unwrap();
    let encoded = baked.encode().await.unwrap();
    assert!(encoded.warnings.is_empty(), "{:?}", encoded.warnings);
    let file = ChartGraphFile::from_bytes(&encoded.bytes).unwrap();
    assert_eq!(file.version, 1);
    let decoded = ChartGraph::decode(&encoded.bytes, &session.state()).unwrap();

    for graph in [&live_graph, &decoded] {
        let r0 = step(graph, &[], 0).await;
        assert_eq!(
            ScalarValue::try_from_array(r0[0][0].column(1), 0).unwrap(),
            ScalarValue::Int64(Some(0))
        );
        let r1 = step(graph, &[activate_event("go")], 1).await;
        assert_eq!(
            ScalarValue::try_from_array(r1[0][0].column(1), 0).unwrap(),
            ScalarValue::Int64(Some(1))
        );
    }
}

#[tokio::test]
async fn streaming_pipe_case_order_and_union_stream_merge() {
    let sql = r#"
        CREATE TYPE Click AS STRUCT<kind 'click', x INT64>;
        CREATE TYPE Key AS STRUCT<kind 'key', code STRING>;
        CREATE TYPE DropIt AS STRUCT<kind 'drop'>;
        CREATE TYPE Input AS Click | Key | DropIt;

        CREATE STREAM raw (item Input);
        INSERT INTO raw
        FROM STREAM_NEW(avenger.events)
        |> WHERE event.type = 'activate'
        |> SELECT
             CASE event.mark_id
               WHEN 'c0' THEN NEW Input { kind: 'click', x: 0 }
               WHEN 'c1' THEN NEW Input { kind: 'click', x: 1 }
               WHEN 'k1' THEN NEW Input { kind: 'key', code: 'a' }
               WHEN 'd1' THEN NEW Input { kind: 'drop' }
               WHEN 'c2' THEN NEW Input { kind: 'click', x: 2 }
               ELSE NEW Input { kind: 'key', code: 'b' }
             END AS item;

        CREATE STREAM tagged AS (
          FROM raw
          |> CASE
               WHEN item.kind = 'click' THEN (
                 |> WHERE item.x > 0
                 |> SELECT seq, FORMAT('click:%d', item.x) AS label
               )
               WHEN item.kind = 'key' THEN (
                 |> SELECT seq, FORMAT('key:%s', item.code) AS label
               )
               ELSE (
                 |> WHERE FALSE
                 |> SELECT seq, '' AS label
               )
             END
          |> IF TRUE THEN (
               |> EXTEND '!' AS bang
             )
        );

        DECLARE trace STRING DEFAULT '';
        SET trace = STREAM_REDUCE(
          tagged,
          avenger.previous.trace,
          (acc, row) -> IF(acc = '', CONCAT(row.label, row.bang), CONCAT(acc, ',', row.label, row.bang))
        );

        -- STREAM_MERGE widening distinct tagged structs into a closed union
        CREATE STREAM clicks AS (
          FROM raw
          |> WHERE item.kind = 'click'
          |> SELECT seq, item AS ev
        );
        CREATE STREAM keys AS (
          FROM raw
          |> WHERE item.kind = 'key'
          |> SELECT seq, item AS ev
        );
        CREATE STREAM merged AS (
          FROM STREAM_MERGE(clicks, keys)
          |> SELECT seq, ev
        );
        DECLARE merged_count INT64 DEFAULT 0;
        SET merged_count = STREAM_REDUCE(merged, avenger.previous.merged_count, (n, e) -> n + 1);

        -- STREAM_MERGE widening overlapping sub-unions (A | B) + (B | C)
        CREATE TYPE A AS STRUCT<kind 'a', v INT64>;
        CREATE TYPE B AS STRUCT<kind 'b'>;
        CREATE TYPE C AS STRUCT<kind 'c', s STRING>;
        CREATE STREAM sa (ev A | B);
        CREATE STREAM sb (ev B | C);
        CREATE STREAM sab AS (FROM STREAM_MERGE(sa, sb) |> SELECT seq, ev);

        -- UNION ALL widening pure string literals, preserving STRING and numeric rules
        CREATE TABLE u_lits AS (
          FROM one_row |> SELECT CAST('click' AS 'click') AS tag, 1 AS num
          |> UNION ALL (FROM one_row |> SELECT CAST('key' AS 'key') AS tag, 2.5 AS num)
        );
        CREATE TABLE u_mixed_str AS (
          FROM one_row |> SELECT CAST('click' AS 'click') AS tag
          |> UNION ALL (FROM one_row |> SELECT 'other' AS tag)
        );
        CREATE TABLE u_structs AS (
          FROM one_row |> SELECT NEW Click { x: 1 } AS ev
          |> UNION ALL (FROM one_row |> SELECT NEW Key { code: 'z' } AS ev)
        );

        FROM one_row
        |> SELECT
             trace,
             merged_count,
             (FROM u_lits |> AGGREGATE COUNT(*) AS n) AS lit_rows,
             (FROM u_mixed_str |> AGGREGATE COUNT(*) AS n) AS str_rows,
             (FROM u_structs |> AGGREGATE COUNT(*) AS n) AS struct_rows;
    "#;
    let (_dir, live_graph) = run_graph(sql).await;
    let session = avenger_sql::bake::baked_session().unwrap();
    let baked = live_graph.bake(&session.state()).await.unwrap();
    let encoded = baked.encode().await.unwrap();
    assert!(encoded.warnings.is_empty(), "{:?}", encoded.warnings);
    let file = ChartGraphFile::from_bytes(&encoded.bytes).unwrap();
    assert_eq!(file.version, 1);
    let decoded = ChartGraph::decode(&encoded.bytes, &session.state()).unwrap();

    for graph in [&live_graph, &decoded] {
        let r1 = step(
            graph,
            &[
                activate_event("c0"),
                activate_event("c1"),
                activate_event("k1"),
                activate_event("d1"),
                activate_event("c2"),
                activate_event("k2"),
            ],
            1,
        )
        .await;
        let trace = ScalarValue::try_from_array(r1[0][0].column(0), 0)
            .unwrap()
            .try_as_str()
            .flatten()
            .unwrap()
            .to_owned();
        assert_eq!(trace, "click:1!,key:a!,click:2!,key:b!");
        assert_eq!(
            ScalarValue::try_from_array(r1[0][0].column(1), 0).unwrap(),
            ScalarValue::Int64(Some(5))
        );
        assert_eq!(
            ScalarValue::try_from_array(r1[0][0].column(2), 0).unwrap(),
            ScalarValue::Int64(Some(2))
        );
        assert_eq!(
            ScalarValue::try_from_array(r1[0][0].column(3), 0).unwrap(),
            ScalarValue::Int64(Some(2))
        );
        assert_eq!(
            ScalarValue::try_from_array(r1[0][0].column(4), 0).unwrap(),
            ScalarValue::Int64(Some(2))
        );
    }

    // Verify widened string-literal UNION ALL preserves enum metadata (not plain STRING).
    let lit_schema = run_graph(
        "FROM one_row |> SELECT CAST('click' AS 'click') AS tag |> UNION ALL (FROM one_row |> SELECT CAST('key' AS 'key') AS tag)",
    )
    .await;
    let lit_res = step(&lit_schema.1, &[], 1).await;
    assert!(
        avenger_sql::types::is_enum(lit_res[0][0].schema().field(0)),
        "expected enum metadata on u_lits, got {:?}",
        lit_res[0][0].schema().field(0)
    );

    // Verify unrelated mixed types are rejected in UNION ALL / STREAM_MERGE, sequential WHERE in
    // streaming |> CASE evaluates lazily, and volatile WHEN is rejected even on identical branches.
    for bad in [
        "FROM one_row |> SELECT CAST('a' AS 'a' | 'b') AS v |> UNION ALL (FROM one_row |> SELECT 1 AS v)",
        "CREATE TYPE Click AS STRUCT<kind 'click', x INT64>;
         CREATE TYPE Key AS STRUCT<kind 'key', code STRING>;
         FROM one_row |> SELECT CAST(NEW Click { x: 1 } AS Click | Key) AS v |> UNION ALL (FROM one_row |> SELECT 1 AS v)",
        "FROM one_row |> SELECT STRUCT(1 AS a) AS v |> UNION ALL (FROM one_row |> SELECT STRUCT('x' AS a) AS v)",
        "FROM one_row |> SELECT CAST('a' AS 'a') AS v |> UNION ALL (FROM one_row |> SELECT STRUCT(1 AS x) AS v)",
        "CREATE STREAM s (x INT64);
         CREATE STREAM out AS (
           FROM s |> CASE WHEN RAND() > 0.5 THEN (|> SELECT seq, 1 AS v) ELSE (|> SELECT seq, 1 AS v) END
         );",
    ] {
        let err = analyze_diagnostics(bad);
        assert!(!err.is_empty(), "expected error for:\n{bad}");
    }
    let lazy_sql = r#"
        CREATE STREAM s (x INT64);
        CREATE STREAM pos AS (
          FROM s |> CASE
            WHEN x >= 0 THEN (|> WHERE x != 0 |> WHERE 100 / x > 5 |> SELECT seq, x)
            ELSE (|> WHERE false |> SELECT seq, x)
          END
        );
        DECLARE cnt INT64 DEFAULT 0;
        SET cnt = STREAM_REDUCE(pos, avenger.previous.cnt, (n, e) -> n + 1);
        FROM one_row |> SELECT cnt;
    "#;
    assert!(analyze_diagnostics(lazy_sql).is_empty());
}

#[tokio::test]
async fn stream_debounce_timers_partition_flush_and_proto_roundtrip() {
    use avenger_query_graph::chart_graph::NextTick;

    let sql = r#"
        CREATE STREAM raw AS (
            FROM avenger.events
            |> MATCH event WHEN { type: 'click', mark_id, modifiers: { shift, ... }, px, ... } THEN (|> SELECT mark_id, shift, px) END
        );
        CREATE STREAM deb AS (
            FROM STREAM_DEBOUNCE(
                raw,
                100,
                max_wait => 200,
                partition => r -> r.mark_id,
                flush => r -> r.shift
            )
        );
        DECLARE seen STRING DEFAULT '';
        SET seen = STREAM_REDUCE(
            deb,
            avenger.previous.seen,
            (s, r) -> CONCAT(s, IF(s = '', '', ','), COALESCE(r.mark_id, 'NULL'), ':', CAST(CAST(COALESCE(r.px, 0.0) AS INT64) AS STRING))
        );
        FROM one_row |> SELECT seen;
    "#;
    let (_dir, graph) = run_graph(sql).await;
    assert!(graph.has_debounced_streams());
    assert_eq!(graph.next_tick(), None);

    let click = |mark_id: Option<&str>, px: f64, shift: bool| Event {
        ty: event_types::CLICK.to_owned(),
        mark_id: mark_id.map(str::to_owned),
        px: Some(px),
        shift,
        ..Default::default()
    };

    let clauses = BTreeMap::new();
    let seen_of = |g: &ChartGraph| -> String {
        match g.scheduled_values().get("seen") {
            Some(ScalarValue::Utf8(Some(s))) | Some(ScalarValue::Utf8View(Some(s))) => s.clone(),
            other => panic!("expected seen string, got {other:?}"),
        }
    };

    // t=0: 'a' buffered (deadline 100), NULL bypasses immediately.
    graph
        .update(
            vec![event_frame(&[
                click(Some("a"), 1.0, false),
                click(None, 99.0, false),
            ])],
            Some(Duration::from_millis(0)),
            true,
            &clauses,
        )
        .await
        .unwrap();
    assert_eq!(seen_of(&graph), "NULL:99");
    assert_eq!(
        graph.next_tick(),
        Some(NextTick::At(Duration::from_millis(100)))
    );

    // t=60: 'a' updated (deadline 160), 'b' buffered (deadline 160).
    graph
        .update(
            vec![event_frame(&[
                click(Some("a"), 2.0, false),
                click(Some("b"), 10.0, false),
            ])],
            Some(Duration::from_millis(60)),
            true,
            &clauses,
        )
        .await
        .unwrap();
    assert_eq!(seen_of(&graph), "NULL:99");
    assert_eq!(
        graph.next_tick(),
        Some(NextTick::At(Duration::from_millis(160)))
    );

    // t=80: flushing 'a' emits immediately and leaves 'b' pending at 160.
    graph
        .update(
            vec![event_frame(&[click(Some("a"), 3.0, true)])],
            Some(Duration::from_millis(80)),
            true,
            &clauses,
        )
        .await
        .unwrap();
    assert_eq!(seen_of(&graph), "NULL:99,a:3");
    assert_eq!(
        graph.next_tick(),
        Some(NextTick::At(Duration::from_millis(160)))
    );

    // t=160: timer flush emits 'b' and graph returns to idle (next_tick() == None).
    graph
        .update(vec![], Some(Duration::from_millis(160)), false, &clauses)
        .await
        .unwrap();
    assert_eq!(seen_of(&graph), "NULL:99,a:3,b:10");
    assert_eq!(graph.next_tick(), None);

    // Protobuf encode/decode round-trip preserves STREAM_DEBOUNCE.
    let session = avenger_sql::bake::baked_session().unwrap();
    let baked = graph.bake(&session.state()).await.unwrap();
    let encoded = baked.encode().await.unwrap();
    assert!(encoded.warnings.is_empty(), "{:?}", encoded.warnings);
    let decoded = ChartGraph::decode(&encoded.bytes, &session.state()).unwrap();
    assert!(decoded.has_debounced_streams());
    assert_eq!(decoded.next_tick(), None);
}

#[tokio::test]
async fn mark_datashade_zoom_debounce_pan_immediate_settle_flush_and_bake() {
    use avenger_chart::{charts_from_arrow, Decode};
    use avenger_query_graph::chart_graph::NextTick;
    use datafusion::arrow::{array::AsArray, datatypes::Float64Type, datatypes::Int64Type};

    let sql = r#"
        IMPORT MODULE avenger.raster.mark_datashade;
        FROM UNNEST([
            STRUCT(0.0 AS x, 0.0 AS y),
            STRUCT(50.0 AS x, 50.0 AS y),
            STRUCT(100.0 AS x, 100.0 AS y)
        ])
        |> AGGREGATE mark_datashade(x => x, y => y, scatter_threshold => 0) AS chart;
    "#;
    let (_dir, graph) = run_graph(sql).await;
    assert!(graph.has_debounced_streams());
    assert_eq!(graph.next_tick(), None);

    let vp = |x0: &str, x1: &str, y0: &str, y1: &str, settled: bool| Event {
        ty: event_types::VIEWPORT.into(),
        mark_id: Some("mark_datashade_1.raster".into()),
        size_marks: vec![Some("mark_datashade_1.raster".into())],
        size_widths: vec![Some(440.0)],
        size_heights: vec![Some(340.0)],
        plot_widths: vec![Some(400.0)],
        plot_heights: vec![Some(300.0)],
        pixel_ratio: Some(1.0),
        settled,
        domain_marks: vec![Some("mark_datashade_1.raster".into())],
        domain_texts: vec![
            Some(vec![Some(x0.into()), Some(x1.into())]),
            Some(vec![Some(y0.into()), Some(y1.into())]),
        ],
        ..Default::default()
    };
    async fn send(g: &ChartGraph, ev: Option<Event>, at_ms: u64) -> (i64, i64, Vec<f64>, Vec<f64>) {
        let clauses = BTreeMap::new();
        let input = ev.is_some();
        let frames = ev.map_or_else(Vec::new, |e| vec![event_frame(&[e])]);
        g.update(frames, Some(Duration::from_millis(at_ms)), input, &clauses)
            .await
            .unwrap();
        let runs = g.run(&clauses, None).await.unwrap();
        let charts = charts_from_arrow(runs[0][0].column(0), Decode::Auto).unwrap();
        let resolved = charts[0].as_ref().expect("chart").resolve();
        let layer = resolved
            .tree
            .layers
            .iter()
            .find(|l| l.table.column_by_name("r").is_some())
            .expect("raster layer");
        let r = layer.table.column_by_name("r").unwrap().as_struct();
        let i64_col = |name| {
            r.column_by_name(name)
                .unwrap()
                .as_primitive::<Int64Type>()
                .value(0)
        };
        let dom_col = |name| {
            r.column_by_name(name)
                .unwrap()
                .as_list::<i32>()
                .value(0)
                .as_primitive::<Float64Type>()
                .values()
                .to_vec()
        };
        (
            i64_col("width"),
            i64_col("height"),
            dom_col("x_domain"),
            dom_col("y_domain"),
        )
    }
    let at = |ms: u64| Some(NextTick::At(Duration::from_millis(ms)));

    // Initial mount (t=0, settled=true): updates immediately with no timer.
    let r0 = send(&graph, Some(vp("0.0", "100.0", "0.0", "100.0", true)), 0).await;
    assert_eq!(graph.next_tick(), None);
    assert_eq!((r0.2, r0.3), (vec![0.0, 100.0], vec![0.0, 100.0]));

    // Unsettled zooms (t=10ms, 80ms) are held until settle or trailing wait expires.
    let held1 = send(&graph, Some(vp("10.0", "90.0", "10.0", "90.0", false)), 10).await;
    assert_eq!(graph.next_tick(), at(210));
    assert_eq!(held1.2, vec![0.0, 100.0]);
    let held2 = send(&graph, Some(vp("20.0", "80.0", "20.0", "80.0", false)), 80).await;
    assert_eq!(graph.next_tick(), at(280));
    assert_eq!(held2.2, vec![0.0, 100.0]);

    // Settle (t=120ms): flushes immediately, cancels timer, native step (0.15, 0.2) with 15% overscan.
    let (w, h, xd, yd) = send(&graph, Some(vp("20.0", "80.0", "20.0", "80.0", true)), 120).await;
    assert_eq!(graph.next_tick(), None);
    assert!(((xd[1] - xd[0]) / w as f64 - 0.15).abs() < 1e-9);
    assert!(((yd[1] - yd[0]) / h as f64 - 0.2).abs() < 1e-9);
    assert!(xd[0] <= 11.0 + 1e-9 && xd[1] >= 89.0 - 1e-9, "xd={xd:?}");
    assert!(yd[0] <= 11.0 + 1e-9 && yd[1] >= 89.0 - 1e-9, "yd={yd:?}");

    // Continuous zoom: trailing deadline extends from 500ms to 600ms, then flushes at t=600ms.
    let _ = send(&graph, Some(vp("25.0", "75.0", "25.0", "75.0", false)), 300).await;
    assert_eq!(graph.next_tick(), at(500));
    let held_c = send(&graph, Some(vp("30.0", "70.0", "30.0", "70.0", false)), 400).await;
    assert_eq!(graph.next_tick(), at(600));
    assert_eq!((held_c.2, held_c.3), (xd, yd));

    let (zw, zh, zxd, zyd) = send(&graph, None, 600).await;
    assert_eq!(graph.next_tick(), None);
    assert!(((zxd[1] - zxd[0]) / zw as f64 - 0.1).abs() < 1e-9);
    assert!(((zyd[1] - zyd[0]) / zh as f64 - 40.0 / 300.0).abs() < 1e-9);

    // Small unsettled pan (span unchanged at 40, inside overscan buffer): no timer, reuses cache.
    let pan_small = send(&graph, Some(vp("31.0", "71.0", "30.0", "70.0", false)), 650).await;
    assert_eq!(graph.next_tick(), None);
    assert_eq!(pan_small.2, zxd);

    // Large unsettled pan (outside overscan buffer): flushes immediately on the same cell lattice.
    let (pw, _, pxd, _) = send(&graph, Some(vp("50.0", "90.0", "30.0", "70.0", false)), 670).await;
    assert_eq!(graph.next_tick(), None);
    assert!(((pxd[1] - pxd[0]) / pw as f64 - 0.1).abs() < 1e-9);
    assert!(
        pxd[0] <= 50.0 + 1e-9 && pxd[1] >= 90.0 - 1e-9,
        "pxd={pxd:?}"
    );
    assert_ne!(pxd, zxd);

    // Unsettled pan arriving while a zoom timer is pending flushes immediately and cancels it.
    let _ = send(&graph, Some(vp("55.0", "85.0", "35.0", "65.0", false)), 750).await;
    assert_eq!(graph.next_tick(), at(950));
    let cancel_pan = send(&graph, Some(vp("10.0", "40.0", "35.0", "65.0", false)), 800).await;
    assert_eq!(graph.next_tick(), None);
    assert!(cancel_pan.2[0] <= 10.0 + 1e-9 && cancel_pan.2[1] >= 40.0 - 1e-9);

    // Faceted mark_datashade analyzes and executes cleanly.
    let faceted_sql = r#"
        IMPORT MODULE avenger.raster.mark_datashade;
        FROM UNNEST([
            STRUCT(0.0 AS x, 0.0 AS y, 'a' AS grp),
            STRUCT(10.0 AS x, 10.0 AS y, 'a' AS grp),
            STRUCT(20.0 AS x, 20.0 AS y, 'b' AS grp),
            STRUCT(30.0 AS x, 30.0 AS y, 'b' AS grp)
        ])
        |> AGGREGATE mark_datashade(x => x, y => y, scatter_threshold => 0) AS chart
           GROUP BY grp
        |> AGGREGATE facet_column(chart, grp, id => 'by_grp') AS chart;
    "#;
    let (_fdir, fgraph) = run_graph(faceted_sql).await;
    assert!(fgraph.has_debounced_streams());
    let _ = step(&fgraph, &[], 0).await;

    // In-process bake preserves debounced streams and executes cleanly (protobuf
    // `encode()` of `rasterize_*` UDAFs is not yet registered in the graph codec).
    let session = avenger_sql::bake::baked_session().unwrap();
    let baked = graph.bake(&session.state()).await.unwrap();
    assert!(baked.has_debounced_streams());
    assert_eq!(baked.next_tick(), None);
    let r_baked = send(&baked, Some(vp("0.0", "100.0", "0.0", "100.0", true)), 0).await;
    assert_eq!(r_baked, (400, 300, vec![0.0, 100.0], vec![0.0, 100.0]));
}

#[tokio::test]
async fn mark_geo_datashade_zoom_debounce_pan_immediate_settle_flush_and_bake() {
    use avenger_chart::{charts_from_arrow, Decode};
    use avenger_query_graph::chart_graph::NextTick;
    use datafusion::arrow::{array::AsArray, datatypes::Float64Type, datatypes::Int64Type};
    use std::f64::consts::PI;

    let merc_x = |lon: f64| lon * PI / 180.0;
    let merc_y = |lat: f64| (PI / 4.0 + lat * PI / 360.0).tan().ln();
    let merc_inv_y = |y: f64| (2.0 * y.exp().atan() - PI / 2.0) * 180.0 / PI;

    let sql = r#"
        IMPORT MODULE avenger.geo_raster.mark_geo_datashade;
        FROM UNNEST([
            STRUCT(-120.0 AS lon, -60.0 AS lat),
            STRUCT(0.0 AS lon, 0.0 AS lat),
            STRUCT(120.0 AS lon, 60.0 AS lat)
        ])
        |> AGGREGATE mark_geo_datashade(
            longitude => lon,
            latitude => lat,
            scatter_threshold => 0
        ) AS chart;
    "#;
    let (_dir, graph) = run_graph(sql).await;
    assert!(graph.has_debounced_streams());
    assert_eq!(graph.next_tick(), None);

    let vp = |lon0: f64, lon1: f64, lat_top: f64, lat_bot: f64, settled: bool| Event {
        ty: event_types::VIEWPORT.into(),
        mark_id: Some("mark_geo_datashade_1.raster".into()),
        size_marks: vec![Some("mark_geo_datashade_1.raster".into())],
        size_widths: vec![Some(440.0)],
        size_heights: vec![Some(340.0)],
        plot_widths: vec![Some(400.0)],
        plot_heights: vec![Some(300.0)],
        pixel_ratio: Some(1.0),
        settled,
        domain_marks: vec![Some("mark_geo_datashade_1.raster".into())],
        domain_texts: vec![
            Some(vec![Some(lon0.to_string()), Some(lon1.to_string())]),
            Some(vec![Some(lat_top.to_string()), Some(lat_bot.to_string())]),
        ],
        ..Default::default()
    };
    async fn send(g: &ChartGraph, ev: Option<Event>, at_ms: u64) -> (i64, i64, Vec<f64>, Vec<f64>) {
        let clauses = BTreeMap::new();
        let input = ev.is_some();
        let frames = ev.map_or_else(Vec::new, |e| vec![event_frame(&[e])]);
        g.update(frames, Some(Duration::from_millis(at_ms)), input, &clauses)
            .await
            .unwrap();
        let runs = g.run(&clauses, None).await.unwrap();
        let charts = charts_from_arrow(runs[0][0].column(0), Decode::Auto).unwrap();
        let resolved = charts[0].as_ref().expect("chart").resolve();
        let layer = resolved
            .tree
            .layers
            .iter()
            .find(|l| l.table.column_by_name("r").is_some())
            .expect("geo raster layer");
        let r = layer.table.column_by_name("r").unwrap().as_struct();
        let i64_col = |name| {
            r.column_by_name(name)
                .unwrap()
                .as_primitive::<Int64Type>()
                .value(0)
        };
        let dom_col = |name| {
            r.column_by_name(name)
                .unwrap()
                .as_list::<i32>()
                .value(0)
                .as_primitive::<Float64Type>()
                .values()
                .to_vec()
        };
        (
            i64_col("width"),
            i64_col("height"),
            dom_col("longitude_domain"),
            dom_col("latitude_domain"),
        )
    }
    let at = |ms: u64| Some(NextTick::At(Duration::from_millis(ms)));

    // Initial mount (t=0, settled=true): updates immediately with no timer.
    let r0 = send(&graph, Some(vp(-120.0, 120.0, 60.0, -60.0, true)), 0).await;
    assert_eq!(graph.next_tick(), None);
    assert_eq!((r0.2, r0.3), (vec![-120.0, 120.0], vec![-60.0, 60.0]));

    // Unsettled zooms (t=10ms, 80ms) are held until settle or trailing wait expires.
    let held1 = send(&graph, Some(vp(-60.0, 60.0, 30.0, -30.0, false)), 10).await;
    assert_eq!(graph.next_tick(), at(210));
    assert_eq!(held1.2, vec![-120.0, 120.0]);
    let held2 = send(&graph, Some(vp(-40.0, 40.0, 20.0, -20.0, false)), 80).await;
    assert_eq!(graph.next_tick(), at(280));
    assert_eq!(held2.2, vec![-120.0, 120.0]);

    // Settle (t=120ms): flushes immediately, cancels timer, projected step matches native base_step.
    let (w, h, lond, latd) = send(&graph, Some(vp(-40.0, 40.0, 20.0, -20.0, true)), 120).await;
    assert_eq!(graph.next_tick(), None);
    let expected_step =
        ((merc_x(40.0) - merc_x(-40.0)) / 400.0).max((merc_y(20.0) - merc_y(-20.0)) / 300.0);
    let step_x = (merc_x(lond[1]) - merc_x(lond[0])) / w as f64;
    let step_y = (merc_y(latd[1]) - merc_y(latd[0])) / h as f64;
    assert!(
        (step_x - expected_step).abs() < 1e-6,
        "step_x={step_x}, expected={expected_step}"
    );
    assert!(
        (step_y - expected_step).abs() < 1e-6,
        "step_y={step_y}, expected={expected_step}"
    );

    // Unsettled vertical Mercator pan (same projected span_uy, shifted northward):
    // must flush immediately (not misclassified as zoom) and keep the exact same step.
    let pan_dy = 0.25;
    let pan_lat_bot = merc_inv_y(merc_y(-20.0) + pan_dy);
    let pan_lat_top = merc_inv_y(merc_y(20.0) + pan_dy);
    let (pw, ph, plond, platd) = send(
        &graph,
        Some(vp(-40.0, 40.0, pan_lat_top, pan_lat_bot, false)),
        300,
    )
    .await;
    assert_eq!(graph.next_tick(), None);
    let pstep_x = (merc_x(plond[1]) - merc_x(plond[0])) / pw as f64;
    let pstep_y = (merc_y(platd[1]) - merc_y(platd[0])) / ph as f64;
    assert!(
        (pstep_x - expected_step).abs() < 1e-6 && (pstep_y - expected_step).abs() < 1e-6,
        "vertical pan changed step: ({pstep_x}, {pstep_y}) vs {expected_step}"
    );
    assert!(
        platd[0] <= pan_lat_bot + 1e-6 && platd[1] >= pan_lat_top - 1e-6,
        "platd={platd:?} did not cover [{pan_lat_bot}, {pan_lat_top}]"
    );

    // Unsettled pan arriving while a zoom timer is pending flushes immediately and cancels it.
    let _ = send(&graph, Some(vp(-25.0, 25.0, 15.0, -15.0, false)), 400).await;
    assert_eq!(graph.next_tick(), at(600));
    let (_cw, _ch, clond, _clatd) =
        send(&graph, Some(vp(-20.0, 30.0, 15.0, -15.0, false)), 450).await;
    assert_eq!(graph.next_tick(), None);
    assert!(
        clond[0] <= -20.0 + 1e-6 && clond[1] >= 30.0 - 1e-6,
        "clond={clond:?}"
    );

    // In-process bake preserves debounced streams and executes cleanly on mount.
    let session = avenger_sql::bake::baked_session().unwrap();
    let baked = graph.bake(&session.state()).await.unwrap();
    assert!(baked.has_debounced_streams());
    assert_eq!(baked.next_tick(), None);
    let r_baked = send(&baked, Some(vp(-120.0, 120.0, 60.0, -60.0, true)), 0).await;
    assert_eq!(
        (r_baked.2, r_baked.3),
        (vec![-120.0, 120.0], vec![-60.0, 60.0])
    );
}
