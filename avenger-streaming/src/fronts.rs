//! The fronts of one plan over the log's events: the split of the plan, whose fronts each read the
//! log's events after the ones that they applied, and the tables that the rest of the plan reads.

use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};

use datafusion::{
    arrow::{array::RecordBatch, compute::concat_batches, datatypes::SchemaRef},
    catalog::TableProvider,
    common::{
        ParamValues, Result, ScalarValue, plan_err,
        tree_node::{Transformed, TreeNode, TreeNodeRecursion},
    },
    datasource::{MemTable, provider_as_source},
    logical_expr::{LogicalPlan, LogicalPlanBuilder},
    prelude::SessionContext,
};

use crate::{
    EventLog, Mode, execute, expr_param_names,
    front::FrontState,
    param_names,
    small::small_state,
    split::{Front, FrontSplit, Latest, Slot, Split, reads_events, split},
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
}

impl Sessions {
    /// The session that runs a plan over `rows` rows.
    pub(crate) fn of(&self, rows: usize) -> &SessionContext {
        match rows <= self.batch {
            true => &self.small,
            false => &self.ctx,
        }
    }
}

/// The fronts of one plan over the events of a log, without the run of the rest of the plan.
///
/// A plan that [`split`] splits runs incrementally: each read of the events has its stages and
/// its front, whose output is a table, and [`Fronts::rest`] is the rest of the plan over those
/// tables. A plan that doesn't split is its own rest, over the table of the log. After
/// [`Fronts::apply`], the rest gives the rows of the plan over every event of the log.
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
        rejection: crate::Rejection,
        plan: LogicalPlan,
        applied: usize,
    },
}

/// The fronts of a plan that splits.
struct Streaming {
    split: Split,
    /// The fronts, in the order of the split's fronts.
    fronts: Vec<FrontRun>,
    /// The table of the events of a batch of the log, which every front's stages read.
    frame: Arc<MemTable>,
    events_schema: SchemaRef,
    /// The rest as the latest rows of the front's output, and the rows that it keeps.
    latest: Option<LatestState>,
    /// The values of the parameters that the fronts read, by their names without `$`.
    params: HashMap<String, ScalarValue>,
    /// Whether the parameters have their first values, and each front its state.
    prepared: bool,
}

/// A front of the plan and the stages over its read of the events.
struct FrontRun {
    /// The stages over the frame, bound to the parameters and optimized.
    stages: LogicalPlan,
    state: FrontState,
    /// The parameters that the stages and the front read.
    reads: BTreeSet<String>,
    /// The number of the log's events that the front holds.
    applied: usize,
    /// Whether the front's output differs from the rows of its slot.
    stale: bool,
}

/// The pieces of [`Latest`], bound to the parameters and optimized, and the first rows of the
/// stages' rows of the front's final rows, in the rest's order.
struct LatestState {
    pieces: Latest,
    stages: LogicalPlan,
    top: LogicalPlan,
    /// The parameters that the stages and the order read.
    reads: BTreeSet<String>,
    kept: Vec<RecordBatch>,
    /// The rows of the slot `limited`, or `None` before the first rows.
    limited: Option<Option<RecordBatch>>,
}

