//! Graphs: the plans of a document, cut into nodes.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
};

use avenger_datafusion_group_rows::{self as group_rows, GroupRowsNode};
use avenger_datafusion_if::{leaf_name, IfNode};
use avenger_datafusion_recursive::{work_table_name, RecursiveNode};
use avenger_selection_datafusion::{
    buckets::Cuts,
    preaggregate::{prepare_with_cuts, Focus, Strategy},
    SelectionRead,
};
use avenger_streaming::small::{reusable_state, small_state};
use datafusion::{
    catalog::TableProvider,
    common::{
        plan_err,
        tree_node::{Transformed, TreeNode, TreeNodeRecursion},
        Result, TableReference,
    },
    datasource::{cte_worktable::CteWorkTable, source_as_provider},
    execution::SessionState,
    logical_expr::{LogicalPlan, TableScan, TableScanBuilder},
};

use crate::{
    cut::{cut_scan, CutSource},
    key::{address, settings_hash, Identity},
    prepared::{Binding, Plans},
    reads::Reads,
    run::{Inputs, Run, RunKey},
    split::split_filters,
    store::{defaults, lock, resolve, ResultStore, Source},
};

/// The number of foci whose variants a graph keeps.
const VARIANTS: usize = 4;

/// The id of a graph in its store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct GraphId(pub u64);

/// The plans of one document, cut into one graph of nodes. Clones share the graph.
#[derive(Clone)]
pub struct QueryGraph {
    pub(crate) inner: Arc<GraphInner>,
}

/// When its last clone is dropped, a graph stops its computations that nothing waits for.
impl Drop for GraphInner {
    fn drop(&mut self) {
        self.store.dropped(self.id);
    }
}

type Variant = (Focus, Option<Cuts>, Arc<Nodes>);

pub(crate) struct GraphInner {
    pub id: GraphId,
    pub store: ResultStore,
    pub state: SessionState,
    /// `state` as the session of small plans, which plans the nodes that read at most a batch
    /// of rows.
    pub small: SessionState,
    /// `state` as the session of reusable plans, which plans the nodes over tables in memory with
    /// more than a batch of rows (keeping `target_partitions` and every physical optimizer rule
    /// except dynamic-filter pushdown).
    pub reusable: SessionState,
    pub settings: u64,
    /// Whether every scan is a node of its own, as the bake of a chart graph needs: a baked graph
    /// has no source, so it keeps the rows of each scan as a result.
    pub cut_scans: bool,
    /// The plans as `compile` took them, which a focus prepares.
    pub plans: Vec<LogicalPlan>,
    pub direct: Arc<Nodes>,
    /// Recent automatic choices, including summaries that did not fit.
    pub trials: Mutex<Vec<crate::run::automatic::Trial>>,
    /// The nodes of the latest foci: the variant of each, or the nodes of the direct plans for a
    /// focus that has cells that are no node.
    pub variants: Mutex<Vec<Variant>>,
}

/// The nodes of a graph's direct plans or of a variant, in an order where each node follows the
/// nodes that it reads, with the top node of each plan.
pub(crate) struct Nodes {
    pub nodes: Arc<[QueryNode]>,
    pub tops: Vec<usize>,
    /// Whether the cells of a rollup are no node, as the cells of a rollup inside a subquery
    /// expression, so no run keeps them.
    pub loose_cells: bool,
}

/// A node: its plan, with each cut as a scan, the inputs that its own operators read, the nodes
/// that it reads, whether its result is kept, and the aggregates that its rollups replace.
#[derive(Clone, Debug)]
pub struct QueryNode {
    pub(crate) plan: LogicalPlan,
    pub(crate) identity: Identity,
    /// What the node's subplan reads, with the nodes below it.
    pub(crate) reads: Reads,
    pub(crate) params: Vec<String>,
    pub(crate) selections: Vec<SelectionRead>,
    pub(crate) tables: Vec<TableReference>,
    /// The tables that the node's subplan scans, with the nodes below it, and their providers.
    pub(crate) sources: Vec<(TableReference, Arc<dyn TableProvider>)>,
    pub(crate) inputs: Vec<usize>,
    pub(crate) top_of: Vec<usize>,
    pub(crate) kept: bool,
    pub(crate) replaces: Vec<LogicalPlan>,
    /// Whether the node is the cells subplan of a pre-aggregation.
    pub(crate) cells: bool,
    /// How a run binds the parameters that the node's own operators read.
    pub(crate) binding: Binding,
    /// The prepared plans of the node.
    pub(crate) plans: Plans,
}

