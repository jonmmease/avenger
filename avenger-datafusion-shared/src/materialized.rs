//! Materialized module table. Expose its plan for dependency analysis without
//! exposing it to DataFusion's view inliner.
use datafusion::{
    arrow::datatypes::SchemaRef,
    catalog::{Session, TableProvider},
    common::Result,
    datasource::MemTable,
    logical_expr::{Expr, LogicalPlan, TableType},
    physical_plan::{ExecutionPlan, collect},
};
use std::sync::Arc;
#[derive(Debug)]
pub struct Materialized {
    pub plan: LogicalPlan,
    rows: futures::lock::Mutex<Option<Arc<MemTable>>>,
}

#[async_trait::async_trait]
impl TableProvider for Materialized {
    fn schema(&self) -> SchemaRef {
        self.plan.schema().inner().clone()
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
        let table = {
            let mut guard = self.rows.lock().await;
            if let Some(table) = guard.as_ref() {
                table.clone()
            } else {
                let exec = state.create_physical_plan(&self.plan).await?;
                let batches = collect(exec, state.task_ctx()).await?;
                let table = Arc::new(MemTable::try_new(self.schema(), vec![batches])?);
                *guard = Some(table.clone());
                table
            }
        };
        table.scan(state, projection, filters, limit).await
    }
}

impl Materialized {
    pub fn new(plan: LogicalPlan) -> Self {
        Self {
            plan,
            rows: Default::default(),
        }
    }
}
