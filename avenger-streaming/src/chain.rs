//! The merge of the partitions of a plan in a session of one partition: one partition after
//! another, without tasks.
//!
//! DataFusion merges the partitions of a plan with `CoalescePartitionsExec`, which reads each
//! partition in a task of its own, and a task needs a Tokio runtime. A `UNION ALL` has a
//! partition for each of its branches, whatever the count of the session, so a plan with one
//! merges partitions in a session of one partition too. Such a session gains nothing from the
//! tasks, and where there is no runtime, as in a page, the merge panics.
//!
//! [`ChainPartitions`] is the rule of the physical optimizer that replaces each merge of a plan
//! with a [`ChainExec`] when the session has one partition. A session with more partitions keeps
//! DataFusion's merge, which reads the partitions at the same time.

use std::{fmt, sync::Arc};

use datafusion::{
    common::{
        Result,
        config::ConfigOptions,
        internal_err,
        tree_node::{Transformed, TreeNode, TreeNodeRecursion},
    },
    execution::{SendableRecordBatchStream, TaskContext},
    physical_expr::PhysicalExpr,
    physical_optimizer::PhysicalOptimizerRule,
    physical_plan::{
        DisplayAs, DisplayFormatType, ExecutionPlan, ExecutionPlanProperties, Partitioning,
        PlanProperties, coalesce_partitions::CoalescePartitionsExec,
        stream::RecordBatchStreamAdapter,
    },
};
use futures::{StreamExt, TryStreamExt};

/// The rows of the partitions of its input as one partition: the rows of the first partition,
/// then those of the second, and so on, up to `fetch` rows. It starts a partition when a reader
/// asks for the first of its rows, and it starts no task.
#[derive(Debug)]
pub struct ChainExec {
    input: Arc<dyn ExecutionPlan>,
    fetch: Option<usize>,
    properties: Arc<PlanProperties>,
}

impl ChainExec {
    /// The chain of the partitions of `input`, which gives at most `fetch` rows.
    pub fn new(input: Arc<dyn ExecutionPlan>, fetch: Option<usize>) -> Self {
        // The rows of one partition after those of another keep no order and no constant of a
        // partition.
        let mut equivalences = input.equivalence_properties().clone();
        equivalences.clear_orderings();
        equivalences.clear_per_partition_constants();
        let properties = PlanProperties::new(
            equivalences,
            Partitioning::UnknownPartitioning(1),
            input.pipeline_behavior(),
            input.boundedness(),
        )
        .with_evaluation_type(input.properties().evaluation_type)
        .with_scheduling_type(input.properties().scheduling_type);
        Self {
            input,
            fetch,
            properties: Arc::new(properties),
        }
    }

    /// The plan whose partitions the chain reads.
    pub fn input(&self) -> &Arc<dyn ExecutionPlan> {
        &self.input
    }
}

impl DisplayAs for ChainExec {
    fn fmt_as(&self, _t: DisplayFormatType, f: &mut fmt::Formatter) -> fmt::Result {
        match self.fetch {
            Some(fetch) => write!(f, "ChainExec: fetch={fetch}"),
            None => write!(f, "ChainExec"),
        }
    }
}

impl ExecutionPlan for ChainExec {
    fn name(&self) -> &str {
        "ChainExec"
    }

    fn properties(&self) -> &Arc<PlanProperties> {
        &self.properties
    }

    fn children(&self) -> Vec<&Arc<dyn ExecutionPlan>> {
        vec![&self.input]
    }

    fn apply_expressions(
        &self,
        _f: &mut dyn FnMut(&Arc<dyn PhysicalExpr>) -> Result<TreeNodeRecursion>,
    ) -> Result<TreeNodeRecursion> {
        Ok(TreeNodeRecursion::Continue)
    }

    fn with_new_children(
        self: Arc<Self>,
        mut children: Vec<Arc<dyn ExecutionPlan>>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        match children.len() {
            1 => Ok(Arc::new(Self::new(children.swap_remove(0), self.fetch))),
            count => internal_err!("ChainExec has one input, and it got {count}"),
        }
    }

