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

pub fn visit<T: 'static>(
    plan: &LogicalPlan,
    seen: &mut HashSet<usize>,
    of: fn(&Expr) -> Option<&T>,
    f: &mut impl FnMut(&T) -> bool,
) -> Result<bool> {
    with_layout(plan, seen, of, &mut |call, _| f(call))
}
pub fn with_layout<T: 'static>(
    plan: &LogicalPlan,
    seen: &mut HashSet<usize>,
    of: fn(&Expr) -> Option<&T>,
    f: &mut impl FnMut(&T, Option<&crate::table::Layout>) -> bool,
) -> Result<bool> {
    let mut stop = false;
    plan.apply_with_subqueries(|node| {
        if let LogicalPlan::TableScan(scan) = node {
            if let Ok(provider) = source_as_provider(&scan.source) {
                if let Some(p) = inner(provider.as_ref()) {
                    if seen.insert(Arc::as_ptr(&provider) as *const () as usize)
                        && with_layout(p, seen, of, f)?
                    {
                        stop = true;
                        return Ok(TreeNodeRecursion::Stop);
                    }
                }
            }
        }
        if let Some(call) =
            crate::table::Node::of(node).and_then(|n| n.function.as_any().downcast_ref::<T>())
        {
            if f(call, crate::table::Node::of(node).map(|n| &n.call.layout)) {
                stop = true;
                return Ok(TreeNodeRecursion::Stop);
            }
        }
        node.apply_expressions(|expr| {
            expr.apply(|e| {
                if of(e).is_some_and(|c| f(c, None)) {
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
