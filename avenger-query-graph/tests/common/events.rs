//! Helpers of the tests of the events: the sessions of pointer events and the log of
//! avenger-streaming's tests, the plan of a query over the log as the table `events`, and the
//! batch plan's rows over every event so far.

use std::{collections::BTreeMap, sync::Arc};

use avenger_query_graph::{chart_graph::ChartGraph, ResultStore};
use avenger_sql::{
    analysis::{analyze, Options},
    catalog::MemoryCatalog,
    library::Library,
};
use avenger_streaming::EventLog;
use datafusion::{
    catalog::TableProvider,
    common::ParamValues,
    logical_expr::LogicalPlan,
    prelude::{SessionConfig, SessionContext},
};

use super::rows;

/// The helpers of avenger-streaming's tests, whose sessions of pointer events the tests of the
/// graph push. The file keeps the format of its own crate.
#[rustfmt::skip]
#[path = "../../../avenger-streaming/tests/common/mod.rs"]
mod streaming;

/// A session of one partition, in which the batch plan of a query runs.
#[allow(unused_imports)]
pub use streaming::context as reference;
// Each test binary reads some of the helpers, and not the others.
#[allow(unused_imports)]
pub use streaming::{batches, events_schema, log, session, Random};

/// A session of two partitions, with the functions of avenger-sql, in which a graph runs.
pub fn context() -> SessionContext {
    let ctx = SessionContext::new_with_config(SessionConfig::new().with_target_partitions(2));
    avenger_sql::register(&ctx).unwrap();
    ctx
}

/// The plan of `query` over `log` as `events`, and over `tables` by their names.
pub fn plan_over(
    query: &str,
    log: &EventLog,
    tables: &[(&str, Arc<dyn TableProvider>)],
) -> LogicalPlan {
    let mut catalog = MemoryCatalog::new().with_table(&["events"], log.table());
    for (name, table) in tables {
        catalog = catalog.with_table(&[name], table.clone());
    }
    let parse = avenger_sql_syntax::parse(query);
    assert!(parse.ok(), "{query}: {:?}", parse.diagnostics());
    let analysis = analyze(
        &parse.syntax(),
        &catalog,
        &Library::new(),
        &Options::default(),
    );
    assert!(
        analysis.diagnostics.is_empty(),
        "{query}: {:?}",
        analysis.diagnostics
    );
    analysis.plan.expect("a plan")
}

/// The plan of `query` over `log` as `events`.
pub fn plan(query: &str, log: &EventLog) -> LogicalPlan {
    plan_over(query, log, &[])
}

/// The batch plan's rows of `plan` over the log's events so far, with `params`.
pub async fn batch_rows(plan: &LogicalPlan, params: Option<ParamValues>) -> Vec<String> {
    let plan = match params {
        Some(params) => plan.clone().with_param_values(params).unwrap(),
        None => plan.clone(),
    };
    let frame = reference().execute_logical_plan(plan).await.unwrap();
    rows(&frame.collect().await.unwrap())
}

/// The live graph of the charts `plans` over `log`, on `store`, in `ctx`.
pub fn charts(
    ctx: &SessionContext,
    store: &ResultStore,
    log: &EventLog,
    plans: Vec<LogicalPlan>,
) -> ChartGraph {
    let none = ParamValues::List(Vec::new());
    ChartGraph::new(store, &ctx.state(), plans, none, Vec::new(), Some(log)).unwrap()
}

/// The rows of each chart of `graph`, for no clause and the first values of its variables.
pub async fn chart_rows(graph: &ChartGraph) -> Vec<Vec<String>> {
    let run = graph.run(&BTreeMap::new(), &BTreeMap::new(), None).await;
    run.unwrap().iter().map(|batches| rows(batches)).collect()
}
