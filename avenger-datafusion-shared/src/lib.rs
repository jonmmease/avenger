//! Shared inputs: a plan that reads one input several times, while the input runs once.
//!
//! [`shared`] wraps an input in a [`SharedNode`], and every reference to that node in a plan reads
//! the same rows. The optimizer still optimizes the input below the node, but the node blocks the
//! pushdown of filters and projections from its readers into its input, because each reader can
//! need different rows and columns. DataFusion still pushes a predicate that names no column into
//! the input, and [`GuardedPushDownFilter`], in the place of DataFusion's `push_down_filter`, keeps
//! it above the node.
//!
//! [`InlineShared`] replaces a node with its input when the input is cheap to compute again: a
//! `VALUES` list, an empty relation, or a scan of an in-memory table, under any number of
//! projections, filters, and aliases. An inlined input keeps the pushdown into each reader. A
//! volatile input is never inlined, so its readers see one set of values.
//!
//! [`PruneShared`] narrows each node's input to the union of the columns that its readers read,
//! after DataFusion's pushdown of projections, so the input computes and buffers no column that
//! no reader reads.
//!
//! [`SharedExtensionPlanner`] plans the references to one node as [`SharedExec`]s of one shared
//! state, which holds the input, optimized once. The first reader of an output partition to run
//! drives the input partition, and the state buffers its batches, under a memory reservation, for
//! the other readers. A batch is freed when every reader has read it.
//!
//! A reader that runs again, as one inside the term of a recursive query does in each iteration,
//! reads the same rows again: the input still runs once for the query. DataFusion resets such a
//! reader with [`ExecutionPlan::reset_state`] before it runs again, and from then on the state
//! keeps every batch of its input until the query ends.

use std::any::Any;
use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use datafusion::arrow::array::RecordBatch;
use datafusion::arrow::datatypes::SchemaRef;
use datafusion::catalog::{MemTable, Session};
use datafusion::common::tree_node::{Transformed, TreeNode, TreeNodeRecursion};
use datafusion::common::{Column, DFSchemaRef, Result};
use datafusion::datasource::source_as_provider;
use datafusion::execution::memory_pool::{MemoryConsumer, MemoryReservation};
use datafusion::execution::{SendableRecordBatchStream, TaskContext};
use datafusion::logical_expr::physical_planning_context::PhysicalPlanningContext;
use datafusion::logical_expr::{
    Expr, Extension, LogicalPlan, Projection, UserDefinedLogicalNode, UserDefinedLogicalNodeCore,
};
use datafusion::optimizer::{ApplyOrder, OptimizerConfig, OptimizerRule};
use datafusion::physical_expr::PhysicalExpr;
use datafusion::physical_plan::execution_plan::reset_plan_states;
use datafusion::physical_plan::stream::RecordBatchStreamAdapter;
use datafusion::physical_plan::{
    DisplayAs, DisplayFormatType, ExecutionPlan, PlanProperties, ReplaceChildrenOptions,
};
use datafusion::physical_planner::{DefaultPhysicalPlanner, ExtensionPlanner, PhysicalPlanner};
use futures::StreamExt;
use futures::lock::Mutex as AsyncMutex;

mod filter;

pub use filter::GuardedPushDownFilter;

// ---------------------------------------------------------------------------------------
// The logical node
// ---------------------------------------------------------------------------------------

/// An input that its readers share. The references to one node have one `id`, a hash of the
/// input when it was made, so equal inputs give equal plans: two analyses of one script plan
/// equally, as a cache of results keyed by their plans needs. A volatile input, such as one that
/// calls `random()`, takes an id of its own instead, so two shared copies of it never run as one.
///
/// The node keeps the columns of its input when it was made. A rule that rebuilds the node over
/// an input with more columns, as DataFusion's pushdown of struct fields toward the leaves does,
/// finds its columns missing from the node and leaves the node as it was, so every reference
/// reads one input. A rule that rebuilds the node over the same columns in other types, as the
/// analyzer's coercion of an expression of the input does, gives the node those types, so the
/// node tells the types of the rows that it gives.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SharedNode {
    pub id: u64,
    pub input: LogicalPlan,
    schema: DFSchemaRef,
}

