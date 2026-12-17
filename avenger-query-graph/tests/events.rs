//! The events of a live chart graph. Each query of a corpus, over seeded sessions of pointer
//! events split into frames at random, has the batch plan's rows over the same events after every
//! frame that a test pushes. A push reports whether a table changed, a run gives the fronts the
//! values of its variables, and a push or a change of a variable while a run computes leaves no
//! result of the rows before it in the store.

mod common;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use avenger_query_graph::{
    chart_graph::{ChartGraph, ChartTable, ChartVariable, Period, TableRows},
    Inputs,
};
use common::{
    events::{
        batch_rows, batches, chart_rows, charts, context, events_schema, log, plan, plan_over,
        session as session_of, Random,
    },
    outcomes, rows, store, until, Gate,
};
use datafusion::{
    arrow::{
        array::{Float64Array, RecordBatch, StringArray},
        compute::concat_batches,
        datatypes::{DataType, Field, Schema},
    },
    catalog::TableProvider,
    common::{ParamValues, ScalarValue},
};
use tokio::sync::watch;

/// The plans of a graph that run in batch, each with its reasons.
fn batch_plans(graph: &ChartGraph) -> Vec<String> {
    (graph.batch_plans().iter())
        .map(ToString::to_string)
        .collect()
}

/// The queries of the fronts: ungrouped and grouped aggregates, and `ORDER BY ... LIMIT`.
const QUERIES: &[&str] = &[
    // Ungrouped aggregates over every event, with NULL, NaN and the infinities.
    "FROM events |> AGGREGATE COUNT(*) AS n, COUNT(x) AS with_x, SUM(x) AS total, MIN(x) AS lo, MAX(x) AS hi, AVG(y) AS mean, MAX(ts) AS last, LOGICAL_OR(x IS NULL) AS any_null",
    // Ungrouped aggregates of a stage's rows, in their order, with DISTINCT and LIMIT.
    "FROM events |> WHERE type = 'click' |> AGGREGATE COUNT(*) AS clicks, ARRAY_AGG(target ORDER BY seq) AS targets, STRING_AGG(target, ',' ORDER BY seq DESC LIMIT 3) AS recent, COUNT(DISTINCT target) AS distinct_targets",
    // Grouped aggregates, with FILTER and a computed group. DataFusion's grouped MIN and MAX
    // over NaN differ from its ungrouped ones, which the streaming front keeps, so the grouped
    // extremes read finite values; the ungrouped query above reads NaN.
    "FROM events |> AGGREGATE COUNT(*) AS n, COUNTIF(x > 400) AS right_side, MIN(seq) AS first_seq, MAX(IF(y > -1e300 AND y < 1e300, y, NULL)) AS low_point GROUP BY type, inside",
    "FROM events |> WHERE x IS NOT NULL |> AGGREGATE COUNT(*) AS n, ARRAY_AGG(seq ORDER BY seq DESC LIMIT 2) AS last_two GROUP BY MOD(seq, 7) AS bucket",
    // Hot targets: a grouped front, then a filter and an ungrouped aggregate downstream.
    "FROM events |> WHERE type = 'click' |> AGGREGATE COUNT(*) AS n GROUP BY target |> WHERE n >= 3 |> AGGREGATE COUNT(*) AS hot_targets",
    // A float group and a float order, whose zeros of either sign are one value in batch.
    "FROM events |> AGGREGATE COUNT(*) AS n GROUP BY x |> AGGREGATE COUNT(*) AS group_count, SUM(n) AS total",
    "FROM events |> ORDER BY x, seq |> LIMIT 40 |> SELECT seq, x",
    // A table function downstream of a grouped front.
    "FROM events |> AGGREGATE COUNT(*) AS n GROUP BY type, inside |> CALL impute(type, [inside], n, value => 0)",
    // The distinct pairs of a stage's columns.
    "FROM events |> SELECT type, inside |> DISTINCT",
    // The last click, and the last pointer position.
    "FROM events |> WHERE type = 'click' |> ORDER BY seq DESC |> LIMIT 1 |> SELECT target, x, y",
    "FROM events |> WHERE type = 'pointermove' |> ORDER BY seq DESC |> LIMIT 1 |> SELECT x, y, ts",
    // MATCH_RECOGNIZE: a drag brush, the latest drag's extent.
    "FROM events |> WHERE type IN ('pointerdown', 'pointermove', 'pointerup') |> MATCH_RECOGNIZE(ORDER BY seq MEASURES FIRST(dn.x) AS x0, LAST(mv.x) AS x1, COUNT(mv.x) AS moves, MAX(seq) AS last_seq PATTERN (dn mv* up?) DEFINE dn AS type = 'pointerdown' AND inside, mv AS type = 'pointermove', up AS type = 'pointerup') |> WHERE moves > 0 |> ORDER BY last_seq DESC |> LIMIT 1 |> SELECT LEAST(x0, x1) AS lo, GREATEST(x0, x1) AS hi",
    // A brush that a double click clears.
    "FROM events |> WHERE type IN ('pointerdown', 'pointermove', 'pointerup', 'dblclick') |> MATCH_RECOGNIZE(ORDER BY seq MEASURES FIRST(dn.x) AS x0, LAST(mv.x) AS x1, COUNT(mv.x) AS moves, COUNT(clr.seq) > 0 AS cleared, MAX(seq) AS last_seq PATTERN (dn mv* up? | clr) DEFINE dn AS type = 'pointerdown' AND inside, mv AS type = 'pointermove', up AS type = 'pointerup', clr AS type = 'dblclick' AND inside) |> WHERE moves > 0 OR cleared |> ORDER BY last_seq DESC |> LIMIT 1 |> WHERE NOT cleared |> SELECT LEAST(x0, x1) AS lo, GREATEST(x0, x1) AS hi",
    // The second and third latest drags, through the latest rows of the match table.
    "FROM events |> WHERE type IN ('pointerdown', 'pointermove', 'pointerup') |> MATCH_RECOGNIZE(ORDER BY seq MEASURES FIRST(dn.x) AS x0, COUNT(mv.x) AS moves, MAX(seq) AS last_seq PATTERN (dn mv* up?) DEFINE dn AS type = 'pointerdown', mv AS type = 'pointermove', up AS type = 'pointerup') |> WHERE moves > 2 |> ORDER BY last_seq DESC |> LIMIT 2 OFFSET 1 |> SELECT x0, moves",
    // The total time of the drags, the one in progress too.
    "FROM events |> WHERE type IN ('pointerdown', 'pointermove', 'pointerup') |> MATCH_RECOGNIZE(ORDER BY seq MEASURES FIRST(dn.ts) AS t0, LAST(mv.ts) AS t1 PATTERN (dn mv+) DEFINE dn AS type = 'pointerdown', mv AS type = 'pointermove') |> AGGREGATE SUM(TIMESTAMP_DIFF(t1, t0, MILLISECOND)) AS total_drag_ms, COUNT(*) AS drags",
    // Hot targets through MATCH_RECOGNIZE.
    "FROM events |> WHERE type = 'click' |> MATCH_RECOGNIZE(ORDER BY seq MEASURES ANY_VALUE(c.target) AS target PATTERN (c) DEFINE c AS TRUE) |> AGGREGATE COUNT(*) AS n GROUP BY target |> WHERE n >= 3 |> AGGREGATE COUNT(*) AS hot_targets",
    // Pauses before a move, with NEXT, whose last row's condition changes as events arrive.
    "FROM events |> WHERE type = 'pointermove' |> MATCH_RECOGNIZE(ORDER BY seq MEASURES MIN(p.seq) AS pause_seq PATTERN (p) DEFINE p AS TIMESTAMP_DIFF(NEXT(ts), ts, MILLISECOND) > 400 OR NEXT(ts) IS NULL) |> AGGREGATE COUNT(*) AS pauses, MAX(pause_seq) AS last_pause",
    // Flicks, with PREV at two offsets, and in partitions.
    "FROM events |> WHERE type = 'pointermove' |> MATCH_RECOGNIZE(ORDER BY seq MEASURES COUNT(*) AS moves PATTERN (f{3,}) DEFINE f AS ABS(x - PREV(x)) > 4 AND ABS(x - PREV(x, 2)) > 6) |> AGGREGATE COUNT(*) AS flicks, MAX(moves) AS longest",
    "FROM events |> WHERE type = 'pointermove' |> MATCH_RECOGNIZE(PARTITION BY inside ORDER BY seq MEASURES COUNT(*) AS moves, MAX(MATCH_ROW_NUMBER()) AS last_row PATTERN (f{2,}) DEFINE f AS ABS(x - PREV(x)) > 3) |> AGGREGATE COUNT(*) AS flicks, MAX(moves) AS longest, SUM(last_row) AS row_total GROUP BY inside",
    // Double clicks in partitions of their target.
    "FROM events |> WHERE type IN ('click', 'dblclick') |> MATCH_RECOGNIZE(PARTITION BY target ORDER BY seq MEASURES COUNT(*) AS n, MATCH_NUMBER() AS m PATTERN (c c? d) DEFINE c AS type = 'click', d AS type = 'dblclick') |> AGGREGATE COUNT(*) AS doubles, SUM(n) AS clicks, MAX(m) AS last_match GROUP BY target",
    // The end of the partition, empty matches, and overlapping matches.
    "FROM events |> WHERE type = 'pointermove' |> MATCH_RECOGNIZE(ORDER BY seq MEASURES COUNT(*) AS n, MATCH_NUMBER() AS m AFTER MATCH SKIP TO NEXT ROW PATTERN (f{2,} $ | g*) DEFINE f AS x > PREV(x), g AS x < PREV(x) - 3) |> AGGREGATE COUNT(*) AS matches, MAX(n) AS longest, SUM(n) AS matched_rows, MAX(m) AS last_match",
    // The longest match, over a reluctant quantifier.
    "FROM events |> WHERE type IN ('pointerdown', 'pointermove', 'pointerup') |> MATCH_RECOGNIZE(ORDER BY seq MEASURES COUNT(*) AS n, STRING_AGG(CLASSIFIER(), '') AS path PATTERN (dn mv+? up?) DEFINE dn AS type = 'pointerdown', mv AS type = 'pointermove', up AS type = 'pointerup' OPTIONS (use_longest_match = TRUE)) |> AGGREGATE COUNT(*) AS drags, MAX(n) AS longest, MIN(LENGTH(path)) AS shortest_path",
    // The three rightmost positions, ties by seq, with NaN, the infinities and zeros of either sign.
    "FROM events |> ORDER BY x DESC, seq DESC |> LIMIT 3 |> SELECT seq, x",
    // An offset, and a stage that computes the order's first key.
    "FROM events |> EXTEND ABS(y - 300) AS distance |> ORDER BY distance, seq |> LIMIT 2 OFFSET 1 |> SELECT seq, distance",
    // Several fronts. The boxes since the last clear: a union of the drags, the double clicks
    // that clear them, and the clicks that clear them inside, each from a MATCH_RECOGNIZE.
    "FROM events |> WHERE type IN ('pointerdown', 'pointermove', 'pointerup') |> MATCH_RECOGNIZE(ORDER BY seq MEASURES MIN(seq) AS start_seq, FIRST(dn.x) AS x0, LAST(mv.x) AS x1, COUNT(mv.x) AS moves PATTERN (dn mv* up?) DEFINE dn AS type = 'pointerdown', mv AS type = 'pointermove', up AS type = 'pointerup') |> WHERE moves > 0 |> SELECT start_seq, LEAST(x0, x1) AS lo, GREATEST(x0, x1) AS hi, FALSE AS clear |> UNION ALL (FROM events |> WHERE type = 'dblclick' |> MATCH_RECOGNIZE(ORDER BY seq MEASURES MIN(seq) AS start_seq PATTERN (d) DEFINE d AS TRUE) |> SELECT start_seq, CAST(NULL AS FLOAT64) AS lo, CAST(NULL AS FLOAT64) AS hi, TRUE AS clear) |> UNION ALL (FROM events |> WHERE type = 'click' |> MATCH_RECOGNIZE(ORDER BY seq MEASURES MIN(seq) AS start_seq PATTERN (c c) DEFINE c AS inside) |> SELECT start_seq, CAST(NULL AS FLOAT64) AS lo, CAST(NULL AS FLOAT64) AS hi, TRUE AS clear) |> EXTEND MAX(IF(clear, start_seq, NULL)) OVER () AS reset_seq |> WHERE NOT clear AND start_seq > IFNULL(reset_seq, 0) |> AGGREGATE COUNT(*) AS boxes, MIN(lo) AS lo, MAX(hi) AS hi",
    // A join of two aggregates by target.
    "FROM events |> WHERE type = 'click' |> AGGREGATE COUNT(*) AS clicks GROUP BY target |> JOIN (FROM events |> WHERE type = 'dblclick' |> AGGREGATE COUNT(*) AS doubles, MAX(seq) AS last_double GROUP BY target) AS d USING (target) |> SELECT target, clicks, doubles, last_double",
    // Subqueries of an expression, as the value of a variable is: the latest click, the latest
    // drag, whose rest keeps the first final rows, and a count, which is one row over no event.
    "FROM one_row |> SELECT IFNULL((FROM events |> WHERE type = 'click' |> ORDER BY seq DESC |> LIMIT 1 |> SELECT target), 'none') AS latest, (FROM events |> AGGREGATE COUNT(*) AS n) AS events",
    "FROM one_row |> SELECT (FROM events |> WHERE type IN ('pointerdown', 'pointermove', 'pointerup') |> MATCH_RECOGNIZE(ORDER BY seq MEASURES MIN(seq) AS first_seq, MAX(seq) AS last_seq PATTERN (dn mv+ up?) DEFINE dn AS type = 'pointerdown', mv AS type = 'pointermove', up AS type = 'pointerup') |> ORDER BY last_seq DESC |> LIMIT 1 |> SELECT STRUCT(first_seq, last_seq)) AS drag",
    // A union of a limit and an aggregate, and a cross join with an ungrouped aggregate.
    "FROM events |> WHERE type = 'click' |> ORDER BY seq DESC |> LIMIT 2 |> SELECT seq, target |> UNION ALL (FROM events |> WHERE type = 'dblclick' |> AGGREGATE MAX(seq) AS seq, ANY_VALUE(target) AS target) |> CROSS JOIN (FROM events |> AGGREGATE COUNT(*) AS total) AS t",
];

