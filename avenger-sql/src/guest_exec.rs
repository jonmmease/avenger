//! A direct DataFrame has no graph coordinator. Keep its operation alive
//! through physical execution, including selectors in nested IF plans.
use avenger_wasm::Scope;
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
        return exec_err!("Wasm execution needs an Avenger session");
    };
    let mut state = state.clone();
    let scope = Arc::new(Scope::start(state.config())?);
    scope.install(state.config_mut());
    let plan = plan.clone();
    #[cfg(not(target_arch = "wasm32"))]
    let input = {
        let _ = planner;
        tokio::task::spawn_blocking(move || {
            tokio::runtime::Handle::current()
                .block_on(super::QueryPlanner.create_physical_plan(&plan, &state))
        })
        .await
        .map_err(|e| datafusion::common::DataFusionError::External(Box::new(e)))??
    };
    #[cfg(target_arch = "wasm32")]
    let input = planner.create_physical_plan(&plan, &state).await?;
    Ok(Arc::new(Direct { input, scope }))
}

#[derive(Debug)]
struct Direct {
    input: Arc<dyn ExecutionPlan>,
    scope: Arc<Scope>,
}
struct Running(Arc<Scope>, bool);
impl Drop for Running {
    fn drop(&mut self) {
        if !self.1 {
            self.0.cancel()
        }
    }
}
impl DisplayAs for Direct {
    fn fmt_as(&self, _: DisplayFormatType, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "WasmQuery")
    }
}
impl ExecutionPlan for Direct {
    fn name(&self) -> &str {
        "WasmQuery"
    }
    fn properties(&self) -> &Arc<PlanProperties> {
        self.input.properties()
    }
    fn children(&self) -> Vec<&Arc<dyn ExecutionPlan>> {
        vec![&self.input]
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
            result.spawn_blocking(move || {
                tokio::runtime::Handle::current().block_on(async move {
                    let mut batches = input.execute(partition, context)?;
                    while let Some(batch) = batches.next().await {
                        if tx.send(batch).await.is_err() {
                            break;
                        }
                    }
                    Ok(())
                })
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
        }))
    }
}
