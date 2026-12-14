//! The tables that a document graph holds across runs. Timers also have
//! a previous result and can read events since the last tick.

use std::{
    collections::BTreeMap,
    fmt,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use avenger_streaming::EventLog;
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

/// The events since the last tick of a statement on a schedule, which a graph holds as a table
/// that the plan of the statement scans: before a run of the statement, the graph gives the
/// table the events of its log after those that the latest run read. The first run reads every
/// event so far. Clones share the table and the place in the log.
#[derive(Clone)]
pub struct NewEvents {
    log: EventLog,
    table: Arc<MemTable>,
    /// The number of the log's events that the runs of the statement have read.
    read: Arc<AtomicUsize>,
}

impl fmt::Debug for NewEvents {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut events = formatter.debug_struct("NewEvents");
        events.field("read", &self.read()).finish_non_exhaustive()
    }
}

impl NewEvents {
    /// The events since the last tick of a statement, over the log `log`, of which the
    /// statement has read no event.
    pub fn new(log: &EventLog) -> Result<Self> {
        Ok(Self {
            log: log.clone(),
            table: empty(&log.schema())?,
            read: Arc::default(),
        })
    }

    /// The table of the events, with the columns of the log's table.
    pub fn table(&self) -> Arc<dyn TableProvider> {
        self.table.clone()
    }

    /// The number of the log's events that the runs of the statement have read.
    pub(crate) fn read(&self) -> usize {
        self.read.load(Ordering::SeqCst)
    }

    /// Sets the number of the log's events that the runs of the statement have read, as after
    /// a run, or as a host does that kept the number across a reload of its document.
    pub(crate) fn set_read(&self, read: usize) {
        self.read.store(read.min(self.log.len()), Ordering::SeqCst);
    }

    /// Gives the table the events of the log that no run of the statement has read. Returns
    /// whether the rows of the table differ from those that it held, and the number of the
    /// log's events that a run of the statement over the table has read.
    pub(crate) async fn fill(&self) -> (bool, usize) {
        let read = self.read();
        let events = self.log.events_after(read).await;
        let rows: usize = events.iter().map(RecordBatch::num_rows).sum();
        let mut held = self.table.batches[0].write().await;
        let changed = !(held.is_empty() && events.is_empty());
        *held = events;
        (changed, read + rows)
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
/// have read, which is 0 for a statement that does not read the events since its last tick,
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
    pub read: usize,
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
        self.values.extend(later.values);
        self.rows.extend(later.rows);
    }
}
