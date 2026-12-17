//! The query of a chart script, ready to run: its frame, unrun, and its collect through the
//! project's store of results.

use std::sync::{Arc, OnceLock};

use avenger_query_graph::{Inputs, QueryGraph, ResultStore, SourceOptions, StoreConfig};
use avenger_sql::analysis::PlannedQuery;
use datafusion::{
    arrow::{array::RecordBatch, datatypes::SchemaRef},
    common::{tree_node::TreeNodeRecursion, Result},
    dataframe::DataFrame,
    datasource::{listing::ListingTable, source_as_provider},
    logical_expr::LogicalPlan,
    prelude::SessionContext,
};

/// The bytes of the results that a project's store keeps before it evicts the least recently
/// used.
const BUDGET: usize = 512 << 20;

/// The bytes of the largest result that a project's store keeps.
const MAX_RESULT: usize = 64 << 20;

/// A store of the results of a project's chart queries.
pub(crate) fn store() -> ResultStore {
    ResultStore::new(StoreConfig {
        budget: BUDGET,
        max_result: MAX_RESULT,
    })
}

/// A name that the queries of one file share: a selection, or a variable. A selection and a
/// variable of one name are two names.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SharedName {
    Selection(String),
    Variable(String),
}

/// What a query does with the names that the queries of its file share: the names that it
/// writes, the selections that its tools and its widgets write and the variables that its
/// widgets set, and the names that it reads, the selections that its query filters by or its
/// marks restyle by and the variables that its rows depend on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SharedNames {
    pub writes: std::collections::BTreeSet<SharedName>,
    pub reads: std::collections::BTreeSet<SharedName>,
}

impl SharedNames {
    /// Whether a query of these names changes a query of the names `other`: it writes a name
    /// that the other reads, or a widget of each sets one variable, so that each of the two
    /// copies of the widget shows the value that the other sets.
    fn changes(&self, other: &SharedNames) -> bool {
        !self.writes.is_disjoint(&other.reads)
            || (self.writes.intersection(&other.writes))
                .any(|name| matches!(name, SharedName::Variable(_)))
    }
}

/// The queries of one file that a host shows with its query at `at`, as indices of `names`, in
/// order: the query, the queries that change it, and the queries that it changes. `names` holds
/// the [`ChartQuery::shared_names`] of each query of the file, as the cells of a document or the
/// queries of a chart script, or `None` for one that did not plan, which shares nothing.
///
/// A query changes another when it writes a name that the other reads: its brush or its widget
/// writes a selection that the other filters or restyles by, or its widget sets a variable that
/// the rows of the other depend on. The queries that change the query are those that a chain of
/// such steps leads from, and the queries that it changes are those that a chain leads to. So
/// a chart shows with its controls and with what it controls, and not with a chart that only
/// follows the same controls.
pub fn connected_queries(names: &[Option<SharedNames>], at: usize) -> Vec<usize> {
    // The queries that a chain of steps reaches from `at`, forward or backward.
    let reach = |forward: bool| {
        let mut reached = std::collections::BTreeSet::from([at]);
        let mut queue = vec![at];
        while let Some(index) = queue.pop() {
            let Some(Some(from)) = names.get(index) else {
                continue;
            };
            for (other, to) in names.iter().enumerate() {
                let steps = to.as_ref().is_some_and(|to| match forward {
                    true => from.changes(to),
                    false => to.changes(from),
                });
                if steps && reached.insert(other) {
                    queue.push(other);
                }
            }
        }
        reached
    };
    let mut connected = reach(true);
    connected.extend(reach(false));
    connected.into_iter().collect()
}

/// The last query of a chart script, ready to run, as [`crate::LoadedProject::run_chart`] plans
/// it: its frame, unrun, and a collect of its rows through the project's store.
///
/// [`ChartQuery::collect`] runs the query through an avenger-query-graph graph of the project's
/// store, with the values of the script's variables as its parameters, so a run reuses the
/// results of the subplans that an earlier run of the project computed and that read nothing
/// that changed: the same tables, and the same values of the variables that they read. Before it
/// reuses a result that reads a table of files, a run lists the table's files, so a changed file
/// gives the rows that a run of the frame reads. A Hive layout's table, which a run can't list,
/// changes when the project builds the table again, as at a reload of its files.
///
/// The frame is the query as DataFusion runs it, without the store: a host that reads its
/// schema, explains it, limits it, or streams its rows, such as a table that reads a page at a
/// time, reads the frame, since a run through the store computes and keeps whole results.
#[derive(Clone)]
pub struct ChartQuery {
    query: PlannedQuery,
    frame: DataFrame,
    ctx: SessionContext,
    store: ResultStore,
    /// The log of the events of the project's charts.
    events: avenger_streaming::EventLog,
    /// The graph of the query, which the first collect compiles. A clone of the query with other
    /// clauses shares the graph, so its collects run the graph that is already cut.
    graph: Arc<OnceLock<QueryGraph>>,
}

