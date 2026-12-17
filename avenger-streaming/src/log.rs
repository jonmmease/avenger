//! Number input once and retain only the suffix promised to readers.
use datafusion::{
    arrow::{
        array::{ArrayRef, Int64Array, RecordBatch},
        datatypes::{DataType, Field, Schema, SchemaRef},
    },
    common::{Result, plan_err},
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicI64, Ordering},
};
/// The name of the column of an event's place in the log.
pub const SEQ: &str = "seq";

/// A single stream's sequence and optional unread queue.
#[derive(Clone)]
pub struct EventQueue {
    inner: Arc<Inner>,
    recording: Option<EventRecording>,
}

/// A host's independent record of successful appends, including timer writes.
/// Draining this handle never advances a SQL reader. A fresh log (e.g. bake) has
/// no observer. Replay attaches one before the initial tick.
#[derive(Clone, Default)]
pub struct EventRecording {
    pending: Arc<Mutex<Vec<RecordBatch>>>,
}

impl EventRecording {
    pub fn take(&self) -> Vec<RecordBatch> {
        std::mem::take(&mut *self.pending.lock().unwrap())
    }
}
struct Inner {
    input: SchemaRef,
    schema: SchemaRef,
    next: AtomicI64,
    unread: Mutex<Option<crate::unread::Unread>>,
    unread_limit: usize,
}
impl EventQueue {
    /// A log of events with the columns of `schema`, which has no column `seq`.
    pub fn new(schema: SchemaRef) -> Result<EventQueue> {
        Self::with_unread_limit(schema, 256 * 1024 * 1024)
    }

    /// Resolve a declaration without instantiating a table or a queue.
    pub fn numbered_schema(schema: &SchemaRef) -> Result<SchemaRef> {
        if schema.field_with_name(SEQ).is_ok() {
            return plan_err!("the log numbers its events in `{SEQ}`, which the events can't have");
        }
        let mut fields = vec![Arc::new(Field::new(SEQ, DataType::Int64, false))];
        fields.extend(schema.fields().iter().cloned());
        Ok(Arc::new(Schema::new(fields)))
    }

    pub fn with_unread_limit(schema: SchemaRef, unread_limit: usize) -> Result<Self> {
        Ok(Self {
            recording: None,
            inner: Arc::new(Inner {
                schema: Self::numbered_schema(&schema)?,
                input: schema,
                next: AtomicI64::new(1),
                unread: Mutex::default(),
                unread_limit,
            }),
        })
    }
    /// Capture successful appends independently of SQL reader cursors.
    pub fn record(&mut self) -> EventRecording {
        self.recording.get_or_insert_default().clone()
    }
    /// The columns supplied by the producer, before numbering.
    pub fn input_schema(&self) -> SchemaRef {
        self.inner.input.clone()
    }

    /// The columns of the table `events`: `seq`, then the columns of an event.
    pub fn schema(&self) -> SchemaRef {
        self.inner.schema.clone()
    }

    /// Last public sequence number. Never narrowed to a host index.
    pub fn position(&self) -> i64 {
        self.inner.next.load(Ordering::SeqCst) - 1
    }

    /// A new statement starts at its creation boundary. A compatible handoff
    /// can restore an older cursor while the queue still covers it.
    pub fn subscribe(&self) -> i64 {
        let mut queue = self.inner.unread.lock().unwrap();
        let position = self.position();
        queue.get_or_insert_with(|| crate::unread::Unread::new(position, self.inner.unread_limit));
        position
    }

    pub fn retention(&self) -> Option<crate::Retention> {
        self.inner
            .unread
            .lock()
            .unwrap()
            .as_ref()
            .map(|q| q.usage())
    }

    pub fn unread(&self, after: i64, end: i64) -> Result<Vec<RecordBatch>> {
        let queue = self.inner.unread.lock().unwrap();
        let Some(queue) = queue.as_ref() else {
            return plan_err!("avenger.events has no unread reader");
        };
        queue.interval(after, end)
    }

    pub fn release(&self, through: i64, reader: &str) {
        if let Some(queue) = self.inner.unread.lock().unwrap().as_mut() {
            queue.release(through, reader);
        }
    }

    pub fn append_numbered(&self, events: RecordBatch) -> Result<RecordBatch> {
        let input = &self.inner.input;
        let fits = events.num_columns() == input.fields().len()
            && (events.schema().fields().iter().zip(input.fields())).all(|(found, want)| {
                found.name() == want.name() && found.data_type() == want.data_type()
            });
        if !fits {
            return plan_err!(
                "the events have the columns {}, where the log takes {}",
                events.schema(),
                input
            );
        }
        let mut queue = self.inner.unread.lock().unwrap();
        let first = self.inner.next.load(Ordering::SeqCst);
        let Some(next) = i64::try_from(events.num_rows())
            .ok()
            .and_then(|n| first.checked_add(n))
        else {
            return datafusion::common::exec_err!("avenger.events sequence exhausted");
        };
        let count = next - first;
        if count == 0 {
            return Ok(RecordBatch::new_empty(self.schema()));
        }
        let seq: ArrayRef = Arc::new(Int64Array::from_iter_values(first..next));
        let mut columns = vec![seq];
        columns.extend(events.columns().iter().cloned());
        // The table's schema checks that a column that can't be NULL has no NULL.
        let batch = RecordBatch::try_new(self.inner.schema.clone(), columns)?;
        if let Some(queue) = queue.as_mut() {
            queue.append(&batch)?;
        }
        self.inner.next.store(next, Ordering::SeqCst);
        if let Some(recording) = &self.recording {
            recording.pending.lock().unwrap().push(batch.clone());
        }
        Ok(batch)
    }
}
/// A private stream's unread suffix and absolute sequence at a delivery boundary.
#[derive(Clone)]
pub struct QueueState(i64, Option<crate::unread::Unread>);
impl EventQueue {
    pub fn checkpoint(&self) -> QueueState {
        let unread = self.inner.unread.lock().unwrap();
        QueueState(self.position(), unread.clone())
    }
    pub fn restore(&self, state: &QueueState) {
        let mut unread = self.inner.unread.lock().unwrap();
        *unread = state.1.clone();
        self.inner.next.store(state.0 + 1, Ordering::SeqCst);
    }
}
