use avenger_streaming::EventQueue;
use datafusion::arrow::array::{ArrayRef, Int64Array, RecordBatch};
use std::sync::Arc;

#[test]
fn only_a_subscriber_or_recorder_keeps_the_numbered_rows() {
    let rows =
        RecordBatch::try_from_iter([("v", Arc::new(Int64Array::from(vec![1, 2])) as ArrayRef)])
            .unwrap();
    let mut log = EventQueue::new(rows.schema()).unwrap();
    let recorded = log.record();
    log.append_numbered(rows.clone()).unwrap();
    assert!(log.retention().is_none());
    let cursor = log.subscribe();
    assert_eq!(cursor, 2);
    let numbered = log.append_numbered(rows).unwrap();
    assert_eq!(numbered.column(0).as_ref(), &Int64Array::from(vec![3, 4]));
    assert_eq!(log.unread(cursor, 4).unwrap(), vec![numbered]);
    log.release(4, "reader");
    assert_eq!(recorded.take().len(), 2);
    assert!(recorded.take().is_empty());
    assert!(EventQueue::new(log.schema()).is_err());
    assert!(
        log.append_numbered(RecordBatch::new_empty(log.schema()))
            .is_err()
    );
    assert_eq!(log.position(), 4);
}