impl std::fmt::Debug for ChartQuery {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChartQuery")
            .field("query", &self.query)
            .finish_non_exhaustive()
    }
}

/// A table that follows the accepted inputs of a live writer graph. Its
/// rows remain lazy so the window can read one page at a time.
pub struct PagedQuery {
    plan: LogicalPlan,
    ctx: SessionContext,
}

impl PagedQuery {
    pub async fn frame(
        &self,
        graph: &avenger_query_graph::chart_graph::ChartGraph,
    ) -> Result<DataFrame> {
        let plan = graph.bind_delivered(self.plan.clone())?;
        self.ctx.execute_logical_plan(plan).await
    }
}

/// The query and debugger paths can execute a DataFrame directly. Delay the
/// initial delivery until the scan so schema inspection remains side-effect free.
#[derive(Debug)]
struct InitialFrame(ChartQuery);

#[async_trait::async_trait]
impl datafusion::catalog::TableProvider for InitialFrame {
    fn schema(&self) -> SchemaRef {
        self.0.schema()
    }
    fn table_type(&self) -> datafusion::datasource::TableType {
        datafusion::datasource::TableType::View
    }
    async fn scan(
        &self,
        state: &dyn datafusion::catalog::Session,
        projection: Option<&Vec<usize>>,
        filters: &[datafusion::logical_expr::Expr],
        limit: Option<usize>,
    ) -> Result<Arc<dyn datafusion::physical_plan::ExecutionPlan>> {
        let clauses = self
            .0
            .query
            .selections
            .iter()
            .map(|(name, state)| (name.clone(), state.clauses.clone()))
            .collect();
        let log = avenger_streaming::EventLog::new(self.0.events.input_schema())?;
        let (graph, _) = ChartQuery::window_graph_on(std::slice::from_ref(&self.0), 1, Some(&log))?;
        let plan = graph.initial_plan(&clauses).await?;
        datafusion::datasource::ViewTable::new(plan, None)
            .scan(state, projection, filters, limit)
            .await
    }
}

impl ChartQuery {
    pub(crate) async fn new(
        query: PlannedQuery,
        ctx: &SessionContext,
        store: &ResultStore,
        events: &avenger_streaming::EventLog,
    ) -> Result<Self> {
        let frame = query.dataframe(ctx).await?;
        Self {
            query,
            frame,
            ctx: ctx.clone(),
            store: store.clone(),
            events: events.clone(),
            graph: Arc::new(OnceLock::new()),
        }
        .with_initial_delivery()
    }

    fn with_initial_delivery(mut self) -> Result<Self> {
        if self.query.needs_initial_delivery() {
            self.frame = self.ctx.read_table(Arc::new(InitialFrame(self.clone())))?;
        }
        Ok(self)
    }

    /// Bind a new query to the frame's values and the live scheduled table providers.
    /// The event provider already belongs to the loader that planned both queries.
    pub fn inspection_plan(
        &self,
        graph: &avenger_query_graph::chart_graph::ChartGraph,
        values: &std::collections::BTreeMap<String, datafusion::scalar::ScalarValue>,
    ) -> Result<LogicalPlan> {
        use avenger_sql::{
            analysis::{reads_new_events, replace_held, scheduled_reads, Held, Tick},
            bake::{bake_plan, Bound},
        };
        let bound = self
            .query
            .variables
            .iter()
            .map(|v| {
                (
                    v.id.clone(),
                    Bound::Value(values.get(&v.name).unwrap_or(&v.value).clone()),
                )
            })
            .collect();
        let plan = bake_plan(self.query.plan.clone(), &bound, &self.ctx.state())?;
        let plan = replace_held(&plan, |held| match held {
            Held::Rows(read) => graph
                .table_rows(read.name())
                .map(|table| match read.tick() {
                    Tick::Now => table.now(),
                    Tick::Previous => table.previous(),
                }),
            Held::NewEvents(_) => None,
        })?;
        if !scheduled_reads(&plan).is_empty() || reads_new_events(&plan) {
            return datafusion::common::plan_err!(
                "inspection query reads a table unavailable in this frame"
            );
        }
        Ok(plan)
    }

    /// The names of the selections whose states the query reads, so a host reruns it when one of
    /// them changes, and not when another does.
    pub fn reads(&self) -> std::collections::BTreeSet<String> {
        self.query.reads()
    }

    /// The names of the selections that the statements of the query's part name: those that its
    /// charts write or restyle by, and those that the query reads. A chart declares every
    /// selection that its script declares before it, so a host of several queries, such as the
    /// cells of a document, tells by these names whether the query's chart acts on a selection.
    pub fn named_selections(&self) -> &std::collections::BTreeSet<String> {
        &self.query.named_selections
    }

