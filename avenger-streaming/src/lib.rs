//! Queries over the events of a chart, which run frame by frame.
//!
//! An [`EventLog`] holds a chart's events in the order of arrival, numbered in the column `seq`,
//! and is the table of events of a catalog. [`split`] splits the plan of a query over that table,
//! and [`Fronts`] runs the fronts of one plan: each frame's events pass through the stages of each
//! read of the events once, and the rows that they keep update its front, whose output is a table
//! that the rest of the plan reads. The fronts take rows that only grow, so none needs a
//! retraction:
//!
//! - an `AGGREGATE` keeps DataFusion's accumulators of each group, which only add rows;
//! - an `ORDER BY ... LIMIT` keeps the first rows of its order, at most its skip and its fetch;
//! - a `MATCH_RECOGNIZE` keeps each partition's rows after its settled frontier.
//!
//! A plan that doesn't split is its own rest over the table of the log. A caller runs the rest
//! where it runs its other plans. [`EventQueries`] holds the queries over one log and runs the
//! rest of each: each query's result equals its batch plan over every event so far.

mod front;
mod fronts;
mod log;
mod matching;
pub mod split;

use std::collections::{BTreeSet, HashMap};

use datafusion::{
    arrow::array::RecordBatch,
    common::{
        ParamValues, Result, ScalarValue, plan_err,
        tree_node::{TreeNode, TreeNodeRecursion},
    },
    logical_expr::{Expr, LogicalPlan},
    prelude::SessionContext,
};

pub use fronts::Fronts;
pub use log::{EventLog, SEQ};
pub use split::{Rejection, reads_events, split};

/// The name of a query of [`EventQueries`], such as the variable or the chart that it feeds.
pub type QueryId = String;

/// How the plan of a query over the events runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// Incrementally: its cost of a frame doesn't grow with the log.
    Streaming,
    /// As its batch plan over the whole log on each frame with events, for the reason that the
    /// rejection gives.
    Batch(Rejection),
}

/// The queries over the events of one log, which run frame by frame.
pub struct EventQueries {
    ctx: SessionContext,
    log: EventLog,
    /// The queries, in the order of their registration.
    queries: Vec<Entry>,
    /// The values of the parameters, by their names without `$`.
    params: HashMap<String, ScalarValue>,
}

struct Entry {
    id: QueryId,
    /// The names of the parameters that the query reads.
    reads: BTreeSet<String>,
    fronts: Fronts,
    /// The rest of the query, bound to the parameters. The rest of a query that splits is
    /// optimized, and the rest of another is optimized by each run, so a function of the clock
    /// reads the time of the run.
    rest: LogicalPlan,
    result: Vec<RecordBatch>,
}

impl EventQueries {
    /// The queries over `log`, which run in `ctx`, a session with the functions of their plans.
    pub fn new(ctx: SessionContext, log: EventLog) -> EventQueries {
        EventQueries {
            ctx,
            log,
            queries: Vec::new(),
            params: HashMap::new(),
        }
    }

    /// The log of the queries' events.
    pub fn log(&self) -> &EventLog {
        &self.log
    }

    /// Adds the query `plan` under `id`, a plan whose table of events is the log's table. The
    /// query runs incrementally when it splits, and otherwise as its batch plan, and its result
    /// is current over the log's events when this returns. The parameters that it reads need
    /// values first, from [`EventQueries::set_params`].
    pub async fn register(&mut self, id: impl Into<QueryId>, plan: LogicalPlan) -> Result<Mode> {
        let id = id.into();
        if self.queries.iter().any(|entry| entry.id == id) {
            return plan_err!("a query is registered as `{id}`");
        }
        let reads = param_names(&plan);
        if let Some(missing) = reads.iter().find(|name| !self.params.contains_key(*name)) {
            return plan_err!(
                "the query `{id}` reads the parameter `{missing}`, which has no value"
            );
        }
        let fronts = Fronts::new(self.ctx.clone(), self.log.clone(), &plan, &self.params).await?;
        let mode = fronts.mode();
        let mut entry = Entry {
            id,
            reads,
            fronts,
            rest: LogicalPlan::default(),
            result: Vec::new(),
        };
        entry.bind(&self.ctx, &self.params)?;
        entry.result = entry.run(&self.ctx).await?;
        self.queries.push(entry);
        Ok(mode)
    }