impl SharedNode {
    /// The bytes of the node without its input: its id. A host that sends a plan to where it
    /// runs writes them, and [`SharedNode::from_bytes`] reads them.
    pub fn to_bytes(&self) -> Vec<u8> {
        self.id.to_le_bytes().to_vec()
    }

    /// The node of `bytes` over `input`, with the schema of `input`.
    pub fn from_bytes(bytes: &[u8], input: LogicalPlan) -> Result<SharedNode> {
        let Ok(id) = <[u8; 8]>::try_from(bytes) else {
            return datafusion::common::plan_err!("the bytes of a shared node hold its id");
        };
        let schema = Arc::clone(input.schema());
        Ok(SharedNode {
            id: u64::from_le_bytes(id),
            input,
            schema,
        })
    }
}

/// `input` as a shared node, whose references in a plan read one run of `input`.
pub fn shared(input: LogicalPlan) -> LogicalPlan {
    let id = shared_id(&input);
    shared_with_id(input, id)
}

fn shared_with_id(input: LogicalPlan, id: u64) -> LogicalPlan {
    let schema = Arc::clone(input.schema());
    LogicalPlan::Extension(Extension {
        node: Arc::new(SharedNode { id, input, schema }),
    })
}

/// Logical name shared by the table extension and plan reuse checks.
pub const EXTERNAL_TABLE: &str = "ExternalTable";

fn volatile_input(plan: &LogicalPlan, seen: &mut HashSet<usize>) -> Result<bool> {
    let mut volatile = false;
    plan.apply_with_subqueries(|node| {
        volatile |= matches!(node,LogicalPlan::Extension(ext) if ext.node.name() == EXTERNAL_TABLE)
            || node.expressions().iter().any(Expr::is_volatile);
        if let LogicalPlan::TableScan(scan) = node
            && let Ok(provider) = source_as_provider(&scan.source)
            && let Some(view) = provider.downcast_ref::<datafusion::datasource::ViewTable>()
            && seen.insert(Arc::as_ptr(&provider) as *const () as usize)
        {
            volatile |= volatile_input(view.logical_plan(), seen)?;
        }
        Ok(if volatile {
            TreeNodeRecursion::Stop
        } else {
            TreeNodeRecursion::Continue
        })
    })?;
    Ok(volatile)
}

/// The id of a shared node of `input`: the hash of the input, or for a volatile input, the next
/// of a counter of the process, which no hash takes since it sets the high bit.
fn shared_id(input: &LogicalPlan) -> u64 {
    use std::hash::{Hash, Hasher};
    const VOLATILE: u64 = 1 << 63;
    let volatile = volatile_input(input, &mut HashSet::new()).unwrap_or(true);
    if volatile {
        return unique_id();
    }
    let mut hasher = std::hash::DefaultHasher::new();
    input.hash(&mut hasher);
    hasher.finish() & !VOLATILE
}

/// IDs in the upper half are disjoint from stable plan hashes.
fn unique_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    (1 << 63) | NEXT.fetch_add(1, AtomicOrdering::Relaxed)
}

/// Count references after planning a SQL table function's active branches. A single
/// reader can push predicates into its input. Repeated readers must see one evaluation.
#[derive(Default)]
pub struct TableArguments {
    ids: HashSet<u64>,
}

impl TableArguments {
    pub fn bind(&mut self, input: LogicalPlan) -> LogicalPlan {
        let id = unique_id();
        self.ids.insert(id);
        shared_with_id(input, id)
    }

    pub fn finish(self, plan: LogicalPlan) -> Result<LogicalPlan> {
        if self.ids.is_empty() {
            return Ok(plan);
        }
        // Count an enclosing shared producer once, even when its own output
        // has several readers. Its argument still has a single consumer.
        let mut seen = HashSet::new();
        let mut readers = HashMap::new();
        plan.apply_with_subqueries(|plan| {
            if let Some(node) = as_shared(plan) {
                if self.ids.contains(&node.id) {
                    let (_, count) = readers
                        .entry(node.id)
                        .or_insert_with(|| (node.input.clone(), 0usize));
                    *count += 1;
                    return Ok(TreeNodeRecursion::Jump);
                }
                if !seen.insert(node.id) {
                    return Ok(TreeNodeRecursion::Jump);
                }
            }
            Ok(TreeNodeRecursion::Continue)
        })?;

        // Rebuild enclosing producers with their final inputs. A provisional
        // argument ID must not affect the identity of a cached plan.
        let mut replacements = readers
            .into_iter()
            .map(|(id, (input, count))| (id, Some(if count > 1 { shared(input) } else { input })))
            .collect();
        Ok(walk_shared(
            plan,
            &mut |node| Ok(Transformed::no(node)),
            &mut replacements,
        )?
        .data)
    }
}