    /// The names of the variables whose values the rows of the query depend on, each one that
    /// the query reads and each one that such a variable was computed from, so a host reruns
    /// the chart's script when a widget sets one of them, and not when it sets another. The
    /// target of a widget is not such a read.
    pub fn variable_reads(&self) -> &std::collections::BTreeSet<String> {
        &self.query.variable_reads
    }

    /// The names of the variables that the widgets of the query's script set, so a host of
    /// several queries, such as the cells of a document, knows the variables that its charts
    /// follow from the widgets of all of them.
    pub fn widget_variables(&self) -> impl Iterator<Item = &str> {
        (self.query.widget_variables.iter()).map(|variable| variable.name.as_str())
    }

    /// What the query does with the names that the queries of its file share, which tells a host
    /// that shows several queries of one file, as the cells of a document or the queries of a
    /// chart script, the queries that change each other: see [`connected_queries`].
    pub fn shared_names(&self) -> SharedNames {
        let selection = |name: &String| SharedName::Selection(name.to_lowercase());
        let variable = |name: &String| SharedName::Variable(name.clone());
        let query = &self.query;
        SharedNames {
            writes: (query.written_selections.iter().map(selection))
                .chain(query.set_variables.iter().map(variable))
                .collect(),
            reads: (query.read_selections.iter().map(selection))
                .chain(query.variable_reads.iter().map(variable))
                .collect(),
        }
    }

