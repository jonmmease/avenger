//! A node that reads at most the rows of one batch, from its inputs and from the tables in memory
//! that it scans, computes with one partition. The other nodes compute with the partitions of the
//! session, and so does a node that scans a table that is not in memory. A node that computes
//! with one partition for its few rows also plans without the rules of the physical optimizer
//! that the session of small plans skips.

mod common;

use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};

use avenger_query_graph::{QueryGraph, SourceOptions};
use common::{context, flights, inputs, plan, rows, store, uncut, ROWS};
use datafusion::{
    arrow::datatypes::SchemaRef,
    catalog::{Session, TableProvider},
    common::{config::ConfigOptions, Result, ScalarValue},
    datasource::MemTable,
    execution::session_state::SessionStateBuilder,
    logical_expr::{Expr, LogicalPlan, TableType},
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

/// A rule of the physical optimizer with the name of a rule that the session of small plans
/// skips, which counts the plans that it gets.
#[derive(Debug, Default)]
struct Skipped(AtomicUsize);

impl PhysicalOptimizerRule for Skipped {
    fn optimize(
        &self,
        plan: Arc<dyn ExecutionPlan>,
        _config: &ConfigOptions,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(plan)
    }

    fn name(&self) -> &str {
        "LimitPushdown"
    }

    fn schema_check(&self) -> bool {
        true
    }
}

/// A table whose rows are not in memory, as far as its type tells: the rows of `flights`.
#[derive(Debug)]
struct Stored(MemTable);

#[async_trait::async_trait]
impl TableProvider for Stored {
    fn schema(&self) -> SchemaRef {
        self.0.schema()
    }

    fn table_type(&self) -> TableType {
        TableType::Base
    }

    async fn scan(
        &self,
        state: &dyn Session,
        projection: Option<&Vec<usize>>,
        filters: &[Expr],
        limit: Option<usize>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        self.0.scan(state, projection, filters, limit).await
    }
}

/// A graph of `sql` in a session of two partitions whose batches have `batch` rows, with the
/// partitions that plan each of its nodes.
struct Planned {
    ctx: SessionContext,
    seen: Arc<Seen>,
    skipped: Arc<Skipped>,
    plan: LogicalPlan,
    graph: QueryGraph,
}

impl Planned {
    /// The graph of `sql`, whose scans of `flights` are nodes when `materialize`. The table
    /// `stored` has the rows of `flights`, and isn't a table in memory.
    async fn new(sql: &str, batch: usize, materialize: bool) -> Self {
        let ctx = context();
        let flights = flights();
        let table = MemTable::try_new(flights.schema(), vec![vec![flights]]).unwrap();
        ctx.register_table("stored", Arc::new(Stored(table)))
            .unwrap();
        assert_eq!(ctx.copied_config().target_partitions(), PARTITIONS);
        let seen = Arc::new(Seen::default());
        let skipped = Arc::new(Skipped::default());
        let mut state = SessionStateBuilder::new_from_existing(ctx.state())
            .with_physical_optimizer_rule(seen.clone())
            .with_physical_optimizer_rule(skipped.clone())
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
            skipped,
            plan,
            graph,
        }
    }

    /// Runs the graph for the year `year`, and checks its rows against the plan run uncut. The
    /// partitions that planned the nodes of the run, in ascending order.
    async fn partitions(&self, year: i64) -> Vec<usize> {
        self.planned(year).await.0
    }

    /// [`partitions`](Self::partitions), with the number of the nodes of the run that planned
    /// with the rule that the session of small plans skips.
    async fn planned(&self, year: i64) -> (Vec<usize>, usize) {
        let values = inputs(&[("year", ScalarValue::from(year))], &[]);
        let run = self.graph.run(&values).await.unwrap();
        let mut seen = std::mem::take(&mut *self.seen.0.lock().unwrap());
        let skipped = self.skipped.0.load(Ordering::SeqCst);
        assert_eq!(
            rows(&run.batches[0]),
            uncut(&self.ctx, &self.plan, &values).await
        );
        // The plan run uncut is planned too, after the nodes.
        self.seen.0.lock().unwrap().clear();
        assert!(self.graph.fallbacks().is_empty());
        seen.sort();
        (seen, skipped)
    }
}