    fn execute(
        &self,
        partition: usize,
        context: Arc<TaskContext>,
    ) -> Result<SendableRecordBatchStream> {
        if partition != 0 {
            return internal_err!(
                "ChainExec has one partition, and it has no partition {partition}"
            );
        }
        let input = Arc::clone(&self.input);
        let count = input.output_partitioning().partition_count();
        let rows = futures::stream::iter(0..count)
            .map(move |partition| input.execute(partition, Arc::clone(&context)))
            .try_flatten()
            .boxed();
        // The rows that the chain still gives. With none left, it reads no other batch.
        let left = self.fetch.unwrap_or(usize::MAX);
        let rows = futures::stream::unfold((rows, left), |(mut rows, left)| async move {
            if left == 0 {
                return None;
            }
            match rows.next().await? {
                Ok(batch) if batch.num_rows() > left => Some((Ok(batch.slice(0, left)), (rows, 0))),
                Ok(batch) => {
                    let left = left - batch.num_rows();
                    Some((Ok(batch), (rows, left)))
                }
                Err(error) => Some((Err(error), (rows, 0))),
            }
        });
        Ok(Box::pin(RecordBatchStreamAdapter::new(
            self.input.schema(),
            rows,
        )))
    }

    fn fetch(&self) -> Option<usize> {
        self.fetch
    }
}

/// The rule of the physical optimizer that merges the partitions of a plan without tasks, in a
/// session of one partition: a [`ChainExec`] takes the place of each `CoalescePartitionsExec`,
/// and a plan that ends with several partitions, which a run would merge with one, ends with a
/// [`ChainExec`]. It is the last rule of a session, since the rules before it add the merges.
#[derive(Debug, Default)]
pub struct ChainPartitions;

impl PhysicalOptimizerRule for ChainPartitions {
    fn optimize(
        &self,
        plan: Arc<dyn ExecutionPlan>,
        config: &ConfigOptions,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        if config.execution.target_partitions != 1 {
            return Ok(plan);
        }
        let plan = plan
            .transform_up(|plan| {
                Ok(match plan.downcast_ref::<CoalescePartitionsExec>() {
                    Some(merge) => {
                        let chain = ChainExec::new(Arc::clone(merge.input()), merge.fetch());
                        Transformed::yes(Arc::new(chain) as Arc<dyn ExecutionPlan>)
                    }
                    None => Transformed::no(plan),
                })
            })?
            .data;
        Ok(match plan.output_partitioning().partition_count() {
            0 | 1 => plan,
            _ => Arc::new(ChainExec::new(plan, None)),
        })
    }

    fn name(&self) -> &str {
        "avenger_chain_partitions"
    }

