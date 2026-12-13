//! The fronts of one plan, whose caller runs the rest: the tables that the rest reads, the tables
//! that a frame changes, and the rest's rows, which are the batch plan's.

mod common;

use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use avenger_streaming::{Fronts, Kind, Mode, Param, reads_events};
use common::{Random, batch_rows, batches, context, log, plan, session};
use datafusion::{
    arrow::{
        array::{AsArray, RecordBatch},
        datatypes::{DataType, TimestampMicrosecondType},
    },
    common::{ParamValues, ScalarValue, config::ConfigOptions, tree_node::Transformed},
    execution::session_state::SessionStateBuilder,
    logical_expr::{
        ColumnarValue, Filter, LogicalPlan, ScalarUDF, Volatility, create_udf,
        utils::{conjunction, split_conjunction_owned},
    },
    physical_optimizer::PhysicalOptimizerRule,
    physical_plan::ExecutionPlan,
    prelude::SessionContext,
};

/// The frames of a session that carry events.
fn frames(count: usize, seed: u64) -> Vec<RecordBatch> {
    batches(&session(count, seed, false))
        .into_iter()
        .filter(|f| f.num_rows() > 0)
        .collect()
}

/// The rows of `rest`, a plan without parameters.
async fn rest_rows(ctx: &SessionContext, rest: &LogicalPlan) -> Vec<String> {
    batch_rows(ctx, rest, None).await
}

/// A function that returns its argument, and the count of its calls. A plan calls it once for
/// each batch of rows, so the stages of a front call it once for the events of a frame.
fn counter() -> (ScalarUDF, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = calls.clone();
    let function = create_udf(
        "counted",
        vec![DataType::Boolean],
        DataType::Boolean,
        Volatility::Immutable,
        Arc::new(move |args: &[ColumnarValue]| {
            counted.fetch_add(1, Ordering::SeqCst);
            Ok(args[0].clone())
        }),
    );
    (function, calls)
}

/// `plan` with the first condition of each `WHERE` in a call of `function`. The conditions
/// that an `AND` joins to it stay beside the call.
fn counted(plan: &LogicalPlan, function: &ScalarUDF) -> LogicalPlan {
    let wrap = |node: LogicalPlan| match node {
        LogicalPlan::Filter(filter) => {
            let mut conditions = split_conjunction_owned(filter.predicate.clone());
            conditions[0] = function.call(vec![conditions[0].clone()]);
            let predicate = conjunction(conditions).expect("the conditions of a WHERE");
            let filter = Filter::try_new(predicate, filter.input.clone())?;
            Ok(Transformed::yes(LogicalPlan::Filter(filter)))
        }
        node => Ok(Transformed::no(node)),
    };
    plan.clone()
        .transform_down_with_subqueries(wrap)
        .unwrap()
        .data
}

/// `params` as the values that bind a plan.
fn bound(params: &HashMap<String, ScalarValue>) -> Option<ParamValues> {
    let values = (params.iter())
        .map(|(name, value)| (name.clone(), value.clone().into()))
        .collect();
    Some(ParamValues::Map(values))
}

#[tokio::test(flavor = "multi_thread")]
async fn the_rest_reads_the_table_of_each_front_which_changes_when_its_rows_do() {
    let ctx = context();
    let log = log();
    // Two fronts, of which the second keeps only the first event.
    let query = "FROM events |> WHERE type = 'click' |> AGGREGATE COUNT(*) AS n \
                 |> CROSS JOIN (FROM events |> ORDER BY seq |> LIMIT 1 |> SELECT type)";
    let plan = plan(query, &log);
    assert!(reads_events(&plan, &log.table()));
    let mut fronts = Fronts::new(&ctx, log.clone(), &plan, &|_| Param::Value).unwrap();
    assert_eq!(fronts.mode(), Mode::Streaming);
    assert_eq!(fronts.tables().len(), 2);
    assert!(!reads_events(fronts.rest(), &log.table()));
    // The first values of the parameters, of which the plan has none, give each table its
    // first rows.
    assert_eq!(fronts.apply().await.unwrap(), Vec::<usize>::new());
    assert_eq!(fronts.set_params(&HashMap::new()).await.unwrap(), [0, 1]);
    assert_eq!(fronts.apply().await.unwrap(), Vec::<usize>::new());
    let mut changes = [0, 0];
    for frame in frames(600, 7) {
        log.append(frame).await.unwrap();
        for table in fronts.apply().await.unwrap() {
            changes[table] += 1;
        }
        let want = batch_rows(&ctx, &plan, None).await;
        assert_eq!(rest_rows(&ctx, fronts.rest()).await, want);
    }
    // The clicks change the first table on some frames, and the first event the second once.
    assert!(changes[0] > 1, "{changes:?}");
    assert_eq!(changes[1], 1);
}

/// A `MATCH_RECOGNIZE` of the drags of the test sessions.
const DRAGS: &str = "FROM events \
    |> MATCH_RECOGNIZE(ORDER BY seq MEASURES min(seq) AS first, max(seq) AS last \
         PATTERN (down move+ up?) \
         DEFINE down AS type = 'pointerdown', move AS type = 'pointermove', up AS type = 'pointerup')";

#[tokio::test(flavor = "multi_thread")]
async fn a_front_keeps_its_latest_rows_for_equal_reads_beside_another_front() {
    let ctx = context();
    let log = log();
    // The clicks after a place, and the latest drag as a table that holds its order and limit,
    // which the rest reads twice.
    let query = format!(
        "FROM events |> WHERE type = 'click' AND seq > @least |> AGGREGATE COUNT(*) AS clicks \
         |> WITH latest AS ({DRAGS} |> ORDER BY last DESC |> LIMIT 1) \
         |> CROSS JOIN latest |> CROSS JOIN latest AS again"
    );
    let plan = plan(&query, &log);
    let mut params = HashMap::from([("least".to_string(), ScalarValue::Int64(Some(0)))]);
    let mut fronts = Fronts::new(&ctx, log.clone(), &plan, &|_| Param::Value).unwrap();
    assert_eq!(fronts.mode(), Mode::Streaming);
    // A table of the count, and one of the latest drag for both of its reads.
    assert_eq!(fronts.tables().len(), 2);
    assert_eq!(fronts.set_params(&params).await.unwrap(), [0, 1]);
    let frames = frames(2_000, 11);
    let half = frames.len() / 2;
    let mut drags = 0;
    for (index, frame) in frames.into_iter().enumerate() {
        log.append(frame).await.unwrap();
        drags += usize::from(fronts.apply().await.unwrap().contains(&1));
        if index == half {
            // A new value of the parameter of the count builds that front again, and the latest
            // drag keeps its rows.
            params.insert(
                "least".to_string(),
                ScalarValue::Int64(Some(log.len() as i64)),
            );
            assert_eq!(fronts.set_params(&params).await.unwrap(), [0]);
        }
        let want = batch_rows(&ctx, &plan, bound(&params)).await;
        assert_eq!(rest_rows(&ctx, fronts.rest()).await, want);
    }
    assert!(drags > 1, "{drags}");
}