/// The shared node of `plan`, when `plan` is one.
pub fn as_shared(plan: &LogicalPlan) -> Option<&SharedNode> {
    match plan {
        LogicalPlan::Extension(extension) => extension.node.as_any().downcast_ref::<SharedNode>(),
        _ => None,
    }
}

/// `plan` after `rewrite` of each of its nodes from the top, in its subqueries too, as
/// [`LogicalPlan::transform_down_with_subqueries`] applies it. A shared node whose input the
/// rewrite changes is made again over the new input, so it takes the id of that input and does
/// not run as one with the references to the old input. The references to one node stay the
/// references to one node, so `rewrite` gives equal plans for equal nodes. A node whose input the
/// rewrite leaves keeps its id.
pub fn transform_down_shared<F>(
    plan: LogicalPlan,
    rewrite: &mut F,
) -> Result<Transformed<LogicalPlan>>
where
    F: FnMut(LogicalPlan) -> Result<Transformed<LogicalPlan>>,
{
    walk_shared(plan, rewrite, &mut HashMap::new())
}

fn walk_shared<F>(
    plan: LogicalPlan,
    rewrite: &mut F,
    made: &mut HashMap<u64, Option<LogicalPlan>>,
) -> Result<Transformed<LogicalPlan>>
where
    F: FnMut(LogicalPlan) -> Result<Transformed<LogicalPlan>>,
{
    plan.transform_down_with_subqueries(|node| {
        let Some(shared_node) = as_shared(&node) else {
            return rewrite(node);
        };
        let id = shared_node.id;
        if !made.contains_key(&id) {
            let input = walk_shared(shared_node.input.clone(), rewrite, made)?;
            made.insert(id, input.transformed.then(|| shared(input.data)));
        }
        Ok(match &made[&id] {
            Some(again) => Transformed::new(again.clone(), true, TreeNodeRecursion::Jump),
            None => Transformed::new(node, false, TreeNodeRecursion::Jump),
        })
    })
}

impl PartialOrd for SharedNode {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        self.id.partial_cmp(&other.id)
    }
}

impl UserDefinedLogicalNodeCore for SharedNode {
    fn name(&self) -> &str {
        "Shared"
    }
    fn inputs(&self) -> Vec<&LogicalPlan> {
        vec![&self.input]
    }
    fn schema(&self) -> &DFSchemaRef {
        &self.schema
    }
    fn expressions(&self) -> Vec<Expr> {
        vec![]
    }
    fn fmt_for_explain(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Shared: id={}", self.id)
    }
    fn with_exprs_and_inputs(&self, _exprs: Vec<Expr>, inputs: Vec<LogicalPlan>) -> Result<Self> {
        let input = inputs
            .into_iter()
            .next()
            .expect("the input of a shared node");
        // The same columns in another type, as the analyzer's coercion of an expression of the
        // input leaves them, are the node's columns in that type. Other columns leave the node's
        // schema as it was.
        let same_columns = |schema: &DFSchemaRef| {
            let names = |schema: &DFSchemaRef| -> Vec<_> {
                (schema.iter())
                    .map(|(qualifier, field)| (qualifier.cloned(), field.name().clone()))
                    .collect()
            };
            names(schema) == names(&self.schema)
        };
        let schema = match same_columns(input.schema()) {
            true => Arc::clone(input.schema()),
            false => Arc::clone(&self.schema),
        };
        Ok(Self {
            id: self.id,
            input,
            schema,
        })
    }
}

// ---------------------------------------------------------------------------------------
// The rule that inlines cheap inputs
// ---------------------------------------------------------------------------------------

/// Replaces a shared node with its input when the input is cheap to compute again.
#[derive(Debug, Default)]
pub struct InlineShared;

impl OptimizerRule for InlineShared {
    fn name(&self) -> &str {
        "inline_shared"
    }

    fn apply_order(&self) -> Option<ApplyOrder> {
        Some(ApplyOrder::BottomUp)
    }