impl std::fmt::Debug for Identity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Identity")
    }
}

impl QueryNode {
    /// The node's plan, with the scan of each node that it reads named `input_<position>`, by the
    /// position of that node in [`inputs`](Self::inputs).
    pub fn plan(&self) -> &LogicalPlan {
        &self.plan
    }

    /// The placeholders of the parameters that the node's own operators read, such as `$year`.
    pub fn params(&self) -> &[String] {
        &self.params
    }

    /// The clauses of the selections that the node's own operators read.
    pub fn selections(&self) -> &[SelectionRead] {
        &self.selections
    }

    /// The tables that the node's own operators scan.
    pub fn tables(&self) -> &[TableReference] {
        &self.tables
    }

    /// The indices of the nodes that the node reads, in the order of its cuts.
    pub fn inputs(&self) -> &[usize] {
        &self.inputs
    }

    /// The indices of the plans whose top node this node is.
    pub fn top_of(&self) -> &[usize] {
        &self.top_of
    }

    /// Whether the node's result is kept: false when the node, or a node below it, calls a
    /// volatile or a stable function.
    pub fn kept(&self) -> bool {
        self.kept
    }

    /// The aggregates that the node's rollups replace.
    pub fn replaces(&self) -> &[LogicalPlan] {
        &self.replaces
    }
}

impl QueryGraph {
    pub(crate) fn compile(
        store: ResultStore,
        state: &SessionState,
        plans: Vec<LogicalPlan>,
        cut_scans: bool,
    ) -> Result<Self> {
        if plans.is_empty() {
            return plan_err!("a graph needs a plan");
        }
        let direct = Arc::new(Builder::compile(&store, state, &plans, &[], cut_scans)?);
        let graph = Self {
            inner: Arc::new(GraphInner {
                id: store.graph_id(),
                settings: settings_hash(state),
                state: state.clone(),
                small: small_state(state),
                reusable: reusable_state(state),
                cut_scans,
                plans,
                direct,
                trials: Mutex::new(Vec::new()),
                variants: Mutex::new(Vec::new()),
                store,
            }),
        };
        graph.record_sources();
        Ok(graph)
    }

    /// Record, for each source that the graph scans, its provider and the graph's session, so
    /// the store can check the source.
    fn record_sources(&self) {
        let session = &self.inner.state;
        let mut state = self.inner.store.state();
        for node in self.inner.direct.nodes.iter() {
            for (table, provider) in &node.sources {
                let source = (state.sources.entry(address(provider))).or_insert_with(|| Source {
                    provider: provider.clone(),
                    names: Vec::new(),
                    version: 0,
                    checked: None,
                    files: None,
                });
                // A name keeps each session whose defaults resolve references differently, so
                // `table_changed` and options resolve a reference as each session does.
                let table = resolve(table, session);
                let known = (source.names.iter())
                    .any(|(name, known)| *name == table && defaults(known) == defaults(session));
                if !known {
                    source.names.push((table, session.clone()));
                }
            }
        }
    }

    /// The nodes of the graph's direct plans, or of its variant for `focus`.
    pub fn nodes(&self, focus: Option<&Focus>) -> Result<Arc<[QueryNode]>> {
        Ok(self.resolved(focus)?.nodes.clone())
    }

    /// The nodes for `focus`: the direct plans' without one, or the variant's.
    pub(crate) fn resolved(&self, focus: Option<&Focus>) -> Result<Arc<Nodes>> {
        let Some(focus) = focus else {
            return Ok(self.inner.direct.clone());
        };
        self.variant(focus, None)
    }

