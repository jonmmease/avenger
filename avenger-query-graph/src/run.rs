//! Runs: the keys of a graph's nodes for a run's inputs, the resolution of the nodes from the top
//! down, and the computation of the misses.

use std::{
    any::Any,
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, OnceLock,
    },
};

use avenger_common::time::{Duration, Instant};
use avenger_datafusion_group_rows as group_rows;
use avenger_datafusion_if::leaf_name;
use avenger_selection::SelectionState;
use avenger_selection_datafusion::{bind_selections, preaggregate::Focus, Owners};
use avenger_streaming::reuse::BatchSlotTable;
use chrono::{DateTime, Utc};
use datafusion::{
    arrow::{array::RecordBatch, datatypes::SchemaRef},
    catalog::TableProvider,
    common::{
        plan_err, tree_node::TreeNodeRecursion, Column, DataFusionError, ParamValues, Result,
    },
    datasource::{source_as_provider, MemTable},
    execution::SessionState,
    logical_expr::{Expr, LogicalPlan, LogicalPlanBuilder},
    physical_expr::expressions::Column as PhysicalColumn,
    physical_plan::ExecutionPlan,
};
use futures::{
    channel::oneshot,
    future::{self, BoxFuture, FutureExt},
};

use crate::{
    cut::{cut_requests, with_results, CutSource, Kept},
    graph::{GraphInner, Nodes, QueryGraph, QueryNode},
    key::{address, resolution_code, KeyParts, NodeKey, SelectionKey},
    prepared::{self, Prepared},
    reuse, sources,
    store::{lock, Abort, Computed, Flight, FlightResult, ResultStore},
};

/// The inputs of a run: the values of the parameters, the states of the selections by the names
/// of their placeholders without `$`, and the focus.
#[derive(Clone, Debug)]
pub struct Inputs {
    pub params: ParamValues,
    pub selections: BTreeMap<String, SelectionState>,
    /// The selection that is about to move. It changes how the run computes its results while it
    /// preserves the query's semantics. Floating-point aggregates can differ in their rounding.
    pub focus: Option<Focus>,
}

impl Default for Inputs {
    fn default() -> Self {
        Self {
            params: ParamValues::List(Vec::new()),
            selections: BTreeMap::new(),
            focus: None,
        }
    }
}

/// A run's batches of each plan, the nodes that it resolved, and what it did with each.
#[derive(Clone, Debug)]
pub struct Run {
    /// The batches of each plan, in the order of the plans that `compile` took.
    pub batches: Vec<Vec<RecordBatch>>,
    /// The nodes that the run resolved: the direct plans', or the variant's for the focus.
    pub nodes: Arc<[QueryNode]>,
    /// The outcome of each node, in the order of `nodes`.
    pub outcomes: Vec<Outcome>,
}

impl Run {
    /// A Graphviz DOT graph of the run's nodes, with the outcome of each.
    pub fn to_dot(&self) -> String {
        crate::dot::to_dot(&self.nodes, Some(&self.outcomes))
    }
}

/// What a run did with a node.
#[derive(Clone, Debug)]
pub enum Outcome {
    /// A kept result served the node.
    Hit(Output),
    /// The node was computed, by the run or by a computation that it waited for, and its result
    /// is kept. `widened` holds the columns that a kept result lacked, when the node computed
    /// because of them, and is empty otherwise.
    Computed {
        output: Output,
        elapsed: Duration,
        widened: Vec<String>,
    },
    /// The node was computed, and its result is not kept: the node calls a volatile or a stable
    /// function, its result is larger than the store keeps, or a table that it scans changed
    /// while it computed.
    Uncached { output: Output, elapsed: Duration },
    /// The node is below a hit, and the run did not resolve it.
    NotRead,
}

/// A node's result as a run used it.
#[derive(Clone, Debug, PartialEq)]
pub struct Output {
    pub rows: usize,
    pub bytes: usize,
    pub columns: Vec<String>,
}

/// The key of a run: the keys of its plans' top nodes and its focus, which identify the inputs
/// that its plans read. Runs with equal keys return the same rows. What they compute depends on
/// the results that the store keeps.
#[derive(Clone, Debug, PartialEq)]
pub struct RunKey {
    tops: Vec<TopKey>,
    focus: Option<Focus>,
}

#[derive(Clone, Debug, PartialEq)]
enum TopKey {
    Kept(NodeKey),
    /// A top node that is not kept, whose runs can return other rows.
    Fresh(u64),
}

static FRESH: AtomicU64 = AtomicU64::new(0);

/// The versions of the store's sources, by the addresses of their providers.
pub(crate) fn versions(graph: &GraphInner) -> HashMap<usize, u64> {
    let state = graph.store.state();
    (state.sources.iter())
        .map(|(address, source)| (*address, source.version))
        .collect()
}