    fn rewrite(
        &self,
        plan: LogicalPlan,
        _config: &dyn OptimizerConfig,
    ) -> Result<Transformed<LogicalPlan>> {
        let LogicalPlan::Extension(extension) = &plan else {
            return Ok(Transformed::no(plan));
        };
        let Some(node) = extension.node.as_any().downcast_ref::<SharedNode>() else {
            return Ok(Transformed::no(plan));
        };
        match cheap(&node.input)? {
            true => Ok(Transformed::yes(node.input.clone())),
            false => Ok(Transformed::no(plan)),
        }
    }
}

/// Whether `plan` is cheap to compute again and computes nothing volatile: a `VALUES` list, an
/// empty relation, or a scan of an in-memory table, under projections, filters, and aliases.
pub fn cheap(plan: &LogicalPlan) -> Result<bool> {
    if plan.expressions().iter().any(Expr::is_volatile) {
        return Ok(false);
    }
    Ok(match plan {
        LogicalPlan::Values(_) | LogicalPlan::EmptyRelation(_) => true,
        LogicalPlan::TableScan(scan) => {
            !scan.filters.iter().any(Expr::is_volatile)
                && source_as_provider(&scan.source).is_ok_and(|provider| {
                    let provider: &dyn Any = provider.as_ref();
                    provider.is::<MemTable>()
                })
        }
        LogicalPlan::Projection(_) | LogicalPlan::Filter(_) | LogicalPlan::SubqueryAlias(_) => {
            cheap(plan.inputs()[0])?
        }
        _ => false,
    })
}

// ---------------------------------------------------------------------------------------
// The rule that prunes the columns of shared inputs
// ---------------------------------------------------------------------------------------

/// Narrows the input of each shared node to the union of the columns that its references' readers
/// read. DataFusion's pushdown of projections stops at a shared node, since each reference sees
/// only its own reader, so without this rule an input computes and buffers every column. The rule
/// reads the readers that the pushdown leaves directly above each reference: a projection or an
/// aggregate reads the columns of its expressions, and any other reader, or a reference at the
/// root of a plan or a subquery, reads every column, so its node keeps its input. Each pruned
/// input is a projection of the original, so every reference of a node keeps one input, and the
/// next pushdown carries the projection into the input.
///
/// Place it after DataFusion's `optimize_projections`.
#[derive(Debug, Default)]
pub struct PruneShared;

impl OptimizerRule for PruneShared {
    fn name(&self) -> &str {
        "prune_shared"
    }

    fn rewrite(
        &self,
        plan: LogicalPlan,
        _config: &dyn OptimizerConfig,
    ) -> Result<Transformed<LogicalPlan>> {
        let kept = kept_columns(&plan)?;
        if kept.is_empty() {
            return Ok(Transformed::no(plan));
        }
        plan.transform_up_with_subqueries(|plan| {
            let Some(node) = as_shared(&plan) else {
                return Ok(Transformed::no(plan));
            };
            let Some(columns) = kept.get(&node.id) else {
                return Ok(Transformed::no(plan));
            };
            let schema = node.input.schema();
            let exprs = (columns.iter())
                .map(|index| Expr::Column(Column::from(schema.qualified_field(*index))))
                .collect();
            let input = Projection::try_new(exprs, Arc::new(node.input.clone()))?;
            let input = LogicalPlan::Projection(input);
            Ok(Transformed::yes(LogicalPlan::Extension(Extension {
                node: Arc::new(SharedNode {
                    id: node.id,
                    schema: Arc::clone(input.schema()),
                    input,
                }),
            })))
        })
    }
}

