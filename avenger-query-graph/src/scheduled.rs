//! The tables that a document graph holds across runs. Timers also have
//! a previous result and can read events since the last tick.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    sync::{
        atomic::{AtomicI64, Ordering},
        Arc,
    },
    time::Duration,
};

use crate::store::ResultStore;
use avenger_streaming::{
    reuse::{BatchSlot, BatchSlotTable},
    EventQueue,
};
use datafusion::{
    arrow::{array::RecordBatch, compute::concat_batches, datatypes::SchemaRef},
    catalog::TableProvider,
    common::{Result, ScalarValue},
    datasource::MemTable,
};

/// A table of `schema` without a row, which its holder gives rows.
fn empty(schema: &SchemaRef) -> Result<Arc<MemTable>> {
    Ok(Arc::new(MemTable::try_new(schema.clone(), vec![vec![]])?))
}

/// The rows of `table`.
async fn rows(table: &MemTable) -> Vec<RecordBatch> {
    table.batches[0].read().await.clone()
}

/// The current rows of one script table. Timers also keep the rows from
/// the start of the latest tick. Clones share both providers.
#[derive(Clone)]
pub struct TableRows {
    schema: SchemaRef,
    now: Arc<MemTable>,
    previous: Arc<MemTable>,
}

impl fmt::Debug for TableRows {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut table = formatter.debug_struct("TableRows");
        table.field("schema", &self.schema).finish_non_exhaustive()
    }
}

impl TableRows {
    /// The rows of a table of the columns `schema`, which has no row.
    pub fn new(schema: SchemaRef) -> Result<Self> {
        Self::with_rows(schema, Vec::new())
    }

    pub(crate) fn with_rows(schema: SchemaRef, batches: Vec<RecordBatch>) -> Result<Self> {
        Ok(Self {
            now: Arc::new(MemTable::try_new(schema.clone(), vec![batches])?),
            previous: empty(&schema)?,
            schema,
        })
    }

    /// The columns of the table.
    pub fn schema(&self) -> SchemaRef {
        self.schema.clone()
    }

    /// The table of the rows of now.
    pub fn now(&self) -> Arc<dyn TableProvider> {
        self.now.clone()
    }

    /// The table of the rows that the table held when the latest tick began.
    pub fn previous(&self) -> Arc<dyn TableProvider> {
        self.previous.clone()
    }

    /// The rows of now.
    pub(crate) async fn rows(&self) -> Vec<RecordBatch> {
        rows(&self.now).await
    }

    /// Gives the table the rows `batches` of a run of its statement, with the types of its
    /// columns, as one batch. Returns whether the rows differ from those that it held.
    pub(crate) async fn set(&self, batches: &[RecordBatch]) -> Result<bool> {
        // The plan of the statement can say that a column holds no NULL, where the table's
        // columns can.
        let batches = (batches.iter().filter(|batch| batch.num_rows() > 0))
            .map(|batch| RecordBatch::try_new(self.schema.clone(), batch.columns().to_vec()))
            .collect::<Result<Vec<_>, _>>()?;
        let next = match batches.len() {
            0 => Vec::new(),
            1 => batches,
            _ => vec![concat_batches(&self.schema, &batches)?],
        };
        let mut held = self.now.batches[0].write().await;
        if *held == next {
            return Ok(false);
        }
        *held = next;
        Ok(true)
    }

    /// Whether `batches` have the columns of the table, by their names and their types.
    pub(crate) fn fits(&self, batches: &[RecordBatch]) -> bool {
        batches.iter().all(|batch| {
            let (wanted, found) = (self.schema.fields(), batch.schema());
            wanted.len() == found.fields().len()
                && (wanted.iter().zip(found.fields())).all(|(wanted, found)| {
                    wanted.name() == found.name() && wanted.data_type() == found.data_type()
                })
        })
    }

    pub(crate) async fn previous_rows(&self) -> Vec<RecordBatch> {
        rows(&self.previous).await
    }

    pub(crate) async fn set_previous(&self, rows: Vec<RecordBatch>) {
        *self.previous.batches[0].write().await = rows;
    }

    /// Keeps the rows of now as the rows of the tick before, as the start of a tick does.
    pub(crate) async fn keep(&self) {
        self.set_previous(self.rows().await).await;
    }
}

/// One statement owns one cursor and one temporary binding. Tuple members
/// and repeated scans use the same binding for the entire evaluation.
#[derive(Clone)]
pub struct NewEvents {
    pub(crate) log: EventQueue,
    pub(crate) source: Option<Arc<avenger_streaming::producer::Producer>>,
    table: Arc<dyn TableProvider>,
    slot: BatchSlot,
    read: Arc<AtomicI64>,
}