    fn schema_check(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use datafusion::{
        arrow::{
            array::{Int64Array, RecordBatch},
            datatypes::{DataType, Field, Schema},
        },
        datasource::MemTable,
        execution::SessionStateBuilder,
        functions_aggregate::expr_fn::sum,
        functions_window::expr_fn::row_number,
        logical_expr::{ExprFunctionExt, JoinType},
        physical_plan::displayable,
        prelude::{DataFrame, SessionConfig, SessionContext, col, lit},
    };
    use futures::executor::block_on;

    use super::*;

    /// A session of `partitions` partitions with the rule, and the table `t` of the rows 1, 2,
    /// and 3 in two batches.
    fn session(partitions: usize) -> SessionContext {
        let state = SessionStateBuilder::new()
            .with_config(SessionConfig::new().with_target_partitions(partitions))
            .with_default_features()
            .with_physical_optimizer_rule(Arc::new(ChainPartitions))
            .build();
        let ctx = SessionContext::new_with_state(state);
        let schema = Arc::new(Schema::new(vec![Field::new("n", DataType::Int64, false)]));
        let batch = |values: Vec<i64>| {
            RecordBatch::try_new(schema.clone(), vec![Arc::new(Int64Array::from(values))])
                .expect("a batch")
        };
        let rows = vec![vec![batch(vec![1, 2]), batch(vec![3])]];
        let table = MemTable::try_new(schema.clone(), rows).expect("a table");
        ctx.register_table("t", Arc::new(table)).expect("a name");
        ctx
    }

    /// The rows of `t`, and then its rows with 10 more in each.
    async fn union(ctx: &SessionContext) -> DataFrame {
        let rows = ctx.table("t").await.expect("the table");
        let more = (rows
            .clone()
            .select(vec![(col("n") + lit(10i64)).alias("n")]))
        .expect("rows");
        rows.union(more).expect("a union")
    }

    /// The physical plan of `frame`, and the values of its first column, from a run outside of
    /// a Tokio runtime, where a task panics.
    async fn run(frame: DataFrame) -> (String, Vec<i64>) {
        let physical = frame.clone().create_physical_plan().await.expect("a plan");
        let plan = displayable(physical.as_ref()).indent(false).to_string();
        let batches = frame.collect().await.expect("rows");
        let values = (batches.iter())
            .flat_map(|batch| {
                let column = batch.column(0).as_any().downcast_ref::<Int64Array>();
                column.expect("a column of INT64").values().to_vec()
            })
            .collect();
        (plan, values)
    }

    #[test]
    fn a_union_at_the_root_runs_branch_after_branch_without_tasks() {
        let (plan, values) = block_on(async { run(union(&session(1)).await).await });
        assert!(plan.starts_with("ChainExec\n"), "{plan}");
        assert!(!plan.contains("CoalescePartitionsExec"), "{plan}");
        assert_eq!(values, [1, 2, 3, 11, 12, 13]);
    }

    #[test]
    fn a_union_under_an_aggregate_runs_without_tasks() {
        let (plan, values) = block_on(async {
            let rows = union(&session(1)).await;
            run(rows.aggregate(vec![], vec![sum(col("n"))]).expect("a sum")).await
        });
        assert!(plan.contains("ChainExec"), "{plan}");
        assert!(!plan.contains("CoalescePartitionsExec"), "{plan}");
        assert_eq!(values, [42]);
    }

    #[test]
    fn a_limit_over_a_union_stops_at_its_count() {
        let (plan, values) = block_on(async {
            let rows = union(&session(1)).await;
            run(rows.limit(0, Some(4)).expect("a limit")).await
        });
        assert!(!plan.contains("CoalescePartitionsExec"), "{plan}");
        assert_eq!(values, [1, 2, 3, 11]);
    }

    #[test]
    fn a_window_over_a_union_runs_without_tasks() {
        let (plan, values) = block_on(async {
            let rows = union(&session(1)).await;
            let number = row_number()
                .partition_by(vec![col("n") % lit(2i64)])
                .order_by(vec![col("n").sort(true, false)])
                .build()
                .expect("a window");
            let numbered = rows.window(vec![number.alias("i")]).expect("a window");
            let sorted = numbered.sort(vec![col("n").sort(true, false)]);
            run(sorted.expect("a sort")).await
        });
        assert!(!plan.contains("RepartitionExec"), "{plan}");
        assert_eq!(values, [1, 2, 3, 11, 12, 13]);
    }

    #[test]
    fn a_join_with_a_union_runs_without_tasks() {
        let (plan, values) = block_on(async {
            let ctx = session(1);
            let rows = ctx.table("t").await.expect("the table");
            let both = union(&ctx).await.select(vec![col("n").alias("m")]);
            let joined = rows.join(both.expect("rows"), JoinType::Inner, &["n"], &["m"], None);
            let sorted = joined
                .expect("a join")
                .sort(vec![col("n").sort(true, false)]);
            run(sorted.expect("a sort")).await
        });
        assert!(!plan.contains("RepartitionExec"), "{plan}");
        assert_eq!(values, [1, 2, 3]);
    }

    #[test]
    fn a_session_of_more_partitions_keeps_the_merge_of_datafusion() {
        let plan = block_on(async {
            let rows = union(&session(4)).await;
            let sum = rows.aggregate(vec![], vec![sum(col("n"))]).expect("a sum");
            let physical = sum.create_physical_plan().await.expect("a plan");
            displayable(physical.as_ref()).indent(false).to_string()
        });
        assert!(plan.contains("CoalescePartitionsExec"), "{plan}");
        assert!(!plan.contains("ChainExec"), "{plan}");
    }
}