    pub(crate) fn variant(&self, focus: &Focus, cuts: Option<&Cuts>) -> Result<Arc<Nodes>> {
        let mut variants = lock(&self.inner.variants);
        if let Some(position) = variants
            .iter()
            .position(|(kept, rail, _)| kept == focus && rail.as_ref() == cuts)
        {
            let variant = variants.remove(position);
            let nodes = variant.2.clone();
            variants.push(variant);
            return Ok(nodes);
        }
        let mut substitutions = Vec::new();
        let mut prepared = Vec::new();
        for plan in &self.inner.plans {
            let ready = prepare_with_cuts(plan, focus, cuts)?;
            for strategy in &ready.strategies {
                if let Strategy::Preaggregated(preaggregation) = strategy {
                    let rollup = split_filters(preaggregation.rollup().clone())?;
                    let cells = split_filters(preaggregation.cells().clone())?;
                    substitutions.push(Substitution {
                        providers: providers(&rollup)?,
                        cells_providers: providers(&cells)?,
                        rollup,
                        aggregate: split_filters(preaggregation.aggregate().clone())?,
                        cells,
                        replaced: preaggregation.aggregate().clone(),
                    });
                }
            }
            prepared.push(ready.plan);
        }
        let nodes = Arc::new(Builder::compile(
            &self.inner.store,
            &self.inner.state,
            &prepared,
            &substitutions,
            self.inner.cut_scans,
        )?);
        // Cells that are no node, as the cells of a rollup inside a subquery expression, are a
        // result that no run keeps, so the focus would compute them again at each move. It runs
        // the direct plans, which cost less.
        let nodes = match nodes.loose_cells {
            true => self.inner.direct.clone(),
            false => nodes,
        };
        if variants.len() == VARIANTS {
            variants.remove(0);
        }
        variants.push((focus.clone(), cuts.cloned(), nodes.clone()));
        Ok(nodes)
    }

    /// The key of a run with `inputs`, for a `Task` request. Runs nothing.
    pub fn key(&self, inputs: &Inputs) -> Result<RunKey> {
        crate::run::run_key(self, inputs)
    }

    /// Run the graph with `inputs`, and return the batches of each plan.
    pub async fn run(&self, inputs: &Inputs) -> Result<Run> {
        crate::run::run(self, inputs).await
    }

    /// The error of each node that stopped preparing its plan or reusing its physical plan, of the
    /// direct plans and of the variants that the graph keeps: its plan failed to prepare, or its
    /// reused plan failed to build or to execute, and the plan that a run bound did not. The node
    /// computes that way from then on.
    pub fn fallbacks(&self) -> Vec<String> {
        let mut all = vec![self.inner.direct.clone()];
        for (_, _, nodes) in lock(&self.inner.variants).iter() {
            // A focus whose cells are no node runs the nodes of the direct plans.
            if !Arc::ptr_eq(nodes, &self.inner.direct) {
                all.push(nodes.clone());
            }
        }
        (all.iter())
            .flat_map(|nodes| nodes.nodes.iter().flat_map(|node| node.plans.fallbacks()))
            .collect()
    }

    /// A Graphviz DOT graph of the nodes of the direct plans, or of the variant for `focus`.
    pub fn to_dot(&self, focus: Option<&Focus>) -> Result<String> {
        Ok(crate::dot::to_dot(&self.nodes(focus)?, None))
    }
}

/// A rollup of a variant, with the aggregate that it replaces and its cells subplan, each with
/// its filters split as the variant's plans are.
pub(crate) struct Substitution {
    rollup: LogicalPlan,
    /// The providers that the rollup scans, by address, which DataFusion's equality of plans
    /// does not compare.
    providers: Vec<usize>,
    cells_providers: Vec<usize>,
    aggregate: LogicalPlan,
    cells: LogicalPlan,
    /// The aggregate as the plan wrote it.
    replaced: LogicalPlan,
}

/// What the cut rule needs to know of a subplan.
#[derive(Clone)]
struct Info {
    reads: Reads,
    /// Whether the subplan is a scan, alone or under projections and aliases that read no input,
    /// or a list of values.
    scan_like: bool,
    /// Whether the subplan is a scan whose source's scans are materialized.
    materialized: bool,
}

/// The state of a compile: the nodes so far, by identity, and what each subplan reads.
struct Builder<'a> {
    store: &'a ResultStore,
    session: &'a SessionState,
    substitutions: &'a [Substitution],
    /// Whether every scan is a node of its own.
    cut_scans: bool,
    /// Whether the cells of each substitution are a node.
    cells_found: Vec<bool>,
    nodes: Vec<QueryNode>,
    index: HashMap<Identity, usize>,
    infos: HashMap<*const LogicalPlan, Info>,
    /// The identities of the store's kept results and computations when the compile began.
    known: HashSet<Identity>,
}