const COUNTS: &str = "SELECT carrier, count(*) AS n FROM flights WHERE year = $year \
                      GROUP BY carrier ORDER BY carrier";

/// The scan reads the rows of the table in memory, and the node above the scan reads the rows
/// of the scan. With batches of that many rows each computes with one partition, and with
/// batches of one row less each computes with the partitions of the session. Both reuse their
/// physical plans and plan once.
#[tokio::test]
async fn a_node_over_at_most_the_rows_of_a_batch_plans_with_one_partition() {
    let at_most = Planned::new(COUNTS, ROWS, true).await;
    assert_eq!(at_most.partitions(2022).await, [1, 1]);
    // The scan is a hit, and the node above it computes for the new year with its plan.
    assert!(at_most.partitions(2023).await.is_empty());

    let more = Planned::new(COUNTS, ROWS - 1, true).await;
    assert_eq!(more.partitions(2022).await, [PARTITIONS, PARTITIONS]);
    // The scan is a hit, and the node above it reuses its multi-partition physical plan.
    assert!(more.partitions(2023).await.is_empty());
}

/// A node that scans a table in memory counts the rows of the table, as it counts the rows of
/// its inputs.
#[tokio::test]
async fn a_node_that_scans_a_table_in_memory_counts_the_rows_of_the_table() {
    let at_most = Planned::new(COUNTS, ROWS, false).await;
    assert_eq!(at_most.partitions(2022).await, [1]);
    assert!(at_most.partitions(2023).await.is_empty());

    let more = Planned::new(COUNTS, ROWS - 1, false).await;
    assert_eq!(more.partitions(2022).await, [PARTITIONS]);
    assert!(more.partitions(2023).await.is_empty());
}

/// A node that scans a table that is not in memory computes with the partitions of the
/// session, whatever the rows of the table, also when it scans a table in memory too.
#[tokio::test]
async fn a_node_that_scans_another_table_plans_with_the_partitions_of_the_session() {
    let stored = COUNTS.replace("flights", "stored");
    let graph = Planned::new(&stored, 8192, false).await;
    assert_eq!(graph.partitions(2022).await, [PARTITIONS]);
    assert_eq!(graph.partitions(2023).await, [PARTITIONS]);

    let both = "SELECT carrier, count(*) AS n FROM flights WHERE year = $year \
                AND carrier IN (SELECT carrier FROM stored WHERE year = $year) \
                GROUP BY carrier ORDER BY carrier";
    let graph = Planned::new(both, 8192, false).await;
    assert_eq!(graph.partitions(2022).await, [PARTITIONS]);
}

/// A node that reads at most the rows of a batch plans without a rule that the session of small
/// plans skips, and a node that reads more rows plans with it. The rule is one of the session's
/// own with the name of a skipped rule, so the test doesn't depend on the plans of DataFusion.
#[tokio::test]
async fn a_node_over_at_most_the_rows_of_a_batch_plans_without_the_skipped_rules() {
    let at_most = Planned::new(COUNTS, ROWS, true).await;
    assert_eq!(at_most.planned(2022).await, (vec![1, 1], 0));

    let more = Planned::new(COUNTS, ROWS - 1, true).await;
    assert_eq!(more.planned(2022).await.1, 2);
}

/// A node that reads no input and scans no table computes with one partition.
#[tokio::test]
async fn a_node_without_inputs_plans_with_one_partition() {
    let graph = Planned::new("SELECT $year + 1 AS next", 8192, false).await;
    assert_eq!(graph.partitions(2022).await, [1]);
}
