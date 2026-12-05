//! The log of events: its numbering, the merge of its small batches, and the columns that it
//! takes.

mod common;

use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};

use avenger_streaming::{EventLog, Fronts};
use common::{batch_rows, batches, context, log, plan, session};
use datafusion::arrow::{
    array::{AsArray, RecordBatch, StringArray},
    datatypes::{DataType, Field, Int64Type, Schema},
};

/// The frames of a session that carry events.
fn frames(count: usize, seed: u64) -> Vec<RecordBatch> {
    batches(&session(count, seed, false))
        .into_iter()
        .filter(|f| f.num_rows() > 0)
        .collect()
}

#[tokio::test]
async fn the_log_numbers_events_in_the_order_of_arrival() {
    let log = log();
    let frames = frames(50, 1);
    let (a, b) = (frames[0].num_rows() as i64, frames[1].num_rows() as i64);
    assert_eq!(log.append(frames[0].clone()).await.unwrap(), 1..1 + a);
    assert_eq!(
        log.append(frames[1].clone()).await.unwrap(),
        1 + a..1 + a + b
    );
    let empty = frames[2].slice(0, 0);
    assert_eq!(log.append(empty).await.unwrap(), 1 + a + b..1 + a + b);
    assert_eq!(log.len(), (a + b) as usize);
    // The table has `seq` first, from 1, without gaps.
    let ctx = context();
    let plan = plan("FROM events |> SELECT seq", &log);
    let batches = ctx
        .execute_logical_plan(plan)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let seq: Vec<i64> = (batches.iter())
        .flat_map(|b| b.column(0).as_primitive::<Int64Type>().values().to_vec())
        .collect();
    assert_eq!(seq, (1..1 + a + b).collect::<Vec<_>>());
    assert_eq!(log.schema().field(0).name(), "seq");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_log_keeps_its_events_in_order_as_it_merges_batches() {
    // Single events, as frames append them, which the log merges into larger batches.
    let log = log();
    let frame = frames(10, 5)[0].slice(0, 1);
    for _ in 0..20_000 {
        log.append(frame.clone()).await.unwrap();
    }
    let ctx = context();
    let seq_plan = plan("FROM events |> SELECT seq", &log);
    let batches = ctx
        .execute_logical_plan(seq_plan)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let seq: Vec<i64> = (batches.iter())
        .flat_map(|b| b.column(0).as_primitive::<Int64Type>().values().to_vec())
        .collect();
    assert_eq!(seq, (1..=20_000).collect::<Vec<_>>());
    // The fronts of a plan over the merged log, and its batch plan, agree.
    let query = "FROM events |> AGGREGATE COUNT(*) AS n, MIN(seq) AS first, MAX(seq) AS last";
    let plan = plan(query, &log);
    let mut fronts = Fronts::new(&ctx, log.clone(), &plan, &BTreeSet::new()).unwrap();
    fronts.set_params(&HashMap::new()).await.unwrap();
    log.append(frame.clone()).await.unwrap();
    fronts.apply().await.unwrap();
    assert_eq!(
        batch_rows(&ctx, fronts.rest(), None).await,
        batch_rows(&ctx, &plan, None).await
    );
}

#[tokio::test]
async fn the_log_takes_only_events_of_its_columns() {
    let with_seq = Arc::new(Schema::new(vec![
        Field::new("seq", DataType::Int64, false),
        Field::new("type", DataType::Utf8, false),
    ]));
    let error = EventLog::new(with_seq).err().unwrap().to_string();
    assert!(error.contains("numbers its events in `seq`"), "{error}");
    let other = Arc::new(Schema::new(vec![Field::new("type", DataType::Utf8, false)]));
    let batch =
        RecordBatch::try_new(other, vec![Arc::new(StringArray::from(vec!["click"]))]).unwrap();
    let error = log().append(batch).await.err().unwrap().to_string();
    assert!(error.contains("where the log takes"), "{error}");
}
