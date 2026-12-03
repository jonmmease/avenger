//! A node that scans no table of its own, and whose inputs have together at most the rows of one
//! batch, computes with one partition. The other nodes compute with the partitions of the
//! session.

mod common;

use std::sync::{Arc, Mutex};

use avenger_query_graph::{QueryGraph, SourceOptions};
use common::{context, inputs, plan, rows, store, uncut, ROWS};
use datafusion::{
    common::{config::ConfigOptions, Result, ScalarValue},
    execution::session_state::SessionStateBuilder,
    logical_expr::LogicalPlan,
    physical_optimizer::PhysicalOptimizerRule,
    physical_plan::ExecutionPlan,
    prelude::SessionContext,
};

/// The partitions of the session of the tests.
const PARTITIONS: usize = 2;

/// A rule of the physical optimizer that records the partitions of the session that plans each
/// physical plan.
#[derive(Debug, Default)]
struct Seen(Mutex<Vec<usize>>);

impl PhysicalOptimizerRule for Seen {
    fn optimize(
        &self,
        plan: Arc<dyn ExecutionPlan>,
        config: &ConfigOptions,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        (self.0.lock().unwrap()).push(config.execution.target_partitions);
        Ok(plan)
    }

    fn name(&self) -> &str {
        "seen"
    }

    fn schema_check(&self) -> bool {
        true
    }
}

/// A graph of `sql` in a session of two partitions whose batches have `batch` rows, with the
/// partitions that plan each of its nodes.
struct Planned {
    ctx: SessionContext,
    seen: Arc<Seen>,
    plan: LogicalPlan,
    graph: QueryGraph,
}

impl Planned {
    /// The graph of `sql`, whose scans of `flights` are nodes when `materialize`.
    async fn new(sql: &str, batch: usize, materialize: bool) -> Self {
        let ctx = context();
        assert_eq!(ctx.copied_config().target_partitions(), PARTITIONS);
        let seen = Arc::new(Seen::default());
        let mut state = SessionStateBuilder::new_from_existing(ctx.state())
            .with_physical_optimizer_rule(seen.clone())
            .build();
        (state.config_mut().options_mut())
            .set("datafusion.execution.batch_size", &batch.to_string())
            .unwrap();
        let ctx = SessionContext::new_with_state(state);
        let store = store();
        let options = SourceOptions {
            materialize,
            ttl: None,
        };
        store.set_source_options("flights", options);
        let plan = plan(&ctx, sql).await;
        let graph = store.compile(&ctx.state(), vec![plan.clone()]).unwrap();
        Self {
            ctx,
            seen,
            plan,
            graph,
        }
    }

    /// Runs the graph for the year `year`, and checks its rows against the plan run uncut. The
    /// partitions that planned the nodes of the run, in ascending order.
    async fn partitions(&self, year: i64) -> Vec<usize> {
        let values = inputs(&[("year", ScalarValue::from(year))], &[]);
        let run = self.graph.run(&values).await.unwrap();
        let mut seen = std::mem::take(&mut *self.seen.0.lock().unwrap());
        assert_eq!(
            rows(&run.batches[0]),
            uncut(&self.ctx, &self.plan, &values).await
        );
        // The plan run uncut is planned too, after the nodes.
        self.seen.0.lock().unwrap().clear();
        assert!(self.graph.fallbacks().is_empty());
        seen.sort();
        seen
    }
}

const COUNTS: &str = "SELECT carrier, count(*) AS n FROM flights WHERE year = $year \
                      GROUP BY carrier ORDER BY carrier";

/// The node above the scan reads the rows of the table. With batches of that many rows it
/// computes with one partition, and with batches of one row less it computes with the
/// partitions of the session, as the scan does.
#[tokio::test]
async fn a_node_over_at_most_the_rows_of_a_batch_plans_with_one_partition() {
    let at_most = Planned::new(COUNTS, ROWS, true).await;
    assert_eq!(at_most.partitions(2022).await, [1, PARTITIONS]);
    // The scan is a hit, and the node above it computes for the new year.
    assert_eq!(at_most.partitions(2023).await, [1]);

    let more = Planned::new(COUNTS, ROWS - 1, true).await;
    assert_eq!(more.partitions(2022).await, [PARTITIONS, PARTITIONS]);
    assert_eq!(more.partitions(2023).await, [PARTITIONS]);
}

/// A node that scans a table of its own computes with the partitions of the session, whatever
/// the rows of the table.
#[tokio::test]
async fn a_node_that_scans_a_table_plans_with_the_partitions_of_the_session() {
    let graph = Planned::new(COUNTS, 8192, false).await;
    assert_eq!(graph.partitions(2022).await, [PARTITIONS]);
    assert_eq!(graph.partitions(2023).await, [PARTITIONS]);
}

/// A node that reads no input and scans no table computes with one partition.
#[tokio::test]
async fn a_node_without_inputs_plans_with_one_partition() {
    let graph = Planned::new("SELECT $year + 1 AS next", 8192, false).await;
    assert_eq!(graph.partitions(2022).await, [1]);
}