/// The columns, by position, that the readers of each shared node of `plan` read, for each node
/// whose readers all read known columns and leave some unread.
fn kept_columns(plan: &LogicalPlan) -> Result<HashMap<u64, BTreeSet<usize>>> {
    // For each node: its references, its width, and the references whose reader reads known
    // columns, with those columns.
    let mut nodes: HashMap<u64, (usize, usize, usize, BTreeSet<usize>)> = HashMap::new();
    plan.apply_with_subqueries(|parent| {
        if let Some(node) = as_shared(parent) {
            let width = node.schema.fields().len();
            nodes
                .entry(node.id)
                .or_insert((0, width, 0, BTreeSet::new()))
                .0 += 1;
        }
        for child in parent.inputs() {
            // A filter alone passes every column on. If the parent fixes demand,
            // include its columns and the predicate before narrowing the producer.
            let (input, predicate) = match child {
                LogicalPlan::Filter(filter) => (filter.input.as_ref(), Some(&filter.predicate)),
                _ => (child, None),
            };
            let Some(node) = as_shared(input) else {
                continue;
            };
            if let Some(mut columns) = columns_read(parent, child) {
                if let Some(predicate) = predicate {
                    if !local_columns(predicate) {
                        continue;
                    }
                    let Some(extra) = predicate
                        .column_refs()
                        .into_iter()
                        .map(|c| input.schema().maybe_index_of_column(c))
                        .collect::<Option<Vec<_>>>()
                    else {
                        continue;
                    };
                    columns.extend(extra);
                }
                let width = node.schema.fields().len();
                let entry = nodes
                    .entry(node.id)
                    .or_insert((0, width, 0, BTreeSet::new()));
                entry.2 += 1;
                entry.3.extend(columns);
            }
        }
        Ok(TreeNodeRecursion::Continue)
    })?;
    Ok((nodes.into_iter())
        .filter(|(_, (references, width, known, columns))| {
            known == references && columns.len() < *width
        })
        .map(|(id, (.., mut columns))| {
            // An input of no columns would lose its rows, which a count reads.
            if columns.is_empty() {
                columns.insert(0);
            }
            (id, columns)
        })
        .collect())
}

/// Whether `Expr::column_refs` accounts for every input column. A correlated
/// subquery can read outer columns without listing them as ordinary references.
pub fn local_columns(expr: &Expr) -> bool {
    !expr
        .exists(|e| {
            Ok(match e {
                Expr::ScalarSubquery(s) => !s.outer_ref_columns.is_empty(),
                Expr::InSubquery(s) => !s.subquery.outer_ref_columns.is_empty(),
                Expr::SetComparison(s) => !s.subquery.outer_ref_columns.is_empty(),
                Expr::Exists(s) => !s.subquery.outer_ref_columns.is_empty(),
                Expr::OuterReferenceColumn(..) => true,
                _ => false,
            })
        })
        .unwrap_or(true)
}

/// The columns of `child`, by position, that its reader `parent` reads, or `None` when the
/// reader can read every column, such as a filter, which passes them all up.
fn columns_read(parent: &LogicalPlan, child: &LogicalPlan) -> Option<BTreeSet<usize>> {
    let exprs: Vec<&Expr> = match parent {
        LogicalPlan::Projection(projection) => projection.expr.iter().collect(),
        LogicalPlan::Aggregate(aggregate) => (aggregate.group_expr.iter())
            .chain(&aggregate.aggr_expr)
            .collect(),
        _ => return None,
    };
    let schema = child.schema();
    let mut columns = BTreeSet::new();
    for expr in exprs {
        if !local_columns(expr) {
            return None;
        }
        for column in expr.column_refs() {
            columns.insert(schema.maybe_index_of_column(column)?);
        }
    }
    Some(columns)
}

// ---------------------------------------------------------------------------------------
// Execution
// ---------------------------------------------------------------------------------------

/// The batches of one output partition of a shared input: the stream of the partition, which
/// the first reader starts, and the batches that some reader has not read yet.
struct Partition {
    stream: Option<SendableRecordBatchStream>,
    done: bool,
    /// The batches from the index `first` on, with the number of readers that have read each.
    batches: VecDeque<(RecordBatch, usize)>,
    first: usize,
    /// The number of readers that stopped before the last batch, each of which counts as a reader
    /// of every later batch.
    stopped: usize,
    reservation: Option<MemoryReservation>,
}

/// The input of the references to one shared node, optimized once, and its buffered batches.
struct SharedState {
    id: u64,
    input: Mutex<Arc<dyn ExecutionPlan>>,
    schema: SchemaRef,
    /// The number of readers, each a [`SharedExec`].
    readers: Mutex<usize>,
    /// Whether a reader runs again, so that the state keeps every batch.
    replayed: AtomicBool,
    partitions: Vec<AsyncMutex<Partition>>,
    /// For each partition, the index of the next batch of each reader whose stream ended before
    /// the last batch, which the next read of the partition counts.
    stops: Vec<Mutex<Vec<usize>>>,
}

