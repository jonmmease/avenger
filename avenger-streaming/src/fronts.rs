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
        tree_node::{Transformed, TreeNode, TreeNodeRecursion},
    },
    datasource::{MemTable, provider_as_source},
    logical_expr::{Expr, LogicalPlan, LogicalPlanBuilder, Operator, simplify::SimplifyContext},
    optimizer::simplify_expressions::ExprSimplifier,
    prelude::SessionContext,
};
use futures::lock::Mutex;

use crate::{
    EventLog, Mode, Planned,
    front::FrontState,
    log::Extent,
    small::small_state,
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
    /// The rows of a batch of the session.
    batch: usize,
    /// The error of each plan whose reusable physical plan failed to build.
    fallbacks: Arc<std::sync::Mutex<Vec<String>>>,
}

impl Sessions {
    #[cfg(test)]
    pub(crate) fn new(state: datafusion::execution::SessionState) -> Self {
        Self {
            small: SessionContext::new_with_state(small_state(&state)),
            batch: state.config().batch_size(),
            ctx: SessionContext::new_with_state(state),
            fallbacks: Arc::default(),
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

    /// The session that runs a plan over `rows` rows.
    pub(crate) fn of(&self, rows: usize) -> &SessionContext {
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

/// A front of the plan: the run that it holds, and what its slot holds of the run's output.
struct FrontRead {
    /// The parameters that the stages and the front read.
    reads: BTreeSet<String>,
    /// The run of the front for the values of its parameters, or `None` before their first
    /// values.
    run: Option<Arc<Mutex<FrontRun>>>,
    /// The version of the run's output that the plan's table holds, or `None` when the table
    /// holds the rows of no version of the run.
    version: Option<u64>,
    /// The latest rows of the front's output that the rest reads, and the rows that it keeps,
    /// for a front that keeps them.
    latest: Option<LatestState>,
}

/// The run of a front over the events of a log: the stages over its read of the events, and the
/// state of the front. The plans whose fronts have equal [`RunKey`]s hold one run.
pub(crate) struct FrontRun {
    sessions: Sessions,
    /// The table of the events of a batch of the log, which the stages read.
    frame: Arc<MemTable>,
    events_schema: SchemaRef,
    /// The stages over the frame, bound to the parameters and optimized.
    stages: Planned,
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
    pieces: Latest,
    stages: Planned,
    top: Planned,
    /// The parameters that the stages and the order read.
    reads: BTreeSet<String>,
    kept: Vec<RecordBatch>,
    /// The number of the batches of the front's final rows that `kept` holds the first rows of.
    given: usize,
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
            batch: state.config().batch_size(),
            ctx: SessionContext::new_with_state(state),
            fallbacks: Arc::default(),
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
        let streaming = split_result.map(Streaming::new);
        let (run, tables) = match streaming {
            Ok(streaming) => {
                let slot = |front: &FrontSplit| match &front.latest {
                    Some(latest) => latest.limited.table(),
                    None => front.slot.table(),
                };
                let tables = streaming.split.fronts.iter().map(slot).collect();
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
                streaming.prepare(&self.sessions, &self.log, &values, &all, &all)?;
                streaming.params = values;
                streaming.prepared = true;
            } else if !changed.is_empty() {
                let reads_changed =
                    |reads: &BTreeSet<String>| reads.iter().any(|name| changed.contains(name));
                let latest: Vec<bool> = (streaming.fronts.iter())
                    .map(|front| {
                        (front.latest.as_ref()).is_some_and(|latest| reads_changed(&latest.reads))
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
    /// The fronts of `split`, which hold no event and no value of a parameter.
    fn new(split: Split) -> Streaming {
        let latest = |pieces: Latest| LatestState {
            stages: Planned::new(LogicalPlan::default()),
            top: Planned::new(LogicalPlan::default()),
            reads: pieces.reads(),
            pieces,
            kept: Vec::new(),
            given: 0,
            limited: None,
        };
        let fronts = (split.fronts.iter())
            .map(|front| FrontRead {
                reads: front.reads(),
                run: None,
                version: None,
                latest: front.latest.clone().map(latest),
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
    /// front whose place `latest` holds or that has another run. The kept rows of the other
    /// fronts stay. Changes commit only once every front succeeds, so an error leaves the
    /// previous runs and caches intact.
    fn prepare(
        &mut self,
        sessions: &Sessions,
        log: &EventLog,
        values: &HashMap<String, ScalarValue>,
        rebuild: &[bool],
        latest: &[bool],
    ) -> Result<()> {
        let mut staged = Vec::with_capacity(self.fronts.len());
        for index in 0..self.fronts.len() {
            let run = if rebuild[index] {
                let front = &self.split.fronts[index];
                let reads = &self.fronts[index].reads;
                let params = Self::param_values(values, reads);
                let key = RunKey {
                    session: sessions.ctx.session_id(),
                    stages: front.stages.clone(),
                    front: front.front.clone(),
                    params: (reads.iter())
                        .filter_map(|name| Some((name.clone(), values.get(name)?.clone())))
                        .collect(),
                };
                Some(log.run(key, || FrontRun::new(sessions, log, front, &params))?)
            } else {
                None
            };
            let latest_plans = if rebuild[index] || latest[index] {
                if let Some(latest) = &self.fronts[index].latest {
                    let params = Self::param_values(values, &latest.reads);
                    let state = sessions.ctx.state();
                    let stages =
                        Planned::new(state.optimize(&bind(&latest.pieces.stages, &params)?)?);
                    let top = Planned::new(state.optimize(&bind(&latest.pieces.top, &params)?)?);
                    Some((stages, top))
                } else {
                    None
                }
            } else {
                None
            };
            staged.push((run, latest_plans));
        }
        for (index, (run, latest_plans)) in staged.into_iter().enumerate() {
            let read = &mut self.fronts[index];
            if let Some(run) = run {
                read.run = Some(run);
                read.version = None;
            }
            if let Some((stages, top)) = latest_plans {
                // The kept rows follow the front's final rows and the parameters of the rest's
                // stages, so they start again from every final row.
                let latest = read.latest.as_mut().expect("the latest rows of the front");
                latest.stages = stages;
                latest.top = top;
                latest.kept = Vec::new();
                latest.given = 0;
                read.version = None;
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
            let run = read.run.clone().expect("the run of a prepared front");
            // A plan holds the lock of one run at a time, so the plans of one log wait for no
            // lock in a circle.
            let mut run = run.lock().await;
            run.apply(log).await?;
            if read.version == Some(run.version) {
                continue;
            }
            match &mut read.latest {
                Some(latest) => {
                    let FrontState::Match(front) = &run.state else {
                        unreachable!("the latest rows are of a front of MATCH_RECOGNIZE");
                    };
                    // The final rows since the ones that the kept rows are of join the kept
                    // rows, and the open rows join a copy of them, whose first rows the rest
                    // reads.
                    let slot = &self.split.fronts[index].slot;
                    let pieces = &latest.pieces;
                    let finals = front.finals();
                    if finals.len() > latest.given {
                        let new = &finals[latest.given..];
                        let mut candidates = latest.kept.clone();
                        candidates.extend(run_over(sessions, slot, &latest.stages, new).await?);
                        latest.kept =
                            run_over(sessions, &pieces.candidates, &latest.top, &candidates)
                                .await?;
                        latest.given = finals.len();
                    }
                    let mut candidates = latest.kept.clone();
                    let open = front.open_rows();
                    candidates.extend(run_over(sessions, slot, &latest.stages, &open).await?);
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
                        changed.insert(index);
                    }
                }
                None => {
                    let slot = &self.split.fronts[index].slot;
                    slot.set_compact(run.output()?).await;
                    changed.insert(index);
                }
            }
            read.version = Some(run.version);
        }
        Ok(())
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
        let frame = Arc::new(MemTable::try_new(events_schema.clone(), vec![vec![]])?);
        let stages = bind(&frame_stages(front, &frame)?, params)?;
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
            edges,
            state: FrontState::new(
                sessions,
                &front.front,
                stages.schema(),
                params,
                state.execution_props(),
            )?,
            stages: Planned::new(state.optimize(&stages)?),
            sessions: sessions.clone(),
            frame,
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
            if !self.edges.iter().any(|edge| edge.excludes(&extents)) {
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
                    *self.frame.batches[0].write().await = vec![events];
                    for kept in self.stages.execute(&self.sessions, rows).await? {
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

/// The stages of `front` over `frame` in place of `events`.
fn frame_stages(front: &FrontSplit, frame: &Arc<MemTable>) -> Result<LogicalPlan> {
    let scan = LogicalPlanBuilder::scan(
        front.scan.table_name.clone(),
        provider_as_source(frame.clone()),
        None,
    )?
    .build()?;
    let original = LogicalPlan::TableScan(front.scan.clone());
    let stages = (front.stages.clone())
        .transform_down(|p| match p == original {
            true => Ok(Transformed::new(
                scan.clone(),
                true,
                TreeNodeRecursion::Jump,
            )),
            false => Ok(Transformed::no(p)),
        })?
        .data;
    Ok(stages)
}

/// `plan` bound to `params`.
fn bind(plan: &LogicalPlan, params: &Option<ParamValues>) -> Result<LogicalPlan> {
    match params {
        Some(params) => plan.clone().with_param_values(params.clone()),
        None => Ok(plan.clone()),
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
