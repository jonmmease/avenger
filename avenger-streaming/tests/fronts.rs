//! The fronts of one plan, whose caller runs the rest: the tables that the rest reads, the tables
//! that a frame changes, and the rest's rows, which are the batch plan's.

mod common;

use std::collections::HashMap;

use avenger_streaming::{Fronts, Mode, reads_events};
use common::{batch_rows, batches, context, log, plan, session};
use datafusion::{
    arrow::array::RecordBatch, common::ScalarValue, logical_expr::LogicalPlan,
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

#[tokio::test(flavor = "multi_thread")]
async fn the_rest_reads_the_table_of_each_front_which_changes_when_its_rows_do() {
    let ctx = context();
    let log = log();
    // Two fronts, of which the second keeps only the first event.
    let query = "FROM events |> WHERE type = 'click' |> AGGREGATE COUNT(*) AS n \
                 |> CROSS JOIN (FROM events |> ORDER BY seq |> LIMIT 1 |> SELECT type)";
    let plan = plan(query, &log);
    assert!(reads_events(&plan, &log.table()));
    let none = HashMap::new();
    let mut fronts = Fronts::new(ctx.clone(), log.clone(), &plan, &none)
        .await
        .unwrap();
    assert_eq!(fronts.mode(), Mode::Streaming);
    assert_eq!(fronts.tables().len(), 2);
    assert!(!reads_events(fronts.rest(), &log.table()));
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
    let mut fronts = Fronts::new(ctx.clone(), log.clone(), &plan, &params)
        .await
        .unwrap();
    assert_eq!(fronts.mode(), Mode::Streaming);
    assert_eq!(fronts.tables().len(), 1);
    assert_eq!(fronts.reads().into_iter().collect::<Vec<_>>(), ["least"]);
    let bound = |params: &HashMap<String, ScalarValue>| {
        let values = (params.iter())
            .map(|(name, value)| (name.clone(), value.clone().into()))
            .collect();
        Some(datafusion::common::ParamValues::Map(values))
    };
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
async fn a_plan_that_doesnt_split_is_its_own_rest_over_the_table_of_the_log() {
    let ctx = context();
    let log = log();
    let query =
        "FROM events AS e |> JOIN events AS f ON e.seq = f.seq + 1 |> AGGREGATE COUNT(*) AS n";
    let plan = plan(query, &log);
    let mut fronts = Fronts::new(ctx.clone(), log.clone(), &plan, &HashMap::new())
        .await
        .unwrap();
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