impl<'a> Builder<'a> {
    fn compile(
        store: &'a ResultStore,
        session: &'a SessionState,
        plans: &[LogicalPlan],
        substitutions: &'a [Substitution],
        cut_scans: bool,
    ) -> Result<Nodes> {
        let plans: Vec<LogicalPlan> = (plans.iter().cloned())
            .map(split_filters)
            .collect::<Result<_>>()?;
        let mut builder = Builder {
            store,
            session,
            substitutions,
            cut_scans,
            cells_found: vec![false; substitutions.len()],
            nodes: Vec::new(),
            index: HashMap::new(),
            infos: HashMap::new(),
            known: store.identities(),
        };
        let mut tops = Vec::new();
        for (position, plan) in plans.iter().enumerate() {
            let top = builder.node(plan)?;
            builder.nodes[top].top_of.push(position);
            tops.push(top);
        }
        Ok(Nodes {
            loose_cells: builder.cells_found.contains(&false),
            nodes: builder.nodes.into(),
            tops,
        })
    }

    fn info(&mut self, plan: &LogicalPlan) -> Result<Info> {
        let address = plan as *const LogicalPlan;
        if let Some(info) = self.infos.get(&address) {
            return Ok(info.clone());
        }
        let own = Reads::of_operator(plan)?;
        let children = (plan.inputs().into_iter())
            .map(|input| self.info(input))
            .collect::<Result<Vec<_>>>()?;
        let mut reads = own.clone();
        for child in &children {
            reads.add(&child.reads);
        }
        let quiet = own.count() == 0 && !own.volatile;
        let (scan_like, materialized) = match plan {
            LogicalPlan::TableScan(scan) => (
                scan.filters.is_empty() && scan.fetch.is_none(),
                self.cut_scans || self.store.materialized(&scan.table_name, self.session),
            ),
            LogicalPlan::Projection(_) | LogicalPlan::SubqueryAlias(_) => {
                let child = &children[0];
                (quiet && child.scan_like, child.materialized)
            }
            LogicalPlan::Values(_) | LogicalPlan::EmptyRelation(_) => (true, false),
            _ => (false, false),
        };
        let info = Info {
            reads,
            scan_like,
            materialized,
        };
        self.infos.insert(address, info.clone());
        Ok(info)
    }

    /// Whether the edge from `op` to its input `child` is cut.
    fn cuts(&mut self, op: &LogicalPlan, child: &LogicalPlan) -> Result<bool> {
        let below = self.info(child)?;
        if below.reads.volatile {
            return Ok(false);
        }
        let above = self.info(op)?;
        if below.scan_like {
            return Ok(below.materialized && !above.scan_like);
        }
        if below.reads != above.reads {
            return Ok(true);
        }
        // A subplan whose result the store keeps, or computes, is a node of its own, so a plan
        // that a reloaded document builds reuses the result where its edit leaves the subplan.
        if self.known.is_empty() {
            return Ok(false);
        }
        let (_, _, identity) = self.identify(child)?;
        Ok(self.known.contains(&identity))
    }

    /// The direct form of `plan`, the tables that it scans with their providers, and its
    /// identity.
    #[allow(clippy::type_complexity)]
    fn identify(
        &self,
        plan: &LogicalPlan,
    ) -> Result<(
        LogicalPlan,
        Vec<(TableReference, Arc<dyn TableProvider>)>,
        Identity,
    )> {
        let direct = self.direct_form(plan)?;
        let mut sources = Vec::new();
        direct.apply_with_subqueries(|node| {
            if let LogicalPlan::TableScan(scan) = node {
                let provider = source_as_provider(&scan.source)?;
                sources.push((scan.table_name.clone(), provider));
            }
            Ok(TreeNodeRecursion::Continue)
        })?;
        let scanned = sources
            .iter()
            .map(|(_, provider)| provider.clone())
            .collect();
        let identity = Identity::new(nameless(&direct)?, scanned);
        Ok((direct, sources, identity))
    }