/// A held result survives eviction. Even a volatile node keeps its rows until
/// a parameter, selection or scanned provider changes.
pub(crate) async fn table_key(graph: &QueryGraph, inputs: &Inputs) -> Result<Vec<NodeKey>> {
    let inner = &graph.inner;
    let sources: BTreeSet<_> = inner
        .direct
        .nodes
        .iter()
        .flat_map(|n| n.sources.iter().map(|(_, p)| address(p)))
        .collect();
    let sources: Vec<_> = sources.into_iter().collect();
    sources::check(&inner.store, &sources).await?;
    let versions = {
        let state = inner.store.state();
        sources
            .iter()
            .filter_map(|id| state.sources.get(id).map(|source| (*id, source.version)))
            .collect()
    };
    table_key_at(inner, inputs, &versions)
}

/// Baking already knows the source versions for its initial, local providers.
pub(crate) fn table_key_at(
    inner: &GraphInner,
    inputs: &Inputs,
    versions: &HashMap<usize, u64>,
) -> Result<Vec<NodeKey>> {
    inner
        .direct
        .nodes
        .iter()
        .map(|n| node_key(inner, n, inputs, versions))
        .collect()
}

/// The key of `node` for `inputs`.
pub(crate) fn node_key(
    graph: &GraphInner,
    node: &QueryNode,
    inputs: &Inputs,
    versions: &HashMap<usize, u64>,
) -> Result<NodeKey> {
    let mut params = Vec::with_capacity(node.reads.params.len());
    for id in &node.reads.params {
        let value = inputs.params.get_placeholders_with_values(id)?.value;
        match node.reads.param_fields.get(id) {
            Some(crate::reads::ParamRead::Whole(crate::reads::ReadMode::Nullness)) => {
                params.push(datafusion::common::ScalarValue::Boolean(Some(
                    value.is_null(),
                )));
            }
            Some(crate::reads::ParamRead::Fields(paths)) => {
                let extracted: Option<Vec<_>> = paths
                    .iter()
                    .map(|(path, mode)| {
                        let (fv, _) = crate::reads::extract_struct_field(&value, path)?;
                        Some(match mode {
                            crate::reads::ReadMode::Nullness => {
                                datafusion::common::ScalarValue::Boolean(Some(fv.is_null()))
                            }
                            crate::reads::ReadMode::Value => fv,
                        })
                    })
                    .collect();
                match extracted {
                    Some(fields) => params.extend(fields),
                    None => params.push(value),
                }
            }
            _ => params.push(value),
        }
    }
    let selections = (node.reads.selections.iter())
        .map(|(parameter, owners)| selection_key(&inputs.selections, parameter, owners))
        .collect::<Result<Vec<_>>>()?;
    let versions = (node.sources.iter())
        .map(|(_, provider)| versions.get(&address(provider)).copied().unwrap_or(0))
        .collect();
    Ok(NodeKey::new(KeyParts {
        identity: node.identity.clone(),
        params,
        selections,
        versions,
        settings: graph.settings,
    }))
}

/// The part of a key for the clauses of `owners` of the selection whose placeholder is
/// `parameter`.
pub(crate) fn selection_key(
    selections: &BTreeMap<String, SelectionState>,
    parameter: &str,
    owners: &Owners,
) -> Result<SelectionKey> {
    let state = selection_state(selections, parameter)?;
    let clauses: Vec<u64> = (state.clauses.iter())
        .filter(|clause| owners.reads(&clause.owner))
        .map(|clause| clause.fingerprint())
        .collect();
    // A test that keeps no clause selects every row, whatever the resolution.
    let resolution = match clauses.is_empty() {
        true => None,
        false => Some(resolution_code(state.resolution)),
    };
    Ok(SelectionKey {
        resolution,
        clauses,
    })
}

/// The state of the selection whose placeholder is `parameter`.
fn selection_state<'a>(
    selections: &'a BTreeMap<String, SelectionState>,
    parameter: &str,
) -> Result<&'a SelectionState> {
    match selections.get(parameter.trim_start_matches('$')) {
        Some(state) => Ok(state),
        None => plan_err!("no state for the selection {parameter}"),
    }
}

pub(crate) fn run_key(graph: &QueryGraph, inputs: &Inputs) -> Result<RunKey> {
    let inner = &graph.inner;
    let versions = versions(inner);
    let tops = (inner.direct.tops.iter())
        .map(|top| {
            let node = &inner.direct.nodes[*top];
            Ok(match node.kept {
                true => TopKey::Kept(node_key(inner, node, inputs, &versions)?),
                false => TopKey::Fresh(FRESH.fetch_add(1, Ordering::Relaxed)),
            })
        })
        .collect::<Result<_>>()?;
    Ok(RunKey {
        tops,
        focus: inputs.focus.clone(),
    })
}