impl SharedState {
    fn new(id: u64, input: Arc<dyn ExecutionPlan>) -> Self {
        let count = input.properties().partitioning.partition_count();
        let schema = input.schema();
        let partitions = (0..count)
            .map(|_| {
                AsyncMutex::new(Partition {
                    stream: None,
                    done: false,
                    batches: VecDeque::new(),
                    first: 0,
                    stopped: 0,
                    reservation: None,
                })
            })
            .collect();
        Self {
            id,
            input: Mutex::new(input),
            schema,
            readers: Mutex::new(0),
            replayed: AtomicBool::new(false),
            stops: (0..count).map(|_| Mutex::new(Vec::new())).collect(),
            partitions,
        }
    }

    fn readers(&self) -> usize {
        *self.readers.lock().expect("the readers of a shared input")
    }

    /// The batch at `index` of `partition`, for a reader that has read the batches before it,
    /// or None after the last batch.
    async fn batch(
        &self,
        partition: usize,
        index: usize,
        context: &Arc<TaskContext>,
    ) -> Result<Option<RecordBatch>> {
        let readers = self.readers();
        let mut p = self.partitions[partition].lock().await;
        // A reader that stopped reads no later batch, so it counts as a reader of each.
        let stops = std::mem::take(&mut *self.stops[partition].lock().expect("the stops"));
        for next in stops {
            let from = next.saturating_sub(p.first);
            for (_, read) in p.batches.iter_mut().skip(from) {
                *read += 1;
            }
            p.stopped += 1;
        }
        if index >= p.first + p.batches.len() {
            if p.done {
                return Ok(None);
            }
            if p.stream.is_none() {
                let input = Arc::clone(&self.input.lock().expect("the input of a shared input"));
                p.stream = Some(input.execute(partition, Arc::clone(context))?);
                p.reservation = Some(
                    MemoryConsumer::new(format!("SharedExec[{}][{partition}]", self.id))
                        .register(context.memory_pool()),
                );
            }
            let next = p.stream.as_mut().expect("a started stream").next().await;
            match next {
                Some(batch) => {
                    let batch = batch?;
                    let size = batch.get_array_memory_size();
                    (p.reservation.as_mut())
                        .expect("a reservation")
                        .try_grow(size)?;
                    let stopped = p.stopped;
                    p.batches.push_back((batch, stopped));
                }
                None => {
                    p.done = true;
                    p.stream = None;
                    return Ok(None);
                }
            }
        }
        let at = index - p.first;
        let (batch, read) = &mut p.batches[at];
        let batch = batch.clone();
        *read += 1;
        // Frees the batches at the front that every reader has read, unless a reader runs again.
        let replayed = self.replayed.load(AtomicOrdering::Relaxed);
        while !replayed && p.batches.front().is_some_and(|(_, read)| *read >= readers) {
            let (freed, _) = p.batches.pop_front().expect("a batch at the front");
            p.first += 1;
            if let Some(reservation) = p.reservation.as_mut() {
                reservation.shrink(freed.get_array_memory_size());
            }
        }
        Ok(Some(batch))
    }
}

/// A reader of a shared input. Every reader of one shared node reads the rows of one run of
/// its input. A reader counts from its planning on. One that the plan drops before it runs, as
/// the physical optimizer can, stops counting then, and one whose stream of a partition ends
/// before the last batch, as under a `LIMIT`, counts as a reader of each later batch.
pub struct SharedExec {
    state: Arc<SharedState>,
    properties: Arc<PlanProperties>,
    executed: AtomicBool,
}

impl SharedExec {
    fn new(state: Arc<SharedState>) -> Self {
        *state.readers.lock().expect("the readers of a shared input") += 1;
        let properties = Arc::clone(
            state
                .input
                .lock()
                .expect("the input of a shared input")
                .properties(),
        );
        Self {
            state,
            properties,
            executed: AtomicBool::new(false),
        }
    }
}