    /// The substitution whose rollup `plan` is: an equal plan over the same providers.
    fn rollup_of(&self, plan: &LogicalPlan) -> Result<Option<&'a Substitution>> {
        for substitution in self.substitutions {
            if substitution.rollup == *plan && providers(plan)? == substitution.providers {
                return Ok(Some(substitution));
            }
        }
        Ok(None)
    }

    /// The subplan with each rollup replaced by the aggregate that it replaces.
    fn direct_form(&self, plan: &LogicalPlan) -> Result<LogicalPlan> {
        if self.substitutions.is_empty() {
            return Ok(plan.clone());
        }
        Ok(plan
            .clone()
            .transform_down_with_subqueries(|node| match self.rollup_of(&node)? {
                Some(substitution) => Ok(Transformed::new(
                    substitution.aggregate.clone(),
                    true,
                    TreeNodeRecursion::Jump,
                )),
                None => Ok(Transformed::no(node)),
            })?
            .data)
    }

    /// The node of the subplan `plan`, which compiles it on first use.
    fn node(&mut self, plan: &LogicalPlan) -> Result<usize> {
        let (direct, sources, identity) = self.identify(plan)?;
        let reads = Reads::of_plan(&direct)?;
        if !reads.volatile {
            if let Some(index) = self.index.get(&identity) {
                return Ok(*index);
            }
        }
        let mut inputs = Vec::new();
        let mut replaces = Vec::new();
        let cut = self.cut_below(plan, &mut inputs, &mut replaces, false)?;
        let own = Reads::of_plan(&cut)?;
        let mut tables = Vec::new();
        cut.apply_with_subqueries(|node| {
            if let LogicalPlan::TableScan(scan) = node {
                if scan.source.as_ref().downcast_ref::<CutSource>().is_none() {
                    tables.push(scan.table_name.clone());
                }
            }
            Ok(TreeNodeRecursion::Continue)
        })?;
        let mut cells = false;
        if (self.substitutions.iter()).any(|s| s.cells == *plan) {
            let scanned = providers(plan)?;
            for (index, substitution) in self.substitutions.iter().enumerate() {
                if substitution.cells == *plan && substitution.cells_providers == scanned {
                    self.cells_found[index] = true;
                    cells = true;
                }
            }
        }
        let params: Vec<String> = own.params.iter().cloned().collect();
        let node = QueryNode {
            binding: Binding::of(&cut, &params)?,
            plans: Plans::default(),
            plan: cut,
            identity: identity.clone(),
            kept: !reads.volatile,
            reads,
            params,
            selections: own.selection_reads(),
            tables,
            sources,
            inputs,
            top_of: Vec::new(),
            replaces,
            cells,
        };
        let index = self.nodes.len();
        if node.kept {
            self.index.insert(identity, index);
        }
        self.nodes.push(node);
        Ok(index)
    }

    /// The operator `op` and the operators below it that are in its node, with each cut below
    /// them replaced by a scan of the cut's node. Inside a recursive query, of DataFusion or of
    /// avenger-datafusion-recursive, only the scans of sources are cut, as inside a subquery
    /// expression: its term reads the work table that the query's execution fills, so no subplan
    /// that holds the scan of the work table is a node. The branches of an `IF` are cut as a term
    /// is, since they read the leaf that the choice of the branch fills, and only the chosen branch
    /// runs. Its input and its selector are cut as any input is. The subqueries of `GROUP ROWS`
    /// are cut as a term is too, since they read the leaves that the node fills for each group,
    /// and its input is cut as any input is.
    fn cut_below(
        &mut self,
        op: &LogicalPlan,
        inputs: &mut Vec<usize>,
        replaces: &mut Vec<LogicalPlan>,
        recursive: bool,
    ) -> Result<LogicalPlan> {
        if let Some(substitution) = self.rollup_of(op)? {
            replaces.push(substitution.replaced.clone());
        }
        if let LogicalPlan::TableScan(scan) = op {
            if recursive && self.cuts_scan(scan) {
                let index = self.node(op)?;
                inputs.push(index);
                return cut_scan(op, inputs.len() - 1);
            }
        }
        // The index of the first input that is cut as a term: 0 for every input of a recursion,
        // the first branch of an `IF`, whose inputs are its input, its selector, and its
        // branches, and the first subquery of `GROUP ROWS`, whose first input is its input.
        let terms = match op {
            LogicalPlan::RecursiveQuery(_) => Some(0),
            LogicalPlan::Extension(extension) => {
                let node = extension.node.as_any();
                match (node.is::<RecursiveNode>(), node.is::<IfNode>()) {
                    (true, _) => Some(0),
                    (_, true) => Some(2),
                    _ => node.is::<GroupRowsNode>().then_some(1),
                }
            }
            _ => None,
        };
        let mut children = Vec::new();
        for (index, child) in op.inputs().into_iter().enumerate() {
            let recursive = recursive || terms.is_some_and(|first| index >= first);
            if !recursive && self.cuts(op, child)? {
                let node = self.node(child)?;
                inputs.push(node);
                children.push(cut_scan(child, inputs.len() - 1)?);
            } else {
                children.push(self.cut_below(child, inputs, replaces, recursive)?);
            }
        }
        let op = match children.is_empty() {
            true => op.clone(),
            false => {
                let mut children = children.into_iter();
                (op.clone())
                    .map_children(|_| {
                        Ok(Transformed::yes(
                            children.next().expect("a child for each input"),
                        ))
                    })?
                    .data
            }
        };
        self.cut_subquery_scans(op, inputs)
    }

    /// Whether a cut reads the scan `scan` alone as a node, inside a subquery expression or a
    /// recursive query: the scan of a source, with no filter and no fetch, of a graph that bakes
    /// or of a table that the store materializes. The work table of a recursion, avenger's or
    /// DataFusion's, the leaf of an `IF`, and the leaves of `GROUP ROWS` are no sources.
    fn cuts_scan(&self, scan: &TableScan) -> bool {
        let source = |provider: Arc<dyn TableProvider>| {
            let any = provider.as_ref() as &dyn std::any::Any;
            work_table_name(provider.as_ref()).is_none()
                && leaf_name(provider.as_ref()).is_none()
                && group_rows::leaf_name(provider.as_ref()).is_none()
                && !any.is::<CteWorkTable>()
        };
        scan.source.as_ref().downcast_ref::<CutSource>().is_none()
            && scan.filters.is_empty()
            && scan.fetch.is_none()
            && source_as_provider(&scan.source).is_ok_and(source)
            && (self.cut_scans || self.store.materialized(&scan.table_name, self.session))
    }

    /// `op` with each scan inside its subquery expressions that a cut reads as a node replaced by a
    /// scan of the cut's node, as [`Builder::cuts`] cuts a scan below an operator: the scans of a
    /// graph that bakes, and of the tables that the store materializes. A subquery keeps its other
    /// operators, which can read the columns of the query outside it, so a plan of a baked graph
    /// holds no scan of a source, such as the scan of the extent of a `bin` over the rows of a
    /// selection.
    fn cut_subquery_scans(
        &mut self,
        op: LogicalPlan,
        inputs: &mut Vec<usize>,
    ) -> Result<LogicalPlan> {
        Ok(op
            .map_subqueries(|subquery| {
                subquery.transform_up_with_subqueries(|node| {
                    let LogicalPlan::TableScan(scan) = &node else {
                        return Ok(Transformed::no(node));
                    };
                    if !self.cuts_scan(scan) {
                        return Ok(Transformed::no(node));
                    }
                    let index = self.node(&node)?;
                    inputs.push(index);
                    Ok(Transformed::yes(cut_scan(&node, inputs.len() - 1)?))
                })
            })?
            .data)
    }
}

