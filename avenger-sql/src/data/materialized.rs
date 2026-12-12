//! A generation of module tables. Each successful scan publishes the full
//! result before applying the caller's projection, filters or limit.
use datafusion::{
    arrow::datatypes::SchemaRef,
    catalog::{Session, TableProvider},
    common::Result,
    datasource::MemTable,
    logical_expr::{Expr, LogicalPlan, TableType},
    physical_plan::{collect, ExecutionPlan},
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

#[derive(Clone, Hash, Eq, PartialEq)]
struct Key {
    module: Vec<String>,
    item: Vec<String>,
}

/// Replace the generation when a source changes. Readers holding an older
/// provider can finish without writing into the new generation.
#[derive(Clone, Default)]
pub struct ModuleTables(Arc<Mutex<HashMap<Key, Arc<dyn TableProvider>>>>);

impl ModuleTables {
    pub(crate) fn table(
        &self,
        module: &[String],
        item: &[String],
        plan: &LogicalPlan,
    ) -> Arc<dyn TableProvider> {
        let canonical = |path: &[String]| path.iter().map(|n| n.to_ascii_lowercase()).collect();
        let key = Key {
            module: canonical(module),
            item: canonical(item),
        };
        self.0
            .lock()
            .expect("module tables")
            .entry(key)
            .or_insert_with(|| {
                Arc::new(Materialized {
                    plan: plan.clone(),
                    rows: Default::default(),
                })
            })
            .clone()
    }
}

#[derive(Debug)]
struct Materialized {
    plan: LogicalPlan,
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
