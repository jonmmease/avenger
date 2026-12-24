//! The tables that a document graph holds across runs. Timers also have
//! a previous result and can read events since the last tick.

use std::{
    collections::BTreeMap,
    fmt,
    sync::{
        atomic::{AtomicI64, Ordering},
        Arc,
    },
    time::Duration,
};

use crate::store::ResultStore;
use avenger_streaming::{
    producer::Sequences,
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
    with_origin: bool,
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
    /// Check the entire unread interval, including earlier failed deliveries.
    pub(crate) fn excludes(&self, types: &std::collections::BTreeSet<String>) -> bool {
        use datafusion::arrow::array::StringArray;
        self.reader.slot.lock().unwrap().iter().all(|batch| {
            batch
                .column_by_name(avenger_chart::events::TYPE)
                .and_then(|column| column.as_any().downcast_ref::<StringArray>())
                .is_some_and(|kinds| kinds.iter().flatten().all(|kind| !types.contains(kind)))
        })
    }

    pub(crate) fn max_origin(&self) -> Result<Option<avenger_streaming::Provenance>> {
        self.reader.log.max_origin(self.reader.read(), self.end)
    }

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
        Self::derived_with_origin(source, false)
    }

    pub fn derived_with_origin(
        source: Arc<avenger_streaming::producer::Producer>,
        with_origin: bool,
    ) -> Result<Self> {
        let mut reader = Self::new_with_origin(&source.log, with_origin)?;
        reader.source = Some(source);
        Ok(reader)
    }

    pub(crate) fn blocked(&self) -> bool {
        self.source.as_ref().is_some_and(|source| source.blocked())
    }

    pub fn new(log: &EventQueue) -> Result<Self> {
        Self::new_with_origin(log, false)
    }

    pub fn new_with_origin(log: &EventQueue, with_origin: bool) -> Result<Self> {
        let slot = BatchSlot::default();
        let schema = if with_origin {
            log.origin_schema()
        } else {
            log.schema()
        };
        Ok(Self {
            log: log.clone(),
            source: None,
            with_origin,
            table: Arc::new(BatchSlotTable::new(schema, slot.clone())),
            slot,
            read: Arc::new(AtomicI64::new(log.subscribe())),
        })
    }

    pub fn with_origin(&self) -> bool {
        self.with_origin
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

    pub(crate) fn fill<'a>(&'a self, store: &'a ResultStore) -> Result<Binding<'a>> {
        let end = self.log.position();
        let rows = if self.with_origin {
            self.log.unread_with_origin(self.read(), end)?
        } else {
            self.log.unread(self.read(), end)?
        };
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

/// The document state a host can take to a new graph after an edit.
/// Unread rows, partial matches and producer errors belong to the old graph.
#[derive(Clone, Debug, Default)]
pub struct Scheduled {
    /// Last raw `seq`, including zero for a document that has seen no events.
    /// Absent on the initial open, before a host has saved any graph.
    pub event_seq: Option<i64>,
    /// Monotonic tick counter preserved across live reloads for global `(tick_id, pos)` ordering.
    pub tick_id: i64,
    /// Last sequence positions by fully qualified stream name.
    pub streams: BTreeMap<String, Sequences>,
    /// What the graph holds of each variable of a `SET` with a schedule, by the name of the
    /// variable, with its value.
    pub values: BTreeMap<String, KeptStatement<ScalarValue>>,
    /// What the graph holds of each temporary table with a schedule, by the name of the
    /// table, with its rows.
    pub rows: BTreeMap<String, KeptStatement<Vec<RecordBatch>>>,
    /// Timer state of scheduled `INSERT INTO` statements, keyed by `(stream_name, writer_order)`.
    pub inserts: BTreeMap<(String, usize), KeptStatement<()>>,
    /// Last observed value of each `STREAM_CHANGES` emitter, keyed by target stream name.
    pub changes: BTreeMap<String, ScalarValue>,
    /// Active popup session tokens by `(panel, mark_id)` of each open popup trigger.
    pub open_popups: BTreeMap<(Option<Vec<u8>>, Option<String>), String>,
}

/// Inputs used only to match a statement across a reload. Arrow batches
/// share their buffers with the old graph until the new one takes over.
#[derive(Clone, Debug, PartialEq)]
pub struct InputState {
    pub(crate) fingerprint: u64,
    pub(crate) tables: BTreeMap<String, Vec<RecordBatch>>,
}

/// The committed value or table rows and the current timer period on the
/// host's clock. A timer that was already enabled keeps its deadline and
/// skips `immediate` on the first tick after an edit.
#[derive(Clone, Debug)]
pub struct KeptStatement<T> {
    pub held: T,
    /// Snapshot visible to readers before the next input batch.
    pub previous: Option<T>,
    pub enabled: bool,
    pub start: Option<Duration>,
    pub period: Option<Duration>,
    /// Identity of an input-driven definition and its last successful inputs
    /// for reload within the same process.
    pub input: Option<InputState>,
}

impl Scheduled {
    /// Adds what `later` holds, in place of what this holds of the same names.
    pub fn extend(&mut self, later: Scheduled) {
        // An edit can temporarily remove a stream or all event readers.
        self.event_seq = self.event_seq.max(later.event_seq);
        self.tick_id = self.tick_id.max(later.tick_id);
        self.streams.extend(later.streams);
        self.values.extend(later.values);
        self.rows.extend(later.rows);
        self.inserts.extend(later.inserts);
        self.changes.extend(later.changes);
        if later.event_seq.is_some() && later.event_seq >= self.event_seq {
            self.open_popups = later.open_popups;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::StoreConfig;
    use avenger_chart::events::{frame, schema, Event};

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

    #[test]
    fn extend_replaces_open_popups_only_for_newer_or_equal_snapshots() {
        let key = (None, Some("menu".to_owned()));
        let mut kept = Scheduled {
            event_seq: Some(2),
            open_popups: std::collections::BTreeMap::from([(key.clone(), "A".to_owned())]),
            ..Default::default()
        };
        // Default / absent event_seq leaves existing popup state intact.
        kept.extend(Scheduled::default());
        assert_eq!(kept.open_popups.get(&key).map(String::as_str), Some("A"));

        // Older snapshot does not overwrite newer popup state.
        kept.extend(Scheduled {
            event_seq: Some(1),
            ..Default::default()
        });
        assert_eq!(kept.open_popups.get(&key).map(String::as_str), Some("A"));

        // Newer snapshot clears popups that closed between reloads.
        kept.extend(Scheduled {
            event_seq: Some(5),
            ..Default::default()
        });
        assert!(kept.open_popups.is_empty());
    }
}