    /// Look through the producers too when a host cannot construct the
    /// complete graph to determine whether static fallback is safe.
    pub fn uses_external_functions(&self) -> Result<bool> {
        fn external(plan: &LogicalPlan) -> Result<bool> {
            Ok(avenger_sql_js_functions::contains_js(plan)?
                || avenger_sql_wasm_functions::contains_wasm(plan)?)
        }
        let q = &self.query;
        if external(&q.plan)? || external(self.frame.logical_plan())? {
            return Ok(true);
        }
        for variable in &q.variables {
            if external(&variable.plan)? {
                return Ok(true);
            }
        }
        for table in &q.tables {
            if external(&table.plan)? {
                return Ok(true);
            }
        }
        for (writer, before) in q.selection_writers() {
            for plan in writer.plan.plans().chain(before.iter().map(|v| &v.plan)) {
                if external(plan)? {
                    return Ok(true);
                }
            }
        }
        for schedule in &q.schedules {
            if let avenger_sql::analysis::Every::Plan(plan) = &schedule.every {
                if external(plan)? {
                    return Ok(true);
                }
            }
            for plan in schedule
                .enabled
                .iter()
                .chain(
                    schedule
                        .variables
                        .iter()
                        .chain(&schedule.sets)
                        .map(|v| &v.plan),
                )
                .chain(schedule.table.iter().map(|v| &v.plan))
            {
                if external(plan)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Whether a SQL writer supplies a selection of this query.
    pub fn has_selection_writers(&self) -> bool {
        self.query.has_selection_writers()
    }

    /// Apply a native snapshot for the named selections. Unnamed selections
    /// retain their state. SQL-owned contributions are refreshed separately.
    pub async fn with_clauses<'c>(
        mut self,
        clauses: impl IntoIterator<Item = (&'c String, &'c Vec<avenger_selection::Clause>)>,
    ) -> Result<Self> {
        let mut changed = std::collections::BTreeSet::new();
        for (name, clauses) in clauses {
            if self.query.accept_native_clauses(name, clauses) {
                changed.insert(name.clone());
            }
        }
        if !changed.is_empty()
            && self
                .query
                .refresh_selection_tables(&self.ctx, &changed)
                .await?
        {
            self.graph = Arc::new(OnceLock::new());
        }
        self.frame = self.query.dataframe(&self.ctx).await?;
        self.with_initial_delivery()
    }

    /// The rows of the query as a frame, unrun.
    pub fn frame(&self) -> &DataFrame {
        &self.frame
    }

    /// The rows of the query as a frame, unrun.
    pub fn into_frame(self) -> DataFrame {
        self.frame
    }

    /// The schema of the query's rows.
    pub fn schema(&self) -> SchemaRef {
        self.frame.schema().inner().clone()
    }

    /// The rows of the query, run through the project's store, as [`ChartQuery`] describes.
    pub async fn collect(&self) -> Result<Vec<RecordBatch>> {
        if self.query.needs_initial_delivery() {
            return self.frame.clone().collect().await;
        }
        let graph = match self.graph.get() {
            Some(graph) => graph.clone(),
            None => {
                let graph = self.compile()?;
                self.graph.get_or_init(|| graph).clone()
            }
        };
        let selections = (self.query.selections.iter())
            .map(|(name, state)| {
                (
                    avenger_sql::analysis::selection_placeholder(name),
                    state.clone(),
                )
            })
            .collect();
        let inputs = Inputs {
            params: self.query.params.clone(),
            selections,
            ..Inputs::default()
        };
        let run = graph.run(&inputs).await?;
        Ok(run.batches.into_iter().next().unwrap_or_default())
    }

    /// The live graph of the query's chart, as [`ChartQuery::chart_graph_of`] builds it for one
    /// query.
    pub fn chart_graph(&self) -> Result<avenger_query_graph::chart_graph::ChartGraph> {
        Self::chart_graph_of(std::slice::from_ref(self))
    }

    /// The live graph of the queries of one document's charts, such as the cells of a Quarto
    /// document, whose charts are the queries' rows in order. The queries share their selections,
    /// with the columns that their tools test, and their variables, by their names.
    ///
    /// A variable that a widget of one of the queries sets is a variable of the graph, whose
    /// value a run takes, and whose first value is the value of its `DEFAULT`. A widget sets its
    /// variable for every query, so the widgets are those of all the queries, as the cells of a
    /// document each hold their own. The value that a `SET` or a `DEFAULT` computes from such a
    /// variable, directly or through another, is a value of the graph, which a run computes
    /// again, and so is the value of a variable whose plan reads the events of the project's
    /// log. Every other variable is a constant of the plans that read it, with the value that
    /// its query's run bound.
    ///
    /// The graph takes the log of the project's events. A query or a value that reads
    /// `avenger.events` follows the frames that a host gives to `ChartGraph::push`.
    ///
    /// A `SET` with a schedule is a value that the graph holds between its ticks. Its plan
    /// reads the variables of its statement by the placeholders of their values, so a run of
    /// the statement reads what the graph holds, and its first value is that of the variable's
    /// `DECLARE`. The graph holds every such statement of the script, whether a query reads
    /// its variable or not, and the first tick of the graph runs each one of each frame and
    /// each one with `immediate`.
    ///
    /// The target of a widget is no read of its variable, as [`ChartQuery::variable_reads`]
    /// tells. A query whose rows depend on the variable runs again with each value, and a widget
    /// in it declares the variable with the value of the run. A query that holds the variable
    /// only as the target of its widgets holds its first value, so its chart stays as it is when
    /// the widget moves.
    ///
    /// The queries are parts of one script, as [`crate::LoadedProject::run_part`] plans them, so
    /// they hold the same statements of each variable, and the analysis of the script reports a
    /// `SET` of a variable that a widget sets. Each query's run evaluated its variables, so two
    /// queries can hold two values of one variable, as when its `DEFAULT` reads the time. A
    /// graph cannot hold both, and it fails for a variable of a widget that starts from two
    /// values, and for a value that two queries compute in two ways.
    ///
    /// A run of the live graph lists the files of each table of files that its plans scan before
    /// it reuses a kept result that reads the table, as [`ChartQuery::collect`] does, so a host
    /// that keeps the graph, such as a window, shows the rows of a file that changed.
    ///
    /// The graph bakes in avenger-sql's `baked_session`, and the baked graph encodes as the file
    /// that a page runs.
    pub fn chart_graph_of(
        queries: &[ChartQuery],
    ) -> Result<avenger_query_graph::chart_graph::ChartGraph> {
        Self::window_graph(queries, queries.len()).map(|(graph, _)| graph)
    }

    /// Keep the writer-dependent tables after the chart outputs as unrun plans.
    pub fn window_graph(
        queries: &[ChartQuery],
        chart_count: usize,
    ) -> Result<(
        avenger_query_graph::chart_graph::ChartGraph,
        Vec<PagedQuery>,
    )> {
        Self::window_graph_on(queries, chart_count, None)
    }

    fn window_graph_on(
        queries: &[ChartQuery],
        chart_count: usize,
        private_log: Option<&avenger_streaming::EventLog>,
    ) -> Result<(
        avenger_query_graph::chart_graph::ChartGraph,
        Vec<PagedQuery>,
    )> {
        use std::collections::{BTreeSet, HashMap};

        use avenger_query_graph::chart_graph::{
            ChartGraph, ChartSchedule, ChartSelection, ChartTable, ChartValue, ChartVariable,
            ChartWriter, FirstDraw, NewEvents, Period, TableRows,
        };
        use avenger_sql::{
            analysis::{
                previous_placeholder, reads_new_events, replace_held, scheduled_reads,
                statement_placeholder, variable_placeholder, Every, Held, PlannedVariable, Tick,
            },
            bake::{bake_plan, variable_placeholders, Bound},
        };
        use datafusion::common::{plan_err, ParamValues};
        use datafusion::logical_expr::LogicalPlan;
        let Some(first) = queries.first() else {
            return plan_err!("a chart graph needs a query");
        };
        let log = private_log.unwrap_or(&first.events);
        let mut selections: Vec<ChartSelection> = Vec::new();
        for query in queries {
            for (name, state) in &query.query.selections {
                let fields = query.query.fields.get(name).cloned().flatten();
                match selections.iter_mut().find(|known| known.name == *name) {
                    // The tools of every chart write the selection, and one tool of unknown
                    // columns makes the columns unknown.
                    Some(known) => {
                        known.fields = match (known.fields.take(), fields) {
                            (Some(mut known), Some(fields)) => {
                                for field in fields {
                                    if !known.contains(&field) {
                                        known.push(field);
                                    }
                                }
                                Some(known)
                            }
                            _ => None,
                        }
                    }
                    None => selections.push(ChartSelection {
                        name: name.clone(),
                        placeholder: avenger_sql::analysis::selection_placeholder(name),
                        resolution: state.resolution,
                        fields,
                    }),
                }
            }
        }
        // The variables that the widgets of the document set, with their types.
        let set: HashMap<&str, &datafusion::arrow::datatypes::DataType> = (queries.iter())
            .flat_map(|query| &query.query.widget_variables)
            .map(|variable| (variable.name.as_str(), &variable.data_type))
            .collect();
        let state = first.ctx.state();
        let mut inspection = state
            .config()
            .get_extension::<crate::InspectVariables>()
            .map(|_| std::collections::BTreeMap::new());
        // Each query holds only its reachable tables. Merge the slices by
        // expanded statement position so linked outputs share a single producer.
        let mut rows: Vec<(&str, TableRows)> = Vec::new();
        let mut schedules = std::collections::BTreeMap::new();
        let mut by_position = std::collections::BTreeMap::new();
        for (writer, before) in queries.iter().flat_map(|q| q.query.selection_writers()) {
            if let Some((known, _)) = by_position.insert(writer.position, (writer, before)) {
                if !Arc::ptr_eq(&known.plan, &writer.plan) {
                    return plan_err!("Linked writers must come from one coordinated binding");
                }
            }
        }
        // Only the original coordinated, empty-input pass can seed startup.
        // A query edited by a host already has a different native snapshot.
        let handoff = !by_position.is_empty()
            && !queries.iter().any(|q| q.query.needs_initial_delivery())
            && queries.iter().all(|q| {
                q.query.selections.iter().all(|(name, s)| {
                    s.clauses.iter().all(|c| {
                        by_position
                            .values()
                            .any(|(w, _)| w.plan.recipe.owns(name, c))
                    })
                })
            });
        let mut first_draw = FirstDraw::default();
        let mut event_producers = avenger_streaming::producer::Producers::default();
        let mut computed_first = HashMap::new();
        let mut writers = Vec::new();
        for schedule in queries.iter().flat_map(|q| &q.query.schedules) {
            schedules.entry(schedule.position).or_insert(schedule);
        }
        for table in schedules
            .values()
            .filter_map(|schedule| schedule.table.as_ref())
        {
            rows.push((&table.name, TableRows::new(table.schema.clone())?));
        }
        // `plan` over the tables that the graph holds, in place of the stand-ins of the
        // analysis: the rows of the tables with a schedule, and `events`, the events since the
        // last tick of the statement of the plan.
        let held = |plan: LogicalPlan, events: Option<&NewEvents>| -> Result<LogicalPlan> {
            let plan = replace_held(&plan, |held| match held {
                Held::Rows(read) => {
                    let named =
                        |(name, _): &&(&str, TableRows)| name.eq_ignore_ascii_case(read.name());
                    let (_, rows) = rows.iter().find(named)?;
                    Some(match read.tick() {
                        Tick::Now => rows.now(),
                        Tick::Previous => rows.previous(),
                    })
                }
                Held::NewEvents(_) => events.map(NewEvents::table),
            })?;
            let plan = match private_log {
                Some(log) => {
                    avenger_query_graph::chart_graph::rebind_events(plan, &first.events, log)?
                }
                None => plan,
            };
            // A stand-in that stays would give the rows of no tick, without an error.
            if let Some((name, _)) = scheduled_reads(&plan).first() {
                return plan_err!(
                    "a plan reads the table `{name}` with a schedule, which the graph of the document does not hold"
                );
            }
            if reads_new_events(&plan) {
                return plan_err!(
                    "a plan without a schedule reads the events since the last tick of its statement"
                );
            }
            Ok(plan)
        };
        let mut variables: Vec<ChartVariable> = Vec::new();
        let mut values: Vec<ChartValue> = Vec::new();
        let mut tables: Vec<ChartTable> = Vec::new();
        // A value joins the graph once, by its placeholder. Two queries, or a query and a
        // statement on a schedule, that compute it in two ways are an error.
        fn join(values: &mut Vec<ChartValue>, value: ChartValue) -> Result<()> {
            match (values.iter()).find(|known| known.placeholder == value.placeholder) {
                Some(known) if known.plan != value.plan => plan_err!(
                    "the variable `{}` takes another value in another chart of the document, \
                     which one graph cannot hold",
                    value.name
                ),
                Some(_) => Ok(()),
                None => {
                    values.push(value);
                    Ok(())
                }
            }
        }
        // The values that the script computes from the variables of the graph, each with the
        // placeholders that its plan reads.
        type Computed = Vec<(ChartValue, BTreeSet<String>)>;
        // The values of `computed` that `read` names, and those that their plans read in turn,
        // join the graph.
        fn join_read(
            values: &mut Vec<ChartValue>,
            computed: Computed,
            mut read: BTreeSet<String>,
        ) -> Result<()> {
            for (value, reads) in computed.iter().rev() {
                if read.contains(&value.placeholder) {
                    read.extend(reads.iter().cloned());
                }
            }
            for (value, _) in computed {
                if read.contains(&value.placeholder) {
                    join(values, value)?;
                }
            }
            Ok(())
        }
        // Binds the statements `planned` of a script's variables, in their order, and gives
        // what the placeholder of each variable holds where the script has come to, with the
        // values that it computes. The variable of a widget is a variable of the graph,
        // whose placeholder a plan holds when `reads` tells that the plans read it, and whose
        // first value otherwise, as the target of its widgets. A statement on a schedule is the
        // value that the graph holds. A `DEFAULT` is computed once, so its value is the constant
        // that the run bound. A `SET` that reads a variable of the graph, the events, or the rows
        // of a table with a schedule changes with them, and every other value is a constant.
        let mut walk = |planned: &[PlannedVariable],
                        reads: &dyn Fn(&str) -> bool,
                        variables: &mut Vec<ChartVariable>|
         -> Result<(HashMap<String, Bound>, Computed)> {
            let mut bound: HashMap<String, Bound> = HashMap::new();
            let mut statements: HashMap<&str, usize> = HashMap::new();
            let mut computed = Vec::new();
            for variable in planned {
                let name = &variable.name;
                let count = statements.entry(name).or_default();
                let statement = *count;
                *count += 1;
                if let Some(declared) = set.get(name.as_str()) {
                    // The analysis of the script reports a `SET` of the variable, so the
                    // statement is its `DECLARE`. Each query's run evaluated the `DEFAULT`, and
                    // a `DEFAULT` whose value changes between runs, such as one that reads the
                    // time, can give two values.
                    let value = variable.value.cast_to(declared)?;
                    match variables.iter().find(|known| known.name == *name) {
                        Some(known) if known.value != value => {
                            return plan_err!(
                                "the variable `{name}` starts from another value in another \
                                 chart of the document, which one graph cannot hold"
                            )
                        }
                        Some(_) => {}
                        None => variables.push(ChartVariable {
                            name: name.clone(),
                            placeholder: variable_placeholder(name),
                            value: value.clone(),
                        }),
                    }
                    let held = match reads(name) {
                        true => Bound::Placeholder(variable_placeholder(name)),
                        false => Bound::Value(value),
                    };
                    bound.insert(variable.id.clone(), held);
                    continue;
                }
                if variable.default {
                    bound.insert(variable.id.clone(), Bound::Value(variable.value.clone()));
                    continue;
                }
                let placeholder = statement_placeholder(name, statement);
                if variable.every.is_some() {
                    bound.insert(variable.id.clone(), Bound::Placeholder(placeholder));
                    continue;
                }
                let plan = bake_plan(variable.plan.clone(), &bound, &state)?;
                let reads = variable_placeholders(&plan);
                let events = avenger_streaming::reads_events(&plan, &first.events.table());
                if reads.is_empty()
                    && !events
                    && scheduled_reads(&plan).is_empty()
                    && avenger_sql::analysis::selection_reads(&plan).is_empty()
                {
                    bound.insert(variable.id.clone(), Bound::Value(variable.value.clone()));
                    continue;
                }
                bound.insert(variable.id.clone(), Bound::Placeholder(placeholder.clone()));
                if handoff {
                    computed_first.insert(placeholder.clone(), variable.value.clone());
                }
                let value = ChartValue {
                    name: name.clone(),
                    placeholder,
                    plan: held(plan, None)?,
                    schedule: None,
                };
                computed.push((value, reads));
            }
            Ok((bound, computed))
        };
        // Insert each producer after its input values. Timers run even when
        // a chart does not currently read their results.
        // Merge by expanded position before assigning dense schedule ids. A
        // writer has no timer and can fall between tables at the same value count.
        let producers = schedules
            .keys()
            .chain(by_position.keys())
            .copied()
            .collect::<BTreeSet<_>>();
        let mut position = 0;
        for at in producers {
            if let Some((writer, before)) = by_position.remove(&at) {
                let (bound, computed) = walk(&before, &|_| true, &mut variables)?;
                let plans = writer
                    .plan
                    .plans()
                    .map(|p| {
                        let plan = held(
                            avenger_sql::bake::bind_plan(p.clone(), &bound, &state)?,
                            None,
                        )?;
                        check_files(&first.store, &plan)?;
                        Ok(plan)
                    })
                    .collect::<Result<Vec<_>>>()?;
                let read = plans.iter().flat_map(variable_placeholders).collect();
                join_read(&mut values, computed, read)?;
                writers.push(ChartWriter {
                    recipe: writer.plan.recipe.clone(),
                    guarded: writer.plan.guard.is_some(),
                    inputs: plans,
                    values_before: values.len(),
                    tables_before: tables.len(),
                });
                if handoff {
                    first_draw.outputs.push(writer.output.clone());
                }
                continue;
            }
            let schedule = schedules[&at];
            // A statement reads the variables of widgets as the plans that read them do.
            let (mut bound, computed) = walk(&schedule.variables, &|_| true, &mut variables)?;
            // The statements of a variable before the statement.
            let statements_of = |name: &str| {
                let of = schedule.variables.iter();
                of.filter(|v| v.name == name).collect::<Vec<_>>()
            };
            // The plans of the statement read the values that the graph holds of its
            // variables, their own among them.
            let mut sets = Vec::with_capacity(schedule.sets.len());
            for variable in &schedule.sets {
                let statement = statements_of(&variable.name).len();
                let placeholder = statement_placeholder(&variable.name, statement);
                bound.insert(variable.id.clone(), Bound::Placeholder(placeholder.clone()));
                sets.push(placeholder);
            }
            let mut read = BTreeSet::new();
            // The plan of an option reads the values as the plans of the statement do.
            let period = match &schedule.every {
                Every::Millis(millis) => Period::Millis(*millis),
                Every::Input => Period::Input,
                Every::Frame => Period::Frame,
                Every::OnChange => Period::OnChange,
                Every::Plan(plan) => {
                    let plan = bake_plan(plan.clone(), &bound, &state)?;
                    read.extend(variable_placeholders(&plan));
                    Period::Plan(held(plan, None)?)
                }
            };
            let enabled = match &schedule.enabled {
                Some(plan) => {
                    let plan = bake_plan(plan.clone(), &bound, &state)?;
                    read.extend(variable_placeholders(&plan));
                    Some(held(plan, None)?)
                }
                None => None,
            };
            // The events since the last tick of the statement, which its plans share.
            let mut new_events: Option<NewEvents> = None;
            let mut since = |plan: &LogicalPlan| -> Result<Option<NewEvents>> {
                if reads_new_events(plan) && new_events.is_none() {
                    new_events = Some(match avenger_sql::analysis::stream_of(plan) {
                        Some(spec) => NewEvents::derived(event_producers.resolve(&spec)?)?,
                        None => NewEvents::new(log)?,
                    });
                }
                Ok(new_events.clone().filter(|_| reads_new_events(plan)))
            };
            let mut scheduled = Vec::with_capacity(schedule.sets.len());
            for (variable, placeholder) in schedule.sets.iter().zip(sets) {
                let plan = bake_plan(variable.plan.clone(), &bound, &state)?;
                read.extend(variable_placeholders(&plan));
                let new_events = since(&plan)?;
                let plan = held(plan, new_events.as_ref())?;
                // The value before the first run: of the variable's `DECLARE`.
                let Some(before) = statements_of(&variable.name).last().map(|v| &v.value) else {
                    return plan_err!(
                        "the variable `{}` of a SET with a schedule has no value before it",
                        variable.name
                    );
                };
                let first = before.cast_to(plan.schema().field(0).data_type())?;
                if handoff {
                    first_draw
                        .values
                        .insert(placeholder.clone(), variable.value.clone());
                }
                scheduled.push(ChartValue {
                    name: variable.name.clone(),
                    placeholder,
                    plan,
                    schedule: Some(ChartSchedule {
                        statement: position,
                        period: period.clone(),
                        enabled: enabled.clone(),
                        immediate: schedule.immediate,
                        first,
                        events: schedule.events,
                        previous: Some(previous_placeholder(&variable.name)),
                        new_events,
                    }),
                });
            }
            // The plan of a table reads the values likewise, and the rows that the graph
            // holds of the tables, its own among them.
            let table = match &schedule.table {
                Some(table) => {
                    let plan = bake_plan(table.plan.clone(), &bound, &state)?;
                    read.extend(variable_placeholders(&plan));
                    let new_events = since(&plan)?;
                    let plan = held(plan, new_events.as_ref())?;
                    let (_, rows) = (rows.iter())
                        .find(|(name, _)| *name == table.name)
                        .expect("each table with a schedule has its rows");
                    Some((table, rows.clone(), plan, new_events))
                }
                None => None,
            };
            join_read(&mut values, computed, read)?;
            for value in scheduled {
                join(&mut values, value)?;
            }
            // The statement of the table runs after the values that stand before it.
            if let Some((table, rows, plan, new_events)) = table {
                if handoff {
                    first_draw.tables.push(table.rows.clone());
                }
                tables.push(ChartTable {
                    name: table.name.clone(),
                    rows,
                    plan,
                    statement: position,
                    period,
                    enabled,
                    immediate: schedule.immediate,
                    values: values.len(),
                    new_events,
                });
            }
            position += 1;
        }
        let mut plans = Vec::with_capacity(queries.len());
        for query in queries {
            // A query that does not read the variable of a widget holds it only as the target
            // of its widgets, which show the first value.
            let reads = |name: &str| query.query.output_reads.contains(name);
            let (mut bound, computed) = walk(
                &query.query.variables,
                &|name| inspection.is_some() || reads(name),
                &mut variables,
            )?;
            let mut inspected = BTreeSet::new();
            if let Some(bindings) = &mut inspection {
                use avenger_query_graph::chart_graph::InspectionBinding;
                // The walk leaves the final binding of each name in the binding map. Earlier
                // assignments can still be dependencies of another expression.
                for variable in &query.query.variables {
                    let binding = match &bound[&variable.id] {
                        Bound::Value(value) => InspectionBinding::Constant(value.clone()),
                        Bound::Placeholder(key) => {
                            inspected.insert(key.clone());
                            InspectionBinding::Parameter(key.clone())
                        }
                    };
                    bindings.insert(variable.name.clone(), binding);
                    // Keep a widget-only target fixed in the chart itself.
                    if set.contains_key(variable.name.as_str()) && !reads(&variable.name) {
                        bound.insert(variable.id.clone(), Bound::Value(variable.value.clone()));
                    }
                }
            }
            let plan = bake_plan(query.query.plan.clone(), &bound, &state)?;
            let plan = held(plan, None)?;
            let mut read = variable_placeholders(&plan);
            read.append(&mut inspected);
            join_read(&mut values, computed, read)?;
            plans.push(plan);
        }
        first_draw.values.extend(computed_first);
        // A live graph reads the files of its tables as they are at each run.
        let value_plans = values.iter().map(|value| &value.plan);
        let table_plans = tables.iter().map(|table| &table.plan);
        for plan in plans.iter().chain(value_plans).chain(table_plans) {
            check_files(&first.store, plan)?;
        }
        if chart_count > queries.len() || (chart_count < queries.len() && writers.is_empty()) {
            return plan_err!("invalid paged writer outputs");
        }
        let pages = plans
            .drain(chart_count..)
            .map(|plan| PagedQuery {
                plan,
                ctx: first.ctx.clone(),
            })
            .collect();
        let graph = ChartGraph::new(
            &first.store,
            &state,
            plans,
            ParamValues::Map(HashMap::new()),
            selections,
            Some(log),
        )?
        .with_variables(variables, values)?
        .with_tables(tables)?
        .with_writers(writers, first_draw)?;
        let graph = match inspection {
            Some(bindings) => graph.with_inspection(bindings),
            None => graph,
        };
        Ok((graph, pages))
    }

    /// The graph of the query's plan, whose listing tables a run checks before it reuses a result
    /// that reads them.
    fn compile(&self) -> Result<QueryGraph> {
        // A run that happens once reads the rows that the first tick gives each table with a
        // schedule.
        let plan = self.query.run_plan()?;
        check_files(&self.store, &plan)?;
        (self.store).compile(&self.ctx.state(), vec![plan])
    }
}

/// Sets each table of files that `plan` scans to be checked by every run of a graph that `store`
/// compiles afterwards, before the run reuses a kept result that reads the table: a run lists
/// the table's files, so a changed file gives its new rows without a reload.
fn check_files(store: &ResultStore, plan: &LogicalPlan) -> Result<()> {
    for table in listing_tables(plan)? {
        let options = SourceOptions {
            materialize: false,
            ttl: Some(std::time::Duration::ZERO),
        };
        store.set_source_options(&table, options);
    }
    Ok(())
}

/// The names of the tables of `plan` whose providers are `ListingTable`s, as the plan's scans
/// name them.
fn listing_tables(plan: &LogicalPlan) -> Result<Vec<String>> {
    let mut tables = Vec::new();
    plan.apply_with_subqueries(|node| {
        if let LogicalPlan::TableScan(scan) = node {
            // A scan whose source is not a provider reads no table of files.
            let provider = source_as_provider(&scan.source).ok();
            if provider.is_some_and(|provider| provider.downcast_ref::<ListingTable>().is_some()) {
                tables.push(scan.table_name.to_quoted_string());
            }
        }
        Ok(TreeNodeRecursion::Continue)
    })?;
    Ok(tables)
}