impl Fronts {
    /// The fronts of `plan`, a plan whose table of events is the log's. The fronts run in a copy
    /// of `ctx`, a session with the functions of the plan, with one partition, since the stages
    /// of a front read the rows of a frame in their order. A plan of a front over at most a
    /// batch of rows, as the stages over the events of a frame, runs in the session of small
    /// plans ([`small_state`]). `states` holds the names, without `$`, of the placeholders of
    /// the plan that take no scalar value, as the state of a selection: a plan with a front
    /// that reads one runs as its batch plan.
    ///
    /// The fronts hold no event until the first [`Fronts::set_params`], which gives their
    /// parameters their first values.
    pub fn new(
        ctx: &SessionContext,
        log: EventLog,
        plan: &LogicalPlan,
        states: &BTreeSet<String>,
    ) -> Result<Fronts> {
        let mut state = ctx.state();
        state.config_mut().options_mut().execution.target_partitions = 1;
        let sessions = Sessions {
            small: SessionContext::new_with_state(small_state(&state)),
            batch: state.config().batch_size(),
            ctx: SessionContext::new_with_state(state),
        };
        let streaming = split(plan, &log.table()).and_then(|split| {
            let streaming = Streaming::new(split);
            let state = streaming.reads().find(|name| states.contains(*name));
            match state.cloned() {
                Some(name) => Err(crate::Rejection {
                    message: format!(
                        "a front over events reads `${name}`, which is no scalar value"
                    ),
                }),
                None => Ok(streaming),
            }
        });
        let (run, tables) = match streaming {
            Ok(streaming) => {
                let slots: Vec<&Slot> = match &streaming.latest {
                    Some(latest) => vec![&latest.pieces.limited],
                    None => (streaming.split.fronts.iter())
                        .map(|front| &front.slot)
                        .collect(),
                };
                let tables = slots.iter().map(|slot| slot.table()).collect();
                (Run::Streaming(Box::new(streaming)), tables)
            }
            Err(rejection) => {
                if !reads_events(plan, &log.table()) {
                    return plan_err!("the plan doesn't read the events of the log");
                }
                let run = Run::Batch {
                    rejection,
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

    /// How the plan runs.
    pub fn mode(&self) -> Mode {
        match &self.run {
            Run::Streaming(_) => Mode::Streaming,
            Run::Batch { rejection, .. } => Mode::Batch(rejection.clone()),
        }
    }

    /// The rest of the plan, which reads [`Fronts::tables`] and holds the plan's parameters as
    /// placeholders. It is the plan itself when the plan doesn't split.
    pub fn rest(&self) -> &LogicalPlan {
        match &self.run {
            Run::Streaming(streaming) => match &streaming.latest {
                Some(latest) => &latest.pieces.rest,
                None => &streaming.split.downstream,
            },
            Run::Batch { plan, .. } => plan,
        }
    }

    /// The tables that the rest reads and that the fronts change: the output of each front, or
    /// the table of the log when the plan doesn't split.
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
    /// parameter whose value changed. Returns the tables whose rows changed, as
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
                streaming.params = values;
                let all = vec![true; streaming.fronts.len()];
                streaming.prepare(&self.sessions, &all, true)?;
                streaming.prepared = true;
            } else if !changed.is_empty() {
                let reads_changed =
                    |reads: &BTreeSet<String>| reads.iter().any(|name| changed.contains(name));
                let latest =
                    (streaming.latest.as_ref()).is_some_and(|latest| reads_changed(&latest.reads));
                let rebuild: Vec<bool> = (streaming.fronts.iter())
                    .map(|front| reads_changed(&front.reads))
                    .collect();
                streaming.params = values;
                streaming.prepare(&self.sessions, &rebuild, latest)?;
            }
        }
        self.apply().await
    }
}

impl Streaming {
    /// The fronts of `split`, which hold no event and no value of a parameter.
    fn new(split: Split) -> Streaming {
        let events_schema = Arc::new(split.fronts[0].scan.projected_schema.as_arrow().clone());
        let frame = MemTable::try_new(events_schema.clone(), vec![vec![]]).expect("a table");
        let fronts = (split.fronts.iter())
            .map(|front| {
                let mut reads = param_names(&front.stages);
                reads.extend(front_reads(&front.front));
                FrontRun {
                    stages: LogicalPlan::default(),
                    state: FrontState::Empty,
                    reads,
                    applied: 0,
                    stale: true,
                }
            })
            .collect();
        let latest = split.latest.clone().map(|pieces| {
            let mut reads = param_names(&pieces.stages);
            reads.extend(param_names(&pieces.top));
            LatestState {
                stages: LogicalPlan::default(),
                top: LogicalPlan::default(),
                pieces,
                reads,
                kept: Vec::new(),
                limited: None,
            }
        });
        Streaming {
            split,
            fronts,
            frame: Arc::new(frame),
            events_schema,
            latest,
            params: HashMap::new(),
            prepared: false,
        }
    }

