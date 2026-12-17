//! The append-only log of a chart's events, which is also the table `events`.

use std::{
    collections::HashMap,
    ops::Range,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicI64, AtomicUsize, Ordering},
    },
};

use datafusion::{
    arrow::{
        array::{ArrayRef, AsArray, Int64Array, RecordBatch},
        compute::{cast, concat_batches, max, min},
        datatypes::{DataType, Field, Int64Type, Schema, SchemaRef},
    },
    catalog::TableProvider,
    common::{Result, plan_err},
    datasource::MemTable,
};

use crate::fronts::{FrontRun, FullGuard, LatestGuard, RunKey, SharedRun};

/// The name of the column of an event's place in the log.
pub const SEQ: &str = "seq";

/// The append-only log of a chart's events. It numbers each event in the order of arrival, in the
/// column `seq` from 1, so the order of the events is a column that queries read and that has no
/// ties. The log is also the table of events: [`EventLog::table`] goes in a catalog, so batch
/// plans read it and [`split`](crate::split()) recognizes it. The log holds the runs of the
/// fronts of the plans over it, so the [`Fronts`](crate::Fronts) of equal fronts share a run.
#[derive(Clone)]
pub struct EventLog {
    inner: Arc<Inner>,
    recording: Option<EventRecording>,
}

/// A host's independent record of successful appends, including timer writes.
/// Draining this handle never advances a SQL reader. A fresh log (e.g. bake) has
/// no observer. Replay attaches one before the initial tick.
#[derive(Clone, Default)]
pub struct EventRecording {
    pending: Arc<Mutex<Vec<RecordBatch>>>,
    history: bool,
}

impl EventRecording {
    pub fn take(&self) -> Vec<RecordBatch> {
        std::mem::take(&mut *self.pending.lock().unwrap())
    }
}

struct Inner {
    /// The columns of an appended event, without `seq`.
    input: SchemaRef,
    /// The columns of the table: `seq`, then the input's.
    schema: SchemaRef,
    table: Arc<MemTable>,
    provider: Arc<dyn TableProvider>,
    /// The `seq` of the next event, and the first of the small batches at the end of the
    /// table, which change while the table's lock is held.
    next: AtomicI64,
    // Legacy scans use offsets into retained history. A reload can start
    // keeping history after an unread-only prefix has already been released.
    history_len: AtomicUsize,
    unread: Mutex<Option<crate::unread::Unread>>,
    unread_limit: usize,
    small_from: AtomicUsize,
    /// The places in the table's columns of `seq` and of each timestamp column, whose extents
    /// the log holds.
    extent_columns: Vec<usize>,
    /// The extents of each batch of the table, which change while the table's lock is held.
    extents: Mutex<Vec<Extents>>,
    /// The runs of the fronts over the log, which the plans of equal fronts share. The log
    /// holds a run while a plan does.
    runs: Mutex<HashMap<RunKey, Weak<SharedRun>>>,
    templates: Mutex<HashMap<String, Weak<KeyedTemplates>>>,
}

/// Event stages that differ only by a binary key can scan the same batch
/// slot. Their match state and cursors remain in the separate runs.
#[derive(Default)]
pub(crate) struct KeyedTemplates {
    pub cache: Arc<Mutex<crate::TemplateCache>>,
    pub lease: futures::lock::Mutex<()>,
}

/// The least and the greatest value of a column over the rows of a batch, as the integer that
/// holds a `seq` or a timestamp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Extent {
    pub least: i64,
    pub greatest: i64,
}

/// The extents of a batch of the table, for `seq` and for each timestamp column, in the order
/// of the columns. A column without a value in the batch has `None`.
pub(crate) type Extents = Arc<[Option<Extent>]>;

/// The rows of a batch of the table, at least, once the log merges small batches.
const MERGED_ROWS: usize = 8_192;

/// The most small batches at the end of the table, which the log merges into one.
const SMALL_BATCHES: usize = 64;