/// The events of `frames` in frames of 1 to 4 frames each, at random.
fn regrouped(frames: &[RecordBatch], random: &mut Random) -> Vec<RecordBatch> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < frames.len() {
        let take = (1 + random.below(4) as usize).min(frames.len() - at);
        out.push(concat_batches(&events_schema(), &frames[at..at + take]).unwrap());
        at += take;
    }
    out
}

/// The frames of a session that carry events.
fn frames(count: usize, seed: u64) -> Vec<RecordBatch> {
    batches(&session_of(count, seed, false))
        .into_iter()
        .filter(|f| f.num_rows() > 0)
        .collect()
}

/// A frame of one event of the type `kind`.
fn event(kind: &str) -> RecordBatch {
    let frame = &frames(10, 4)[0];
    let mut columns = frame.slice(0, 1).columns().to_vec();
    columns[1] = Arc::new(StringArray::from(vec![kind]));
    RecordBatch::try_new(events_schema(), columns).unwrap()
}

/// No clause and no value.
fn none<T>() -> BTreeMap<String, T> {
    BTreeMap::new()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_charts_have_the_batch_rows_after_every_frame() {
    let ctx = context();
    let mut checked = 0;
    for (q, query) in QUERIES.iter().enumerate() {
        for seed in [11u64, 23] {
            let frames = batches(&session_of(300, seed * 1_000 + q as u64, true));
            let mut random = Random(seed + 7);
            let frames = regrouped(&frames, &mut random);
            let log = log();
            let plan = plan(query, &log);
            let graph = charts(&ctx, &store(), &log, vec![plan.clone()]);
            assert!(graph.reads_events());
            assert_eq!(graph.batch_plans(), [], "{query}");
            let mut previous = batch_rows(&plan, None).await;
            assert_eq!(
                chart_rows(&graph).await[0],
                previous,
                "{query} over no events"
            );
            for frame in frames {
                if frame.num_rows() == 0 {
                    continue;
                }
                let changed = graph.push(frame).await.unwrap();
                let want = batch_rows(&plan, None).await;
                assert_eq!(
                    chart_rows(&graph).await[0],
                    want,
                    "{query}, seed {seed}, at {} events",
                    log.len()
                );
                // A change of the rows is reported.
                if want != previous {
                    assert!(changed, "{query}: the change is reported");
                }
                previous = want;
                checked += 1;
            }
            assert_eq!(graph.fallbacks(), Vec::<String>::new(), "{query}");
        }
    }
    assert!(checked > 1_000, "{checked} frames");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_variable_rebuilds_the_front_or_runs_the_rest_again() {
    let ctx = context();
    let cases = [
        // The stages read the variable, so its change replays every event.
        (
            "FROM events |> WHERE x > @min_x |> AGGREGATE COUNT(*) AS n, MAX(x) AS hi",
            "min_x",
            ScalarValue::Float64(Some(380.0)),
            ScalarValue::Float64(Some(420.0)),
        ),
        // The stages read the variable as a lower bound of the time of the events, so its
        // change replays the events of the batches of the log at and after it.
        (
            "FROM events |> WHERE ts >= @since |> AGGREGATE COUNT(*) AS n, MIN(seq) AS first, MAX(seq) AS last",
            "since",
            ScalarValue::TimestampMicrosecond(Some(5_000_000), Some("UTC".into())),
            ScalarValue::TimestampMicrosecond(Some(25_000_000), Some("UTC".into())),
        ),
        // The stages after MATCH_RECOGNIZE read the variable, before the latest match.
        (
            "FROM events |> WHERE type IN ('pointerdown', 'pointermove', 'pointerup') |> MATCH_RECOGNIZE(ORDER BY seq MEASURES COUNT(mv.x) AS moves, MAX(seq) AS last_seq PATTERN (dn mv* up?) DEFINE dn AS type = 'pointerdown', mv AS type = 'pointermove', up AS type = 'pointerup') |> WHERE moves >= @least |> ORDER BY last_seq DESC |> LIMIT 1",
            "least",
            ScalarValue::Int64(Some(10)),
            ScalarValue::Int64(Some(90)),
        ),
        // One of two fronts reads the variable, so only it replays every event.
        (
            "FROM events |> WHERE x > @min_x |> AGGREGATE COUNT(*) AS n GROUP BY target |> JOIN (FROM events |> WHERE type = 'click' |> AGGREGATE COUNT(*) AS clicks GROUP BY target) USING (target)",
            "min_x",
            ScalarValue::Float64(Some(380.0)),
            ScalarValue::Float64(Some(420.0)),
        ),
        // Only the rest reads the variable.
        (
            "FROM events |> WHERE type = 'click' |> AGGREGATE COUNT(*) AS n GROUP BY target |> WHERE n >= @k |> AGGREGATE COUNT(*) AS hot_targets, SUM(n) AS hot_clicks",
            "k",
            ScalarValue::Int64(Some(1)),
            ScalarValue::Int64(Some(2)),
        ),
    ];
    let params = |name: &str, value: &ScalarValue| {
        let value = (name.to_string(), value.clone().into());
        Some(ParamValues::Map(HashMap::from([value])))
    };
    for (query, name, first, second) in cases {
        let frames = frames(2_000, 5);
        // The variable changes halfway, after the front has state.
        let change = frames.len() / 2;
        let log = log();
        let plan = plan(query, &log);
        let variable = ChartVariable {
            name: name.to_string(),
            placeholder: name.to_string(),
            value: first.clone(),
        };
        let graph = charts(&ctx, &store(), &log, vec![plan.clone()])
            .with_variables(vec![variable], Vec::new())
            .unwrap();
        assert_eq!(graph.batch_plans(), [], "{query}");
        // The graph tells that the chart follows the variable, also where only a front reads it.
        assert_eq!(graph.variable_reads(), BTreeSet::from([name.to_string()]));
        let mut results = HashSet::new();
        for (i, frame) in frames.into_iter().enumerate() {
            graph.push(frame).await.unwrap();
            let current = if i >= change { &second } else { &first };
            let variables = BTreeMap::from([(name.to_string(), current.clone())]);
            let run = graph.run(&none(), &variables, None).await.unwrap();
            let want = batch_rows(&plan, params(name, current)).await;
            assert_eq!(rows(&run[0]), want, "{query} after {} frames", i + 1);
            results.insert(want);
        }
        assert!(
            results.len() > 5,
            "{query}: the results vary, {}",
            results.len()
        );
        assert_eq!(graph.fallbacks(), Vec::<String>::new(), "{query}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_that_doesnt_split_runs_over_the_log_after_each_frame() {
    let ctx = context();
    let log = log();
    let query = "FROM events |> EXTEND ROW_NUMBER() OVER (PARTITION BY type ORDER BY seq) AS n |> WHERE n <= 2 |> AGGREGATE COUNT(*) AS first_two";
    let plan = plan(query, &log);
    let graph = charts(&ctx, &store(), &log, vec![plan.clone()]);
    assert_eq!(
        batch_plans(&graph),
        ["the chart 0: This window reads every row of avenger.events, so the query does not run incrementally: each frame of events reads every event again"]
    );
    let mut changes = 0;
    for frame in frames(300, 2) {
        assert!(graph.push(frame).await.unwrap());
        let want = batch_rows(&plan, None).await;
        assert_eq!(chart_rows(&graph).await[0], want);
        changes += 1;
    }
    assert!(changes > 10);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_graph_built_after_events_holds_them() {
    let ctx = context();
    let log = log();
    for frame in frames(5_000, 3) {
        log.append(frame).await.unwrap();
    }
    let query = "FROM events |> WHERE type = 'click' |> AGGREGATE COUNT(*) AS n GROUP BY target";
    let plan = plan(query, &log);
    let graph = charts(&ctx, &store(), &log, vec![plan.clone()]);
    assert_eq!(chart_rows(&graph).await[0], batch_rows(&plan, None).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_push_reports_whether_a_table_changed() {
    let ctx = context();
    let log = log();
    let last_click =
        "FROM events |> WHERE type = 'click' |> ORDER BY seq DESC |> LIMIT 1 |> SELECT seq";
    let moves = "FROM events |> WHERE type = 'pointermove' |> AGGREGATE COUNT(*) AS n";
    let plans = vec![plan(last_click, &log), plan(moves, &log)];
    let graph = charts(&ctx, &store(), &log, plans);
    // Before the first run, the fronts hold no event, and a push changes no table of theirs.
    assert!(!graph.push(event("pointermove")).await.unwrap());
    assert_eq!(chart_rows(&graph).await, [vec![], vec!["1".to_string()]]);
    assert!(graph.push(event("pointermove")).await.unwrap());
    assert!(graph.push(event("click")).await.unwrap());
    assert!(!graph.push(event("pointerup")).await.unwrap());
    assert!(!graph.push(event("pointerup").slice(0, 0)).await.unwrap());
    assert_eq!(
        chart_rows(&graph).await,
        [vec!["3".to_string()], vec!["2".to_string()]]
    );
    // A graph that reads no event takes frames, and none changes a table.
    let fixed = plan("FROM one_row |> SELECT 1 AS one", &log);
    let graph = charts(&ctx, &store(), &log, vec![fixed]);
    assert!(!graph.reads_events());
    assert!(!graph.push(event("click")).await.unwrap());
    // A graph without a log takes none.
    let fixed = plan("FROM one_row |> SELECT 1 AS one", &log);
    let none = ParamValues::List(Vec::new());
    let graph = ChartGraph::new(&store(), &ctx.state(), vec![fixed], none, Vec::new(), None);
    let error = graph.unwrap().push(event("click")).await.err().unwrap();
    assert!(
        error.to_string().contains("without a log of events"),
        "{error}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_frames_of_one_push_apply_as_the_frames_of_a_push_each_do() {
    let ctx = context();
    let last_click =
        "FROM events |> WHERE type = 'click' |> ORDER BY seq DESC |> LIMIT 1 |> SELECT seq";
    let moves = "FROM events |> WHERE type = 'pointermove' |> AGGREGATE COUNT(*) AS n";
    let drags = QUERIES[11];
    let graph = || {
        let log = log();
        let plans = [last_click, moves, drags].map(|query| plan(query, &log));
        charts(&ctx, &store(), &log, plans.to_vec())
    };
    let (each, together) = (graph(), graph());
    assert_eq!(chart_rows(&each).await, chart_rows(&together).await);
    // The frames of a drag and a click, with a frame of no row among them.
    let kinds = [
        "pointerdown",
        "pointermove",
        "pointermove",
        "pointerup",
        "click",
    ];
    let mut frames: Vec<RecordBatch> = kinds.map(event).to_vec();
    frames.insert(2, event("click").slice(0, 0));
    let mut changed = false;
    for frame in frames.clone() {
        changed |= each.push(frame).await.unwrap();
    }
    assert!(changed);
    assert!(together.push_frames(frames).await.unwrap());
    let rows = chart_rows(&together).await;
    assert_eq!(rows, chart_rows(&each).await);
    assert_eq!(rows[..2], [vec!["5".to_string()], vec!["2".to_string()]]);
    // No frame and frames of no row change nothing.
    assert!(!together.push_frames(Vec::new()).await.unwrap());
    let empty = vec![event("click").slice(0, 0); 2];
    assert!(!together.push_frames(empty).await.unwrap());
    assert_eq!(chart_rows(&together).await, rows);
    // A frame that the log refuses ends the push: the frame before it applies, and the frame
    // after it does not join the log.
    let other = Schema::new(vec![Field::new("x", DataType::Float64, true)]);
    let column = Arc::new(Float64Array::from(vec![1.0]));
    let refused = RecordBatch::try_new(Arc::new(other), vec![column]).unwrap();
    let frames = vec![event("pointermove"), refused, event("click")];
    let error = together.push_frames(frames).await.err().unwrap();
    assert!(error.to_string().contains("the log takes"), "{error}");
    let rows = chart_rows(&together).await;
    assert_eq!(rows[..2], [vec!["5".to_string()], vec!["3".to_string()]]);
}

#[tokio::test(flavor = "multi_thread")]
async fn two_charts_of_equal_rests_read_the_tables_of_their_own_fronts() {
    // The rest of each chart is the one row of its front's table, under the same names.
    let ctx = context();
    let log = log();
    let clicks = plan(
        "FROM events |> WHERE type = 'click' |> AGGREGATE COUNT(*) AS n",
        &log,
    );
    let moves = plan(
        "FROM events |> WHERE type = 'pointermove' |> AGGREGATE COUNT(*) AS n",
        &log,
    );
    let graph = charts(&ctx, &store(), &log, vec![clicks.clone(), moves.clone()]);
    let mut differ = 0;
    for frame in frames(400, 13) {
        graph.push(frame).await.unwrap();
        let rows = chart_rows(&graph).await;
        assert_eq!(rows[0], batch_rows(&clicks, None).await);
        assert_eq!(rows[1], batch_rows(&moves, None).await);
        differ += usize::from(rows[0] != rows[1]);
    }
    assert!(differ > 10, "{differ}");
}

#[tokio::test]
async fn inspecting_a_held_table_and_the_log_preserves_the_next_run() {
    let ctx = context();
    let log = log();
    let statement = plan("FROM UNNEST([42]) AS amount |> SELECT amount", &log);
    let held = TableRows::new(Arc::new(statement.schema().as_arrow().clone())).unwrap();
    let tables = [("totals", held.now())];
    let graph = charts(
        &ctx,
        &store(),
        &log,
        vec![
            plan_over("FROM totals |> SELECT amount", &log, &tables),
            plan("FROM events |> AGGREGATE COUNT(*) AS n", &log),
        ],
    )
    .with_tables(vec![ChartTable {
        name: "totals".into(),
        rows: held,
        plan: statement,
        statement: 0,
        period: Period::Frame,
        enabled: None,
        immediate: true,
        values: 0,
        new_events: None,
    }])
    .unwrap();
    graph.tick(Duration::ZERO, &none(), &none()).await.unwrap();
    graph.push(event("click")).await.unwrap();
    let before = chart_rows(&graph).await;
    assert_eq!(before, [vec!["42"], vec!["1"]]);

    let query = plan_over(
        "FROM totals |> CROSS JOIN events |> SELECT amount, type",
        &log,
        &[("totals", graph.table_rows("totals").unwrap().now())],
    );
    assert_eq!(
        rows(&graph.inspect(query, &none()).await.unwrap()),
        ["42|click"]
    );
    assert_eq!(chart_rows(&graph).await, before);
    graph.push(event("move")).await.unwrap();
    assert_eq!(chart_rows(&graph).await, [vec!["42"], vec!["2"]]);
}

#[tokio::test]
async fn the_host_clock_dates_the_chart_the_statement_and_its_set_event() {
    use avenger_query_graph::{
        chart_graph::{ChartSchedule, ChartValue},
        ReplayClock,
    };
    use avenger_streaming::EventLog;
    use datafusion::prelude::SessionContext;

    let time = |second| chrono::DateTime::from_timestamp(second, 0).unwrap();
    let replay = ReplayClock::new(time(1));
    let ctx = SessionContext::new_with_config(replay.config());
    avenger_sql::register(&ctx).unwrap();
    let log = EventLog::new(avenger_chart::events::schema()).unwrap();
    let clock = "CAST(date_part('epoch', now()) AS BIGINT)";
    let chart = common::plan(
        &ctx,
        &format!("SELECT {clock} AS now, CAST($beat AS BIGINT) AS beat"),
    )
    .await;
    let statement = common::plan(&ctx, &format!("SELECT {clock} AS beat")).await;
    let value = ChartValue {
        name: "beat".into(),
        placeholder: "beat".into(),
        plan: statement,
        schedule: Some(ChartSchedule {
            statement: 0,
            period: Period::Frame,
            enabled: None,
            immediate: true,
            first: ScalarValue::from(0_i64),
            events: true,
            previous: None,
            new_events: None,
        }),
    };
    let events = plan("FROM events |> WHERE type = 'set' |> SELECT ts", &log);
    let graph = charts(&ctx, &store(), &log, vec![chart, events])
        .with_variables(vec![], vec![value])
        .unwrap();

    for second in 1..=3 {
        replay.set_time(time(second));
        graph
            .tick(Duration::from_secs(second as u64 - 1), &none(), &none())
            .await
            .unwrap();
        let batches = graph.run(&none(), &none(), None).await.unwrap();
        assert_eq!(rows(&batches[0]), [format!("{second}|{second}")]);
        let times = batches[1]
            .iter()
            .flat_map(|batch| {
                batch
                    .column(0)
                    .as_any()
                    .downcast_ref::<datafusion::arrow::array::TimestampMicrosecondArray>()
                    .unwrap()
                    .values()
                    .iter()
                    .copied()
            })
            .collect::<Vec<_>>();
        assert_eq!(
            times,
            (1..=second).map(|s| s * 1_000_000).collect::<Vec<_>>()
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_batch_plan_reads_the_clock_of_each_run() {
    let ctx = context();
    let log = log();
    let query =
        "FROM events |> AGGREGATE MAX(ts) AS last |> SELECT CURRENT_TIMESTAMP() AS now, last";
    let graph = charts(&ctx, &store(), &log, vec![plan(query, &log)]);
    assert_eq!(graph.batch_plans().len(), 1, "{:?}", graph.batch_plans());
    let now = |graph: ChartGraph| async move {
        let run = graph.run(&none(), &none(), None).await.unwrap();
        let column = datafusion::arrow::compute::cast(run[0][0].column(0), &DataType::Int64);
        ScalarValue::try_from_array(&column.unwrap(), 0).unwrap()
    };
    let frames = frames(50, 6);
    graph.push(frames[0].clone()).await.unwrap();
    let first = now(graph.clone()).await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    graph.push(frames[1].clone()).await.unwrap();
    assert!(now(graph.clone()).await > first, "the clock moved");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_event_that_a_front_fails_on_fails_each_run_after_it() {
    let ctx = context();
    let log = log();
    // A click divides by zero, as its batch plan does over every event from then on.
    let query = "FROM events |> SELECT IF(type = 'click', DIV(1, 0 * CAST(inside AS INT64)), 1) AS one |> AGGREGATE SUM(one) AS total";
    let graph = charts(&ctx, &store(), &log, vec![plan(query, &log)]);
    assert_eq!(graph.batch_plans(), []);
    graph.push(event("pointermove")).await.unwrap();
    assert_eq!(chart_rows(&graph).await[0], ["1"]);
    // The push tells the host to run, and the run has the error.
    assert!(graph.push(event("click")).await.unwrap());
    assert!(graph.run(&none(), &none(), None).await.is_err());
    assert!(graph.push(event("pointermove")).await.unwrap());
    assert!(
        graph.run(&none(), &none(), None).await.is_err(),
        "the click stays in the log"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_front_needs_the_value_of_each_parameter_that_it_reads() {
    let ctx = context();
    let log = log();
    let query = "FROM events |> WHERE x > @min_x |> AGGREGATE COUNT(*) AS n";
    let plan = plan(query, &log);
    let graph = charts(&ctx, &store(), &log, vec![plan.clone()]);
    let error = graph.run(&none(), &none(), None).await.err().unwrap();
    assert!(
        error
            .to_string()
            .contains("reads the parameter `min_x`, which has no value"),
        "{error}"
    );
    // A parameter of the graph is a value of every run.
    let value = ScalarValue::Float64(Some(400.0));
    let params = ParamValues::Map(HashMap::from([("min_x".to_string(), value.into())]));
    let graph = ChartGraph::new(
        &store(),
        &ctx.state(),
        vec![plan.clone()],
        params.clone(),
        Vec::new(),
        Some(&log),
    )
    .unwrap();
    for frame in frames(300, 8) {
        graph.push(frame).await.unwrap();
    }
    assert_eq!(
        chart_rows(&graph).await[0],
        batch_rows(&plan, Some(params)).await
    );
}

/// The file of a graph whose plans read the events follows the frames that its reader pushes,
/// as the live graph does: each query of the corpus, baked after events, has the rows of no
/// event at first, splits after `decode` as it splits in the live graph, and has the batch
/// plan's rows after each frame, in the baked graph and in the graph of its file.
#[tokio::test(flavor = "multi_thread")]
async fn the_file_of_a_graph_follows_the_frames_as_the_live_graph_does() {
    let ctx = context();
    let session = avenger_sql::bake::baked_session().unwrap().state();
    let mut checked = 0;
    for (q, query) in QUERIES.iter().enumerate() {
        let frames = batches(&session_of(120, 5_000 + q as u64, true));
        let frames = regrouped(&frames, &mut Random(q as u64 + 3));
        // The live graph holds events before it bakes, and the bake reads none of them.
        let log = log();
        let live = charts(&ctx, &store(), &log, vec![plan(query, &log)]);
        for frame in frames.iter().take(3) {
            live.push(frame.clone()).await.unwrap();
        }
        let held = log.len();
        let baked = live.bake(&session).await.unwrap();
        assert_eq!(log.len(), held, "{query}: the bake leaves the log");
        let encoded = baked.encode().await.unwrap();
        assert_eq!(encoded.warnings, Vec::<String>::new(), "{query}");
        assert_eq!(encoded.plans, 1, "{query}");
        let decoded = ChartGraph::decode(&encoded.bytes, &session).unwrap();
        // The batch plan over a log of the same events as the two graphs took.
        let reference = common::events::log();
        let batch = plan(query, &reference);
        let empty = batch_rows(&batch, None).await;
        for (name, graph) in [("baked", &baked), ("decoded", &decoded)] {
            assert!(graph.is_baked() && graph.reads_events(), "{query}, {name}");
            assert_eq!(graph.batch_plans(), [], "{query}, {name}");
            assert_eq!(
                chart_rows(graph).await[0],
                empty,
                "{query}, {name}, no event"
            );
        }
        for frame in frames {
            if frame.num_rows() == 0 {
                continue;
            }
            reference.append(frame.clone()).await.unwrap();
            let want = batch_rows(&batch, None).await;
            for (name, graph) in [("baked", &baked), ("decoded", &decoded)] {
                graph.push(frame.clone()).await.unwrap();
                assert_eq!(
                    chart_rows(graph).await[0],
                    want,
                    "{query}, {name}, at {} events",
                    reference.len()
                );
            }
            checked += 1;
        }
        for graph in [&baked, &decoded] {
            assert_eq!(graph.fallbacks(), Vec::<String>::new(), "{query}");
        }
    }
    assert!(checked > 500, "{checked} frames");
}

/// A graph whose plans read no event bakes as before, and a chart that reads the events only
/// through a plan that does not split travels with its plan, which runs over the log.
#[tokio::test(flavor = "multi_thread")]
async fn a_baked_graph_holds_a_log_only_for_the_plans_that_read_the_events() {
    let ctx = context();
    let session = avenger_sql::bake::baked_session().unwrap().state();
    let log = log();
    let quiet = plan("FROM one_row |> SELECT 1 AS n", &log);
    let graph = charts(&ctx, &store(), &log, vec![quiet]);
    let baked = graph.bake(&session).await.unwrap();
    assert!(!baked.reads_events());
    let decoded = ChartGraph::decode(&baked.encode().await.unwrap().bytes, &session).unwrap();
    assert!(!decoded.reads_events());
    assert!(decoded.push(event("click")).await.is_err());

    // A window over the events reads every row, so its plan is its own rest.
    let query = "FROM events |> EXTEND COUNT(*) OVER () AS n |> AGGREGATE MAX(n) AS n";
    let graph = charts(&ctx, &store(), &log, vec![plan(query, &log)]);
    assert_eq!(graph.batch_plans().len(), 1);
    graph.push(event("click")).await.unwrap();
    let baked = graph.bake(&session).await.unwrap();
    let encoded = baked.encode().await.unwrap();
    assert_eq!(encoded.warnings, Vec::<String>::new());
    let decoded = ChartGraph::decode(&encoded.bytes, &session).unwrap();
    assert_eq!(batch_plans(&decoded), batch_plans(&graph));
    assert_eq!(chart_rows(&decoded).await[0], ["null"]);
    assert!(decoded.push(event("click")).await.unwrap());
    assert!(decoded.push(event("click")).await.unwrap());
    assert_eq!(chart_rows(&decoded).await[0], ["2"]);
}

/// A gated table of the column `one`, with the sender that releases its scans and the count of
/// its scans.
fn gated() -> (
    Arc<dyn TableProvider>,
    watch::Sender<bool>,
    Arc<AtomicUsize>,
) {
    let schema = Arc::new(Schema::new(vec![Field::new(
        "one",
        DataType::Float64,
        false,
    )]));
    let one = Arc::new(Float64Array::from(vec![1.0]));
    let batch = RecordBatch::try_new(schema, vec![one]).unwrap();
    let (released, _) = watch::channel(false);
    let gated = common::gated(batch, Gate::Open(released.clone()));
    (gated.table, released, gated.scans)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_push_waits_for_the_current_draw_then_invalidates_its_result() {
    let ctx = context();
    let log = log();
    let (table, released, scans) = gated();
    // The rest joins the table of the front with a table whose scan waits.
    let query = "FROM events |> AGGREGATE COUNT(*) AS n |> CROSS JOIN gate";
    let plan = plan_over(query, &log, &[("gate", table)]);
    let graph = charts(&ctx, &store(), &log, vec![plan.clone()]);
    graph.push(event("click")).await.unwrap();
    let running = {
        let graph = graph.clone();
        tokio::spawn(async move { graph.run(&none(), &none(), None).await })
    };
    until(|| scans.load(Ordering::SeqCst) == 1).await;
    // A draw holds the lane until its last scan completes.
    let mut pending = Box::pin(graph.push(event("click")));
    assert!(futures::poll!(&mut pending).is_pending());
    released.send_replace(true);
    assert!(pending.await.unwrap());
    let rows_of = |batches: &[RecordBatch]| rows(batches);
    let first = running.await.unwrap().unwrap();
    assert_eq!(rows_of(&first[0]), ["1|1.0"]);
    let inner = graph.graph().unwrap();
    let next = inner.run(&Inputs::default()).await.unwrap();
    assert!(!outcomes(&next).contains(&"hit"), "{:?}", outcomes(&next));
    assert_eq!(rows_of(&next.batches[0]), ["2|1.0"]);
    let again = inner.run(&Inputs::default()).await.unwrap();
    assert!(outcomes(&again).contains(&"hit"), "{:?}", outcomes(&again));
    assert_eq!(chart_rows(&graph).await[0], batch_rows(&plan, None).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_change_of_a_variable_while_a_run_computes_leaves_no_result_of_the_rows_before_it() {
    let ctx = context();
    let log = log();
    let (table, released, scans) = gated();
    let query = "FROM events |> WHERE x > @min_x |> AGGREGATE COUNT(*) AS n |> CROSS JOIN gate";
    let plan = plan_over(query, &log, &[("gate", table)]);
    let variable = ChartVariable {
        name: "min_x".to_string(),
        placeholder: "min_x".to_string(),
        value: ScalarValue::Float64(Some(380.0)),
    };
    let graph = charts(&ctx, &store(), &log, vec![plan.clone()])
        .with_variables(vec![variable], Vec::new())
        .unwrap();
    for frame in frames(600, 21) {
        graph.push(frame).await.unwrap();
    }
    let run = |min_x: f64| {
        let graph = graph.clone();
        let values = BTreeMap::from([("min_x".to_string(), ScalarValue::Float64(Some(min_x)))]);
        tokio::spawn(async move { graph.run(&none(), &values, None).await })
    };
    let want = |min_x: f64| {
        let value = (
            "min_x".to_string(),
            ScalarValue::Float64(Some(min_x)).into(),
        );
        batch_rows(&plan, Some(ParamValues::Map(HashMap::from([value]))))
    };
    let first = run(380.0);
    until(|| scans.load(Ordering::SeqCst) == 1).await;
    // A second draw cannot rebind the shared front under the first.
    let values = BTreeMap::from([("min_x".to_string(), ScalarValue::Float64(Some(420.0)))]);
    let clauses = none();
    let mut second = Box::pin(graph.run(&clauses, &values, None));
    assert!(futures::poll!(&mut second).is_pending());
    assert_eq!(scans.load(Ordering::SeqCst), 1);
    released.send_replace(true);
    assert_eq!(rows(&first.await.unwrap().unwrap()[0]), want(380.0).await);
    assert_eq!(rows(&second.await.unwrap()[0]), want(420.0).await);
    assert_ne!(want(380.0).await, want(420.0).await);
    // Each value has its rows again, and no run reads a result of the other's front.
    assert_eq!(
        rows(&run(380.0).await.unwrap().unwrap()[0]),
        want(380.0).await
    );
    assert_eq!(
        rows(&run(420.0).await.unwrap().unwrap()[0]),
        want(420.0).await
    );
}

/// `ChartGraph::fallbacks()` surfaces fallbacks recorded inside its streaming `Fronts`, not just
/// its `QueryGraph` rest plans.
#[tokio::test(flavor = "multi_thread")]
async fn chart_graph_fallbacks_includes_streaming_front_fallbacks() {
    use datafusion::{
        common::{config::ConfigOptions, DataFusionError, Result},
        execution::session_state::SessionStateBuilder,
        physical_optimizer::PhysicalOptimizerRule,
        physical_plan::ExecutionPlan,
        prelude::SessionContext,
    };

    #[derive(Debug)]
    struct RejectLiveExec;

    impl PhysicalOptimizerRule for RejectLiveExec {
        fn optimize(
            &self,
            plan: Arc<dyn ExecutionPlan>,
            _config: &ConfigOptions,
        ) -> Result<Arc<dyn ExecutionPlan>> {
            let mut found = false;
            let _ = datafusion::common::tree_node::TreeNode::apply(&plan, |node| {
                if node.name() == "LiveExec" {
                    found = true;
                }
                Ok(datafusion::common::tree_node::TreeNodeRecursion::Continue)
            });
            if found {
                return Err(DataFusionError::Plan(
                    "injected LiveExec failure for fallback observability test".into(),
                ));
            }
            Ok(plan)
        }
        fn name(&self) -> &str {
            "reject_live_exec"
        }
        fn schema_check(&self) -> bool {
            false
        }
    }

    let base_ctx = context();
    let state = SessionStateBuilder::new_from_existing(base_ctx.state())
        .with_physical_optimizer_rule(Arc::new(RejectLiveExec))
        .build();
    let ctx = SessionContext::new_with_state(state);
    let log = log();
    let query = "FROM events |> WHERE x > 0 |> AGGREGATE COUNT(*) AS n";
    let p = plan(query, &log);
    let graph = charts(&ctx, &store(), &log, vec![p.clone()]);
    graph.push(event("click")).await.unwrap();
    assert_eq!(chart_rows(&graph).await[0], batch_rows(&p, None).await);

    let fallbacks = graph.fallbacks();
    assert!(
        fallbacks
            .iter()
            .any(|msg| msg.contains("injected LiveExec failure")),
        "expected front fallback in ChartGraph::fallbacks(), got {fallbacks:?}"
    );
}