    /// The names of the parameters that the fronts read.
    fn reads(&self) -> impl Iterator<Item = &String> {
        let fronts = self.fronts.iter().flat_map(|front| &front.reads);
        let latest = self.latest.iter().flat_map(|latest| &latest.reads);
        fronts.chain(latest)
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

    /// The values of the parameters `names`, or `None` without parameters.
    fn param_values(&self, names: &BTreeSet<String>) -> Option<ParamValues> {
        if names.is_empty() {
            return None;
        }
        let values = (names.iter())
            .filter_map(|name| Some((name.clone(), self.params.get(name)?.clone().into())))
            .collect();
        Some(ParamValues::Map(values))
    }

    /// A new front for each front whose place `rebuild` holds, with the plans of the parameters,
    /// and the plans of the latest rows when `latest` or when a front is new.
    fn prepare(&mut self, sessions: &Sessions, rebuild: &[bool], latest: bool) -> Result<()> {
        let state = sessions.ctx.state();
        let mut rebuilt = false;
        for (index, _) in rebuild.iter().enumerate().filter(|(_, rebuild)| **rebuild) {
            rebuilt = true;
            let front = &self.split.fronts[index];
            let params = self.param_values(&self.fronts[index].reads);
            let stages = bind(&frame_stages(front, &self.frame)?, &params)?;
            let run = &mut self.fronts[index];
            run.state = FrontState::new(
                sessions,
                &front.front,
                stages.schema(),
                &params,
                state.execution_props(),
            )?;
            run.stages = state.optimize(&stages)?;
            run.applied = 0;
            run.stale = true;
        }
        if !(latest || rebuilt) {
            return Ok(());
        }
        // The kept rows follow the front's final rows and the parameters of the rest's stages, so
        // they start again from every final row.
        let params = (self.latest.as_ref()).and_then(|latest| self.param_values(&latest.reads));
        if let Some(latest) = &mut self.latest {
            latest.stages = state.optimize(&bind(&latest.pieces.stages, &params)?)?;
            latest.top = state.optimize(&bind(&latest.pieces.top, &params)?)?;
            latest.kept = Vec::new();
            for run in &mut self.fronts {
                run.stale = true;
                if let FrontState::Match(front) = &mut run.state {
                    front.give_finals_again();
                }
            }
        }
        Ok(())
    }

    /// Runs the log's events after the applied ones through each front's stages and the front,
    /// gives each table the rows of its front, and adds the tables whose rows changed to
    /// `changed`. A table has its new rows before a later front can fail.
    async fn apply(
        &mut self,
        sessions: &Sessions,
        log: &EventLog,
        changed: &mut BTreeSet<usize>,
    ) -> Result<()> {
        for index in 0..self.fronts.len() {
            let run = &mut self.fronts[index];
            run.stale |= apply_front(sessions, log, &self.frame, &self.events_schema, run).await?;
            if !run.stale {
                continue;
            }
            match &mut self.latest {
                Some(latest) => {
                    let FrontState::Match(front) = &mut run.state else {
                        unreachable!("the latest rows are of a front of MATCH_RECOGNIZE");
                    };
                    // The final rows since the last frame join the kept rows, and the open rows
                    // join a copy of them, whose first rows the rest reads.
                    let slot = &self.split.fronts[index].slot;
                    let pieces = &latest.pieces;
                    let finals = front.take_new_finals();
                    if !finals.is_empty() {
                        let mut candidates = latest.kept.clone();
                        candidates.extend(run_over(sessions, slot, &latest.stages, &finals).await?);
                        latest.kept =
                            run_over(sessions, &pieces.candidates, &latest.top, &candidates)
                                .await?;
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
                        changed.insert(0);
                    }
                }
                None => {
                    (self.split.fronts[index].slot)
                        .set(run.state.output()?)
                        .await;
                    changed.insert(index);
                }
            }
            run.stale = false;
        }
        Ok(())
    }
}

/// Runs the log's events after the ones that `run` applied through its stages, which read them
/// from `frame`, and its front, and returns whether the front's output changed.
async fn apply_front(
    sessions: &Sessions,
    log: &EventLog,
    frame: &MemTable,
    events_schema: &SchemaRef,
    run: &mut FrontRun,
) -> Result<bool> {
    let batches = log.events_after(run.applied).await;
    // The stages map each row on its own and the fronts read rows in order, so a catch-up over
    // many batches runs them in chunks. The cursor passes a chunk once it applied, so an event
    // that fails fails again on the next frame, as the batch plan does.
    let mut changed = false;
    let mut chunk: Vec<RecordBatch> = Vec::new();
    let mut rows = 0;
    let count = batches.len();
    for (index, events) in batches.into_iter().enumerate() {
        rows += events.num_rows();
        chunk.push(RecordBatch::try_new(
            events_schema.clone(),
            events.columns().to_vec(),
        )?);
        if rows >= CHUNK_ROWS || index + 1 == count {
            let events = concat_batches(events_schema, &chunk)?;
            chunk.clear();
            rows = 0;
            let count = events.num_rows();
            *frame.batches[0].write().await = vec![events];
            for kept in execute(sessions.of(count), &run.stages).await? {
                if kept.num_rows() > 0 {
                    changed |= run.state.apply(&kept).await?;
                }
            }
            run.applied += count;
        }
    }
    Ok(changed)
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
    plan: &LogicalPlan,
    rows: &[RecordBatch],
) -> Result<Vec<RecordBatch>> {
    let Some(rows) = concat(rows)? else {
        return Ok(Vec::new());
    };
    slot.set(rows.columns().to_vec()).await;
    execute(sessions.of(rows.num_rows()), plan).await
}

/// The parameters that `front` reads.
fn front_reads(front: &Front) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    match front {
        Front::Aggregate { groups, aggregates } => {
            for expr in groups.iter().chain(aggregates) {
                expr_param_names(expr, &mut names);
            }
        }
        Front::Limit { order, .. } => {
            for key in order {
                expr_param_names(&key.expr, &mut names);
            }
        }
        Front::MatchRecognize(front) => {
            names.extend(param_names(&front.conditions));
            names.extend(param_names(&front.measures));
            for expr in &front.partition {
                expr_param_names(expr, &mut names);
            }
        }
    }
    names
}
