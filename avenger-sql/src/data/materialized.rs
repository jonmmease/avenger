//! A generation of module tables. Each successful scan publishes the full
//! result before applying the caller's projection, filters or limit.
use avenger_datafusion_shared::materialized::Materialized;
use datafusion::{catalog::TableProvider, datasource::ViewTable, logical_expr::LogicalPlan};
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
    /// Follow scans through views and materialized definitions so watches cover the
    /// sources behind a table without subscribing to every file in a module.
    pub fn reads(query: &crate::analysis::PlannedQuery, target: &Arc<dyn TableProvider>) -> bool {
        fn reads(plan: &LogicalPlan, target: &Arc<dyn TableProvider>) -> bool {
            use datafusion::common::tree_node::TreeNodeRecursion;
            let mut found = false;
            let _ = plan.apply_with_subqueries(|node| {
                if let LogicalPlan::TableScan(scan) = node {
                    if let Ok(provider) = datafusion::datasource::source_as_provider(&scan.source) {
                        found = Arc::ptr_eq(&provider, target)
                            || provider
                                .downcast_ref::<Materialized>()
                                .is_some_and(|m| reads(&m.plan, target))
                            || provider
                                .downcast_ref::<ViewTable>()
                                .is_some_and(|view| reads(view.logical_plan(), target));
                    }
                }
                Ok(if found {
                    TreeNodeRecursion::Stop
                } else {
                    TreeNodeRecursion::Continue
                })
            });
            found
        }
        reads(&query.plan, target)
            || query.tables.iter().any(|t| reads(&t.plan, target))
            || query.variables.iter().any(|v| reads(&v.plan, target))
    }

    pub(crate) fn uncached(plan: &LogicalPlan) -> Arc<dyn TableProvider> {
        Arc::new(Materialized::new(plan.clone()))
    }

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
            .or_insert_with(|| Self::uncached(plan))
            .clone()
    }
}
