//! The fronts of one plan over the log's events: the split of the plan, whose fronts each read the
//! log's events after the ones that they applied, and the tables that the rest of the plan reads.
//!
//! The run of a front, its stages and its state, belongs to the log: the plans over one log whose
//! fronts are equal hold one run, which reads each event once, and each plan gives the table of
//! its own front the rows of the run.

use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};

use datafusion::{
    arrow::{
        array::{ArrayRef, RecordBatch},
        compute::concat_batches,
        datatypes::SchemaRef,
    },
    catalog::TableProvider,
    common::{
        DataFusionError, ParamValues, Result, ScalarValue, plan_err,
        tree_node::{Transformed, TreeNode},
    },
    logical_expr::{Expr, LogicalPlan, Operator, simplify::SimplifyContext},
    optimizer::simplify_expressions::ExprSimplifier,
    prelude::SessionContext,
};
use futures::lock::Mutex;

use crate::{
    EventLog, Mode, Planned, TemplateCache,
    front::FrontState,
    log::Extent,
    small::{reusable_state, small_state},
    split::{
        Bound, Front, FrontSplit, Latest, Param, Reason, Slot, Split, compact, reads_events, split,
    },
};

/// The most events that a catch-up runs through the stages at once.
const CHUNK_ROWS: usize = 8_192;

/// The sessions that run the plans of the fronts, each with one partition, since the stages of
/// a front read the rows of a frame in their order.
#[derive(Clone)]
pub(crate) struct Sessions {
    /// A copy of the caller's session, which prepares the fronts.
    pub(crate) ctx: SessionContext,
    /// The session of small plans, which runs a plan over at most `batch` rows.
    small: SessionContext,
    /// The session of reusable plans over more than `batch` rows (skips only dynamic-filter
    /// pushdown).
    reusable: SessionContext,
    /// The rows of a batch of the session.
    batch: usize,
    /// The error of each plan whose reusable physical plan failed to build or execute.
    fallbacks: Arc<std::sync::Mutex<Vec<String>>>,
    /// Cached parameterized templates shared across parameter updates of this session's fronts.
    pub(crate) templates: Arc<std::sync::Mutex<TemplateCache>>,
}