pub(crate) struct Binding<'a> {
    reader: &'a NewEvents,
    store: &'a ResultStore,
    end: i64,
}

impl Binding<'_> {
    pub fn commit(self) {
        self.reader.set_read(self.end);
    }
}

impl Drop for Binding<'_> {
    fn drop(&mut self) {
        self.reader.slot.lock().unwrap().clear();
        // Release results that can otherwise pin sliced input buffers. The
        // input key depends on the source position, never on this version.
        self.store.provider_changed(&self.reader.table);
    }
}

impl fmt::Debug for NewEvents {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut events = formatter.debug_struct("NewEvents");
        events.field("read", &self.read()).finish_non_exhaustive()
    }
}

impl NewEvents {
    pub fn derived(source: Arc<avenger_streaming::producer::Producer>) -> Result<Self> {
        let mut reader = Self::new(&source.log)?;
        reader.source = Some(source);
        Ok(reader)
    }

    pub(crate) fn blocked(&self) -> bool {
        self.source.as_ref().is_some_and(|source| source.blocked())
    }

    pub fn new(log: &EventQueue) -> Result<Self> {
        let slot = BatchSlot::default();
        Ok(Self {
            log: log.clone(),
            source: None,
            table: Arc::new(BatchSlotTable::new(log.schema(), slot.clone())),
            slot,
            read: Arc::new(AtomicI64::new(log.subscribe())),
        })
    }

    pub fn table(&self) -> Arc<dyn TableProvider> {
        self.table.clone()
    }

    pub(crate) fn read(&self) -> i64 {
        self.read.load(Ordering::SeqCst)
    }

    pub(crate) fn set_read(&self, read: i64) {
        self.read.store(read, Ordering::SeqCst);
    }

    /// An added or long-absent reader is a new subscription. Only resume
    /// when the source still owns the whole interval it was promised.
    pub(crate) fn restore(&self, read: Option<i64>) {
        if let (Some(read), Some(retained)) = (read, self.log.retention()) {
            if (retained.through..=retained.end).contains(&read) {
                self.set_read(read);
            }
        }
    }

    pub(crate) fn fill<'a>(&'a self, store: &'a ResultStore) -> Result<Binding<'a>> {
        let end = self.log.position();
        let rows = self.log.unread(self.read(), end)?;
        *self.slot.lock().unwrap() = rows;
        store.provider_changed(&self.table);
        Ok(Binding {
            reader: self,
            store,
            end,
        })
    }

    /// Whether `other` is these events, as a clone is.
    pub(crate) fn same(&self, other: &NewEvents) -> bool {
        Arc::ptr_eq(&self.table, &other.table)
    }
}

/// What a graph holds of its statements on a schedule between their ticks, as a host keeps it
/// across a reload of its document, for the graph of the document after the reload: the
/// counter of a document goes on, its tables keep their rows, and each period goes on from
/// its start, through an edit of its file.
#[derive(Clone, Debug, Default)]
pub struct Scheduled {
    /// Present for a stream document. Only a complete definition match can
    /// restore a document that owns a pending gesture.
    pub streams: Option<Arc<StreamState>>,
    /// What the graph holds of each variable of a `SET` with a schedule, by the name of the
    /// variable, with its value.
    pub values: BTreeMap<String, KeptStatement<ScalarValue>>,
    /// What the graph holds of each temporary table with a schedule, by the name of the
    /// table, with its rows.
    pub rows: BTreeMap<String, KeptStatement<Vec<RecordBatch>>>,
}

/// Inputs used only to match a statement across a reload. Arrow batches
/// share their buffers with the old graph until the new one takes over.
#[derive(Clone, Debug, PartialEq)]
pub struct InputState {
    pub(crate) fingerprint: u64,
    pub(crate) tables: BTreeMap<String, Vec<RecordBatch>>,
}

/// What a graph holds of one statement on a schedule: the value of its variable or the rows of
/// its table, `held`, the number `read` of the log's events that the runs of the statement
/// have read, absent for a statement without an unread cursor,
/// whether a tick found the statement `enabled`, the time `start` where its period of
/// milliseconds started, on the clock of the host's ticks, once a tick gave the graph a time,
/// and the length `period` of the period in progress of a statement whose plan gives it.
///
/// A statement that was enabled stays so in the graph that takes this: the first tick of
/// that graph does not run it for its `immediate`, and its period goes on.
#[derive(Clone, Debug)]
pub struct KeptStatement<T> {
    pub held: T,
    /// Snapshot visible to readers before the next input batch.
    pub previous: Option<T>,
    pub read: Option<i64>,
    pub enabled: bool,
    pub start: Option<Duration>,
    pub period: Option<Duration>,
    /// Identity of an input-driven definition and its last successful inputs
    /// for reload within the same process.
    pub input: Option<InputState>,
}