/// A wait for a computation, by a run or by a computation that reads its result, which counts as
/// a waiter until it is dropped. A computation without waiters stops at the next run of its
/// graph, unless that run waits for it.
struct Waiting(Arc<Flight>);

impl Waiting {
    fn new(flight: &Arc<Flight>) -> Self {
        *lock(&flight.waiters) += 1;
        Self(flight.clone())
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        let mut waiters = lock(&self.0.waiters);
        *waiters = waiters.saturating_sub(1);
    }
}

type KeptFuture = BoxFuture<'static, Result<Arc<Kept>, Arc<DataFusionError>>>;

/// The plan of a computation: a plan that the run optimized, or the node's prepared plan with the
/// values of the run, which the computation binds or reuses the physical plan of.
enum Plan {
    Optimized(LogicalPlan),
    Prepared(Prepared),
}

impl Plan {
    /// The optimized plan, before the run binds its values when it is prepared.
    fn logical(&self) -> &LogicalPlan {
        match self {
            Plan::Optimized(plan) => plan,
            Plan::Prepared(prepared) => &prepared.entry.plan,
        }
    }
}

/// What a computation needs once the nodes below it are resolved: its plan, the result of each
/// cut that the plan scans, and its waits for the computations of those results, which it holds
/// until it finishes.
struct Job {
    plan: Plan,
    inputs: Vec<Option<KeptFuture>>,
    _waiting: Vec<Waiting>,
}

/// A computation's job before the run sends it: the sender, the optimized plan, and whether the
/// plan scans each of the node's cuts.
struct Unsent {
    sender: oneshot::Sender<Job>,
    plan: Plan,
    present: Vec<bool>,
}

/// How a run resolved a node.
enum Resolution {
    NotRead,
    Hit(Arc<Kept>),
    /// A computation, which the run started, with the job that it still has to send, or which
    /// it waits for.
    Computing {
        flight: Arc<Flight>,
        job: Option<Box<Unsent>>,
    },
}

/// The columns `columns` of `node`'s plan.
pub(crate) fn projected(node: &QueryNode, columns: &BTreeSet<usize>) -> Result<LogicalPlan> {
    let schema = node.plan.schema();
    match columns.len() == schema.fields().len() {
        true => Ok(node.plan.clone()),
        false => {
            let exprs: Vec<Expr> = (columns.iter())
                .map(|index| Expr::Column(Column::from(schema.qualified_field(*index))))
                .collect();
            LogicalPlanBuilder::from(node.plan.clone())
                .project(exprs)?
                .build()
        }
    }
}

/// The columns `columns` of `node`'s plan, bound for `inputs` and then optimized with `state`.
fn direct(
    node: &QueryNode,
    columns: &BTreeSet<usize>,
    inputs: &Inputs,
    state: &SessionState,
) -> Result<LogicalPlan> {
    let plan = projected(node, columns)?;
    let states: Vec<(&str, &SelectionState)> = (inputs.selections.iter())
        .map(|(name, state)| (name.as_str(), state))
        .collect();
    let plan = bind_selections(plan, &states)?.with_param_values(inputs.params.clone())?;
    state.optimize(&plan)
}

/// The plan of a computation of the columns `columns` of `node` for `inputs`: the node's prepared
/// plan with the values of the run, or the direct plan for a node that prepares no plan or whose
/// plan fails to prepare where the direct plan does not, which then stops preparing its plan.
fn job_plan(
    node: &QueryNode,
    columns: &BTreeSet<usize>,
    inputs: &Inputs,
    state: &SessionState,
) -> Result<Plan> {
    if !prepared::prepares(node) {
        return Ok(Plan::Optimized(direct(node, columns, inputs, state)?));
    }
    match prepared::prepared(node, columns, inputs, state) {
        Ok(prepared) => Ok(Plan::Prepared(prepared)),
        Err(error) => {
            let plan = direct(node, columns, inputs, state)?;
            node.plans.fall_back(&error);
            Ok(Plan::Optimized(plan))
        }
    }
}

/// Removes a computation from the store when it is dropped: when its task finishes, panics, or
/// stops. A removal that the store made already does nothing.
struct Landing {
    store: ResultStore,
    key: Option<NodeKey>,
    id: u64,
}

impl Drop for Landing {
    fn drop(&mut self) {
        self.store.state().land(&self.key, self.id);
    }
}

/// The parts of a computation that exist before its task: the result, which waits to be handed
/// the task, and the sender of that handoff.
fn result() -> (FlightResult, oneshot::Sender<crate::task::Task>) {
    let (sender, receiver) = oneshot::channel::<crate::task::Task>();
    let result = async move {
        let task = receiver.await.map_err(|_| {
            Arc::new(DataFusionError::Execution(
                "the computation's task was never spawned".into(),
            ))
        })?;
        match task.await {
            Ok(result) => result.map_err(Arc::new),
            Err(_) => Err(Arc::new(DataFusionError::Execution(
                "the computation's task ended without a result".into(),
            ))),
        }
    }
    .boxed()
    .shared();
    (result, sender)
}