impl Sessions {
    #[cfg(test)]
    pub(crate) fn new(state: datafusion::execution::SessionState) -> Self {
        Self {
            small: SessionContext::new_with_state(small_state(&state)),
            reusable: SessionContext::new_with_state(reusable_state(&state)),
            batch: state.config().batch_size(),
            ctx: SessionContext::new_with_state(state),
            fallbacks: Arc::default(),
            templates: Arc::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn fallbacks(&self) -> Vec<String> {
        let fallbacks = self
            .fallbacks
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        fallbacks.clone()
    }

    /// The session that builds and runs a reusable plan over `rows` rows.
    pub(crate) fn of(&self, rows: usize) -> &SessionContext {
        match self.small(rows) {
            true => &self.small,
            false => &self.reusable,
        }
    }

    /// The session that runs a fresh fallback plan over `rows` rows.
    pub(crate) fn fallback_of(&self, rows: usize) -> &SessionContext {
        match self.small(rows) {
            true => &self.small,
            false => &self.ctx,
        }
    }

    /// Whether a plan over `rows` rows runs in the session of small plans.
    pub(crate) fn small(&self, rows: usize) -> bool {
        rows <= self.batch
    }

    /// Keep `error`, for which a plan plans its physical plan at each run.
    pub(crate) fn fall_back(&self, error: &DataFusionError) {
        self.fall_back_message(error.to_string());
    }

    /// Keep `message`, for which a plan plans its physical plan at each run.
    pub(crate) fn fall_back_message(&self, message: impl Into<String>) {
        let mut fallbacks = self
            .fallbacks
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        fallbacks.push(message.into());
    }
}

/// A cloneable handle that reads the reuse fallback errors of a [`Fronts`] without locking it.
#[derive(Clone)]
pub struct Fallbacks(Arc<std::sync::Mutex<Vec<String>>>);

impl Fallbacks {
    /// The errors recorded so far for plans of the fronts that fell back from physical plan reuse.
    pub fn get(&self) -> Vec<String> {
        let fallbacks = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        fallbacks.clone()
    }
}

/// The fronts of one plan over the events of a log, without the run of the rest of the plan.
///
/// A plan that [`split`] splits runs incrementally: each read of the events has its stages and
/// its front, whose output is a table, and [`Fronts::rest`] is the rest of the plan over those
/// tables. A plan that doesn't split is its own rest, over the table of the log. After
/// [`Fronts::apply`], the rest gives the rows of the plan over every event of the log.
///
/// The fronts of the plans of one session over one log share the runs of their equal fronts:
/// the fronts of equal stages, of equal reductions of their rows, and of equal values of the
/// parameters that they read. Such a run reads each event of the log once, for all its plans,
/// and each plan has tables of its own, which hold the rows of the runs as of its last
/// [`Fronts::apply`].
pub struct Fronts {
    sessions: Sessions,
    log: EventLog,
    run: Run,
    /// The tables that the rest reads.
    tables: Vec<Arc<dyn TableProvider>>,
    /// The tables whose rows changed since a caller took them.
    changed: BTreeSet<usize>,
}

enum Run {
    Streaming(Box<Streaming>),
    /// A plan that doesn't split, and the number of the log's events at the last apply.
    Batch {
        reasons: Vec<Reason>,
        plan: LogicalPlan,
        applied: usize,
    },
}

/// The fronts of a plan that splits.
struct Streaming {
    split: Split,
    /// The fronts, in the order of the split's fronts.
    fronts: Vec<FrontRead>,
    /// The values of the parameters that the fronts read, by their names without `$`.
    params: HashMap<String, ScalarValue>,
    /// Whether the parameters have their first values, and each front its state.
    prepared: bool,
}

/// A front of the plan: the run that it holds, and what its tables hold of the run's output.
struct FrontRead {
    /// The parameters that the stages and the front read.
    reads: BTreeSet<String>,
    /// The run of the front for the values of its parameters, or `None` before their first
    /// values.
    run: Option<Arc<SharedRun>>,
    /// Index into `Fronts::tables` for `front.slot.table()`, or `None` when every read of the
    /// front's slot was replaced by a `Latest` consumer.
    slot_table: Option<usize>,
    /// The version of the run's output that `front.slot` holds, or `None` before the first apply
    /// of this run.
    slot_version: Option<u64>,
    /// RAII registration keeping full-history `MatchState::finals` alive while `slot_table` is
    /// active on `run`.
    full_guard: Option<FullGuard>,
    /// The latest rows of the front's output that the rest reads, one per distinct `Latest`
    /// consumer on this front.
    latest: Vec<LatestState>,
}

/// Active consumers attached to a [`FrontRun`], synchronized synchronously so RAII guards can
/// unregister in `Drop` and [`EventLog::run`] can check eviction without awaiting the run mutex.
#[derive(Default)]
struct Consumers {
    /// Number of active full-history readers attached to this run.
    full_readers: usize,
    /// Next unique id for a [`LatestGuard`].
    next_id: u64,
    /// Number of `MatchState::finals` batches folded by each active `Latest` consumer.
    latest_given: HashMap<u64, usize>,
    /// Whether any `MatchState::finals` batch has been evicted from this run. Once true, no new
    /// consumer starting from batch 0 may attach to this run.
    evicted: bool,
}

/// A shared [`FrontRun`] paired with its synchronous consumer watermark tracker.
pub(crate) struct SharedRun {
    pub(crate) run: Mutex<FrontRun>,
    consumers: Arc<std::sync::Mutex<Consumers>>,
}

impl SharedRun {
    pub(crate) fn new(run: FrontRun) -> Self {
        SharedRun {
            run: Mutex::new(run),
            consumers: Arc::default(),
        }
    }

    /// Atomically checks that this run has not evicted any final match batches and registers the
    /// requested consumer guards (each `LatestGuard` starting at `given = 0`). Returns `None` if
    /// eviction has already occurred.
    pub(crate) fn attach_if_not_evicted(
        &self,
        need_full: bool,
        latest_count: usize,
    ) -> Option<(Option<FullGuard>, Vec<LatestGuard>)> {
        let mut guard = self
            .consumers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if guard.evicted {
            return None;
        }
        Some(self.register_locked(&mut guard, need_full, latest_count))
    }

    /// Registers consumer guards on a freshly constructed (non-evicted) run.
    pub(crate) fn attach_fresh(
        &self,
        need_full: bool,
        latest_count: usize,
    ) -> (Option<FullGuard>, Vec<LatestGuard>) {
        let mut guard = self
            .consumers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        self.register_locked(&mut guard, need_full, latest_count)
    }

    /// Atomically pins `count` new `LatestGuard`s at `given = 0` if this run has not evicted any
    /// final match batches. Used when a `Latest` consumer's own parameter changes without
    /// rebuilding the `FrontRun`.
    fn register_latest_if_not_evicted(&self, count: usize) -> Option<Vec<LatestGuard>> {
        let mut guard = self
            .consumers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if guard.evicted {
            return None;
        }
        let (_, latest) = self.register_locked(&mut guard, false, count);
        Some(latest)
    }

    fn register_locked(
        &self,
        consumers: &mut Consumers,
        need_full: bool,
        latest_count: usize,
    ) -> (Option<FullGuard>, Vec<LatestGuard>) {
        let full = if need_full {
            consumers.full_readers += 1;
            Some(FullGuard {
                consumers: self.consumers.clone(),
            })
        } else {
            None
        };
        let mut latest = Vec::with_capacity(latest_count);
        for _ in 0..latest_count {
            let id = consumers.next_id;
            consumers.next_id += 1;
            consumers.latest_given.insert(id, 0);
            latest.push(LatestGuard {
                consumers: self.consumers.clone(),
                id,
            });
        }
        (full, latest)
    }

    /// Evicts `MatchState::finals` up to `min(given)` when no full-history reader is attached and
    /// at least one `Latest` consumer is registered, marking `evicted = true` whenever any batch
    /// is dropped.
    fn try_evict(&self, state: &mut FrontState) {
        let FrontState::Match(front) = state else {
            return;
        };
        if front.retained_finals() == 0 {
            return;
        }
        let mut consumers = self
            .consumers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if consumers.full_readers > 0 || consumers.latest_given.is_empty() {
            return;
        }
        if let Some(up_to) = consumers.latest_given.values().copied().min()
            && front.evict_finals(up_to) > 0
        {
            consumers.evicted = true;
        }
    }

    #[cfg(test)]
    fn is_evicted(&self) -> bool {
        self.consumers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .evicted
    }
}

/// RAII guard for a full-history reader attached to a [`SharedRun`].
pub(crate) struct FullGuard {
    consumers: Arc<std::sync::Mutex<Consumers>>,
}

impl Drop for FullGuard {
    fn drop(&mut self) {
        let mut guard = self
            .consumers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        guard.full_readers = guard.full_readers.saturating_sub(1);
    }
}

/// RAII guard for a `Latest` consumer attached to a [`SharedRun`].
pub(crate) struct LatestGuard {
    consumers: Arc<std::sync::Mutex<Consumers>>,
    id: u64,
}

impl LatestGuard {
    fn set_given(&self, given: usize) {
        let mut guard = self
            .consumers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(entry) = guard.latest_given.get_mut(&self.id) {
            *entry = given;
        }
    }
}

impl Drop for LatestGuard {
    fn drop(&mut self) {
        let mut guard = self
            .consumers
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        guard.latest_given.remove(&self.id);
    }
}

/// The run of a front over the events of a log: the stages over its read of the events, and the
/// state of the front. The plans whose fronts have equal [`RunKey`]s hold one run.
pub(crate) struct FrontRun {
    sessions: Sessions,
    events_schema: SchemaRef,
    /// The stages over a frame, backed by a parameterized reusable template.
    stages: Planned,
    key: Option<EventKey>,
    /// The bounds of the stages with the values of the parameters. The run reads no batch of
    /// the log that one of them excludes.
    edges: Vec<Edge>,
    state: FrontState,
    /// The number of the log's events that the front holds.
    applied: usize,
    /// The number of the changes of the front's output.
    version: u64,
    /// The compact columns of the output of the version, once a plan read them.
    output: Option<Vec<ArrayRef>>,
}

/// A bound of the stages of a front with the value of its parameters: the place of its column in
/// the extents of the log's batches, the comparison with the column on its left, and the value
/// as the integer that holds it, or `None` for `NULL`, with which no row compares.
struct Edge {
    column: usize,
    op: Operator,
    value: Option<i64>,
}

impl Edge {
    /// `bound` with the values `params`, over the columns of `log`, or `None` for a value that
    /// is no constant of the type of the column, which excludes no batch.
    fn new(
        bound: &Bound,
        params: &Option<ParamValues>,
        log: &EventLog,
        simplify: &SimplifyContext,
    ) -> Result<Option<Edge>> {
        let Some(column) = log.extent_of(&bound.column) else {
            return Ok(None);
        };
        let value = (bound.value.clone()).transform(|e| match (&e, params) {
            (Expr::Placeholder(placeholder), Some(params)) => {
                let value = params.get_placeholders_with_values(&placeholder.id)?;
                Ok(Transformed::yes(Expr::Literal(value.value, None)))
            }
            _ => Ok(Transformed::no(e)),
        })?;
        let value = ExprSimplifier::new(simplify.clone()).simplify(value.data);
        let Ok(Expr::Literal(value, _)) = value else {
            return Ok(None);
        };
        let schema = log.schema();
        let typed = &value.data_type() == schema.field_with_name(&bound.column)?.data_type();
        let value = match value {
            value if value.is_null() => None,
            ScalarValue::Int64(value)
            | ScalarValue::TimestampSecond(value, _)
            | ScalarValue::TimestampMillisecond(value, _)
            | ScalarValue::TimestampMicrosecond(value, _)
            | ScalarValue::TimestampNanosecond(value, _)
                if typed =>
            {
                value
            }
            _ => return Ok(None),
        };
        Ok(Some(Edge {
            column,
            op: bound.op,
            value,
        }))
    }

    /// Whether no row of a batch with `extents` passes the bound.
    fn excludes(&self, extents: &[Option<Extent>]) -> bool {
        let Some(value) = self.value else {
            return true;
        };
        let Some(Extent { least, greatest }) = extents[self.column] else {
            return true;
        };
        match self.op {
            Operator::GtEq => greatest < value,
            Operator::Gt => greatest <= value,
            Operator::Eq => value < least || greatest < value,
            Operator::LtEq => value < least,
            Operator::Lt => value <= least,
            _ => false,
        }
    }
}

/// What tells the run of a front from the other runs over a log: the session, the stages and the
/// front as [`split`] gives them, and the values of the parameters that they read, in the order
/// of the names. The fronts of equal keys give equal rows: the stages and the front hold no
/// subquery, so they read no table but the events of the log and the slots of the front.
#[derive(PartialEq, Eq, Hash)]
pub(crate) struct RunKey {
    session: String,
    stages: LogicalPlan,
    front: Front,
    params: Vec<(String, ScalarValue)>,
}

/// The pieces of [`Latest`], bound to the parameters and optimized, and the first rows of the
/// stages' rows of the front's final rows, in the rest's order.
struct LatestState {
    /// Index into `Fronts::tables` for `pieces.limited.table()`.
    table: usize,
    pieces: Latest,
    stages: Planned,
    top: Planned,
    /// The parameters that the stages and the order read.
    reads: BTreeSet<String>,
    kept: Vec<RecordBatch>,
    /// The number of the batches of the front's final rows that `kept` holds the first rows of.
    given: usize,
    /// RAII consumer watermark registration on the owning `SharedRun`.
    guard: Option<LatestGuard>,
    /// The version of the run's output that `limited` reflects, or `None` before the first apply
    /// of this run or parameter set.
    version: Option<u64>,
    /// The rows of the slot `limited`, or `None` before the first rows.
    limited: Option<Option<RecordBatch>>,
}

impl Fronts {
    /// The fronts of `plan`, a plan whose table of events is the log's. The fronts run in a copy
    /// of `ctx`, a session with the functions of the plan, with one partition, since the stages
    /// of a front read the rows of a frame in their order. A plan of a front over at most a
    /// batch of rows, as the stages over the events of a frame, runs in the session of small
    /// plans ([`small_state`]). `param` tells what each placeholder of the plan holds, by its
    /// name without `$`, as [`split`] takes it: a plan with a front that reads a placeholder
    /// that takes no scalar value, as the state of a selection, runs as its batch plan.
    ///
    /// The fronts hold no event until the first [`Fronts::set_params`], which gives their
    /// parameters their first values.
    pub fn new(
        ctx: &SessionContext,
        log: EventLog,
        plan: &LogicalPlan,
        param: &dyn Fn(&str) -> Param,
    ) -> Result<Fronts> {
        if !reads_events(plan, &log.table()) {
            return plan_err!("the plan doesn't read the events of the log");
        }
        let mut state = ctx.state();
        state.config_mut().options_mut().execution.target_partitions = 1;
        let sessions = Sessions {
            small: SessionContext::new_with_state(small_state(&state)),
            reusable: SessionContext::new_with_state(reusable_state(&state)),
            batch: state.config().batch_size(),
            ctx: SessionContext::new_with_state(state),
            fallbacks: Arc::default(),
            templates: Arc::default(),
        };
        let constant = std::cell::RefCell::new(None);
        let checked = |name: &str| {
            let kind = param(name);
            if kind == Param::Constant {
                let mut slot = constant.borrow_mut();
                if slot.is_none() {
                    *slot = Some(name.to_string());
                }
            }
            kind
        };
        let split_result = split(plan, &log.table(), &checked);
        if let Some(name) = constant.into_inner() {
            return plan_err!(
                "Fronts::new cannot run a plan with Param::Constant for `{name}`; bind constants before building fronts"
            );
        }
        let (run, tables) = match split_result {
            Ok(split) => {
                let mut tables = Vec::new();
                let streaming = Streaming::new(split, &mut tables);
                (Run::Streaming(Box::new(streaming)), tables)
            }
            Err(reasons) => {
                let run = Run::Batch {
                    reasons,
                    plan: plan.clone(),
                    applied: 0,
                };
                (run, vec![log.table()])
            }
        };
        Ok(Fronts {
            sessions,
            log,
            run,
            tables,
            changed: BTreeSet::new(),
        })
    }

    /// The error of each plan of the fronts whose physical plan failed to build or execute for
    /// reuse, which then plans its physical plan at each run. A test of a host can assert that it
    /// is empty.
    pub fn fallbacks(&self) -> Vec<String> {
        self.fallback_reader().get()
    }

    /// A handle that reads [`Fronts::fallbacks`] without locking `self`.
    pub fn fallback_reader(&self) -> Fallbacks {
        Fallbacks(self.sessions.fallbacks.clone())
    }

    /// How the plan runs.
    pub fn mode(&self) -> Mode {
        match &self.run {
            Run::Streaming(_) => Mode::Streaming,
            Run::Batch { reasons, .. } => Mode::Batch(reasons.clone()),
        }
    }

    /// The rest of the plan, which reads [`Fronts::tables`] and holds the plan's parameters as
    /// placeholders. It is the plan itself when the plan doesn't split.
    pub fn rest(&self) -> &LogicalPlan {
        match &self.run {
            Run::Streaming(streaming) => &streaming.split.rest,
            Run::Batch { plan, .. } => plan,
        }
    }

    /// The tables that the rest reads and that the fronts change, one for each front in their
    /// order: the output of the front, or its latest rows when the front keeps them. The one
    /// table of a plan that doesn't split is the log's.
    pub fn tables(&self) -> &[Arc<dyn TableProvider>] {
        &self.tables
    }

    /// The names of the parameters that the fronts read, without `$`. The rest can read others.
    pub fn reads(&self) -> BTreeSet<String> {
        match &self.run {
            Run::Streaming(streaming) => streaming.reads().cloned().collect(),
            Run::Batch { .. } => BTreeSet::new(),
        }
    }

    /// Applies the log's events after the ones that the fronts applied. Returns the places in
    /// [`Fronts::tables`] of the tables whose rows changed since the last call that returned
    /// them. Before the first [`Fronts::set_params`], the fronts of a plan that splits apply no
    /// event.
    pub async fn apply(&mut self) -> Result<Vec<usize>> {
        match &mut self.run {
            Run::Streaming(streaming) if !streaming.prepared => return Ok(Vec::new()),
            Run::Streaming(streaming) => {
                streaming
                    .apply(&self.sessions, &self.log, &mut self.changed)
                    .await?
            }
            Run::Batch { applied, .. } => {
                let events = self.log.len();
                if events != *applied {
                    *applied = events;
                    self.changed.insert(0);
                }
            }
        }
        Ok(std::mem::take(&mut self.changed).into_iter().collect())
    }

    /// Sets the values of the parameters that the fronts read, from `params`, which holds a value
    /// for each of them, by its name without `$`, and can hold others. The first call builds
    /// each front, and a later one builds again, from the log's events, each front that reads a
    /// parameter whose value changed, or takes the run of another plan's equal front of those
    /// values. Returns the tables whose rows changed, as
    /// [`Fronts::apply`] does, and applies the log's events as it does.
    pub async fn set_params(
        &mut self,
        params: &HashMap<String, ScalarValue>,
    ) -> Result<Vec<usize>> {
        if let Run::Streaming(streaming) = &mut self.run {
            let values = streaming.values(params)?;
            let changed: BTreeSet<&String> = (values.iter())
                .filter(|(name, value)| streaming.params.get(*name) != Some(value))
                .map(|(name, _)| name)
                .collect();
            if !streaming.prepared {
                let all = vec![true; streaming.fronts.len()];
                let all_latest: Vec<Vec<bool>> = (streaming.fronts.iter())
                    .map(|front| vec![true; front.latest.len()])
                    .collect();
                streaming.prepare(&self.sessions, &self.log, &values, &all, &all_latest)?;
                streaming.params = values;
                streaming.prepared = true;
            } else if !changed.is_empty() {
                let reads_changed =
                    |reads: &BTreeSet<String>| reads.iter().any(|name| changed.contains(name));
                let latest: Vec<Vec<bool>> = (streaming.fronts.iter())
                    .map(|front| {
                        (front.latest.iter())
                            .map(|latest| reads_changed(&latest.reads))
                            .collect()
                    })
                    .collect();
                let rebuild: Vec<bool> = (streaming.fronts.iter())
                    .map(|front| reads_changed(&front.reads))
                    .collect();
                streaming.prepare(&self.sessions, &self.log, &values, &rebuild, &latest)?;
                streaming.params = values;
            }
        }
        self.apply().await
    }
}

impl Streaming {
    /// The fronts of `split`, which hold no event and no value of a parameter, registering each
    /// table that the rest reads in `tables`.
    fn new(split: Split, tables: &mut Vec<Arc<dyn TableProvider>>) -> Streaming {
        let fronts = (split.fronts.iter())
            .map(|front| {
                let slot_table = if front.reads_all || front.latest.is_empty() {
                    let index = tables.len();
                    tables.push(front.slot.table());
                    Some(index)
                } else {
                    None
                };
                let latest = (front.latest.iter())
                    .map(|pieces| {
                        let table = tables.len();
                        tables.push(pieces.limited.table());
                        LatestState {
                            table,
                            stages: Planned::new(LogicalPlan::default()),
                            top: Planned::new(LogicalPlan::default()),
                            reads: pieces.reads(),
                            pieces: pieces.clone(),
                            kept: Vec::new(),
                            given: 0,
                            guard: None,
                            version: None,
                            limited: None,
                        }
                    })
                    .collect();
                FrontRead {
                    reads: front.reads(),
                    run: None,
                    slot_table,
                    slot_version: None,
                    full_guard: None,
                    latest,
                }
            })
            .collect();
        Streaming {
            split,
            fronts,
            params: HashMap::new(),
            prepared: false,
        }
    }

    /// The names of the parameters that the fronts read.
    fn reads(&self) -> impl Iterator<Item = &String> {
        (self.fronts.iter()).flat_map(|front| {
            let latest = front.latest.iter().flat_map(|latest| &latest.reads);
            front.reads.iter().chain(latest)
        })
    }

    /// The values of the parameters that the fronts read, from `params`.
    fn values(
        &self,
        params: &HashMap<String, ScalarValue>,
    ) -> Result<HashMap<String, ScalarValue>> {
        self.reads()
            .map(|name| match params.get(name) {
                Some(value) => Ok((name.clone(), value.clone())),
                None => plan_err!("a front reads the parameter `{name}`, which has no value"),
            })
            .collect()
    }

    /// The values of the parameters `names` from `values`, or `None` without parameters.
    fn param_values(
        values: &HashMap<String, ScalarValue>,
        names: &BTreeSet<String>,
    ) -> Option<ParamValues> {
        if names.is_empty() {
            return None;
        }
        let map = (names.iter())
            .filter_map(|name| Some((name.clone(), values.get(name)?.clone().into())))
            .collect();
        Some(ParamValues::Map(map))
    }

    /// The run of the values of the parameters for each front whose place `rebuild` holds, which
    /// is the log's run of an equal front or a new one, and the plans of the latest rows of each
    /// `Latest` consumer whose place `latest` holds or whose front has another run. When a
    /// `Latest` consumer's own parameter changes after its run has already evicted final match
    /// batches, the front rebuilds from the log so the consumer can re-fold from batch 0. The
    /// kept rows of unchanged consumers stay. Changes commit only once every front succeeds, so
    /// an error leaves the previous runs and caches intact.
    fn prepare(
        &mut self,
        sessions: &Sessions,
        log: &EventLog,
        values: &HashMap<String, ScalarValue>,
        rebuild: &[bool],
        latest: &[Vec<bool>],
    ) -> Result<()> {
        enum StagedFront {
            Unchanged,
            Rebuilt {
                run: Arc<SharedRun>,
                full_guard: Option<FullGuard>,
                latest: Vec<(LatestGuard, Planned, Planned)>,
            },
            LatestOnly {
                updates: Vec<(usize, LatestGuard, Planned, Planned)>,
            },
        }

        let mut staged = Vec::with_capacity(self.fronts.len());
        for index in 0..self.fronts.len() {
            let any_latest_changed = latest[index].iter().any(|&c| c);
            if !rebuild[index] && !any_latest_changed {
                staged.push(StagedFront::Unchanged);
                continue;
            }
            if !rebuild[index]
                && any_latest_changed
                && let Some(shared) = &self.fronts[index].run
            {
                let changed_indices: Vec<usize> = (latest[index].iter().enumerate())
                    .filter(|(_, c)| **c)
                    .map(|(i, _)| i)
                    .collect();
                if let Some(guards) = shared.register_latest_if_not_evicted(changed_indices.len()) {
                    let mut updates = Vec::with_capacity(changed_indices.len());
                    for (li, guard) in changed_indices.into_iter().zip(guards) {
                        let consumer = &self.fronts[index].latest[li];
                        let params = Self::param_values(values, &consumer.reads);
                        let stages = Planned::from_template(
                            sessions,
                            &consumer.pieces.stages,
                            None,
                            &params,
                        )?;
                        let top =
                            Planned::from_template(sessions, &consumer.pieces.top, None, &params)?;
                        updates.push((li, guard, stages, top));
                    }
                    staged.push(StagedFront::LatestOnly { updates });
                    continue;
                }
            }
            let front = &self.split.fronts[index];
            let read = &self.fronts[index];
            let params = Self::param_values(values, &read.reads);
            let key = RunKey {
                session: sessions.ctx.session_id(),
                stages: front.stages.clone(),
                front: front.front.clone(),
                params: (read.reads.iter())
                    .filter_map(|name| Some((name.clone(), values.get(name)?.clone())))
                    .collect(),
            };
            let (run, full_guard, latest_guards) =
                log.run(key, read.slot_table.is_some(), read.latest.len(), || {
                    FrontRun::new(sessions, log, front, &params)
                })?;
            let mut latest_staged = Vec::with_capacity(read.latest.len());
            for (consumer, guard) in read.latest.iter().zip(latest_guards) {
                let params = Self::param_values(values, &consumer.reads);
                let stages =
                    Planned::from_template(sessions, &consumer.pieces.stages, None, &params)?;
                let top = Planned::from_template(sessions, &consumer.pieces.top, None, &params)?;
                latest_staged.push((guard, stages, top));
            }
            staged.push(StagedFront::Rebuilt {
                run,
                full_guard,
                latest: latest_staged,
            });
        }
        for (index, stage) in staged.into_iter().enumerate() {
            let read = &mut self.fronts[index];
            match stage {
                StagedFront::Unchanged => {}
                StagedFront::Rebuilt {
                    run,
                    full_guard,
                    latest,
                } => {
                    read.run = Some(run);
                    read.full_guard = full_guard;
                    read.slot_version = None;
                    for (consumer, (guard, stages, top)) in read.latest.iter_mut().zip(latest) {
                        consumer.guard = Some(guard);
                        consumer.stages = stages;
                        consumer.top = top;
                        consumer.kept = Vec::new();
                        consumer.given = 0;
                        consumer.version = None;
                    }
                }
                StagedFront::LatestOnly { updates } => {
                    for (li, guard, stages, top) in updates {
                        let consumer = &mut read.latest[li];
                        consumer.guard = Some(guard);
                        consumer.stages = stages;
                        consumer.top = top;
                        consumer.kept = Vec::new();
                        consumer.given = 0;
                        consumer.version = None;
                    }
                }
            }
        }
        Ok(())
    }

    /// Has the run of each front apply the log's events after the ones that it applied, which
    /// the run of another plan's equal front did already, gives each table the rows of its
    /// front, and adds the tables whose rows changed to `changed`. A table has its new rows
    /// before a later front can fail.
    async fn apply(
        &mut self,
        sessions: &Sessions,
        log: &EventLog,
        changed: &mut BTreeSet<usize>,
    ) -> Result<()> {
        for index in 0..self.fronts.len() {
            let read = &mut self.fronts[index];
            let shared = read.run.clone().expect("the run of a prepared front");
            // A plan holds the lock of one run at a time, so the plans of one log wait for no
            // lock in a circle.
            let mut run = shared.run.lock().await;
            run.apply(log).await?;
            let version = run.version;
            if let Some(slot_table) = read.slot_table
                && read.slot_version != Some(version)
            {
                let slot = &self.split.fronts[index].slot;
                slot.set_compact(run.output()?).await;
                changed.insert(slot_table);
                read.slot_version = Some(version);
            }
            for latest in &mut read.latest {
                if latest.version == Some(version) {
                    continue;
                }
                let FrontState::Match(front) = &run.state else {
                    unreachable!("the latest rows are of a front of MATCH_RECOGNIZE");
                };
                // The final rows since the ones that the kept rows are of join the kept rows,
                // and the open rows join a copy of them, whose first rows the rest reads.
                let pieces = &latest.pieces;
                let total = front.finals_total();
                if total > latest.given {
                    let new = front
                        .finals_from(latest.given)
                        .expect("finals retained while LatestGuard holds watermark");
                    let mut candidates = latest.kept.clone();
                    candidates
                        .extend(run_over(sessions, &pieces.input, &latest.stages, &new).await?);
                    latest.kept =
                        run_over(sessions, &pieces.candidates, &latest.top, &candidates).await?;
                    latest.given = total;
                    if let Some(guard) = &latest.guard {
                        guard.set_given(total);
                    }
                }
                let mut candidates = latest.kept.clone();
                let open = front.open_rows();
                candidates.extend(run_over(sessions, &pieces.input, &latest.stages, &open).await?);
                let first =
                    run_over(sessions, &pieces.candidates, &latest.top, &candidates).await?;
                let rows = concat(&first)?.and_then(|rows| {
                    let skip = pieces.skip.min(rows.num_rows());
                    (skip < rows.num_rows()).then(|| rows.slice(skip, rows.num_rows() - skip))
                });
                if latest.limited.as_ref() != Some(&rows) {
                    match &rows {
                        Some(rows) => pieces.limited.set(rows.columns().to_vec()).await,
                        None => pieces.limited.set_empty().await,
                    }
                    latest.limited = Some(rows);
                    changed.insert(latest.table);
                }
                latest.version = Some(version);
            }
            shared.try_evict(&mut run.state);
        }
        Ok(())
    }
}

/// Extract only a direct equality over the event scan. Moving a predicate
/// through a projection or an OR could change which rows (or errors) survive.
struct EventKey {
    column: usize,
    value: Vec<u8>,
    templates: Arc<crate::log::KeyedTemplates>,
}

impl EventKey {
    fn stages(
        front: &FrontSplit,
        log: &EventLog,
        sessions: &Sessions,
        params: &Option<ParamValues>,
    ) -> Result<(Planned, Option<Self>)> {
        use datafusion::arrow::datatypes::DataType;
        let mut key = None;
        let stages = front.stages.clone().transform_up(|node| {
            if let LogicalPlan::Filter(filter) = &node
                && matches!(filter.input.as_ref(),LogicalPlan::TableScan(scan) if scan == &front.scan)
                && let Expr::BinaryExpr(eq) = &filter.predicate
                && eq.op == Operator::Eq
                && let Expr::Column(name) = eq.left.as_ref()
                && let Expr::Literal(ScalarValue::Binary(Some(value)), _) = eq.right.as_ref()
                && let Ok(column) = log.schema().index_of(&name.name)
                && log.schema().field(column).data_type() == &DataType::Binary
            {
                key = Some(Self { column, value:value.clone(), templates:log.keyed_templates(sessions.ctx.session_id()) });
                return Ok(Transformed::yes(filter.input.as_ref().clone()));
            }
            Ok(Transformed::no(node))
        })?.data;
        let mut shared;
        let scope = match &key {
            Some(key) => {
                shared = sessions.clone();
                shared.templates = key.templates.cache.clone();
                &shared
            }
            None => sessions,
        };
        Ok((
            Planned::from_template(scope, &stages, Some(&front.scan), params)?,
            key,
        ))
    }

    fn select(&self, events: RecordBatch) -> Result<Option<RecordBatch>> {
        use datafusion::arrow::{
            array::{BinaryArray, BooleanArray},
            compute::filter_record_batch,
        };
        let values = events
            .column(self.column)
            .as_any()
            .downcast_ref::<BinaryArray>()
            .expect("binary event key");
        let matches = |value: Option<&[u8]>| value == Some(self.value.as_slice());
        if !values.iter().any(matches) {
            return Ok(None);
        }
        if events.num_rows() == 1 {
            return Ok(Some(events));
        }
        let mask = BooleanArray::from_iter(values.iter().map(matches));
        Ok(Some(filter_record_batch(&events, &mask)?))
    }
}

impl FrontRun {
    /// The run of `front` over `log` with the values `params` of its parameters, which holds no
    /// event.
    fn new(
        sessions: &Sessions,
        log: &EventLog,
        front: &FrontSplit,
        params: &Option<ParamValues>,
    ) -> Result<FrontRun> {
        let events_schema = Arc::new(front.scan.projected_schema.as_arrow().clone());
        let (stages, key) = EventKey::stages(front, log, sessions, params)?;
        let state = sessions.ctx.state();
        let simplify = SimplifyContext::builder()
            .with_config_options(state.config_options().clone())
            .with_query_execution_start_time(state.execution_props().query_execution_start_time)
            .build();
        let mut edges = Vec::new();
        for bound in front.bounds() {
            edges.extend(Edge::new(&bound, params, log, &simplify)?);
        }
        Ok(FrontRun {
            key,
            edges,
            state: FrontState::new(
                sessions,
                &front.front,
                stages.unoptimized_schema(),
                params,
                state.execution_props(),
            )?,
            stages,
            sessions: sessions.clone(),
            events_schema,
            applied: 0,
            version: 0,
            output: None,
        })
    }

    /// Runs the log's events after the applied ones through the stages, which read them from
    /// the frame, and the front. The version counts each change of the front's output, so a
    /// plan that holds the run reads the change whichever plan applied the events.
    async fn apply(&mut self, log: &EventLog) -> Result<()> {
        let batches = log.batches_after(self.applied).await;
        // The stages map each row on its own and the fronts read rows in order, so a catch-up
        // over many batches runs them in chunks. The cursor passes a chunk once it applied, so
        // an event that fails fails again on the next frame, and for each plan that holds the
        // run, as the batch plan does. A batch that a bound excludes gives the stages no row,
        // so the cursor passes it with the chunk before it.
        let mut chunk: Vec<RecordBatch> = Vec::new();
        let (mut rows, mut passed) = (0, 0);
        let count = batches.len();
        for (index, (events, extents)) in batches.into_iter().enumerate() {
            passed += events.num_rows();
            if !self.edges.iter().any(|edge| edge.excludes(&extents))
                && let Some(events) = match &self.key {
                    Some(key) => key.select(events)?,
                    None => Some(events),
                }
            {
                rows += events.num_rows();
                chunk.push(RecordBatch::try_new(
                    self.events_schema.clone(),
                    events.columns().to_vec(),
                )?);
            }
            if rows >= CHUNK_ROWS || index + 1 == count {
                if !chunk.is_empty() {
                    let events = concat_batches(&self.events_schema, &chunk)?;
                    chunk.clear();
                    // Small and large executions use the same input slot.
                    let batches = {
                        let _lease = match &self.key {
                            Some(key) => Some(key.templates.lease.lock().await),
                            None => None,
                        };
                        self.stages
                            .execute_with_input(&self.sessions, rows, events)
                            .await?
                    };
                    for kept in batches {
                        if kept.num_rows() > 0 && self.state.apply(&kept).await? {
                            self.version += 1;
                            self.output = None;
                        }
                    }
                }
                self.applied += passed;
                (rows, passed) = (0, 0);
            }
        }
        Ok(())
    }

    /// The columns of the front's output, compact as [`Slot::set`] makes them, once for the
    /// plans that hold the run.
    fn output(&mut self) -> Result<Vec<ArrayRef>> {
        if self.output.is_none() {
            let columns = self.state.output()?;
            self.output = Some(columns.into_iter().map(compact).collect());
        }
        Ok(self.output.clone().expect("the columns of the output"))
    }
}

/// The rows of `batches` as one batch, or `None` without rows.
fn concat(batches: &[RecordBatch]) -> Result<Option<RecordBatch>> {
    let batches: Vec<&RecordBatch> = batches.iter().filter(|b| b.num_rows() > 0).collect();
    match batches.first() {
        None => Ok(None),
        Some(first) => Ok(Some(concat_batches(
            &first.schema(),
            batches.iter().copied(),
        )?)),
    }
}

/// The rows of `plan` over `rows`, which it reads through `slot`, or none without rows.
async fn run_over(
    sessions: &Sessions,
    slot: &Slot,
    plan: &Planned,
    rows: &[RecordBatch],
) -> Result<Vec<RecordBatch>> {
    let Some(rows) = concat(rows)? else {
        return Ok(Vec::new());
    };
    slot.set(rows.columns().to_vec()).await;
    plan.execute(sessions, rows.num_rows()).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use datafusion::arrow::{
        array::{Float64Array, StringArray},
        datatypes::{DataType, Field, Schema},
    };

    fn test_log() -> EventLog {
        let schema = Arc::new(Schema::new(vec![
            Field::new("type", DataType::Utf8, false),
            Field::new("x", DataType::Float64, false),
        ]));
        EventLog::new(schema).unwrap()
    }

    fn test_plan(query: &str, log: &EventLog) -> LogicalPlan {
        let parse = avenger_sql_syntax::parse(query);
        assert!(parse.ok(), "{query}: {:?}", parse.diagnostics());
        let catalog =
            avenger_sql::catalog::MemoryCatalog::new().with_table(&["events"], log.table());
        let analysis = avenger_sql::analysis::analyze(
            &parse.syntax(),
            &catalog,
            &avenger_sql::library::Library::new(),
            &avenger_sql::analysis::Options::default(),
        );
        assert!(
            analysis.diagnostics.is_empty(),
            "{query}: {:?}",
            analysis.diagnostics
        );
        analysis.plan.unwrap()
    }

    fn drag_frame(log: &EventLog, start_x: f64, moves: usize) -> RecordBatch {
        let mut types = Vec::with_capacity(moves + 2);
        let mut xs = Vec::with_capacity(moves + 2);
        types.push("pointerdown");
        xs.push(start_x);
        for i in 0..moves {
            types.push("pointermove");
            xs.push(start_x + (i + 1) as f64);
        }
        types.push("pointerup");
        xs.push(start_x + (moves + 1) as f64);
        RecordBatch::try_new(
            log.input_schema(),
            vec![
                Arc::new(StringArray::from(types)),
                Arc::new(Float64Array::from(xs)),
            ],
        )
        .unwrap()
    }

    async fn match_stats(fronts: &Fronts) -> (usize, usize, bool, Arc<SharedRun>) {
        let Run::Streaming(streaming) = &fronts.run else {
            panic!("expected streaming fronts");
        };
        let shared = streaming.fronts[0].run.clone().unwrap();
        let run = shared.run.lock().await;
        let FrontState::Match(front) = &run.state else {
            panic!("expected MatchState");
        };
        (
            front.retained_finals(),
            front.finals_base(),
            shared.is_evicted(),
            shared.clone(),
        )
    }

    async fn collect_rows(ctx: &SessionContext, plan: &LogicalPlan) -> Vec<Vec<String>> {
        let df = ctx.execute_logical_plan(plan.clone()).await.unwrap();
        let batches = df.collect().await.unwrap();
        let mut out = Vec::new();
        for batch in batches {
            for row in 0..batch.num_rows() {
                let mut cols = Vec::with_capacity(batch.num_columns());
                for col in 0..batch.num_columns() {
                    cols.push(
                        ScalarValue::try_from_array(batch.column(col), row)
                            .unwrap()
                            .to_string(),
                    );
                }
                out.push(cols);
            }
        }
        out.sort();
        out
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn match_finals_evict_at_min_watermark_and_handle_lagging_late_and_param_changes() {
        let ctx = SessionContext::new();
        avenger_sql::register(&ctx).unwrap();
        let log = test_log();
        let drag = "FROM events \
            |> MATCH_RECOGNIZE(ORDER BY seq MEASURES min(seq) AS first, max(seq) AS last, count(*) AS steps \
                 PATTERN (down move+ up?) \
                 DEFINE down AS type = 'pointerdown', move AS type = 'pointermove', up AS type = 'pointerup')";

        // Query A: two distinct `Latest` consumers on one front (no full reader).
        let q_a = format!(
            "CREATE VIEW drags AS ({drag});\n\
             FROM drags AS a |> WHERE a.steps >= @min_steps |> ORDER BY a.last DESC |> LIMIT 1 |> SELECT a.first AS af, a.last AS al\n\
             |> CROSS JOIN (FROM drags AS b |> ORDER BY b.first ASC |> LIMIT 1 |> SELECT b.first AS bf, b.last AS bl)"
        );
        // Query B: another `Fronts` with one `Latest` consumer sharing the exact same `FrontRun`.
        let q_b = format!("{drag} |> ORDER BY last DESC |> LIMIT 1 |> SELECT first, last");

        let plan_a = test_plan(&q_a, &log);
        let plan_b = test_plan(&q_b, &log);
        let mut fronts_a = Fronts::new(&ctx, log.clone(), &plan_a, &|_| Param::Value).unwrap();
        let mut fronts_b = Fronts::new(&ctx, log.clone(), &plan_b, &|_| Param::Value).unwrap();

        let p0 = HashMap::from([("min_steps".to_string(), ScalarValue::Int64(Some(0)))]);
        fronts_a.set_params(&p0).await.unwrap();
        fronts_b.set_params(&HashMap::new()).await.unwrap();

        // Both fronts share the same `SharedRun` before eviction.
        let (_, _, _, run_a0) = match_stats(&fronts_a).await;
        let (_, _, _, run_b0) = match_stats(&fronts_b).await;
        assert!(Arc::ptr_eq(&run_a0, &run_b0));

        // Append two finalized drags, apply ONLY `fronts_a`: `fronts_b` lags at `given = 0`, so
        // finals MUST be retained and `evicted` MUST remain false.
        log.append(drag_frame(&log, 10.0, 2)).await.unwrap();
        log.append(drag_frame(&log, 20.0, 4)).await.unwrap();
        fronts_a.apply().await.unwrap();
        let (retained, base, evicted, _) = match_stats(&fronts_a).await;
        assert!(retained > 0, "lagging consumer must pin finals");
        assert_eq!(base, 0);
        assert!(!evicted);

        // Now `fronts_b` catches up: `min(given)` reaches `finals_total()`, so all finals evict.
        fronts_b.apply().await.unwrap();
        let (retained, base, evicted, _) = match_stats(&fronts_a).await;
        assert_eq!(retained, 0, "all consumed finals must be evicted");
        assert!(base > 0);
        assert!(evicted);

        // Append another drag and drop `fronts_b` before it applies: `fronts_b`'s RAII guard
        // unregisters so `fronts_a`'s next apply evicts cleanly.
        log.append(drag_frame(&log, 30.0, 1)).await.unwrap();
        drop(fronts_b);
        fronts_a.apply().await.unwrap();
        let (retained, base_after, evicted, _) = match_stats(&fronts_a).await;
        assert_eq!(retained, 0);
        assert!(base_after > base);
        assert!(evicted);

        // Late-joining `Fronts C` after eviction MUST NOT share the evicted `SharedRun`, and MUST
        // see the full history from batch 0 (matching batch execution).
        let q_c = format!("{drag} |> AGGREGATE COUNT(*) AS total, MIN(first) AS earliest");
        let plan_c = test_plan(&q_c, &log);
        let mut fronts_c = Fronts::new(&ctx, log.clone(), &plan_c, &|_| Param::Value).unwrap();
        fronts_c.set_params(&HashMap::new()).await.unwrap();
        let (c_retained, c_base, c_evicted, run_c) = match_stats(&fronts_c).await;
        assert!(!Arc::ptr_eq(&run_a0, &run_c));
        assert!(c_retained > 0, "full-history reader must retain finals");
        assert_eq!(c_base, 0);
        assert!(!c_evicted);
        assert_eq!(
            collect_rows(&ctx, fronts_c.rest()).await,
            collect_rows(&ctx, &plan_c).await
        );

        // Changing a `Latest`-only parameter (`@min_steps`) on `fronts_a` AFTER eviction MUST
        // rebuild its `FrontRun` from the log so `min_steps = 5` finds the historical drag with
        // 6 steps (`moves = 4` + down + up) rather than missing evicted finals!
        let p5 = HashMap::from([("min_steps".to_string(), ScalarValue::Int64(Some(5)))]);
        fronts_a.set_params(&p5).await.unwrap();
        let bound_a = plan_a
            .clone()
            .with_param_values(ParamValues::Map(HashMap::from([(
                "min_steps".to_string(),
                ScalarValue::Int64(Some(5)).into(),
            )])))
            .unwrap();
        assert_eq!(
            collect_rows(&ctx, fronts_a.rest()).await,
            collect_rows(&ctx, &bound_a).await
        );
        // Note: `fronts_c` is a full-history reader sharing the fresh non-evicted run with
        // `fronts_a` now, so once `fronts_c` drops, `fronts_a`'s next apply evicts again!
        drop(fronts_c);
        fronts_a.apply().await.unwrap();
        let (retained, base_rebuilt, evicted_rebuilt, _) = match_stats(&fronts_a).await;
        assert_eq!(retained, 0);
        assert!(base_rebuilt > 0);
        assert!(evicted_rebuilt);
    }
}
