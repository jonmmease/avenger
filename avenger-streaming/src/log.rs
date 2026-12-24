//! Number input once and retain only the suffix promised to readers.
use crate::provenance::{host_origin_array, origin_field};
use datafusion::{
    arrow::{
        array::{Array, ArrayRef, FixedSizeBinaryArray, Int64Array, RecordBatch},
        datatypes::{DataType, Field, Schema, SchemaRef},
    },
    common::{Result, exec_err, plan_err},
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
    origin_schema: SchemaRef,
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

    /// The numbered schema extended with a trailing non-null `__avenger_origin` column.
    pub fn schema_with_origin(numbered: &SchemaRef) -> SchemaRef {
        let mut fields = numbered.fields().to_vec();
        fields.push(Arc::new(origin_field()));
        Arc::new(Schema::new(fields))
    }

    pub fn with_unread_limit(schema: SchemaRef, unread_limit: usize) -> Result<Self> {
        let numbered = Self::numbered_schema(&schema)?;
        let origin_schema = Self::schema_with_origin(&numbered);
        Ok(Self {
            recording: None,
            inner: Arc::new(Inner {
                schema: numbered,
                origin_schema,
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

    /// The columns of the table with trailing hidden `__avenger_origin`.
    pub fn origin_schema(&self) -> SchemaRef {
        self.inner.origin_schema.clone()
    }

    /// Last public sequence number. Never narrowed to a host index.
    pub fn position(&self) -> i64 {
        self.inner.next.load(Ordering::SeqCst) - 1
    }

    /// A new reader sees only rows published after it subscribes.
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

    /// Return unread batches with the trailing `__avenger_origin` column attached.
    pub fn unread_with_origin(&self, after: i64, end: i64) -> Result<Vec<RecordBatch>> {
        let pairs = self.unread_with_origins(after, end)?;
        pairs
            .into_iter()
            .map(|(batch, origins)| {
                let mut columns = batch.columns().to_vec();
                columns.push(Arc::new(origins) as ArrayRef);
                Ok(RecordBatch::try_new(
                    self.inner.origin_schema.clone(),
                    columns,
                )?)
            })
            .collect()
    }

    /// Return unread `(batch, origins)` pairs without copying payload columns.
    pub fn unread_with_origins(
        &self,
        after: i64,
        end: i64,
    ) -> Result<Vec<(RecordBatch, FixedSizeBinaryArray)>> {
        let queue = self.inner.unread.lock().unwrap();
        let Some(queue) = queue.as_ref() else {
            return plan_err!("avenger.events has no unread reader");
        };
        queue.interval_with_origins(after, end)
    }

    /// Return the maximum stored [`crate::Provenance`] across unread rows in `(after, end]`, if any.
    pub fn max_origin(&self, after: i64, end: i64) -> Result<Option<crate::Provenance>> {
        let pairs = self.unread_with_origins(after, end)?;
        let mut best: Option<[u8; 16]> = None;
        for (_, origins) in pairs {
            for i in 0..origins.len() {
                let bytes: [u8; 16] = origins.value(i).try_into().expect("16-byte provenance");
                if best.is_none_or(|b| bytes > b) {
                    best = Some(bytes);
                }
            }
        }
        Ok(best.map(|b| crate::Provenance::decode(&b)))
    }

    pub fn release(&self, through: i64, reader: &str) {
        if let Some(queue) = self.inner.unread.lock().unwrap().as_mut() {
            queue.release(through, reader);
        }
    }

    pub fn validate_input(&self, events: &RecordBatch) -> Result<()> {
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
        Ok(())
    }

    /// Append rows stamped with explicit composite provenance `(tick_id, pos)`.
    pub fn append_with_provenance(
        &self,
        events: RecordBatch,
        origins: FixedSizeBinaryArray,
    ) -> Result<RecordBatch> {
        self.validate_input(&events)?;
        if origins.len() != events.num_rows() || origins.null_count() != 0 {
            return exec_err!(
                "stream provenance length ({}) must match row count ({}) with no nulls",
                origins.len(),
                events.num_rows()
            );
        }
        let mut queue = self.inner.unread.lock().unwrap();
        let first = self.inner.next.load(Ordering::SeqCst);
        let Some(next) = i64::try_from(events.num_rows())
            .ok()
            .and_then(|n| first.checked_add(n))
        else {
            return exec_err!("avenger.events sequence exhausted");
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
            queue.append(&batch, &origins)?;
        }
        self.inner.next.store(next, Ordering::SeqCst);
        if let Some(recording) = &self.recording {
            recording.pending.lock().unwrap().push(batch.clone());
        }
        Ok(batch)
    }

    /// Append host `avenger.events` rows, assigning provenance `(tick_id, host_seq)` atomically.
    pub fn append_host_events(
        &self,
        events: RecordBatch,
        tick_id: i64,
    ) -> Result<(RecordBatch, FixedSizeBinaryArray)> {
        self.validate_input(&events)?;
        let mut queue = self.inner.unread.lock().unwrap();
        let first = self.inner.next.load(Ordering::SeqCst);
        let Some(next) = i64::try_from(events.num_rows())
            .ok()
            .and_then(|n| first.checked_add(n))
        else {
            return exec_err!("avenger.events sequence exhausted");
        };
        let count = next - first;
        if count == 0 {
            return Ok((
                RecordBatch::new_empty(self.schema()),
                crate::provenance::origin_array(std::iter::empty()),
            ));
        }
        let seq_arr = Int64Array::from_iter_values(first..next);
        let origins = host_origin_array(tick_id, &seq_arr);
        let seq: ArrayRef = Arc::new(seq_arr);
        let mut columns = vec![seq];
        columns.extend(events.columns().iter().cloned());
        let batch = RecordBatch::try_new(self.inner.schema.clone(), columns)?;
        if let Some(queue) = queue.as_mut() {
            queue.append(&batch, &origins)?;
        }
        self.inner.next.store(next, Ordering::SeqCst);
        if let Some(recording) = &self.recording {
            recording.pending.lock().unwrap().push(batch.clone());
        }
        Ok((batch, origins))
    }

    /// Append host events at tick 0 (legacy helper for tests and callers without a tick counter).
    pub fn append_numbered(&self, events: RecordBatch) -> Result<RecordBatch> {
        self.append_host_events(events, 0).map(|(batch, _)| batch)
    }

    /// Continue numbering on a newly built queue. No unread rows cross a reload.
    pub fn resume_at(&self, position: i64) {
        let mut unread = self.inner.unread.lock().unwrap();
        if unread.is_some() {
            *unread = Some(crate::unread::Unread::new(
                position,
                self.inner.unread_limit,
            ));
        }
        self.inner.next.store(position + 1, Ordering::SeqCst);
    }
}