#[tokio::test(flavor = "multi_thread")]
async fn two_fronts_of_one_plan_each_keep_their_latest_rows() {
    let ctx = context();
    let log = log();
    let query = format!(
        "{DRAGS} |> ORDER BY last DESC |> LIMIT 1 \
         |> UNION ALL ({DRAGS} |> WHERE last - first > 30 |> ORDER BY last DESC |> LIMIT 2 OFFSET 1)"
    );
    let plan = plan(&query, &log);
    let mut fronts = Fronts::new(&ctx, log.clone(), &plan, &|_| Param::Value).unwrap();
    assert_eq!(fronts.mode(), Mode::Streaming);
    assert_eq!(fronts.tables().len(), 2);
    fronts.set_params(&HashMap::new()).await.unwrap();
    let mut changes = [0, 0];
    for frame in frames(2_000, 5) {
        log.append(frame).await.unwrap();
        for table in fronts.apply().await.unwrap() {
            changes[table] += 1;
        }
        let want = batch_rows(&ctx, &plan, None).await;
        assert_eq!(rest_rows(&ctx, fronts.rest()).await, want);
    }
    // The long drags are fewer than the drags, so their table changes on fewer frames.
    assert!(changes[1] > 0 && changes[1] < changes[0], "{changes:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_rest_of_the_latest_matches_reads_one_table_of_their_rows() {
    let ctx = context();
    let log = log();
    let query = "FROM events \
        |> MATCH_RECOGNIZE(ORDER BY seq MEASURES min(seq) AS first, max(seq) AS last \
             PATTERN (down move+ up?) \
             DEFINE down AS type = 'pointerdown', move AS type = 'pointermove', up AS type = 'pointerup') \
        |> WHERE last - first > @least \
        |> ORDER BY last DESC |> LIMIT 1 |> SELECT first, last";
    let plan = plan(query, &log);
    let mut params = HashMap::from([("least".to_string(), ScalarValue::Int64(Some(0)))]);
    let mut fronts = Fronts::new(&ctx, log.clone(), &plan, &|_| Param::Value).unwrap();
    assert_eq!(fronts.mode(), Mode::Streaming);
    assert_eq!(fronts.tables().len(), 1);
    assert_eq!(fronts.reads().into_iter().collect::<Vec<_>>(), ["least"]);
    let error = fronts.set_params(&HashMap::new()).await.err().unwrap();
    assert!(
        error
            .to_string()
            .contains("reads the parameter `least`, which has no value"),
        "{error}"
    );
    assert_eq!(fronts.set_params(&params).await.unwrap(), [0]);
    let (mut changed, mut frames_seen) = (0, 0);
    for frame in frames(2_000, 11) {
        log.append(frame).await.unwrap();
        frames_seen += 1;
        changed += fronts.apply().await.unwrap().len();
        let want = batch_rows(&ctx, &plan, bound(&params)).await;
        assert_eq!(rest_rows(&ctx, fronts.rest()).await, want);
    }
    // The frames between two drags change no row of the latest one.
    assert!(
        changed > 0 && changed < frames_seen,
        "{changed} of {frames_seen}"
    );
    // A parameter of the stages of the rest gives the table other rows, from every final match:
    // no drag is that long.
    params.insert("least".to_string(), ScalarValue::Int64(Some(100_000)));
    assert_eq!(fronts.set_params(&params).await.unwrap(), [0]);
    let want = batch_rows(&ctx, &plan, bound(&params)).await;
    assert_eq!(rest_rows(&ctx, fronts.rest()).await, want);
    assert_eq!(
        fronts.set_params(&params).await.unwrap(),
        Vec::<usize>::new()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_rest_reads_the_table_of_one_front_at_each_of_its_equal_reads() {
    let ctx = context();
    let drags = "FROM events \
        |> MATCH_RECOGNIZE(ORDER BY seq MEASURES min(seq) AS first, max(seq) AS last \
             PATTERN (down move+ up?) \
             DEFINE down AS type = 'pointerdown', move AS type = 'pointermove', up AS type = 'pointerup')";
    let queries = [
        // An aggregate at two places.
        (
            "FROM one_row |> WITH clicks AS (FROM events |> WHERE type = 'click' |> AGGREGATE COUNT(*) AS n GROUP BY target) \
             |> SELECT (FROM clicks |> AGGREGATE MAX(n) AS most) AS most, (FROM clicks |> AGGREGATE COUNT(*) AS targets) AS targets"
                .to_string(),
            vec![0],
        ),
        // A pattern at two places, of which the first reads its latest match and the second
        // reads every match: the front exposes both its full slot table and its `Latest` table.
        (
            format!(
                "FROM one_row |> WITH drags AS ({drags}) \
                 |> SELECT (FROM drags |> ORDER BY last DESC |> LIMIT 1 |> SELECT last - first) AS latest, \
                           (FROM drags |> AGGREGATE COUNT(*) AS n) AS drags"
            ),
            vec![0, 1],
        ),
    ];
    for (query, initial_tables) in queries {
        let log = log();
        let plan = plan(&query, &log);
        let mut fronts = Fronts::new(&ctx, log.clone(), &plan, &|_| Param::Value).unwrap();
        assert_eq!(fronts.mode(), Mode::Streaming, "{query}");
        assert_eq!(fronts.tables().len(), initial_tables.len(), "{query}");
        assert_eq!(
            fronts.set_params(&HashMap::new()).await.unwrap(),
            initial_tables
        );
        for frame in frames(1_500, 5) {
            log.append(frame).await.unwrap();
            fronts.apply().await.unwrap();
            let want = batch_rows(&ctx, &plan, None).await;
            assert_eq!(rest_rows(&ctx, fronts.rest()).await, want, "{query}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_plans_of_one_log_run_an_equal_front_once() {
    let ctx = context();
    let log = log();
    let (function, calls) = counter();
    let drags = "FROM events |> WHERE type IN ('pointerdown', 'pointermove', 'pointerup') \
        |> MATCH_RECOGNIZE(ORDER BY seq MEASURES min(seq) AS first, max(seq) AS last \
             PATTERN (down move+ up?) \
             DEFINE down AS type = 'pointerdown', move AS type = 'pointermove', up AS type = 'pointerup')";
    // The latest drag, whose plan keeps the first final rows of its order, and a plan of two
    // fronts that reads every drag.
    let queries = [
        format!("{drags} |> ORDER BY last DESC |> LIMIT 1 |> SELECT first, last"),
        format!(
            "{drags} |> AGGREGATE COUNT(*) AS drags, SUM(last - first) AS length \
             |> CROSS JOIN (FROM events |> AGGREGATE COUNT(*) AS events)"
        ),
    ];
    let plans: Vec<LogicalPlan> = (queries.iter())
        .map(|query| counted(&plan(query, &log), &function))
        .collect();
    let mut all = Vec::new();
    for (plan, tables) in plans.iter().zip([1, 2]) {
        let mut fronts = Fronts::new(&ctx, log.clone(), plan, &|_| Param::Value).unwrap();
        assert_eq!(fronts.mode(), Mode::Streaming);
        assert_eq!(fronts.tables().len(), tables);
        fronts.set_params(&HashMap::new()).await.unwrap();
        all.push(fronts);
    }
    // The stages of the pattern, the one `WHERE` of both plans, run once for the events of a
    // frame, and each plan has the rows of its batch plan.
    let (mut frames_seen, mut stage_runs) = (0, 0);
    for frame in frames(2_000, 13) {
        log.append(frame).await.unwrap();
        frames_seen += 1;
        let before = calls.load(Ordering::SeqCst);
        for fronts in &mut all {
            fronts.apply().await.unwrap();
        }
        stage_runs += calls.load(Ordering::SeqCst) - before;
        for (fronts, plan) in all.iter().zip(&plans) {
            let want = batch_rows(&ctx, plan, None).await;
            assert_eq!(rest_rows(&ctx, fronts.rest()).await, want);
        }
    }
    assert_eq!(stage_runs, frames_seen);
    // A plan that comes later holds the run with its events, which the stages do not read again.
    let before = calls.load(Ordering::SeqCst);
    let mut late = Fronts::new(&ctx, log.clone(), &plans[1], &|_| Param::Value).unwrap();
    assert_eq!(late.set_params(&HashMap::new()).await.unwrap(), [0, 1]);
    assert_eq!(calls.load(Ordering::SeqCst), before);
    let want = batch_rows(&ctx, &plans[1], None).await;
    assert_eq!(rest_rows(&ctx, late.rest()).await, want);
    // Without a plan that holds it, the log drops the run, and a new plan reads the log again.
    drop((all, late));
    let before = calls.load(Ordering::SeqCst);
    let mut again = Fronts::new(&ctx, log.clone(), &plans[0], &|_| Param::Value).unwrap();
    again.set_params(&HashMap::new()).await.unwrap();
    assert!(calls.load(Ordering::SeqCst) > before);
    let want = batch_rows(&ctx, &plans[0], None).await;
    assert_eq!(rest_rows(&ctx, again.rest()).await, want);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_plans_share_a_front_while_the_values_that_it_reads_are_equal() {
    let ctx = context();
    let log = log();
    let (function, calls) = counter();
    let query = "FROM events |> WHERE x > @min_x |> AGGREGATE COUNT(*) AS n, MAX(x) AS hi";
    let plan = counted(&plan(query, &log), &function);
    let value = |x: f64| HashMap::from([("min_x".to_string(), ScalarValue::Float64(Some(x)))]);
    let mut params = [value(380.0), value(420.0)];
    let mut all = Vec::new();
    for params in &params {
        let mut fronts = Fronts::new(&ctx, log.clone(), &plan, &|_| Param::Value).unwrap();
        assert_eq!(fronts.mode(), Mode::Streaming);
        fronts.set_params(params).await.unwrap();
        all.push(fronts);
    }
    let frames = frames(1_200, 17);
    let (first, rest) = frames.split_at(frames.len() / 3);
    let (second, third) = rest.split_at(rest.len() / 2);
    // The stage runs of the frames `frames`, after which each plan has the rows of its batch
    // plan with its own value.
    async fn runs(
        frames: &[RecordBatch],
        all: &mut [Fronts],
        params: &[HashMap<String, ScalarValue>],
        calls: &AtomicUsize,
        (ctx, log, plan): (&SessionContext, &avenger_streaming::EventLog, &LogicalPlan),
    ) -> usize {
        let mut stage_runs = 0;
        for frame in frames {
            log.append(frame.clone()).await.unwrap();
            let before = calls.load(Ordering::SeqCst);
            for fronts in all.iter_mut() {
                fronts.apply().await.unwrap();
            }
            stage_runs += calls.load(Ordering::SeqCst) - before;
            for (fronts, params) in all.iter().zip(params) {
                let want = batch_rows(ctx, plan, bound(params)).await;
                assert_eq!(rest_rows(ctx, fronts.rest()).await, want);
            }
        }
        stage_runs
    }
    let of = (&ctx, &log, &plan);
    // Two values: a run for each plan.
    assert_eq!(
        runs(first, &mut all, &params, &calls, of).await,
        2 * first.len()
    );
    // The value of the first plan for the second: one run, which the first plan holds already.
    params[1] = params[0].clone();
    let before = calls.load(Ordering::SeqCst);
    assert_eq!(all[1].set_params(&params[1]).await.unwrap(), [0]);
    assert_eq!(calls.load(Ordering::SeqCst), before);
    assert_eq!(
        runs(second, &mut all, &params, &calls, of).await,
        second.len()
    );
    // Another value for the first plan: a new run for it, from the events of the log, and the
    // second plan keeps the run and its rows.
    params[0] = value(450.0);
    assert_eq!(all[0].set_params(&params[0]).await.unwrap(), [0]);
    assert_eq!(
        runs(third, &mut all, &params, &calls, of).await,
        2 * third.len()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_that_doesnt_split_is_its_own_rest_over_the_table_of_the_log() {
    let ctx = context();
    let log = log();
    let query =
        "FROM events AS e |> JOIN events AS f ON e.seq = f.seq + 1 |> AGGREGATE COUNT(*) AS n";
    let plan = plan(query, &log);
    let mut fronts = Fronts::new(&ctx, log.clone(), &plan, &|_| Param::Value).unwrap();
    assert!(matches!(fronts.mode(), Mode::Batch(_)));
    assert_eq!(fronts.rest(), &plan);
    let [table] = fronts.tables() else {
        panic!("one table");
    };
    assert!(std::ptr::addr_eq(
        std::sync::Arc::as_ptr(table),
        std::sync::Arc::as_ptr(&log.table())
    ));
    assert_eq!(fronts.apply().await.unwrap(), Vec::<usize>::new());
    log.append(frames(10, 3)[0].clone()).await.unwrap();
    assert_eq!(fronts.apply().await.unwrap(), [0]);
    assert_eq!(fronts.apply().await.unwrap(), Vec::<usize>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_whose_front_reads_a_state_is_its_own_rest() {
    let ctx = context();
    let log = log();
    let query = "FROM events |> WHERE x > @min_x |> AGGREGATE COUNT(*) AS n";
    let plan = plan(query, &log);
    let param = |name: &str| match name {
        "min_x" => Param::State,
        _ => Param::Value,
    };
    let fronts = Fronts::new(&ctx, log.clone(), &plan, &param).unwrap();
    let Mode::Batch(reasons) = fronts.mode() else {
        panic!("a batch plan");
    };
    let kinds: Vec<Kind> = reasons.iter().map(|reason| reason.kind).collect();
    assert_eq!(kinds, [Kind::SelectionState]);
    assert!(reasons[0].message.contains("`$min_x`"));
    assert_eq!(fronts.rest(), &plan);
    assert!(fronts.reads().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_fronts_built_after_events_hold_them() {
    let ctx = context();
    let log = log();
    for frame in frames(5_000, 3) {
        log.append(frame).await.unwrap();
    }
    let query = "FROM events |> WHERE type = 'click' |> AGGREGATE COUNT(*) AS n GROUP BY target";
    let plan = plan(query, &log);
    let mut fronts = Fronts::new(&ctx, log.clone(), &plan, &|_| Param::Value).unwrap();
    assert_eq!(fronts.set_params(&HashMap::new()).await.unwrap(), [0]);
    let want = batch_rows(&ctx, &plan, None).await;
    assert_eq!(rest_rows(&ctx, fronts.rest()).await, want);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_fronts_of_a_session_of_several_partitions_read_a_frame_in_its_order() {
    // A catch-up of more rows than a batch, which a session of several partitions would deal
    // to its partitions in turn.
    let ctx = datafusion::prelude::SessionContext::new_with_config(
        datafusion::prelude::SessionConfig::new().with_target_partitions(8),
    );
    avenger_sql::register(&ctx).unwrap();
    let log = log();
    for frame in frames(30_000, 9) {
        log.append(frame).await.unwrap();
    }
    let query = "FROM events |> WHERE type IN ('pointerdown', 'pointermove', 'pointerup') \
        |> MATCH_RECOGNIZE(ORDER BY seq MEASURES min(seq) AS first, max(seq) AS last \
             PATTERN (down move+ up?) \
             DEFINE down AS type = 'pointerdown', move AS type = 'pointermove', up AS type = 'pointerup') \
        |> AGGREGATE COUNT(*) AS drags, SUM(last - first) AS length";
    let plan = plan(query, &log);
    let mut fronts = Fronts::new(&ctx, log.clone(), &plan, &|_| Param::Value).unwrap();
    assert_eq!(fronts.mode(), Mode::Streaming);
    fronts.set_params(&HashMap::new()).await.unwrap();
    let want = batch_rows(&context(), &plan, None).await;
    assert_eq!(rest_rows(&context(), fronts.rest()).await, want);
}

/// A rule of the physical optimizer that counts the plans that it gets and changes nothing.
#[derive(Debug, Default)]
struct Counted(AtomicUsize);

impl PhysicalOptimizerRule for Counted {
    fn optimize(
        &self,
        plan: Arc<dyn ExecutionPlan>,
        _config: &ConfigOptions,
    ) -> datafusion::common::Result<Arc<dyn ExecutionPlan>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(plan)
    }

    fn name(&self) -> &str {
        "counted"
    }

    fn schema_check(&self) -> bool {
        true
    }
}

/// The plans of the fronts over the rows of a frame each plan their physical plan once, in the
/// session of small plans, and run it again at each frame, with the rows of the batch plan. The
/// latest matches run five such plans: the stages, the conditions and the measures of the
/// matches, and the stages and the order of the latest rows.
#[tokio::test(flavor = "multi_thread")]
async fn the_plans_of_the_fronts_plan_their_physical_plans_once() {
    let counted = Arc::new(Counted::default());
    let state = SessionStateBuilder::new_from_existing(context().state())
        .with_physical_optimizer_rule(counted.clone())
        .build();
    let ctx = SessionContext::new_with_state(state);
    let log = log();
    let query = "FROM events \
        |> MATCH_RECOGNIZE(ORDER BY seq MEASURES min(seq) AS first, max(seq) AS last \
             PATTERN (down move+ up?) \
             DEFINE down AS type = 'pointerdown', move AS type = 'pointermove', up AS type = 'pointerup') \
        |> WHERE last - first > @least \
        |> ORDER BY last DESC |> LIMIT 1 |> SELECT first, last";
    let plan = plan(query, &log);
    let params = HashMap::from([("least".to_string(), ScalarValue::Int64(Some(0)))]);
    let mut fronts = Fronts::new(&ctx, log.clone(), &plan, &|_| Param::Value).unwrap();
    fronts.set_params(&params).await.unwrap();
    let (mut planned, mut frames_seen) = (0, 0);
    for frame in frames(2_000, 11) {
        log.append(frame).await.unwrap();
        frames_seen += 1;
        let before = counted.0.load(Ordering::SeqCst);
        fronts.apply().await.unwrap();
        planned += counted.0.load(Ordering::SeqCst) - before;
        let want = batch_rows(&ctx, &plan, bound(&params)).await;
        assert_eq!(rest_rows(&ctx, fronts.rest()).await, want);
    }
    assert!(frames_seen > 100, "{frames_seen}");
    assert!(planned <= 5, "{planned} plans in {frames_seen} frames");
    assert!(fronts.fallbacks().is_empty(), "{:?}", fronts.fallbacks());
}

/// A value of the column `ts` of the events.
fn time(micros: Option<i64>) -> ScalarValue {
    ScalarValue::TimestampMicrosecond(micros, Some("UTC".into()))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_front_with_a_bound_has_the_rows_of_the_batch_plan() {
    let ctx = context();
    let log = log();
    // The frames of a session in another order, so the times of the events of the log neither
    // rise nor fall, and a search that takes the log as ordered by time loses events.
    let mut frames = frames(20_000, 23);
    let mut random = Random(41);
    for index in (1..frames.len()).rev() {
        frames.swap(index, random.below(index as u64 + 1) as usize);
    }
    let (first, later) = frames.split_at(frames.len() * 3 / 4);
    for frame in first {
        log.append(frame.clone()).await.unwrap();
    }
    let times = |frames: &[RecordBatch]| -> Vec<i64> {
        let mut times: Vec<i64> = (frames.iter())
            .flat_map(|frame| {
                let column = frame.column(0);
                column
                    .as_primitive::<TimestampMicrosecondType>()
                    .values()
                    .to_vec()
            })
            .collect();
        times.sort();
        times
    };
    // The values of each column: before every event, at the first, inside, at the last, after
    // every event, and `NULL`.
    let values = |log: &avenger_streaming::EventLog, frames: &[RecordBatch]| {
        let events = log.len() as i64;
        let seqs = [0, 1, events / 3, events - 40, events, events + 1];
        let mut seqs: Vec<ScalarValue> = seqs.into_iter().map(|n| n.into()).collect();
        seqs.push(ScalarValue::Int64(None));
        let all = times(frames);
        let last = all.len() - 1;
        let places = [0, all.len() / 3, last - 40, last];
        let mut at: Vec<ScalarValue> = vec![time(Some(all[0] - 1)), time(Some(all[last] + 1))];
        at.extend(places.into_iter().map(|place| time(Some(all[place]))));
        at.push(time(None));
        // A value of another unit, which the plan casts to the unit of the column.
        at.push(ScalarValue::TimestampMillisecond(
            Some(all[last / 2] / 1_000),
            Some("UTC".into()),
        ));
        (seqs, at)
    };
    let reduce = "AGGREGATE COUNT(*) AS n, MIN(seq) AS first, MAX(seq) AS last, MIN(x) AS low, MAX(x) AS high";
    let mut all = Vec::new();
    for column in ["seq", "ts"] {
        for comparison in [">=", ">", "=", "<=", "<"] {
            let query = format!("FROM events |> WHERE {column} {comparison} @v |> {reduce}");
            let plan = plan(&query, &log);
            let fronts = Fronts::new(&ctx, log.clone(), &plan, &|_| Param::Value).unwrap();
            assert_eq!(fronts.mode(), Mode::Streaming, "{query}");
            all.push((column, query, plan, fronts));
        }
    }
    // Each value in turn: a new run of the front, over the events of the log.
    async fn check(
        ctx: &SessionContext,
        (query, plan, fronts): (&str, &LogicalPlan, &mut Fronts),
        value: &ScalarValue,
    ) {
        let params = HashMap::from([("v".to_string(), value.clone())]);
        fronts.set_params(&params).await.unwrap();
        let want = batch_rows(ctx, plan, bound(&params)).await;
        assert_eq!(rest_rows(ctx, fronts.rest()).await, want, "{query} {value}");
    }
    let (seqs, at) = values(&log, first);
    for (column, query, plan, fronts) in &mut all {
        for value in if *column == "seq" { &seqs } else { &at } {
            check(&ctx, (query, plan, fronts), value).await;
        }
    }
    // The frames after: each run reads the events of a frame, which its bound keeps or not.
    for (column, query, plan, fronts) in &mut all {
        let value = if *column == "seq" { &seqs[3] } else { &at[3] };
        check(&ctx, (query, plan, fronts), value).await;
    }
    let values_at_3 = (seqs[3].clone(), at[3].clone());
    for (index, frame) in later.iter().enumerate() {
        log.append(frame.clone()).await.unwrap();
        if index % 97 != 0 && index + 1 != later.len() {
            continue;
        }
        for (column, query, plan, fronts) in &mut all {
            fronts.apply().await.unwrap();
            let value = if *column == "seq" {
                &values_at_3.0
            } else {
                &values_at_3.1
            };
            let params = HashMap::from([("v".to_string(), value.clone())]);
            let want = batch_rows(&ctx, plan, bound(&params)).await;
            assert_eq!(
                rest_rows(&ctx, fronts.rest()).await,
                want,
                "{query} {value}"
            );
        }
    }
    // New values once the log merged the batches of those frames.
    let (seqs, at) = values(&log, &frames);
    for (column, query, plan, fronts) in &mut all {
        for value in if *column == "seq" { &seqs } else { &at } {
            check(&ctx, (query, plan, fronts), value).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_run_with_a_lower_bound_reads_the_latest_batches_of_the_log() {
    let ctx = context();
    let log = log();
    let (function, calls) = counter();
    let query = "FROM events |> WHERE type != 'none' AND seq > @after |> AGGREGATE COUNT(*) AS n";
    let plan = counted(&plan(query, &log), &function);
    let mut fronts = Fronts::new(&ctx, log.clone(), &plan, &|_| Param::Value).unwrap();
    assert_eq!(fronts.mode(), Mode::Streaming);
    // The calls of the stages of a new run for the value `after`, which has the rows of the
    // batch plan.
    async fn runs(
        after: i64,
        fronts: &mut Fronts,
        calls: &AtomicUsize,
        (ctx, plan): (&SessionContext, &LogicalPlan),
    ) -> usize {
        let params = HashMap::from([("after".to_string(), ScalarValue::Int64(Some(after)))]);
        let before = calls.load(Ordering::SeqCst);
        fronts.set_params(&params).await.unwrap();
        let runs = calls.load(Ordering::SeqCst) - before;
        let want = batch_rows(ctx, plan, bound(&params)).await;
        assert_eq!(rest_rows(ctx, fronts.rest()).await, want);
        runs
    }
    let frames = frames(120_000, 29);
    let (short, long) = frames.split_at(frames.len() / 4);
    // A value near the latest events: the stages read the batches at the end of the log, in a
    // short log and in a long one.
    for frames in [short, long] {
        for frame in frames {
            log.append(frame.clone()).await.unwrap();
        }
        let events = log.len() as i64;
        let near = runs(events - 100, &mut fronts, &calls, (&ctx, &plan)).await;
        assert!((1..=2).contains(&near), "{near} of {events}");
    }
    // A value before every event: the stages read the whole log.
    let whole = runs(0, &mut fronts, &calls, (&ctx, &plan)).await;
    assert!(whole > 10, "{whole}");
    // A bound of the time of the events, a second before the latest of them.
    let query = "FROM events |> WHERE type != 'none' AND ts >= @since |> AGGREGATE COUNT(*) AS n";
    let plan = counted(&common::plan(query, &log), &function);
    let mut fronts = Fronts::new(&ctx, log.clone(), &plan, &|_| Param::Value).unwrap();
    let latest = frames[frames.len() - 1].column(0);
    let latest = latest.as_primitive::<TimestampMicrosecondType>().value(0);
    let params = HashMap::from([("since".to_string(), time(Some(latest - 1_000_000)))]);
    let before = calls.load(Ordering::SeqCst);
    fronts.set_params(&params).await.unwrap();
    let near = calls.load(Ordering::SeqCst) - before;
    assert!((1..=2).contains(&near), "{near}");
    let want = batch_rows(&ctx, &plan, bound(&params)).await;
    assert_eq!(rest_rows(&ctx, fronts.rest()).await, want);
}

#[test]
fn fronts_rejects_param_constant() {
    let ctx = context();
    let log = log();
    let plan = plan(
        "DECLARE n INT64 DEFAULT 2;\nFROM events |> ORDER BY seq DESC |> LIMIT n",
        &log,
    );
    let constant = |name: &str| match name {
        "__var_n" => Param::Constant,
        _ => Param::Value,
    };
    let err = Fronts::new(&ctx, log, &plan, &constant)
        .err()
        .expect("Fronts::new must reject Param::Constant");
    assert!(
        err.to_string().contains("Param::Constant"),
        "unexpected error: {err}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn two_fronts_share_match_recognize_run_with_different_latest_caches() {
    let ctx = context();
    let log = log();
    let base = "FROM events \
        |> MATCH_RECOGNIZE(ORDER BY seq MEASURES min(seq) AS first, max(seq) AS last \
             PATTERN (down move+ up?) \
             DEFINE down AS type = 'pointerdown', move AS type = 'pointermove', up AS type = 'pointerup')";
    let query_a = format!("{base} |> WHERE last - first > @least |> ORDER BY last DESC |> LIMIT 1");
    let query_b = format!("{base} |> ORDER BY first ASC |> LIMIT 2 OFFSET 1");
    let plan_a = plan(&query_a, &log);
    let plan_b = plan(&query_b, &log);

    let mut fronts_a = Fronts::new(&ctx, log.clone(), &plan_a, &|_| Param::Value).unwrap();
    let mut fronts_b = Fronts::new(&ctx, log.clone(), &plan_b, &|_| Param::Value).unwrap();
    assert_eq!(fronts_a.mode(), Mode::Streaming);
    assert_eq!(fronts_b.mode(), Mode::Streaming);

    let mut params_a = HashMap::from([("least".to_string(), ScalarValue::Int64(Some(1)))]);
    fronts_a.set_params(&params_a).await.unwrap();
    fronts_b.set_params(&HashMap::new()).await.unwrap();

    for (i, frame) in frames(300, 17).into_iter().enumerate() {
        log.append(frame).await.unwrap();
        if i == 5 {
            params_a.insert("least".to_string(), ScalarValue::Int64(Some(3)));
            fronts_a.set_params(&params_a).await.unwrap();
        } else {
            fronts_a.apply().await.unwrap();
        }
        fronts_b.apply().await.unwrap();

        let want_a = batch_rows(&ctx, &plan_a, bound(&params_a)).await;
        let want_b = batch_rows(&ctx, &plan_b, None).await;
        assert_eq!(
            rest_rows(&ctx, fronts_a.rest()).await,
            want_a,
            "frame {i} a"
        );
        assert_eq!(
            rest_rows(&ctx, fronts_b.rest()).await,
            want_b,
            "frame {i} b"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn set_params_error_leaves_state_intact_for_retry_with_identical_params() {
    let ctx = context();
    let log = log();
    let query = "FROM events \
        |> WHERE x > @a \
        |> AGGREGATE COUNT(*) AS n \
        |> CROSS JOIN ( \
             FROM events \
             |> MATCH_RECOGNIZE(ORDER BY seq MEASURES min(seq) AS first, max(seq) AS last \
                  PATTERN (down move+ up?) \
                  DEFINE down AS type = 'pointerdown', move AS type = 'pointermove', up AS type = 'pointerup') \
             |> WHERE last - first > @b \
             |> ORDER BY last DESC |> LIMIT 1 \
           )";
    let plan = plan(query, &log);
    let mut fronts = Fronts::new(&ctx, log.clone(), &plan, &|_| Param::Value).unwrap();
    assert_eq!(fronts.mode(), Mode::Streaming);

    // An error on the first prepare leaves `prepared = false` and `params` uncommitted, so
    // retrying with identical params fails again instead of skipping `prepare()`.
    let bad = HashMap::from([
        ("a".to_string(), ScalarValue::Float64(Some(0.0))),
        (
            "b".to_string(),
            ScalarValue::Utf8(Some("not_an_int".into())),
        ),
    ]);
    assert!(fronts.set_params(&bad).await.is_err());
    assert!(fronts.set_params(&bad).await.is_err());

    // Valid params succeed and apply events.
    let good = HashMap::from([
        ("a".to_string(), ScalarValue::Float64(Some(0.0))),
        ("b".to_string(), ScalarValue::Int64(Some(0))),
    ]);
    fronts.set_params(&good).await.unwrap();
    for frame in frames(200, 19).into_iter().take(4) {
        log.append(frame).await.unwrap();
        fronts.apply().await.unwrap();
    }
    let want = batch_rows(&ctx, &plan, bound(&good)).await;
    assert_eq!(rest_rows(&ctx, fronts.rest()).await, want);

    // A later mid-prepare error (front 0 changes `@a` and succeeds; front 1's latest stages fail
    // on `@b`) leaves both `params` and front 0's run uncommitted, so retrying with the exact
    // same failing params fails again and continuing with the previous state still matches `good`.
    let mid_bad = HashMap::from([
        ("a".to_string(), ScalarValue::Float64(Some(10.0))),
        ("b".to_string(), ScalarValue::Utf8(Some("still_bad".into()))),
    ]);
    assert!(fronts.set_params(&mid_bad).await.is_err());
    assert!(fronts.set_params(&mid_bad).await.is_err());

    // Applying a new frame still runs against the intact `good` runs and caches.
    for frame in frames(200, 19).into_iter().skip(4).take(2) {
        log.append(frame).await.unwrap();
        fronts.apply().await.unwrap();
    }
    let want_after = batch_rows(&ctx, &plan, bound(&good)).await;
    assert_eq!(rest_rows(&ctx, fronts.rest()).await, want_after);
}

#[tokio::test(flavor = "multi_thread")]
async fn latest_limit_zero_over_match_recognize() {
    let ctx = context();
    let log = log();
    for suffix in ["LIMIT 0", "LIMIT 0 OFFSET 2"] {
        let query = format!(
            "FROM events \
             |> MATCH_RECOGNIZE(ORDER BY seq MEASURES min(seq) AS first, max(seq) AS last \
                  PATTERN (down move+ up?) \
                  DEFINE down AS type = 'pointerdown', move AS type = 'pointermove', up AS type = 'pointerup') \
             |> ORDER BY last DESC |> {suffix}"
        );
        let plan = plan(&query, &log);
        let mut fronts = Fronts::new(&ctx, log.clone(), &plan, &|_| Param::Value).unwrap();
        assert_eq!(fronts.mode(), Mode::Streaming);
        assert!(
            fronts
                .rest()
                .display_indent()
                .to_string()
                .contains("TableScan: limited"),
            "{suffix}"
        );
        fronts.set_params(&HashMap::new()).await.unwrap();
        for frame in frames(150, 23).into_iter().take(3) {
            log.append(frame).await.unwrap();
            fronts.apply().await.unwrap();
            let want = batch_rows(&ctx, &plan, None).await;
            assert_eq!(rest_rows(&ctx, fronts.rest()).await, want, "{suffix}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn aliased_multi_read_of_match_recognize_shares_latest_and_matches_batch() {
    let ctx = context();
    let log = log();
    let query = "\
        CREATE VIEW drags AS ( \
            FROM events \
            |> MATCH_RECOGNIZE(ORDER BY seq MEASURES min(seq) AS first, max(seq) AS last \
                 PATTERN (down move+ up?) \
                 DEFINE down AS type = 'pointerdown', move AS type = 'pointermove', up AS type = 'pointerup') \
        ); \
        FROM drags AS a |> ORDER BY a.last DESC |> LIMIT 1 |> SELECT a.first AS a_first, a.last AS a_last \
        |> CROSS JOIN ( \
            FROM drags AS b |> ORDER BY b.last DESC |> LIMIT 1 |> SELECT b.first AS b_first, b.last AS b_last \
        )";
    let plan = plan(query, &log);
    let mut fronts = Fronts::new(&ctx, log.clone(), &plan, &|_| Param::Value).unwrap();
    assert_eq!(fronts.mode(), Mode::Streaming);
    assert!(
        fronts
            .rest()
            .display_indent()
            .to_string()
            .contains("TableScan: limited")
    );
    fronts.set_params(&HashMap::new()).await.unwrap();
    for frame in frames(200, 29).into_iter().take(5) {
        log.append(frame).await.unwrap();
        fronts.apply().await.unwrap();
        let want = batch_rows(&ctx, &plan, None).await;
        assert_eq!(rest_rows(&ctx, fronts.rest()).await, want);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn runtime_pruning_on_expression_and_between_bounds() {
    let ctx = context();
    let log = log();
    let frames = frames(120_000, 31);
    for frame in &frames {
        log.append(frame.clone()).await.unwrap();
    }
    let events = log.len() as i64;
    let latest = frames[frames.len() - 1].column(0);
    let latest = latest.as_primitive::<TimestampMicrosecondType>().value(0);

    // Arithmetic expression on `seq`: `seq > @after - 10` prunes earlier batches and matches batch.
    let (function, calls) = counter();
    let query =
        "FROM events |> WHERE type != 'none' AND seq > @after - 10 |> AGGREGATE COUNT(*) AS n";
    let plan = counted(&common::plan(query, &log), &function);
    let mut fronts = Fronts::new(&ctx, log.clone(), &plan, &|_| Param::Value).unwrap();
    let params = HashMap::from([("after".to_string(), ScalarValue::Int64(Some(events - 90)))]);
    let before = calls.load(Ordering::SeqCst);
    fronts.set_params(&params).await.unwrap();
    let near = calls.load(Ordering::SeqCst) - before;
    assert!((1..=2).contains(&near), "{near} of {events}");
    let want = batch_rows(&ctx, &plan, bound(&params)).await;
    assert_eq!(rest_rows(&ctx, fronts.rest()).await, want);

    // Interval arithmetic on `ts`: `ts >= @since - INTERVAL 1 SECOND` prunes earlier batches.
    let query = "FROM events |> WHERE type != 'none' AND ts >= CAST(@since AS TIMESTAMP) - INTERVAL 1 SECOND |> AGGREGATE COUNT(*) AS n";
    let plan = counted(&common::plan(query, &log), &function);
    let mut fronts = Fronts::new(&ctx, log.clone(), &plan, &|_| Param::Value).unwrap();
    let params = HashMap::from([("since".to_string(), time(Some(latest)))]);
    let before = calls.load(Ordering::SeqCst);
    fronts.set_params(&params).await.unwrap();
    let near = calls.load(Ordering::SeqCst) - before;
    assert!((1..=2).contains(&near), "{near}");
    let want = batch_rows(&ctx, &plan, bound(&params)).await;
    assert_eq!(rest_rows(&ctx, fronts.rest()).await, want);

    // `BETWEEN` on `seq`: prunes batches outside `[lo, hi]` on both sides.
    let query = "FROM events |> WHERE type != 'none' AND seq BETWEEN @lo AND @hi |> AGGREGATE COUNT(*) AS n";
    let plan = counted(&common::plan(query, &log), &function);
    let mut fronts = Fronts::new(&ctx, log.clone(), &plan, &|_| Param::Value).unwrap();
    let mid = events / 2;
    let params = HashMap::from([
        ("lo".to_string(), ScalarValue::Int64(Some(mid))),
        ("hi".to_string(), ScalarValue::Int64(Some(mid + 100))),
    ]);
    let before = calls.load(Ordering::SeqCst);
    fronts.set_params(&params).await.unwrap();
    let window = calls.load(Ordering::SeqCst) - before;
    assert!((1..=2).contains(&window), "{window} of {events}");
    let want = batch_rows(&ctx, &plan, bound(&params)).await;
    assert_eq!(rest_rows(&ctx, fronts.rest()).await, want);
}

#[tokio::test(flavor = "multi_thread")]
async fn bounded_rebuild_on_match_recognize_with_latest() {
    let ctx = context();
    let log = log();
    let frames = frames(12_000, 37);
    let (first, later) = frames.split_at(frames.len() * 3 / 4);
    for frame in first {
        log.append(frame.clone()).await.unwrap();
    }
    let query = "\
        FROM events \
        |> WHERE ts >= @since \
        |> MATCH_RECOGNIZE( \
             ORDER BY seq \
             MEASURES min(seq) AS first, max(seq) AS last, max(ts) AS ended \
             PATTERN (down move+ up?) \
             DEFINE down AS type = 'pointerdown', move AS type = 'pointermove', up AS type = 'pointerup' \
           ) \
        |> ORDER BY last DESC |> LIMIT 1";
    let plan = plan(query, &log);
    let mut fronts = Fronts::new(&ctx, log.clone(), &plan, &|_| Param::Value).unwrap();
    assert_eq!(fronts.mode(), Mode::Streaming);
    assert!(
        fronts
            .rest()
            .display_indent()
            .to_string()
            .contains("TableScan: limited")
    );

    let ts_of = |frame: &RecordBatch| {
        frame
            .column(0)
            .as_primitive::<TimestampMicrosecondType>()
            .value(0)
    };
    let earliest = ts_of(&first[0]);
    let middle = ts_of(&first[first.len() / 2]);
    let past_all = ts_of(&first[first.len() - 1]) + 10_000_000;

    // Start at earliest -> move to middle (same latest match, unchanged) -> move past all matches
    // (empty, changed) -> move back to middle (restored, changed).
    for (since, expect_changed) in [
        (earliest, true),
        (middle, false),
        (past_all, true),
        (middle, true),
    ] {
        let params = HashMap::from([("since".to_string(), time(Some(since)))]);
        let changed = fronts.set_params(&params).await.unwrap();
        assert_eq!(!changed.is_empty(), expect_changed, "since={since}");
        let want = batch_rows(&ctx, &plan, bound(&params)).await;
        assert_eq!(rest_rows(&ctx, fronts.rest()).await, want, "since={since}");
        if since == past_all {
            assert!(want.is_empty(), "expected empty table: {want:?}");
        }
    }

    // Continuing with new frames keeps matching batch.
    let params = HashMap::from([("since".to_string(), time(Some(middle)))]);
    for frame in later.iter().take(5) {
        log.append(frame.clone()).await.unwrap();
        fronts.apply().await.unwrap();
        let want = batch_rows(&ctx, &plan, bound(&params)).await;
        assert_eq!(rest_rows(&ctx, fronts.rest()).await, want);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn all_null_optional_timestamp_batches_are_pruned() {
    use datafusion::arrow::{
        array::{ArrayRef, StringArray, TimestampMicrosecondArray},
        datatypes::{Field, Schema, TimeUnit},
    };

    let schema = Arc::new(Schema::new(vec![
        Field::new(
            "ts_opt",
            DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into())),
            true,
        ),
        Field::new("type", DataType::Utf8, false),
    ]));
    let log = avenger_streaming::EventLog::new(schema.clone()).unwrap();
    let null_batch_size = 8_192usize;
    // Append 5 all-NULL batches (at `MERGED_ROWS` so each stays its own batch) and 1 non-NULL batch.
    for _ in 0..5 {
        let ts_opt: ArrayRef = Arc::new(
            TimestampMicrosecondArray::from(vec![None; null_batch_size]).with_timezone("UTC"),
        );
        let kinds: ArrayRef = Arc::new(StringArray::from(vec!["click"; null_batch_size]));
        let batch = RecordBatch::try_new(schema.clone(), vec![ts_opt, kinds]).unwrap();
        log.append(batch).await.unwrap();
    }
    let non_null_size = 1_000usize;
    let ts_opt: ArrayRef = Arc::new(
        TimestampMicrosecondArray::from_iter((0..non_null_size as i64).map(|i| Some(i * 1_000)))
            .with_timezone("UTC"),
    );
    let kinds: ArrayRef = Arc::new(StringArray::from(vec!["click"; non_null_size]));
    let batch = RecordBatch::try_new(schema.clone(), vec![ts_opt, kinds]).unwrap();
    log.append(batch).await.unwrap();

    let ctx = context();
    let (function, calls) = counter();
    let query =
        "FROM events |> WHERE type != 'none' AND ts_opt >= @since |> AGGREGATE COUNT(*) AS n";
    let plan = counted(&common::plan(query, &log), &function);
    let mut fronts = Fronts::new(&ctx, log.clone(), &plan, &|_| Param::Value).unwrap();
    assert_eq!(fronts.mode(), Mode::Streaming);

    let params = HashMap::from([("since".to_string(), time(Some(500_000)))]);
    let before = calls.load(Ordering::SeqCst);
    fronts.set_params(&params).await.unwrap();
    let ran = calls.load(Ordering::SeqCst) - before;
    // All 5 all-NULL batches must be skipped; only the single non-NULL batch runs.
    assert_eq!(ran, 1, "expected only the non-NULL batch to run, ran {ran}");
    let want = batch_rows(&ctx, &plan, bound(&params)).await;
    assert_eq!(rest_rows(&ctx, fronts.rest()).await, want);
}

#[tokio::test(flavor = "multi_thread")]
async fn mismatched_timezone_timestamp_bound_matches_batch() {
    let ctx = context();
    let log = log();
    let frames = frames(12_000, 43);
    for frame in &frames {
        log.append(frame.clone()).await.unwrap();
    }
    let mid_ts = frames[frames.len() / 2]
        .column(0)
        .as_primitive::<TimestampMicrosecondType>()
        .value(0);
    let query = "FROM events |> WHERE ts >= @since |> AGGREGATE COUNT(*) AS n, MIN(seq) AS lo, MAX(seq) AS hi";
    let plan = common::plan(query, &log);
    let mut fronts = Fronts::new(&ctx, log.clone(), &plan, &|_| Param::Value).unwrap();
    assert_eq!(fronts.mode(), Mode::Streaming);

    // Both naive (None timezone) and named non-UTC timezone values must match batch evaluation.
    for value in [
        ScalarValue::TimestampMicrosecond(Some(mid_ts), None),
        ScalarValue::TimestampMicrosecond(Some(mid_ts), Some("America/New_York".into())),
        ScalarValue::TimestampMillisecond(Some(mid_ts / 1_000), Some("America/New_York".into())),
    ] {
        let params = HashMap::from([("since".to_string(), value.clone())]);
        fronts.set_params(&params).await.unwrap();
        let want = batch_rows(&ctx, &plan, bound(&params)).await;
        assert_eq!(
            rest_rows(&ctx, fronts.rest()).await,
            want,
            "value={value:?}"
        );
    }
}

/// A logical optimizer rule that counts optimization runs without modifying the plan.
#[derive(Debug, Default)]
struct CountedLogical(AtomicUsize);

impl datafusion::optimizer::OptimizerRule for CountedLogical {
    fn name(&self) -> &str {
        "counted_logical"
    }

    fn rewrite(
        &self,
        plan: LogicalPlan,
        _config: &dyn datafusion::optimizer::OptimizerConfig,
    ) -> datafusion::common::Result<datafusion::common::tree_node::Transformed<LogicalPlan>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(datafusion::common::tree_node::Transformed::no(plan))
    }
}

/// Scalar parameter updates via `set_params` reuse cached logically-optimized and physical plans
/// across rolling windows, `MATCH_RECOGNIZE` conditions/measures, `Latest` stages/top, typed
/// `NULL`s, and re-plan cleanly on parameter type changes.
#[tokio::test(flavor = "multi_thread")]
async fn set_params_reuses_optimized_and_physical_plans_across_scalar_changes() {
    let logical = Arc::new(CountedLogical::default());
    let physical = Arc::new(Counted::default());
    let state = SessionStateBuilder::new_from_existing(context().state())
        .with_optimizer_rule(logical.clone())
        .with_physical_optimizer_rule(physical.clone())
        .build();
    let ctx = SessionContext::new_with_state(state);

    // 1. Rolling-window front (`FrontRun::stages`) with many changing `@since` values + typed NULL
    //    and a type change (`Int64` -> `Float64` -> `Int64`).
    let log = log();
    for frame in frames(2_000, 17) {
        log.append(frame).await.unwrap();
    }
    let rolling = common::plan(
        "FROM events |> WHERE seq > @since |> AGGREGATE COUNT(*) AS n, SUM(x) AS total",
        &log,
    );
    let mut fronts = Fronts::new(&ctx, log.clone(), &rolling, &|_| Param::Value).unwrap();
    let p = |v: ScalarValue| HashMap::from([("since".to_string(), v)]);

    fronts
        .set_params(&p(ScalarValue::Int64(Some(100))))
        .await
        .unwrap();
    let want = batch_rows(&ctx, &rolling, bound(&p(ScalarValue::Int64(Some(100))))).await;
    assert_eq!(rest_rows(&ctx, fronts.rest()).await, want);

    // Reset counters after warmup; all subsequent Int64 values (including typed NULL) must hit
    // both the template cache (0 logical optimizations) and the reusable physical plan (0 physical
    // plans).
    logical.0.store(0, Ordering::SeqCst);
    physical.0.store(0, Ordering::SeqCst);
    for value in [
        ScalarValue::Int64(Some(250)),
        ScalarValue::Int64(Some(500)),
        ScalarValue::Int64(Some(1000)),
        ScalarValue::Int64(None),
        ScalarValue::Int64(Some(1500)),
    ] {
        let params = p(value.clone());
        let l_before = logical.0.load(Ordering::SeqCst);
        let p_before = physical.0.load(Ordering::SeqCst);
        fronts.set_params(&params).await.unwrap();
        let l_delta = logical.0.load(Ordering::SeqCst) - l_before;
        let p_delta = physical.0.load(Ordering::SeqCst) - p_before;
        assert_eq!(l_delta, 0, "expected 0 logical optimizations for {value:?}");
        assert_eq!(p_delta, 0, "expected 0 physical plans for {value:?}");
        let want = batch_rows(&ctx, &rolling, bound(&params)).await;
        assert_eq!(rest_rows(&ctx, fronts.rest()).await, want, "{value:?}");
    }

    // Type change (`Float64`) plans once, reuses on second `Float64`, and returning to `Int64`
    // hits the cached `Int64` entry with 0 optimizations/plans.
    let l_before = logical.0.load(Ordering::SeqCst);
    let p_before = physical.0.load(Ordering::SeqCst);
    fronts
        .set_params(&p(ScalarValue::Float64(Some(300.5))))
        .await
        .unwrap();
    assert!(logical.0.load(Ordering::SeqCst) > l_before);
    assert!(physical.0.load(Ordering::SeqCst) > p_before);
    let want = batch_rows(&ctx, &rolling, bound(&p(ScalarValue::Float64(Some(300.5))))).await;
    assert_eq!(rest_rows(&ctx, fronts.rest()).await, want);

    for value in [
        ScalarValue::Float64(Some(600.5)),
        ScalarValue::Int64(Some(750)),
    ] {
        let params = p(value.clone());
        let l_before = logical.0.load(Ordering::SeqCst);
        let p_before = physical.0.load(Ordering::SeqCst);
        fronts.set_params(&params).await.unwrap();
        assert_eq!(logical.0.load(Ordering::SeqCst) - l_before, 0, "{value:?}");
        assert_eq!(physical.0.load(Ordering::SeqCst) - p_before, 0, "{value:?}");
        let want = batch_rows(&ctx, &rolling, bound(&params)).await;
        assert_eq!(rest_rows(&ctx, fronts.rest()).await, want, "{value:?}");
    }
    assert!(fronts.fallbacks().is_empty(), "{:?}", fronts.fallbacks());

    // 2. `MATCH_RECOGNIZE` (`conditions`, `measures`) + `Latest` (`stages`, `top`) all parameterized.
    let mr = common::plan(
        "FROM events \
         |> MATCH_RECOGNIZE(ORDER BY seq \
              MEASURES min(seq) AS first, max(seq) + @bonus AS last \
              PATTERN (down move+ up?) \
              DEFINE down AS type = 'pointerdown' AND x >= @min_x, \
                     move AS type = 'pointermove', \
                     up AS type = 'pointerup') \
         |> WHERE last - first > @least \
         |> ORDER BY last DESC |> LIMIT 1 |> SELECT first, last",
        &log,
    );
    let mut fronts = Fronts::new(&ctx, log.clone(), &mr, &|_| Param::Value).unwrap();
    let mr_params = |min_x: f64, bonus: i64, least: i64| {
        HashMap::from([
            ("min_x".to_string(), ScalarValue::Float64(Some(min_x))),
            ("bonus".to_string(), ScalarValue::Int64(Some(bonus))),
            ("least".to_string(), ScalarValue::Int64(Some(least))),
        ])
    };
    let p0 = mr_params(0.0, 0, 0);
    fronts.set_params(&p0).await.unwrap();
    assert_eq!(
        rest_rows(&ctx, fronts.rest()).await,
        batch_rows(&ctx, &mr, bound(&p0)).await
    );

    logical.0.store(0, Ordering::SeqCst);
    physical.0.store(0, Ordering::SeqCst);
    for (min_x, bonus, least) in [(100.0, 10, 2), (200.0, 20, 5), (50.0, 0, 1)] {
        let params = mr_params(min_x, bonus, least);
        let l_before = logical.0.load(Ordering::SeqCst);
        let p_before = physical.0.load(Ordering::SeqCst);
        fronts.set_params(&params).await.unwrap();
        assert_eq!(
            logical.0.load(Ordering::SeqCst) - l_before,
            0,
            "MATCH_RECOGNIZE logical re-opt for ({min_x}, {bonus}, {least})"
        );
        assert_eq!(
            physical.0.load(Ordering::SeqCst) - p_before,
            0,
            "MATCH_RECOGNIZE physical re-plan for ({min_x}, {bonus}, {least})"
        );
        assert_eq!(
            rest_rows(&ctx, fronts.rest()).await,
            batch_rows(&ctx, &mr, bound(&params)).await
        );
    }
    assert!(fronts.fallbacks().is_empty(), "{:?}", fronts.fallbacks());
}

#[tokio::test(flavor = "multi_thread")]
async fn multi_consumer_latest_mixed_and_intervening_projections_match_batch() {
    let ctx = context();
    let log = log();
    let drag = "FROM events \
        |> MATCH_RECOGNIZE(ORDER BY seq MEASURES min(seq) AS first, max(seq) AS last, count(*) AS steps \
             PATTERN (down move+ up?) \
             DEFINE down AS type = 'pointerdown', move AS type = 'pointermove', up AS type = 'pointerup')";

    // 1. Multiple distinct `Latest` consumers on the same `MATCH_RECOGNIZE` front (different
    //    filters, orders, and limits/offsets), with no full-history reader.
    let multi_latest = format!(
        "CREATE VIEW drags AS ({drag});\n\
         FROM drags AS a |> ORDER BY a.last DESC |> LIMIT 1 |> SELECT a.first AS latest_first, a.last AS latest_last\n\
         |> CROSS JOIN (FROM drags AS b |> WHERE b.steps > 2 |> ORDER BY b.first ASC |> LIMIT 2 OFFSET 1 |> AGGREGATE COUNT(*) AS long_count, MIN(b.first) AS long_first)"
    );
    let multi_plan = plan(&multi_latest, &log);
    let mut multi = Fronts::new(&ctx, log.clone(), &multi_plan, &|_| Param::Value).unwrap();
    assert_eq!(multi.mode(), Mode::Streaming);
    assert_eq!(multi.tables().len(), 2);
    let multi_rest = multi.rest().display_indent().to_string();
    assert!(multi_rest.contains("TableScan: limited"), "{multi_rest}");
    assert!(
        multi_rest.contains("TableScan: limited_0_1"),
        "{multi_rest}"
    );
    assert!(!multi_rest.contains("TableScan: front"), "{multi_rest}");

    // 2. Mixed `Latest` + full-history aggregate on the same `MATCH_RECOGNIZE` front.
    let mixed_query = format!(
        "CREATE VIEW drags AS ({drag});\n\
         FROM drags AS a |> ORDER BY a.last DESC |> LIMIT 1 |> SELECT a.last AS latest_last\n\
         |> CROSS JOIN (FROM drags AS b |> AGGREGATE COUNT(*) AS total_drags, SUM(b.steps) AS total_steps)"
    );
    let mixed_plan = plan(&mixed_query, &log);
    let mut mixed = Fronts::new(&ctx, log.clone(), &mixed_plan, &|_| Param::Value).unwrap();
    assert_eq!(mixed.mode(), Mode::Streaming);
    assert_eq!(mixed.tables().len(), 2);
    let mixed_rest = mixed.rest().display_indent().to_string();
    assert!(mixed_rest.contains("TableScan: front"), "{mixed_rest}");
    assert!(mixed_rest.contains("TableScan: limited"), "{mixed_rest}");

    // 3. `Projection` / `SubqueryAlias` between `Sort` and `Limit` on both `Front::Limit` and
    //    `Latest` (including two reads differing only in post-`Sort` projections sharing one `Latest`).
    let proj_front_plan = {
        use datafusion::{
            datasource::provider_as_source,
            logical_expr::{LogicalPlanBuilder, col},
        };
        LogicalPlanBuilder::scan("events", provider_as_source(log.table()), None)
            .unwrap()
            .sort(vec![
                col("events.x").sort(false, false),
                col("events.seq").sort(true, false),
            ])
            .unwrap()
            .alias("s")
            .unwrap()
            .project(vec![col("s.x"), col("s.type")])
            .unwrap()
            .limit(1, Some(3))
            .unwrap()
            .build()
            .unwrap()
    };
    let mut proj_front =
        Fronts::new(&ctx, log.clone(), &proj_front_plan, &|_| Param::Value).unwrap();
    assert_eq!(proj_front.mode(), Mode::Streaming);

    let proj_latest_plan = {
        use datafusion::logical_expr::{LogicalPlanBuilder, col};
        let mr = plan(drag, &log);
        let left = LogicalPlanBuilder::from(mr.clone())
            .sort(vec![col("last").sort(false, false)])
            .unwrap()
            .alias("a")
            .unwrap()
            .project(vec![col("a.first").alias("f1")])
            .unwrap()
            .limit(0, Some(1))
            .unwrap()
            .build()
            .unwrap();
        let right = LogicalPlanBuilder::from(mr)
            .sort(vec![col("last").sort(false, false)])
            .unwrap()
            .alias("b")
            .unwrap()
            .project(vec![col("b.last").alias("l2")])
            .unwrap()
            .limit(0, Some(1))
            .unwrap()
            .build()
            .unwrap();
        LogicalPlanBuilder::from(left)
            .cross_join(right)
            .unwrap()
            .build()
            .unwrap()
    };
    let mut proj_latest =
        Fronts::new(&ctx, log.clone(), &proj_latest_plan, &|_| Param::Value).unwrap();
    assert_eq!(proj_latest.mode(), Mode::Streaming);
    assert_eq!(proj_latest.tables().len(), 1);
    assert!(
        proj_latest
            .rest()
            .display_indent()
            .to_string()
            .contains("TableScan: limited")
    );

    let empty = HashMap::new();
    multi.set_params(&empty).await.unwrap();
    mixed.set_params(&empty).await.unwrap();
    proj_front.set_params(&empty).await.unwrap();
    proj_latest.set_params(&empty).await.unwrap();

    for frame in frames(250, 41).into_iter().take(6) {
        log.append(frame).await.unwrap();
        multi.apply().await.unwrap();
        mixed.apply().await.unwrap();
        proj_front.apply().await.unwrap();
        proj_latest.apply().await.unwrap();

        assert_eq!(
            rest_rows(&ctx, multi.rest()).await,
            batch_rows(&ctx, &multi_plan, None).await
        );
        assert_eq!(
            rest_rows(&ctx, mixed.rest()).await,
            batch_rows(&ctx, &mixed_plan, None).await
        );
        assert_eq!(
            rest_rows(&ctx, proj_front.rest()).await,
            batch_rows(&ctx, &proj_front_plan, None).await
        );
        assert_eq!(
            rest_rows(&ctx, proj_latest.rest()).await,
            batch_rows(&ctx, &proj_latest_plan, None).await
        );
    }

    assert!(multi.fallbacks().is_empty(), "{:?}", multi.fallbacks());
    assert!(mixed.fallbacks().is_empty(), "{:?}", mixed.fallbacks());
    assert!(
        proj_front.fallbacks().is_empty(),
        "{:?}",
        proj_front.fallbacks()
    );
    assert!(
        proj_latest.fallbacks().is_empty(),
        "{:?}",
        proj_latest.fallbacks()
    );
}

#[tokio::test]
async fn keyed_event_runs_share_the_stage_plan_but_keep_their_own_state() {
    use datafusion::{
        arrow::array::{ArrayRef, BinaryArray},
        datasource::provider_as_source,
        functions_aggregate::expr_fn::sum,
        logical_expr::LogicalPlanBuilder,
        prelude::{col, lit},
    };
    let physical = Arc::new(Counted::default());
    let ctx = SessionContext::new_with_state(
        SessionStateBuilder::new_from_existing(context().state())
            .with_physical_optimizer_rule(physical.clone())
            .build(),
    );
    let frame = |keys: Vec<Option<&[u8]>>| {
        RecordBatch::try_from_iter([("panel", Arc::new(BinaryArray::from(keys)) as ArrayRef)])
            .unwrap()
    };
    let both = frame(vec![Some(b"a"), None, Some(b"b"), Some(b"a")]);
    let log = avenger_streaming::EventLog::new(both.schema()).unwrap();
    let make = |key: u8| {
        let plan = LogicalPlanBuilder::scan("events", provider_as_source(log.table()), None)
            .unwrap()
            .filter(col("panel").eq(lit(ScalarValue::Binary(Some(vec![key])))))
            .unwrap()
            .project([col("seq")])
            .unwrap()
            .aggregate(
                Vec::<datafusion::logical_expr::Expr>::new(),
                [sum(col("seq"))],
            )
            .unwrap()
            .build()
            .unwrap();
        let fronts = Fronts::new(&ctx, log.clone(), &plan, &|_| Param::Value).unwrap();
        (fronts, plan)
    };
    let (mut a, left) = make(b'a');
    let (mut b, right) = make(b'b');
    log.append(both).await.unwrap();
    a.set_params(&HashMap::new()).await.unwrap();
    let built = physical.0.swap(0, Ordering::SeqCst);
    assert!(built > 0);
    b.set_params(&HashMap::new()).await.unwrap();
    log.append(frame(vec![Some(b"b")])).await.unwrap();
    assert!(a.apply().await.unwrap().is_empty());
    assert!(!b.apply().await.unwrap().is_empty());
    assert_eq!(physical.0.load(Ordering::SeqCst), 0);
    for (fronts, plan) in [(a, left), (b, right)] {
        assert_eq!(
            rest_rows(&ctx, fronts.rest()).await,
            batch_rows(&ctx, &plan, None).await
        );
    }
}