    /// Removes the query `id`, and returns whether it was registered.
    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.queries.len();
        self.queries.retain(|entry| entry.id != id);
        self.queries.len() != before
    }

    /// How the query `id` runs.
    pub fn mode(&self, id: &str) -> Option<Mode> {
        self.entry(id).map(|entry| entry.fronts.mode())
    }

    /// The current result of the query `id`: its batch plan's rows over every event so far.
    pub fn result(&self, id: &str) -> Option<&[RecordBatch]> {
        self.entry(id).map(|entry| entry.result.as_slice())
    }

    /// Appends a frame's events to the log, with the columns of [`EventLog::input_schema`], and
    /// applies them to every query. Returns the queries whose result changed, in the order of
    /// their registration.
    pub async fn push(&mut self, events: RecordBatch) -> Result<Vec<QueryId>> {
        if events.num_rows() == 0 {
            return Ok(Vec::new());
        }
        self.log.append(events).await?;
        let mut changed = Vec::new();
        for entry in &mut self.queries {
            if entry.fronts.apply().await?.is_empty() {
                continue;
            }
            if entry.rerun(&self.ctx).await? {
                changed.push(entry.id.clone());
            }
        }
        Ok(changed)
    }

    /// Sets the values of parameters, by their names without `$`, over the values so far. Each
    /// query that reads a parameter whose value changed rebuilds the fronts that read it from the
    /// log, and runs the rest of its plan again. Returns the queries whose result changed.
    pub async fn set_params(
        &mut self,
        values: impl IntoIterator<Item = (String, ScalarValue)>,
    ) -> Result<Vec<QueryId>> {
        let mut changed_names = BTreeSet::new();
        for (name, value) in values {
            let name = name.trim_start_matches('$').to_string();
            if self.params.get(&name) != Some(&value) {
                self.params.insert(name.clone(), value);
                changed_names.insert(name);
            }
        }
        let mut changed = Vec::new();
        for entry in &mut self.queries {
            if entry.reads.is_disjoint(&changed_names) {
                continue;
            }
            entry.fronts.set_params(&self.params).await?;
            entry.bind(&self.ctx, &self.params)?;
            if entry.rerun(&self.ctx).await? {
                changed.push(entry.id.clone());
            }
        }
        Ok(changed)
    }

    fn entry(&self, id: &str) -> Option<&Entry> {
        self.queries.iter().find(|entry| entry.id == id)
    }
}

impl Entry {
    /// Binds the rest of the query to `params`.
    fn bind(&mut self, ctx: &SessionContext, params: &HashMap<String, ScalarValue>) -> Result<()> {
        let rest = self.fronts.rest();
        let values: HashMap<_, _> = (param_names(rest).into_iter())
            .filter_map(|name| {
                let value = params.get(&name)?.clone();
                Some((name, value.into()))
            })
            .collect();
        let bound = match values.is_empty() {
            true => rest.clone(),
            false => rest.clone().with_param_values(ParamValues::Map(values))?,
        };
        self.rest = match self.fronts.mode() {
            Mode::Streaming => ctx.state().optimize(&bound)?,
            Mode::Batch(_) => bound,
        };
        Ok(())
    }

    /// The rows of the rest of the query.
    async fn run(&self, ctx: &SessionContext) -> Result<Vec<RecordBatch>> {
        match self.fronts.mode() {
            Mode::Streaming => execute(ctx, &self.rest).await,
            Mode::Batch(_) => {
                let rows = ctx.execute_logical_plan(self.rest.clone()).await?;
                rows.collect().await
            }
        }
    }

    /// Runs the rest of the query, and returns whether the result changed. A rest that fails
    /// keeps the last result.
    async fn rerun(&mut self, ctx: &SessionContext) -> Result<bool> {
        let rows = self.run(ctx).await?;
        let differs = rows != self.result;
        self.result = rows;
        Ok(differs)
    }
}

/// Runs the physical plan of the optimized `plan`.
pub(crate) async fn execute(ctx: &SessionContext, plan: &LogicalPlan) -> Result<Vec<RecordBatch>> {
    let state = ctx.state();
    let physical = state
        .query_planner()
        .create_physical_plan(plan, &state)
        .await?;
    datafusion::physical_plan::collect(physical, state.task_ctx()).await
}

/// The names of the parameters that `plan` reads, in its subqueries too, without `$`.
pub(crate) fn param_names(plan: &LogicalPlan) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let _ = plan.apply_with_subqueries(|node| {
        let _ = node.apply_expressions(|expr| {
            let _ = expr.apply(|e| {
                if let Expr::Placeholder(placeholder) = e {
                    names.insert(placeholder.id.trim_start_matches('$').to_string());
                }
                Ok(TreeNodeRecursion::Continue)
            });
            Ok(TreeNodeRecursion::Continue)
        });
        Ok(TreeNodeRecursion::Continue)
    });
    names
}
