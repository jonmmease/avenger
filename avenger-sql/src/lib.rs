//! GoogleSQL pipe queries that build avenger charts, planned onto DataFusion.
//!
//! A mark of avenger-chart is an aggregate function, so a query builds a chart of its rows, or one
//! chart for each group with `GROUP BY`, in a `BinaryView` column whose field has the extension
//! name `avenger.chart`:
//!
//! ```sql
//! IMPORT MODULE fixture.*;
//! FROM penguins
//! |> AGGREGATE count(*) AS n GROUP BY species
//! |> AGGREGATE mark_bar(x => species, y => n) AS chart
//! ```
//!
//! [`sql`] plans self-contained scripts. Use [`sql_with_modules`] for SQL module text,
//! [`sql_with_mounts`] for host tables, or [`sql_with_sources`] for both. A registration in a
//! DataFusion session alone does not expose a host table to SQL. For a single batch, use
//! [`catalog::ModuleMount::from_batch`] and import it as in the example above.
//! The functions of a
//! script are those of the [`library`]: GoogleSQL's functions, the marks and constructors of
//! avenger-chart, the transforms of avenger-datafusion-transforms, `bin`, `timeunit`, `lump`,
//! and `impute`, and the functions of the standard library, written in avenger-sql, such as
//! `stack`, which its prelude gives every script. The errors of a script are a [`ScriptError`]
//! of its diagnostics, each at its range.
//!
//! [`register`] adds what the plans of the transforms need to run to a session: [`QueryPlanner`],
//! which plans `impute`, the inputs that a plan shares, and recursions, and the optimizer rules
//! of shared inputs and of groups by a struct.
//!
//! The parts of planning GoogleSQL with [`avenger_sql_syntax`]: [`library`] maps GoogleSQL's
//! functions and avenger's onto DataFusion, [`types`] maps GoogleSQL's types to Arrow types, and
//! [`catalog`] looks up the tables that a script names.
//!
//! [`data`] handles file options and providers. Scripts keep their definitions local.
//! Modules expose public tables and views through imports. [`project`] supplies the
//! catalog that resolves them.

#[cfg(test)]
extern crate self as avenger_sql;

pub mod analysis;
pub mod bake;
pub mod catalog;
pub mod data;
mod functions;
mod lambda_projection;
pub mod library;
mod parts;
mod pipeline;
pub mod project;
pub mod types;

/// The short guide to the language, `SPEC.md`, which the crate ships for the tools that print it.
pub const SPEC: &str = include_str!("../SPEC.md");

use datafusion::{common::Result, prelude::SessionContext};

pub use analysis::{analyze, analyze_module};
pub use parts::AnalyzedScript;
pub use pipeline::{
    lift, lift_with_modules, lift_with_mounts, sql, sql_with_modules, sql_with_mounts,
    sql_with_sources, ScriptError,
};

/// A new log of the events of the charts of a document, with the columns of
/// `avenger_chart::events`, which [`register_event_log`] registers in `ctx`.
pub fn register_events(ctx: &SessionContext) -> Result<avenger_streaming::EventLog> {
    let log = avenger_streaming::EventLog::new(avenger_chart::events::schema())?;
    register_event_log(ctx, &log)?;
    Ok(log)
}

/// Registers the table of `log` in `ctx` as [`analysis::EVENTS`] of the default catalog, in
/// place of a table of that path. The plan of a script that reads the events and that a catalog
/// of the session analyzes scans the table of the log, so a host that captures the events of the
/// charts appends them to the log, and the fronts of a chart graph read them from it. A host
/// that opens a new session for the same charts registers its log again, and keeps the events.
pub fn register_event_log(ctx: &SessionContext, log: &avenger_streaming::EventLog) -> Result<()> {
    use datafusion::{catalog::MemorySchemaProvider, common::plan_err};
    use std::sync::Arc;

    let [schema, table] = analysis::EVENTS;
    let default = ctx.state().config_options().catalog.default_catalog.clone();
    let Some(catalog) = ctx.catalog(&default) else {
        return plan_err!("the session has no catalog `{default}`");
    };
    let tables = match catalog.schema(schema) {
        Some(tables) => tables,
        None => {
            let tables = Arc::new(MemorySchemaProvider::new());
            catalog.register_schema(schema, tables.clone())?;
            tables
        }
    };
    tables.deregister_table(table)?;
    tables.register_table(table.to_string(), log.table())?;
    Ok(())
}