/// The states of the session of a run, each with the time where the run first planned a node.
struct States {
    /// The state of the graph.
    session: SessionState,
    /// The state of the graph as the session of small plans, which plans the nodes that read at
    /// most a batch of rows.
    small: SessionState,
    /// The state of the graph as the session of reusable plans, which plans the nodes over tables
    /// in memory with more than a batch of rows (preserving `target_partitions` and all rules
    /// except dynamic-filter pushdown).
    reusable: SessionState,
}

impl States {
    /// All sessions share the replay clock, statement timestamp or run start time.
    fn start(
        inner: &GraphInner,
        operation: Option<&Arc<avenger_sql_js_functions::Operation>>,
        wasm: Option<&avenger_sql_wasm_functions::Scope>,
        statement_time: Option<DateTime<Utc>>,
    ) -> Arc<Self> {
        let mut session = inner.state.clone();
        session.mark_start_execution();
        let replay = crate::ReplayClock::of(&session).map(|clock| clock.time());
        if let Some(time) = replay.or(statement_time) {
            session.execution_props_mut().query_execution_start_time = Some(time);
        }
        let mut small = inner.small.clone();
        *small.execution_props_mut() = session.execution_props().clone();
        let mut reusable = inner.reusable.clone();
        *reusable.execution_props_mut() = session.execution_props().clone();
        if let Some(scope) = wasm {
            for state in [&mut session, &mut small, &mut reusable] {
                scope.install(state.config_mut());
            }
        }
        if let Some(op) = operation {
            for state in [&mut session, &mut small, &mut reusable] {
                state.config_mut().set_extension(op.clone());
            }
        }
        Arc::new(Self {
            session,
            small,
            reusable,
        })
    }
}

/// Spawn the task of the computation `flight` of a node: it waits for its job, then computes the
/// node, keeps its result under `key` when the node is kept, and leaves the store. The caller
/// does not hold the store's lock, because a runtime that shuts down drops the task at once, and
/// its guard then takes the lock to remove the computation.
#[allow(clippy::too_many_arguments)]
fn spawn(
    store: &ResultStore,
    states: &Arc<States>,
    flight: &Flight,
    key: Option<NodeKey>,
    handoff: oneshot::Sender<crate::task::Task>,
    receiver: oneshot::Receiver<Job>,
    columns: Vec<usize>,
    widened: Vec<String>,
) {
    let store = store.clone();
    let states = states.clone();
    // The computation leaves the store when its task finishes, fails, panics, or stops, even
    // before the task's first poll, since the task owns the guard from its start.
    let landing = Landing {
        store: store.clone(),
        key: key.clone(),
        id: flight.id,
    };
    let (task, abort) = crate::task::spawn(async move {
        let landing = landing;
        let computed = compute(&store, &states, receiver, key.as_ref(), columns, widened).await;
        drop(landing);
        computed
    });
    flight.spawned(abort);
    let _ = handoff.send(task);
}