/// Resets every [`SharedExec`] reachable from `plan` (including those nested inside another
/// shared input) for a fresh top-level execution of a reused physical plan.
///
/// Unlike [`ExecutionPlan::reset_state`] — which marks a shared state for intra-run replay (e.g.,
/// inside a `RecursiveExec` term or a `GroupRowsExec` subquery) so later iterations read the same
/// batches — this resets each shared state's inner `input` via [`reset_plan_states`], clears its
/// buffered partitions and early-stop records, and clears `replayed`. Callers must hold exclusive
/// access to the physical plan (no execution of `plan` in flight).
pub async fn reset_shared_states(plan: &Arc<dyn ExecutionPlan>) -> Result<()> {
    let mut visited: HashSet<usize> = HashSet::new();
    let mut states: Vec<Arc<SharedState>> = Vec::new();
    let mut stack: Vec<Arc<dyn ExecutionPlan>> = vec![Arc::clone(plan)];

    // Phase 1: transitively collect every unique SharedState and reset each inner input plan.
    // Resetting an outer input via `reset_plan_states` may call `reset_state` on an inner
    // SharedExec and set `replayed = true`; phase 2 clears `replayed` across all collected states
    // once every inner reset is done, making the reset order-independent.
    while let Some(node) = stack.pop() {
        if let Some(shared) = (node.as_ref() as &dyn Any).downcast_ref::<SharedExec>() {
            let state = Arc::clone(&shared.state);
            if visited.insert(Arc::as_ptr(&state) as usize) {
                let input = {
                    let guard = state.input.lock().expect("the input of a shared input");
                    Arc::clone(&guard)
                };
                let reset = reset_plan_states(input)?;
                *state.input.lock().expect("the input of a shared input") = Arc::clone(&reset);
                states.push(state);
                stack.push(reset);
            }
            continue;
        }
        for child in node.children() {
            stack.push(Arc::clone(child));
        }
    }

    // Phase 2: clear buffered batches, early stops, and the intra-run replay flag.
    for state in states {
        state.replayed.store(false, AtomicOrdering::SeqCst);
        for stops in &state.stops {
            stops.lock().expect("the stops").clear();
        }
        for partition in &state.partitions {
            let mut p = partition.lock().await;
            p.stream = None;
            p.done = false;
            p.batches.clear();
            p.first = 0;
            p.stopped = 0;
            p.reservation = None;
        }
    }

    Ok(())
}

impl Drop for SharedExec {
    fn drop(&mut self) {
        if !self.executed.load(AtomicOrdering::Relaxed) {
            *self
                .state
                .readers
                .lock()
                .expect("the readers of a shared input") -= 1;
        }
    }
}

/// The place of a reader in a partition: the index of its next batch, and whether it read the
/// last. A reader dropped before the last batch records its next index as a stop.
struct Reader {
    state: Arc<SharedState>,
    partition: usize,
    next: usize,
    done: bool,
}

impl Drop for Reader {
    fn drop(&mut self) {
        if !self.done {
            let mut stops = self.state.stops[self.partition].lock().expect("the stops");
            stops.push(self.next);
        }
    }
}

impl fmt::Debug for SharedExec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SharedExec {{ id: {} }}", self.state.id)
    }
}

impl DisplayAs for SharedExec {
    fn fmt_as(&self, _t: DisplayFormatType, f: &mut fmt::Formatter) -> fmt::Result {
        write!(
            f,
            "SharedExec: id={}, readers={}",
            self.state.id,
            self.state.readers()
        )
    }
}

impl ExecutionPlan for SharedExec {
    fn name(&self) -> &str {
        "SharedExec"
    }
    fn properties(&self) -> &Arc<PlanProperties> {
        &self.properties
    }
    // The input is a part of the shared state, which the planner optimized once, so the
    // physical optimizer sees a leaf, and leaves the input the same for every reader.
    fn children(&self) -> Vec<&Arc<dyn ExecutionPlan>> {
        vec![]
    }
    fn apply_expressions(
        &self,
        _f: &mut dyn FnMut(&Arc<dyn PhysicalExpr>) -> Result<TreeNodeRecursion>,
    ) -> Result<TreeNodeRecursion> {
        Ok(TreeNodeRecursion::Continue)
    }
    fn with_new_children(
        self: Arc<Self>,
        _children: Vec<Arc<dyn ExecutionPlan>>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        Ok(self)
    }
    fn replace_children(
        self: Arc<Self>,
        _children: Vec<Arc<dyn ExecutionPlan>>,
        _options: ReplaceChildrenOptions,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        Ok(self)
    }
    // The reader runs again, as one inside the term of a recursive query does, and reads the
    // same rows again, so the state keeps every batch from now on. A recursion resets its term
    // before the first iteration too, so no batch that the reader needs is freed before.
    fn reset_state(self: Arc<Self>) -> Result<Arc<dyn ExecutionPlan>> {
        self.state.replayed.store(true, AtomicOrdering::Relaxed);
        Ok(self)
    }
    fn execute(
        &self,
        partition: usize,
        context: Arc<TaskContext>,
    ) -> Result<SendableRecordBatchStream> {
        self.executed.store(true, AtomicOrdering::Relaxed);
        let reader = Reader {
            state: Arc::clone(&self.state),
            partition,
            next: 0,
            done: false,
        };
        let stream = futures::stream::unfold(Some(reader), move |reader| {
            let context = Arc::clone(&context);
            async move {
                let mut reader = reader?;
                let state = Arc::clone(&reader.state);
                match state.batch(partition, reader.next, &context).await {
                    Ok(Some(batch)) => {
                        reader.next += 1;
                        Some((Ok(batch), Some(reader)))
                    }
                    Ok(None) => {
                        reader.done = true;
                        None
                    }
                    Err(error) => Some((Err(error), None)),
                }
            }
        });
        Ok(Box::pin(RecordBatchStreamAdapter::new(
            Arc::clone(&self.state.schema),
            stream,
        )))
    }
}