/// Registers in `ctx` what the plans of avenger-sql need to run: [`QueryPlanner`], which plans the
/// extension nodes of avenger, so `ctx` must have DataFusion's default query planner, the rule that
/// computes cheap shared inputs again in place of sharing them, the rule that narrows a shared
/// input to the columns that its readers read, DataFusion's pushdown of filters with the guard
/// that keeps a predicate that names no column above an extension node, the rule that joins the
/// scalar subqueries over the rows of a group of `GROUP ROWS`, the rule that groups by the
/// fields of a struct, such as a bin, the rule that computes running aggregates, such as a running
/// `SUM`, in one scan of each partition, the rule that plans an aggregate grouped by a lump
/// without joining the lump to its rows, the rule that merges the partitions of a plan without
/// tasks in a session of one partition, and `selected`, which reads a selection. Registering two
/// times adds the rules once.
pub fn register(ctx: &SessionContext) -> Result<()> {
    use avenger_datafusion_group_rows::LeafSubqueryJoins;
    use avenger_datafusion_shared::{GuardedPushDownFilter, InlineShared, PruneShared};
    use avenger_datafusion_transforms::{
        lump::LumpAggregateFusion, running::RunningAggregates, StructGroupSplit,
    };
    use avenger_streaming::chain::ChainPartitions;
    use datafusion::{
        common::plan_err,
        execution::SessionStateBuilder,
        optimizer::{AnalyzerRule, OptimizerRule},
        physical_optimizer::PhysicalOptimizerRule,
    };
    use std::sync::Arc;

    let state = ctx.state_ref();
    let mut state = state.write();
    let planner = format!("{:?}", state.query_planner());
    // DataFusion's default planner is not public, so only its name identifies it.
    if planner != "DefaultQueryPlanner" && planner != "QueryPlanner" {
        return plan_err!(
            "avenger-sql plans its extension nodes with a query planner of its own, but the session has the query planner {planner}"
        );
    }
    let mut rules = state.optimizers().to_vec();
    if let Some(at) = (rules.iter()).position(|rule| rule.name() == "push_down_filter") {
        // A predicate that names no column stays above an extension node, such as a shared input
        // or a recursion, whose result it would change.
        rules[at] = Arc::new(GuardedPushDownFilter::default());
    }
    if !rules.iter().any(|rule| rule.name() == InlineShared.name()) {
        // Before the rules that push filters and projections, which then reach an inlined input.
        rules.insert(0, Arc::new(InlineShared));
    }
    if !rules.iter().any(|rule| rule.name() == PruneShared.name()) {
        // After the pushdown of projections, which leaves the columns of each reader above its
        // reference, and before the next pass's pushdown, which carries the pruned columns into
        // the input.
        let Some(at) = (rules.iter()).position(|rule| rule.name() == "optimize_projections") else {
            return plan_err!("the session has no optimizer rule optimize_projections");
        };
        rules.insert(at + 1, Arc::new(PruneShared));
    }
    if !rules
        .iter()
        .any(|rule| rule.name() == StructGroupSplit.name())
    {
        // Early in each pass, so that the later rules merge and prune the projection that it adds
        // above an aggregate.
        let Some(at) = (rules.iter()).position(|rule| rule.name() == "simplify_expressions") else {
            return plan_err!("the session has no optimizer rule simplify_expressions");
        };
        rules.insert(at + 1, Arc::new(StructGroupSplit));
    }
    if !(rules.iter()).any(|rule| rule.name() == LeafSubqueryJoins.name()) {
        // Beside DataFusion's rule of correlated scalar subqueries, so that the later rules
        // decorrelate and push down through the joins.
        let Some(at) = (rules.iter()).position(|rule| rule.name() == "scalar_subquery_to_join")
        else {
            return plan_err!("the session has no optimizer rule scalar_subquery_to_join");
        };
        rules.insert(at + 1, Arc::new(LeafSubqueryJoins));
    }
    if !(rules.iter()).any(|rule| rule.name() == RunningAggregates.name()) {
        // Last, after the rules that fold and prune the window expressions of a plan.
        rules.push(Arc::new(RunningAggregates));
    }
    let mut analyzers = state.analyzer().rules.clone();
    if !(analyzers.iter()).any(|rule| rule.name() == LumpAggregateFusion.name()) {
        // After DataFusion's rules, which inline views and coerce the types of the plan.
        analyzers.push(Arc::new(LumpAggregateFusion));
    }
    let mut physical = state.physical_optimizers().to_vec();
    // ProjectionPushdown runs twice, including after limit pushdown.
    let rebind = lambda_projection::RebindLambdas;
    if !physical.iter().any(|rule| rule.name() == rebind.name()) {
        physical.push(Arc::new(rebind));
    }
    if !(physical.iter()).any(|rule| rule.name() == ChainPartitions.name()) {
        // Last, after the rules that add the merges of partitions. A session of one partition,
        // as that of a page, then merges them without tasks, which need a Tokio runtime.
        physical.push(Arc::new(ChainPartitions));
    }
    *state = SessionStateBuilder::new_from_existing(state.clone())
        .with_query_planner(Arc::new(QueryPlanner))
        .with_analyzer_rules(analyzers)
        .with_optimizer_rules(rules)
        .with_physical_optimizer_rules(physical)
        .build();
    library::array::lambda::register(&mut *state)?;
    // `selected`, which a read of a selection plans, and the rewrite that names a selection that
    // a run did not bind.
    if !state.scalar_functions().contains_key("selected") {
        avenger_selection_datafusion::register(&mut *state)?;
    }
    // The extension nodes of avenger-sql's plans, which travel in a plan that a host sends to
    // where it runs, such as a page.
    let hosts = avenger_chart_datafusion::codec::Hosts::of(state.config()).with(bake::host());
    state.config_mut().set_extension(Arc::new(hosts));
    Ok(())
}