/// Wait for a computation's job, then compute the node and keep its result under `key`.
async fn compute(
    store: &ResultStore,
    states: &States,
    receiver: oneshot::Receiver<Job>,
    key: Option<&NodeKey>,
    columns: Vec<usize>,
    widened: Vec<String>,
) -> Result<Arc<Computed>> {
    let job = receiver.await.map_err(|_| {
        DataFusionError::Execution("the run that started the computation ended".into())
    })?;
    let mut results = Vec::with_capacity(job.inputs.len());
    let mut pending = Vec::new();
    for input in job.inputs {
        match input {
            Some(input) => {
                pending.push(input);
                results.push(true);
            }
            None => results.push(false),
        }
    }
    let mut computed = (future::try_join_all(pending).await)
        .map_err(DataFusionError::Shared)?
        .into_iter();
    let results: Vec<Option<Arc<Kept>>> = (results.into_iter())
        .map(|present| present.then(|| computed.next().expect("a result for each cut")))
        .collect();
    let started = Instant::now();
    // A node whose scans are all in memory reuses its physical plan across runs: when its inputs
    // total at most one batch of rows it plans in `states.small` (1 partition, light optimizer),
    // and when larger it plans in `states.reusable` (full `target_partitions` and every physical
    // optimizer rule except dynamic-filter pushdown). A node that scans an external table runs in
    // `states.session`, since nothing counts its rows or exposes a `LiveTable` scan.
    let mut state = &states.session;
    let mut reuse_mode: Option<bool> = None;
    if let Some(tables) = tables_in_memory(job.plan.logical())? {
        let mut rows: usize = (results.iter().flatten()).map(|kept| kept.rows).sum();
        for table in tables {
            // A slot already scans the live binding on each execution. Unlike
            // a MemTable it needs no substitution when building a reusable plan.
            if let Some(slot) = (table.as_ref() as &dyn Any).downcast_ref::<BatchSlotTable>() {
                rows += slot.row_count();
                continue;
            }
            if let Some(mat) = (table.as_ref() as &dyn Any)
                .downcast_ref::<avenger_datafusion_shared::materialized::Materialized>(
            ) {
                rows += mat.cached_rows().await.unwrap_or(0);
                continue;
            }
            let table = memory(&table).expect("a table in memory");
            // The lock of each partition is free again before the next `await`.
            for partition in &table.batches {
                rows += (partition.read().await.iter())
                    .map(RecordBatch::num_rows)
                    .sum::<usize>();
            }
        }
        if rows <= state.config().batch_size() {
            state = &states.small;
            reuse_mode = Some(true);
        } else {
            state = &states.reusable;
            reuse_mode = Some(false);
        }
    }
    count_work!(execute);
    let (physical, batches) = match (job.plan, reuse_mode) {
        (Plan::Prepared(prepared), Some(small)) => {
            reuse::reused(prepared, &results, state, small).await?
        }
        (Plan::Prepared(prepared), None) => fresh(prepared.bind()?, &results, state).await?,
        (Plan::Optimized(plan), _) => fresh(plan, &results, state).await?,
    };
    // One partition gives the rows in an order that a reader can depend on, and the plan can
    // declare which order it is.
    let properties = physical.properties();
    let ordered = properties.output_partitioning().partition_count() == 1;
    let ordering = match ordered {
        true => (properties.output_ordering().into_iter().flatten())
            .map_while(|sort| {
                let column = sort.expr.downcast_ref::<PhysicalColumn>()?;
                Some((columns[column.index()], sort.options))
            })
            .collect(),
        false => Vec::new(),
    };
    let kept = Arc::new(Kept::new(columns, batches, ordered, ordering));
    let elapsed = started.elapsed();
    let stored = match key {
        Some(key) => (store.state()).keep(store.config(), key.clone(), kept.clone()),
        None => false,
    };
    Ok(Arc::new(Computed {
        kept,
        elapsed,
        widened,
        stored,
    }))
}

/// The physical plan of the optimized `plan` of a node in `state`, with each cut's scan reading
/// its result of `results`, and its batches.
pub(crate) async fn fresh(
    plan: LogicalPlan,
    results: &[Option<Arc<Kept>>],
    state: &SessionState,
) -> Result<(Arc<dyn ExecutionPlan>, Vec<RecordBatch>)> {
    let plan = with_results(plan, results)?;
    #[cfg(not(target_arch = "wasm32"))]
    let guests = (
        avenger_sql_js_functions::contains_js(&plan)?,
        avenger_sql_wasm_functions::contains_wasm(&plan)?,
    );
    #[cfg(not(target_arch = "wasm32"))]
    if guests.0 || guests.1 {
        let state = state.clone();
        let work = async move { physical_batches(plan, &state).await };
        return avenger_sql_external_functions::on_guest_runtime(guests.0, guests.1, work).await;
    }
    physical_batches(plan, state).await
}

async fn physical_batches(
    plan: LogicalPlan,
    state: &SessionState,
) -> Result<(Arc<dyn ExecutionPlan>, Vec<RecordBatch>)> {
    count_work!(physical);
    let physical = (state.query_planner())
        .create_physical_plan(&plan, state)
        .await?;
    let batches = avenger_chart_datafusion::functions::with_intermediates(
        datafusion::physical_plan::collect(physical.clone(), state.task_ctx()),
    )
    .await?;
    Ok((physical, batches))
}

/// The tables in memory that `plan`, the plan of a node, scans, in its subqueries too, or
/// `None` when it scans a table that is neither in memory, nor the result of a cut, nor the
/// leaf of an `IF` or of `GROUP ROWS`, whose rows are those of the node's input, nor the work
/// table of a recursion, whose rows are those of the recursion's iterations.
fn tables_in_memory(plan: &LogicalPlan) -> Result<Option<Vec<Arc<dyn TableProvider>>>> {
    let mut tables = Some(Vec::new());
    plan.apply_with_subqueries(|plan| {
        let LogicalPlan::TableScan(scan) = plan else {
            return Ok(TreeNodeRecursion::Continue);
        };
        let leaf = source_as_provider(&scan.source).is_ok_and(|provider| {
            leaf_name(provider.as_ref()).is_some()
                || group_rows::leaf_name(provider.as_ref()).is_some()
                || avenger_datafusion_recursive::work_table_name(provider.as_ref()).is_some()
        });
        if scan.source.as_ref().downcast_ref::<CutSource>().is_some() || leaf {
            return Ok(TreeNodeRecursion::Continue);
        }
        match source_as_provider(&scan.source) {
            Ok(table)
                if memory(&table).is_some()
                    || (table.as_ref() as &dyn Any).is::<BatchSlotTable>()
                    || (table.as_ref() as &dyn Any)
                        .is::<avenger_datafusion_shared::materialized::Materialized>() =>
            {
                tables.as_mut().expect("tables until a stop").push(table);
                Ok(TreeNodeRecursion::Continue)
            }
            _ => {
                tables = None;
                Ok(TreeNodeRecursion::Stop)
            }
        }
    })?;
    Ok(tables)
}