impl EventLog {
    /// A log of events with the columns of `schema`, which has no column `seq`.
    pub fn new(schema: SchemaRef) -> Result<EventLog> {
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

    /// Limit only the rows promised to unread readers. Legacy history and an
    /// explicit recording have independent lifetimes.
    pub fn with_unread_limit(schema: SchemaRef, unread_limit: usize) -> Result<EventLog> {
        let table_schema = Self::numbered_schema(&schema)?;
        let table = Arc::new(MemTable::try_new(table_schema.clone(), vec![vec![]])?);
        let provider: Arc<dyn TableProvider> = table.clone();
        let extent_columns = (table_schema.fields().iter().enumerate())
            .filter(|(index, field)| {
                *index == 0 || matches!(field.data_type(), DataType::Timestamp(..))
            })
            .map(|(index, _)| index)
            .collect();
        Ok(EventLog {
            recording: None,
            inner: Arc::new(Inner {
                input: schema,
                schema: table_schema,
                table,
                provider,
                next: AtomicI64::new(1),
                history_len: AtomicUsize::new(0),
                unread: Mutex::default(),
                unread_limit,
                small_from: AtomicUsize::new(0),
                extent_columns,
                extents: Mutex::new(Vec::new()),
                runs: Mutex::new(HashMap::new()),
                templates: Mutex::default(),
            }),
        })
    }

    /// Capture the numbered rows appended through this handle and its clones.
    /// Set `history` if a later SQL inspection may also read the raw table.
    pub fn record(&mut self, history: bool) -> EventRecording {
        let recording = self.recording.get_or_insert_default();
        recording.history = history;
        recording.clone()
    }

    pub fn inspects_history(&self) -> bool {
        self.recording.as_ref().is_some_and(|r| r.history)
    }

    pub(crate) fn keyed_templates(&self, session: String) -> Arc<KeyedTemplates> {
        let mut caches = self.inner.templates.lock().unwrap();
        caches.retain(|_, cache| cache.strong_count() > 0);
        if let Some(cache) = caches.get(&session).and_then(Weak::upgrade) {
            return cache;
        }
        let cache = Arc::new(KeyedTemplates::default());
        caches.insert(session, Arc::downgrade(&cache));
        cache
    }

    /// The columns of an event that [`EventLog::append`] takes, without `seq`.
    pub fn input_schema(&self) -> SchemaRef {
        self.inner.input.clone()
    }

    /// The columns of the table `events`: `seq`, then the columns of an event.
    pub fn schema(&self) -> SchemaRef {
        self.inner.schema.clone()
    }

    /// The table of every event so far, for avenger-sql's catalog as `events`.
    pub fn table(&self) -> Arc<dyn TableProvider> {
        self.inner.provider.clone()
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

    /// Number of rows in a legacy history scan.
    pub fn len(&self) -> usize {
        self.inner.history_len.load(Ordering::SeqCst)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Appends a frame's events, in the order of arrival, with the columns of
    /// [`EventLog::input_schema`], and numbers them from the next `seq`. Returns their `seq`.
    pub async fn append(&self, events: RecordBatch) -> Result<Range<i64>> {
        self.append_frame(events, true).await
    }

    /// A graph with only unread consumers does not populate the history table.
    pub async fn append_frame(&self, events: RecordBatch, history: bool) -> Result<Range<i64>> {
        Ok(self.append_numbered(events, history).await?.0)
    }

    /// Give the producer graph the exact immutable batch that was accepted.
    pub async fn append_numbered(
        &self,
        events: RecordBatch,
        history: bool,
    ) -> Result<(Range<i64>, RecordBatch)> {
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
        let mut batches = self.inner.table.batches[0].write().await;
        let first = self.inner.next.load(Ordering::SeqCst);
        let Some(next) = i64::try_from(events.num_rows())
            .ok()
            .and_then(|n| first.checked_add(n))
        else {
            return datafusion::common::exec_err!("avenger.events sequence exhausted");
        };
        let count = next - first;
        if count == 0 {
            return Ok((first..first, RecordBatch::new_empty(self.schema())));
        }
        let seq: ArrayRef = Arc::new(Int64Array::from_iter_values(first..next));
        let mut columns = vec![seq];
        columns.extend(events.columns().iter().cloned());
        // The table's schema checks that a column that can't be NULL has no NULL.
        let batch = RecordBatch::try_new(self.inner.schema.clone(), columns)?;
        let mut queue = self.inner.unread.lock().unwrap();
        let publish = |queue: &mut Option<crate::unread::Unread>| -> Result<()> {
            if let Some(queue) = queue {
                queue.append(&batch)?;
            }
            self.inner.next.store(next, Ordering::SeqCst);
            if let Some(recording) = &self.recording {
                recording.pending.lock().unwrap().push(batch.clone());
            }
            Ok(())
        };
        if !history {
            publish(&mut queue)?;
            return Ok((first..next, batch));
        }
        let Some(len) = self.len().checked_add(batch.num_rows()) else {
            return datafusion::common::exec_err!("event history exceeds address space");
        };
        let batch_extents = self.extents_of(&batch)?;
        let mut extents = self.inner.extents.lock().expect("the extents of the log");
        // Each frame appends a few events, and a plan reads many small batches slowly, so the
        // log merges the small batches at the end of the table into one.
        let small_from = self.inner.small_from.load(Ordering::SeqCst);
        let small_rows: usize = batches[small_from..]
            .iter()
            .map(|b| b.num_rows())
            .sum::<usize>()
            + batch.num_rows();
        if small_rows >= MERGED_ROWS || batches.len() + 1 - small_from >= SMALL_BATCHES {
            let mut to_merge: Vec<&RecordBatch> = batches[small_from..].iter().collect();
            to_merge.push(&batch);
            let merged = concat_batches(&self.inner.schema, to_merge)?;
            let mut extent_parts: Vec<Extents> = extents[small_from..].to_vec();
            extent_parts.push(batch_extents);
            let merged_extents = union(&extent_parts);
            publish(&mut queue)?;
            batches.truncate(small_from);
            batches.push(merged);
            extents.truncate(small_from);
            extents.push(merged_extents);
            if small_rows >= MERGED_ROWS {
                self.inner.small_from.store(batches.len(), Ordering::SeqCst);
            }
        } else {
            publish(&mut queue)?;
            batches.push(batch.clone());
            extents.push(batch_extents);
        }
        self.inner.history_len.store(len, Ordering::SeqCst);
        Ok((first..next, batch))
    }

    /// The run of the front of `key` that a plan over the log holds (if it has not evicted final
    /// match batches), or the fresh run that `new` makes, which a later plan of an equal front
    /// shares until eviction. Consumer guards are registered atomically under the run's consumer
    /// lock so no concurrent eviction can drop batches before the new consumer attaches.
    pub(crate) fn run(
        &self,
        key: RunKey,
        need_full: bool,
        latest_count: usize,
        new: impl FnOnce() -> Result<FrontRun>,
    ) -> Result<(Arc<SharedRun>, Option<FullGuard>, Vec<LatestGuard>)> {
        let mut runs = self.inner.runs.lock().expect("the runs of the log");
        runs.retain(|_, run| run.strong_count() > 0);
        if let Some(shared) = runs.get(&key).and_then(Weak::upgrade)
            && let Some((full_guard, latest_guards)) =
                shared.attach_if_not_evicted(need_full, latest_count)
        {
            return Ok((shared, full_guard, latest_guards));
        }
        let shared = Arc::new(SharedRun::new(new()?));
        let (full_guard, latest_guards) = shared.attach_fresh(need_full, latest_count);
        runs.insert(key, Arc::downgrade(&shared));
        Ok((shared, full_guard, latest_guards))
    }

    /// The events after the first `from`, in batches.
    pub async fn events_after(&self, from: usize) -> Vec<RecordBatch> {
        let batches = self.batches_after(from).await;
        batches.into_iter().map(|(batch, _)| batch).collect()
    }

    /// The events after the first `from`, in batches, each with the extents of the batch of the
    /// table that holds it, which are no narrower than its own.
    pub(crate) async fn batches_after(&self, from: usize) -> Vec<(RecordBatch, Extents)> {
        let batches = self.inner.table.batches[0].read().await;
        let extents = self.inner.extents.lock().expect("the extents of the log");
        let mut out = Vec::new();
        let mut at = 0;
        for (batch, extents) in batches.iter().zip(extents.iter()) {
            let rows = batch.num_rows();
            if at + rows > from {
                let skip = from.saturating_sub(at);
                out.push((batch.slice(skip, rows - skip), extents.clone()));
            }
            at += rows;
        }
        out
    }

    /// The place in the [`Extents`] of a batch of the column `name` of the table, which is
    /// `seq` or a timestamp column.
    pub(crate) fn extent_of(&self, name: &str) -> Option<usize> {
        let index = self.inner.schema.index_of(name).ok()?;
        self.inner.extent_columns.iter().position(|c| *c == index)
    }

    /// The extents of `batch`, a batch of the table.
    fn extents_of(&self, batch: &RecordBatch) -> Result<Extents> {
        (self.inner.extent_columns.iter())
            .map(|index| {
                let values = cast(batch.column(*index), &DataType::Int64)?;
                let values = values.as_primitive::<Int64Type>();
                Ok(min(values)
                    .zip(max(values))
                    .map(|(least, greatest)| Extent { least, greatest }))
            })
            .collect()
    }
}

/// The extents of the rows of the batches of `parts` together.
fn union(parts: &[Extents]) -> Extents {
    let columns = parts.first().map_or(0, |part| part.len());
    (0..columns)
        .map(|column| {
            parts
                .iter()
                .filter_map(|part| part[column])
                .reduce(|a, b| Extent {
                    least: a.least.min(b.least),
                    greatest: a.greatest.max(b.greatest),
                })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use datafusion::arrow::{
        array::{TimestampMicrosecondArray, TimestampMillisecondArray},
        datatypes::TimeUnit,
    };
    use futures::executor::block_on;

    use super::*;

    #[test]
    fn history_offsets_do_not_count_an_unread_only_prefix() {
        let rows =
            RecordBatch::try_from_iter([("v", Arc::new(Int64Array::from(vec![1, 2])) as ArrayRef)])
                .unwrap();
        let log = EventLog::new(rows.schema()).unwrap();
        block_on(log.append_frame(rows.clone(), false)).unwrap();
        assert!(log.is_empty());
        assert_eq!(log.position(), 2);
        assert_eq!(block_on(log.append(rows)).unwrap(), 3..5);
        assert_eq!(log.len(), 2);
        assert_eq!(
            block_on(log.events_after(1))[0]
                .column(0)
                .as_primitive::<Int64Type>()
                .value(0),
            4
        );
    }

    #[test]
    fn the_extents_of_a_batch_hold_the_values_of_its_rows_as_the_log_merges_batches() {
        // A timestamp that is out of order across the events, and one that most events lack.
        let schema = Arc::new(Schema::new(vec![
            Field::new(
                "ts",
                DataType::Timestamp(TimeUnit::Microsecond, None),
                false,
            ),
            Field::new("n", DataType::Int64, false),
            Field::new("at", DataType::Timestamp(TimeUnit::Millisecond, None), true),
        ]));
        let log = EventLog::new(schema.clone()).unwrap();
        assert_eq!(log.extent_of("seq"), Some(0));
        assert_eq!(log.extent_of("ts"), Some(1));
        assert_eq!(log.extent_of("at"), Some(2));
        assert_eq!(log.extent_of("n"), None);
        let event = |index: i64| {
            let ts = (index * 7_919) % 10_007;
            let at = (index > 15_000 && index % 3 == 0).then_some(-index);
            let columns: Vec<ArrayRef> = vec![
                Arc::new(TimestampMicrosecondArray::from(vec![ts])),
                Arc::new(Int64Array::from(vec![index])),
                Arc::new(TimestampMillisecondArray::from(vec![at])),
            ];
            RecordBatch::try_new(schema.clone(), columns).unwrap()
        };
        for index in 0..20_000 {
            block_on(log.append(event(index))).unwrap();
        }
        let batches = block_on(log.batches_after(0));
        assert!(batches.len() < 100, "{}", batches.len());
        let (mut rows, mut without) = (0, 0);
        for (batch, extents) in &batches {
            rows += batch.num_rows();
            for (place, column) in [0, 1, 3].into_iter().enumerate() {
                let values = cast(batch.column(column), &DataType::Int64).unwrap();
                let values = values.as_primitive::<Int64Type>();
                let want = (min(values).zip(max(values)))
                    .map(|(least, greatest)| Extent { least, greatest });
                assert_eq!(extents[place], want);
                without += usize::from(want.is_none());
            }
        }
        assert_eq!(rows, 20_000);
        assert!(without > 0);
        // The rest of a batch has the extents of the batch.
        let rest = block_on(log.batches_after(5));
        assert_eq!(rest[0].0.num_rows(), batches[0].0.num_rows() - 5);
        assert_eq!(rest[0].1, batches[0].1);
    }
}

/// A private stream's unread suffix and absolute sequence at a delivery boundary.
#[derive(Clone)]
pub(crate) struct QueueState(i64, Option<crate::unread::Unread>);
impl EventLog {
    pub(crate) fn checkpoint(&self) -> QueueState {
        QueueState(self.position(), self.inner.unread.lock().unwrap().clone())
    }
    pub(crate) fn restore(&self, state: &QueueState) {
        *self.inner.unread.lock().unwrap() = state.1.clone();
        self.inner.next.store(state.0 + 1, Ordering::SeqCst);
    }
}