/// The name of a scan in the identity of a node that is the scan alone.
const SCAN: &str = "scan";

/// `plan` as the identity of its node holds it. A scan of a table alone, without filters and
/// without a fetch, takes one name for every table, since the identity tells its table by its
/// provider. So the scans of one table under the names of several queries, as a front end that
/// gives each scan of a document a name of its own writes them, are one node, whose rows a store
/// keeps once and a baked graph holds once. The readers of a node read its columns by their
/// positions, so the name of the scan is no part of what they read.
fn nameless(plan: &LogicalPlan) -> Result<LogicalPlan> {
    match plan {
        LogicalPlan::TableScan(scan) if scan.filters.is_empty() && scan.fetch.is_none() => {
            let scan = TableScanBuilder::new(SCAN, scan.source.clone())
                .with_projection(scan.projection.clone())
                .build()?;
            Ok(LogicalPlan::TableScan(scan))
        }
        plan => Ok(plan.clone()),
    }
}

/// The addresses of the providers that `plan` scans, in the order of its scans.
fn providers(plan: &LogicalPlan) -> Result<Vec<usize>> {
    let mut providers = Vec::new();
    plan.apply_with_subqueries(|node| {
        if let LogicalPlan::TableScan(scan) = node {
            if let Ok(provider) = source_as_provider(&scan.source) {
                providers.push(address(&provider));
            }
        }
        Ok(TreeNodeRecursion::Continue)
    })?;
    Ok(providers)
}