/// `table` as a table in memory, if it is one.
fn memory(table: &Arc<dyn TableProvider>) -> Option<&MemTable> {
    let table: &dyn Any = table.as_ref();
    table.downcast_ref()
}

/// The kept result of a resolved node, as the input of a job.
fn input_of(resolution: &Resolution) -> KeptFuture {
    match resolution {
        Resolution::Hit(kept) => future::ready(Ok(kept.clone())).boxed(),
        Resolution::Computing { flight, .. } => {
            let result = flight.result.clone();
            async move { result.await.map(|computed| computed.kept.clone()) }.boxed()
        }
        Resolution::NotRead => future::ready(Err(Arc::new(DataFusionError::Internal(
            "a job reads a node that the run did not resolve".into(),
        ))))
        .boxed(),
    }
}

/// The names of the columns `columns` of `node`'s output.
fn names(node: &QueryNode, columns: impl IntoIterator<Item = usize>) -> Vec<String> {
    let schema = node.plan.schema();
    (columns.into_iter())
        .map(|index| schema.field(index).name().clone())
        .collect()
}

fn output(node: &QueryNode, kept: &Kept) -> Output {
    Output {
        rows: kept.rows,
        bytes: kept.bytes,
        columns: names(node, kept.columns.iter().copied()),
    }
}

/// Add the requests of the optimized `plan` of `node` to the nodes that it reads, when `only`
/// accepts them. A cut that the optimizer removed requests nothing, and its node is not read.
/// The presence of each cut in the plan, by position.
fn request(
    nodes: &Nodes,
    node: &QueryNode,
    plan: &Plan,
    requests: &mut [BTreeSet<usize>],
    needed: &mut [bool],
    only: impl Fn(&QueryNode) -> bool,
) -> Result<Vec<bool>> {
    let wanted = match plan {
        Plan::Optimized(plan) => &cut_requests(plan, node.inputs.len())?,
        Plan::Prepared(prepared) => &prepared.entry.cuts,
    };
    for (position, columns) in wanted.iter().enumerate() {
        let input = node.inputs[position];
        if let Some(columns) = columns {
            if only(&nodes.nodes[input]) {
                requests[input].extend(columns.iter().copied());
                needed[input] = true;
            }
        }
    }
    Ok(wanted.iter().map(Option::is_some).collect())
}

/// What a run resolved: its nodes, what it did with each, and the result of each node that it
/// read.
pub(crate) struct Resolved {
    pub nodes: Arc<Nodes>,
    pub outcomes: Vec<Outcome>,
    pub results: Vec<Option<Arc<Kept>>>,
}

pub(crate) async fn run(
    graph: &QueryGraph,
    inputs: &Inputs,
    statement_time: Option<DateTime<Utc>>,
) -> Result<Run> {
    let resolved = resolve(graph, inputs, &[], &[], statement_time).await?;
    let nodes = &resolved.nodes;
    let batches = (nodes.tops.iter())
        .map(|top| {
            let node = &nodes.nodes[*top];
            let kept = resolved.results[*top]
                .as_ref()
                .expect("a top node resolves");
            let schema: SchemaRef = Arc::new(node.plan.schema().as_arrow().clone());
            let columns: Vec<usize> = (0..schema.fields().len()).collect();
            kept.project(&columns, schema)
        })
        .collect::<Result<_>>()?;
    Ok(Run {
        batches,
        nodes: nodes.nodes.clone(),
        outcomes: resolved.outcomes,
    })
}