/// The query planner of avenger's extension nodes: DataFusion's default planner, with the
/// extension planners of `impute`, of shared inputs, and of recursions. A session has one query
/// planner, so it plans every extension node of avenger.
///
/// Before DataFusion's planner, it chooses the branch of each `IF` of avenger-datafusion-if: it
/// plans and runs the selector of each outermost `IF` through itself, so a selector that holds an
/// `IF` chooses too, and puts the selected branch in the place of the `IF`. It chooses again until
/// the plan holds no `IF`, so an `IF` in a branch that is not selected never runs its selector.
/// The `IF`s of one name are copies of one `IF`, and its selector runs once.
#[derive(Debug)]
pub struct QueryPlanner;
mod guest_exec;

#[async_trait::async_trait]
impl datafusion::execution::context::QueryPlanner for QueryPlanner {
    async fn create_physical_plan(
        &self,
        plan: &datafusion::logical_expr::LogicalPlan,
        session: &dyn datafusion::catalog::Session,
    ) -> Result<std::sync::Arc<dyn datafusion::physical_plan::ExecutionPlan>> {
        use avenger_datafusion_group_rows::GroupRowsExtensionPlanner;
        use avenger_datafusion_recursive::RecursiveExtensionPlanner;
        use avenger_datafusion_shared::SharedExtensionPlanner;
        use avenger_datafusion_transforms::table_function::TableFunctionExtensionPlanner;
        use datafusion::physical_planner::{DefaultPhysicalPlanner, PhysicalPlanner};
        use std::sync::Arc;

        // Graph jobs and nested IF branches already own admission and
        // cancellation. Only the outer standalone plan needs a Direct wrapper.
        if session
            .config()
            .get_extension::<avenger_sql_external_functions::Budget>()
            .is_none()
            && avenger_sql_wasm_functions::contains_wasm(plan)?
        {
            return guest_exec::plan(self, plan, session).await;
        }
        let mut plan = plan.clone();
        loop {
            let ifs = avenger_datafusion_if::outermost(&plan)?;
            if ifs.is_empty() {
                break;
            }
            let mut chosen = std::collections::HashMap::new();
            for node in ifs {
                if chosen.contains_key(&node.name) {
                    continue;
                }
                let selector = self.create_physical_plan(&node.selector, session).await?;
                let branches = node.branches.len();
                let index =
                    avenger_datafusion_if::select(selector, session.task_ctx(), branches).await?;
                chosen.insert(node.name, index);
            }
            plan = avenger_datafusion_if::choose(plan, &chosen)?;
        }
        let plan = avenger_sql_js_functions::bind(plan, session.config())?;
        let plan = avenger_sql_wasm_functions::bind(plan, session.config())?;
        DefaultPhysicalPlanner::with_extension_planners(vec![
            Arc::new(TableFunctionExtensionPlanner),
            Arc::new(SharedExtensionPlanner::default()),
            Arc::new(RecursiveExtensionPlanner),
            Arc::new(GroupRowsExtensionPlanner),
        ])
        .create_physical_plan(&plan, session)
        .await
    }
}