// ---------------------------------------------------------------------------------------
// Physical planning
// ---------------------------------------------------------------------------------------

/// Plans the references to each [`SharedNode`] as [`SharedExec`]s of one shared state. A planner
/// serves the planning of one query, as a query planner makes one for each plan.
#[derive(Default)]
pub struct SharedExtensionPlanner {
    states: Mutex<HashMap<u64, Arc<SharedState>>>,
}

impl fmt::Debug for SharedExtensionPlanner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SharedExtensionPlanner")
    }
}

#[async_trait]
impl ExtensionPlanner for SharedExtensionPlanner {
    async fn plan_extension(
        &self,
        _planner: &dyn PhysicalPlanner,
        node: &dyn UserDefinedLogicalNode,
        _logical_inputs: &[&LogicalPlan],
        physical_inputs: &[Arc<dyn ExecutionPlan>],
        session: &dyn Session,
        _ctx: &PhysicalPlanningContext,
    ) -> Result<Option<Arc<dyn ExecutionPlan>>> {
        let Some(node) = node.as_any().downcast_ref::<SharedNode>() else {
            return Ok(None);
        };
        let known = self
            .states
            .lock()
            .expect("the states of shared inputs")
            .get(&node.id)
            .cloned();
        let state = match known {
            // A later reference reads the state of the first, and its own copy of the input,
            // which the physical planner planned, is never run.
            Some(state) => state,
            None => {
                let input = DefaultPhysicalPlanner::default().optimize_physical_plan(
                    Arc::clone(&physical_inputs[0]),
                    session,
                    |_, _| {},
                )?;
                let state = Arc::new(SharedState::new(node.id, input));
                self.states
                    .lock()
                    .expect("the states of shared inputs")
                    .insert(node.id, Arc::clone(&state));
                state
            }
        };
        Ok(Some(Arc::new(SharedExec::new(state))))
    }
}

pub mod materialized;

/// Like `ScalarValue::try_from_array`, preserving item `Field` metadata on `ListArray`s
/// (DataFusion's `SingleRowListArrayBuilder::with_field` drops item metadata).
pub fn scalar_from_array(
    array: &dyn datafusion::arrow::array::Array,
    index: usize,
) -> Result<datafusion::common::ScalarValue> {
    if matches!(
        array.data_type(),
        datafusion::arrow::datatypes::DataType::List(_)
    ) {
        let list = if array.is_null(index) {
            let null = datafusion::arrow::array::new_null_array(array.data_type(), 1);
            null.as_any()
                .downcast_ref::<datafusion::arrow::array::ListArray>()
                .expect("new_null_array on List returns ListArray")
                .clone()
        } else {
            let taken = datafusion::arrow::compute::take(
                array,
                &datafusion::arrow::array::UInt32Array::from(vec![index as u32]),
                None,
            )?;
            taken
                .as_any()
                .downcast_ref::<datafusion::arrow::array::ListArray>()
                .expect("take on ListArray returns ListArray")
                .clone()
        };
        return Ok(datafusion::common::ScalarValue::List(Arc::new(list)));
    }
    datafusion::common::ScalarValue::try_from_array(array, index)
}