/// Resolves the nodes that the plans' top nodes read for `inputs`, and each node of `extra` with at
/// least its columns, also when no top node reads it, as the bake of a chart graph needs the
/// columns that another state of a selection reads. The indices of `extra` are those of the graph's
/// direct nodes.
pub(crate) async fn resolve(
    graph: &QueryGraph,
    inputs: &Inputs,
    extra: &[(usize, BTreeSet<usize>)],
    deferred: &[std::ops::Range<usize>],
    statement_time: Option<DateTime<Utc>>,
) -> Result<Resolved> {
    let inner = &graph.inner;
    let read: BTreeSet<usize> = (inner.direct.nodes.iter())
        .flat_map(|node| node.sources.iter().map(|(_, provider)| address(provider)))
        .collect();
    sources::check(&inner.store, &read.into_iter().collect::<Vec<_>>()).await?;

    let javascript = inner.direct.nodes.iter().any(|node| {
        node.reads.volatile && avenger_sql_js_functions::contains_js(&node.plan).unwrap_or(true)
    });
    let wasm = inner.direct.nodes.iter().any(|n| {
        n.reads.volatile && avenger_sql_wasm_functions::contains_wasm(&n.plan).unwrap_or(true)
    });
    // Deferred writers can be present during baking without running.
    // Binding a selected Wasm node still requires a lease and a budget.
    let scope = (wasm
        && inner
            .state
            .config()
            .get_extension::<avenger_sql_wasm_functions::Policy>()
            .is_some())
    .then(|| avenger_sql_wasm_functions::Scope::start(inner.state.config()))
    .transpose()?;
    let guard = avenger_sql_js_functions::CancelOnDrop(if javascript {
        let mut config = inner.state.config().clone();
        if let Some(s) = &scope {
            s.install(&mut config);
        }
        avenger_sql_js_functions::Operation::start(&config)
    } else {
        None
    });
    let nodes: Arc<Nodes> = match &inputs.focus {
        Some(focus)
            if !javascript
                && !wasm
                && focus.serves(selection_state(&inputs.selections, &focus.parameter)?) =>
        {
            graph.resolved(Some(focus))?
        }
        _ => inner.direct.clone(),
    };
    let forced = !Arc::ptr_eq(&nodes, &inner.direct);
    // The run makes its states when it first plans a node, so a run whose nodes all hit makes
    // none. A tuple SET passes the start time of its statement.
    let started = OnceLock::new();
    let states = || {
        started
            .get_or_init(|| States::start(inner, guard.0.as_ref(), scope.as_ref(), statement_time))
    };

    let versions = versions(inner);

    // The first pass: resolve the nodes from the top down, so each node's readers have requested
    // their columns before it resolves.
    let count = nodes.nodes.len();
    let mut requests: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); count];
    let mut needed = vec![false; count];
    for (position, top) in nodes.tops.iter().enumerate() {
        if deferred.iter().any(|range| range.contains(&position)) {
            continue;
        }
        needed[*top] = true;
        requests[*top] = (0..nodes.nodes[*top].plan.schema().fields().len()).collect();
    }
    for (index, columns) in extra {
        needed[*index] = true;
        requests[*index].extend(columns.iter().copied());
    }
    if forced {
        // The cells resolve for the first move, through the nodes of their rollups with every
        // column, which a move can read even when this run reads none of them.
        for (index, node) in nodes.nodes.iter().enumerate() {
            if !node.replaces.is_empty() {
                needed[index] = true;
                requests[index] = (0..node.plan.schema().fields().len()).collect();
            }
        }
    }
    let mut resolutions: Vec<Resolution> = (0..count).map(|_| Resolution::NotRead).collect();
    let mut waiting = Vec::new();
    let mut started: Vec<(Option<NodeKey>, Arc<Flight>)> = Vec::new();
    let failure = (|| -> Result<()> {
        for index in (0..count).rev() {
            if !needed[index] {
                continue;
            }
            let node = &nodes.nodes[index];
            let mut columns = requests[index].clone();
            if columns.is_empty() && !node.plan.schema().fields().is_empty() {
                // A reader that needs only the rows, such as `count(*)`, keeps one column. A
                // node without columns keeps only its rows.
                columns.insert(0);
            }
            let reads_cells = forced && node.inputs.iter().any(|input| nodes.nodes[*input].cells);
            let key = match node.kept && !javascript && !wasm {
                true => Some(node_key(inner, node, inputs, &versions)?),
                false => None,
            };
            let mut store = inner.store.state();
            if let Some(key) = &key {
                let found = match store.hit(key, &columns) {
                    Some(kept) => Some(Resolution::Hit(kept)),
                    None => store.flight(key, &columns).map(|flight| {
                        waiting.push(Waiting::new(&flight));
                        Resolution::Computing { flight, job: None }
                    }),
                };
                if let Some(found) = found {
                    drop(store);
                    resolutions[index] = found;
                    if reads_cells {
                        // The cells below the hit resolve for the first move.
                        let plan = job_plan(node, &columns, inputs, &states().session)?;
                        request(&nodes, node, &plan, &mut requests, &mut needed, |n| n.cells)?;
                    }
                    continue;
                }
            }
            // A miss: compute the requested columns, and the columns that the result or the
            // computations of the key hold, so the new result replaces them.
            let mut widened = Vec::new();
            if let Some(key) = &key {
                if let Some(kept) = store.kept_columns(key) {
                    widened = names(node, columns.iter().copied().filter(|c| !kept.contains(c)));
                    columns.extend(kept);
                }
                columns.extend(store.flight_columns(key));
                // A narrower computation that no run waits for stops.
                let bucket = Some(key.clone());
                let narrower: Vec<Arc<Flight>> = (store.flights.get(&bucket).into_iter())
                    .flatten()
                    .filter(|flight| *lock(&flight.waiters) == 0)
                    .cloned()
                    .collect();
                for flight in narrower {
                    flight.stop();
                    store.land(&bucket, flight.id);
                }
            }
            store.next_flight += 1;
            let id = store.next_flight;
            let (result, handoff) = result();
            // Every computation is in the store, so the next run can stop it, and only a kept
            // node's computation is under its key, which other runs can join. It is registered
            // before its task is spawned, and the task is spawned after the lock is released.
            let flight = Arc::new(Flight {
                id,
                columns: columns.clone(),
                result,
                abort: std::sync::Mutex::new(Abort::default()),
                waiters: std::sync::Mutex::new(0),
                reads: std::sync::Mutex::new(Vec::new()),
                graph: inner.id,
            });
            waiting.push(Waiting::new(&flight));
            (store.flights.entry(key.clone()).or_default()).push(flight.clone());
            started.push((key.clone(), flight.clone()));
            drop(store);
            let (sender, receiver) = oneshot::channel::<Job>();
            spawn(
                &inner.store,
                states(),
                &flight,
                key,
                handoff,
                receiver,
                columns.iter().copied().collect(),
                widened,
            );
            let plan = job_plan(node, &columns, inputs, &states().session)?;
            let present = request(&nodes, node, &plan, &mut requests, &mut needed, |_| true)?;
            resolutions[index] = Resolution::Computing {
                flight,
                job: Some(Box::new(Unsent {
                    sender,
                    plan,
                    present,
                })),
            };
        }
        Ok(())
    })();
    if let Err(error) = failure {
        // The computations that this run started stop and leave the store, so no other run
        // waits for them.
        let mut store = inner.store.state();
        for (key, flight) in &started {
            flight.stop();
            store.land(key, flight.id);
        }
        return Err(error);
    }

    // The second pass: give each computation the results of the cuts that its plan scans, and
    // its waits for the computations of those results.
    for index in 0..count {
        let Resolution::Computing { job, .. } = &mut resolutions[index] else {
            continue;
        };
        let Some(unsent) = job.take() else {
            continue;
        };
        let Unsent {
            sender,
            plan,
            present,
        } = *unsent;
        let node = &nodes.nodes[index];
        let mut job_inputs = Vec::new();
        let mut job_waiting = Vec::new();
        for (input, present) in node.inputs.iter().zip(present) {
            let resolution = &resolutions[*input];
            if !present {
                job_inputs.push(None);
                continue;
            }
            if let Resolution::Computing { flight, .. } = resolution {
                job_waiting.push(Waiting::new(flight));
            }
            job_inputs.push(Some(input_of(resolution)));
        }
        if let Resolution::Computing { flight, .. } = &resolutions[index] {
            *lock(&flight.reads) = job_waiting
                .iter()
                .map(|waiting| waiting.0.clone())
                .collect();
        }
        let _ = sender.send(Job {
            plan,
            inputs: job_inputs,
            _waiting: job_waiting,
        });
    }

    // The run has computed its keys, and its computations wait for the computations that they
    // read: the graph's computations that nothing waits for stop, with the computations that
    // only they wait for.
    inner.store.state().stop_idle(Some(inner.id));

    let mut outcomes = Vec::with_capacity(count);
    let mut results: Vec<Option<Arc<Kept>>> = vec![None; count];
    let mut failed = None;
    for (index, resolution) in resolutions.iter().enumerate() {
        let node = &nodes.nodes[index];
        let outcome = match resolution {
            Resolution::NotRead => Outcome::NotRead,
            Resolution::Hit(kept) => {
                results[index] = Some(kept.clone());
                Outcome::Hit(output(node, kept))
            }
            Resolution::Computing { flight, .. } => match flight.result.clone().await {
                Ok(computed) => {
                    results[index] = Some(computed.kept.clone());
                    let output = output(node, &computed.kept);
                    match computed.stored {
                        true => Outcome::Computed {
                            output,
                            elapsed: computed.elapsed,
                            widened: computed.widened.clone(),
                        },
                        false => Outcome::Uncached {
                            output,
                            elapsed: computed.elapsed,
                        },
                    }
                }
                Err(error) => {
                    failed.get_or_insert(error);
                    Outcome::NotRead
                }
            },
        };
        outcomes.push(outcome);
    }
    drop(waiting);
    if let Some(error) = failed {
        return Err(DataFusionError::Shared(error));
    }
    Ok(Resolved {
        nodes,
        outcomes,
        results,
    })
}
