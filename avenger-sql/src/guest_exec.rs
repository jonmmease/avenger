//! A direct DataFrame has no graph coordinator. Keep its operation alive
//! through physical execution, including selectors in nested IF plans.
use avenger_sql_external_functions::Budget;
use avenger_sql_wasm_functions::Scope;

#[derive(Debug)]
struct Operation {
    wasm: Option<Scope>,
    budget: Arc<Budget>,
}

use datafusion::{
    catalog::Session,
    common::{exec_err, tree_node::TreeNodeRecursion, Result},
    execution::{
        context::{QueryPlanner, SessionState},
        SendableRecordBatchStream, TaskContext,
    },
    logical_expr::LogicalPlan,
    physical_expr::PhysicalExpr,
    physical_plan::{
        execution_plan::ReplaceChildrenOptions, stream::RecordBatchStreamAdapter, DisplayAs,
        DisplayFormatType, ExecutionPlan, PlanProperties,
    },
};
use futures::StreamExt;
use std::{fmt, sync::Arc};

pub async fn plan(
    planner: &super::QueryPlanner,
    plan: &LogicalPlan,
    session: &dyn Session,
) -> Result<Arc<dyn ExecutionPlan>> {
    let Some(state) = session.as_any().downcast_ref::<SessionState>() else {
        return exec_err!("Guest execution needs an Avenger session");
    };
    let mut state = state.clone();
    let js = avenger_sql_js_functions::contains_js(plan)?;
    let wasm = avenger_sql_wasm_functions::contains_wasm(plan)?;
    let registration = wasm.then(|| Scope::start(state.config())).transpose()?;
    if let Some(owner) = &registration {
        owner.install(state.config_mut());
    } else {
        state
            .config_mut()
            .set_extension(Arc::new(Budget::default()));
    }
    let scope = Arc::new(Operation {
        wasm: registration,
        budget: state.config().get_extension::<Budget>().unwrap(),
    });
    if js
        && state
            .config()
            .get_extension::<avenger_sql_js_functions::Operation>()
            .is_none()
    {
        if let Some(operation) = avenger_sql_js_functions::Operation::start(state.config()) {
            state.config_mut().set_extension(operation);
        }
    }
    let plan = plan.clone();
    #[cfg(not(target_arch = "wasm32"))]
    let input = {
        let _ = planner;
        let slot = avenger_sql_external_functions::admit(js, wasm).await;
        tokio::task::spawn_blocking(move || {
            let _slot = slot;
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?
                .block_on(super::QueryPlanner.create_physical_plan(&plan, &state))
        })
        .await
        .map_err(|e| datafusion::common::DataFusionError::External(Box::new(e)))??
    };
    #[cfg(target_arch = "wasm32")]
    let input = planner.create_physical_plan(&plan, &state).await?;
    #[cfg(not(target_arch = "wasm32"))]
    let input = {
        use datafusion::physical_plan::{
            coalesce_partitions::CoalescePartitionsExec, ExecutionPlanProperties,
        };
        // One consumer owns the whole operation. Repartition tasks must run
        // together on its executor rather than block each other on permits.
        if input.output_partitioning().partition_count() != 1 {
            Arc::new(CoalescePartitionsExec::new(input)) as Arc<dyn ExecutionPlan>
        } else {
            input
        }
    };
    Ok(Arc::new(Direct { input, scope, js }))
}

#[derive(Debug)]
struct Direct {
    input: Arc<dyn ExecutionPlan>,
    scope: Arc<Operation>,
    js: bool,
}
struct Running(Arc<Operation>, bool);
impl Drop for Running {
    fn drop(&mut self) {
        if !self.1 {
            if let Some(owner) = &self.0.wasm {
                owner.cancel();
                return;
            }
            self.0
                .budget
                .cancelled
                .store(true, std::sync::atomic::Ordering::Release)
        }
    }
}
impl DisplayAs for Direct {
    fn fmt_as(&self, _: DisplayFormatType, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "GuestQuery")
    }
}
impl ExecutionPlan for Direct {
    fn name(&self) -> &str {
        "GuestQuery"
    }
    fn properties(&self) -> &Arc<PlanProperties> {
        self.input.properties()
    }
    fn children(&self) -> Vec<&Arc<dyn ExecutionPlan>> {
        vec![&self.input]
    }
    #[cfg(not(target_arch = "wasm32"))]
    fn input_distribution_requirements(
        &self,
    ) -> datafusion::physical_plan::InputDistributionRequirements {
        use datafusion::physical_plan::{Distribution, InputDistributionRequirements};
        InputDistributionRequirements::new(vec![Distribution::SinglePartition])
    }
    fn apply_expressions(
        &self,
        _: &mut dyn FnMut(&Arc<dyn PhysicalExpr>) -> Result<TreeNodeRecursion>,
    ) -> Result<TreeNodeRecursion> {
        Ok(TreeNodeRecursion::Continue)
    }
    fn with_new_children(
        self: Arc<Self>,
        children: Vec<Arc<dyn ExecutionPlan>>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        self.replace(children)
    }
    fn replace_children(
        self: Arc<Self>,
        children: Vec<Arc<dyn ExecutionPlan>>,
        _: ReplaceChildrenOptions,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        self.replace(children)
    }
    fn execute(
        &self,
        partition: usize,
        context: Arc<TaskContext>,
    ) -> Result<SendableRecordBatchStream> {
        let input = self.input.clone();
        #[cfg(not(target_arch = "wasm32"))]
        let mut stream = {
            let mut result =
                datafusion::physical_plan::stream::RecordBatchReceiverStreamBuilder::new(
                    self.schema(),
                    2,
                );
            let tx = result.tx();
            let js = self.js;
            let wasm = self.scope.wasm.is_some();
            result.spawn(async move {
                let slot = avenger_sql_external_functions::admit(js, wasm).await;
                tokio::task::spawn_blocking(move || {
                    let _slot = slot;
                    tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()?
                        .block_on(async move {
                            let mut batches = input.execute(partition, context)?;
                            while let Some(batch) = batches.next().await {
                                let failed = batch.is_err();
                                if tx.send(batch).await.is_err() || failed {
                                    break;
                                }
                            }
                            Ok(())
                        })
                })
                .await
                .map_err(|e| datafusion::common::DataFusionError::External(Box::new(e)))?
            });
            result.build()
        };
        #[cfg(target_arch = "wasm32")]
        let mut stream = input.execute(partition, context)?;
        let mut running = Running(self.scope.clone(), false);
        let guarded = futures::stream::poll_fn(move |cx| {
            let poll = stream.poll_next_unpin(cx);
            if matches!(poll, std::task::Poll::Ready(None)) {
                running.1 = true
            }
            let _guard = &running;
            poll
        });
        Ok(Box::pin(RecordBatchStreamAdapter::new(
            self.schema(),
            guarded,
        )))
    }
}

impl Direct {
    fn replace(
        self: Arc<Self>,
        mut children: Vec<Arc<dyn ExecutionPlan>>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        if children.len() != 1 {
            return exec_err!("WasmQuery requires one child");
        }
        Ok(Arc::new(Self {
            input: children.remove(0),
            scope: self.scope.clone(),
            js: self.js,
        }))
    }
}
