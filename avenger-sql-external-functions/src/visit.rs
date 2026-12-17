use avenger_datafusion_shared::materialized::Materialized;
use datafusion::{
    catalog::TableProvider,
    common::{
        tree_node::{TreeNode, TreeNodeRecursion},
        Result,
    },
    datasource::{source_as_provider, ViewTable},
    logical_expr::{Expr, LogicalPlan},
};
use std::{collections::HashSet, sync::Arc};
pub fn inner(provider: &dyn TableProvider) -> Option<&LogicalPlan> {
    provider
        .downcast_ref::<Materialized>()
        .map(|t| &t.plan)
        .or_else(|| {
            provider
                .downcast_ref::<ViewTable>()
                .map(|t| t.logical_plan())
        })
}

pub fn visit(
    plan: &LogicalPlan,
    seen: &mut HashSet<usize>,
    f: &mut impl FnMut(&Expr) -> bool,
) -> Result<bool> {
    let mut stop = false;
    plan.apply_with_subqueries(|node| {
        if let LogicalPlan::TableScan(scan) = node {
            if let Ok(provider) = source_as_provider(&scan.source) {
                if let Some(p) = inner(provider.as_ref()) {
                    if seen.insert(Arc::as_ptr(&provider) as *const () as usize)
                        && visit(p, seen, f)?
                    {
                        stop = true;
                        return Ok(TreeNodeRecursion::Stop);
                    }
                }
            }
        }
        node.apply_expressions(|expr| {
            expr.apply(|e| {
                if f(e) {
                    stop = true;
                    Ok(TreeNodeRecursion::Stop)
                } else {
                    Ok(TreeNodeRecursion::Continue)
                }
            })
        })
    })?;
    Ok(stop)
}