pub struct StreamState {
    pub(crate) started: bool,
    pub(crate) raw: avenger_streaming::QueueState,
    pub(crate) identity: Vec<String>,
    pub(crate) sources: BTreeMap<String, avenger_streaming::producer::Checkpoint>,
    pub(crate) armed: BTreeSet<usize>,
    pub(crate) position: i64,
}

impl fmt::Debug for StreamState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StreamState")
            .field("sources", &self.sources.keys())
            .finish_non_exhaustive()
    }
}

impl Scheduled {
    /// Adds what `later` holds, in place of what this holds of the same names.
    pub fn extend(&mut self, later: Scheduled) {
        if self.streams.is_some() || later.streams.is_some() {
            *self = later;
            return;
        }
        // Keep the values of temporarily absent declarations, but a removed
        // reader no longer owns a claim on this source.
        for value in self.values.values_mut() {
            value.read = None;
        }
        for table in self.rows.values_mut() {
            table.read = None;
        }
        self.values.extend(later.values);
        self.rows.extend(later.rows);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::StoreConfig;
    use avenger_chart::events::{frame, schema, Event};

    #[tokio::test]
    async fn a_new_reader_cannot_restore_a_missing_or_compacted_interval() {
        let log = EventQueue::new(schema()).unwrap();
        let old = NewEvents::new(&log).unwrap();
        log.append_numbered(frame(&vec![Event::default(); 3]))
            .unwrap();
        log.release(2, "remaining reader");
        let new = NewEvents::new(&log).unwrap();
        new.restore(None);
        assert_eq!(new.read(), 3);
        new.restore(Some(old.read()));
        assert_eq!(new.read(), 3);
        new.restore(Some(2));
        assert_eq!(new.read(), 2);
    }

    #[tokio::test]
    async fn a_reused_plan_reads_each_new_binding() {
        use crate::instrumentation::measure_work;
        use datafusion::prelude::SessionContext;
        let log = EventQueue::new(schema()).unwrap();
        let reader = NewEvents::new(&log).unwrap();
        let store = ResultStore::new(StoreConfig {
            budget: 1 << 20,
            max_result: 1 << 20,
        });
        let ctx = SessionContext::new();
        ctx.register_table("incoming", reader.table()).unwrap();
        let plan = ctx
            .sql("SELECT seq FROM incoming WHERE seq > 0")
            .await
            .unwrap()
            .into_unoptimized_plan();
        let graph = store.compile(&ctx.state(), vec![plan]).unwrap();
        for seq in 1..=3 {
            log.append_numbered(frame(&[Event::default()])).unwrap();
            let binding = reader.fill(&store).unwrap();
            let (run, counts) = measure_work(graph.run(&Default::default())).await;
            let run = run.unwrap();
            assert_eq!(
                ScalarValue::try_from_array(run.batches[0][0].column(0), 0).unwrap(),
                ScalarValue::from(seq as i64)
            );
            assert!(counts.execute > 0);
            assert_eq!(counts.physical > 0, seq == 1);
            binding.commit();
        }
    }

    #[tokio::test]
    async fn dropping_an_evaluation_releases_its_table_but_not_its_promise() {
        let log = EventQueue::new(schema()).unwrap();
        let reader = NewEvents::new(&log).unwrap();
        let store = ResultStore::new(StoreConfig {
            budget: 0,
            max_result: 0,
        });
        let rows = frame(&vec![Event::default(); 4096]);
        log.append_numbered(rows).unwrap();
        let mut pending = Box::pin(async {
            let _guard = reader.fill(&store).unwrap();
            futures::future::pending::<()>().await;
        });
        assert!(futures::poll!(&mut pending).is_pending());
        assert_eq!(reader.slot.lock().unwrap().len(), 1);
        drop(pending);
        assert!(reader.slot.lock().unwrap().is_empty());
        assert_eq!(reader.read(), 0);
        let held = log.retention().unwrap();
        assert!(held.bytes > 0);
        reader.fill(&store).unwrap().commit();
        assert!(reader.slot.lock().unwrap().is_empty());
        assert_eq!(reader.read(), 4096);
        log.release(reader.read(), "test");
        assert_eq!(log.retention().unwrap().bytes, 0);
        assert_eq!(log.position(), 4096);
    }
}
