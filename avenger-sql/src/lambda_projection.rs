//! DataFusion 55.2 numbers lambda parameters after the input columns. When
//! ProjectionPushdown merges two projections it remaps the columns but leaves
//! parameters at their old indices. A wider input can then turn a parameter
//! into a captured column. Repair just those projections, before execution.
use std::sync::Arc;

use datafusion::{
    common::{
        config::ConfigOptions,
        internal_err,
        tree_node::{Transformed, TreeNode},
        Result,
    },
    physical_expr::{
        expressions::{LambdaExpr, LambdaVariable},
        PhysicalExpr,
    },
    physical_optimizer::PhysicalOptimizerRule,
    physical_plan::{projection::ProjectionExec, ExecutionPlan},
};

#[derive(Debug)]
pub(crate) struct RebindLambdas;

impl PhysicalOptimizerRule for RebindLambdas {
    fn name(&self) -> &str {
        "avenger_rebind_lambdas"
    }

    fn schema_check(&self) -> bool {
        true
    }

    fn optimize(
        &self,
        plan: Arc<dyn ExecutionPlan>,
        _: &ConfigOptions,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        Ok(plan
            .transform_up(|plan| {
                let Some(projection) = plan.downcast_ref::<ProjectionExec>() else {
                    return Ok(Transformed::no(plan));
                };
                let width = projection.input().schema().fields().len();
                let mut repaired = None;
                for (i, item) in projection.expr().iter().enumerate() {
                    let expr = rebind(item.expr.clone(), width, &mut Vec::new())?;
                    if expr.transformed {
                        let items = repaired.get_or_insert_with(|| projection.expr().to_vec());
                        items[i].expr = expr.data;
                    }
                }
                let Some(items) = repaired else {
                    return Ok(Transformed::no(plan));
                };
                let fixed = ProjectionExec::try_new_with_schema_metadata(
                    items,
                    projection.input().clone(),
                    &projection.schema(),
                )?;
                Ok(Transformed::yes(Arc::new(fixed) as Arc<dyn ExecutionPlan>))
            })?
            .data)
    }
}

// Nested lambdas follow the parameters of their enclosing lambdas. Rebuild
// each changed body so DataFusion recomputes its compact capture projection.
fn rebind(
    expr: Arc<dyn PhysicalExpr>,
    width: usize,
    params: &mut Vec<String>,
) -> Result<Transformed<Arc<dyn PhysicalExpr>>> {
    if let Some(var) = expr.downcast_ref::<LambdaVariable>() {
        let Some(i) = params.iter().rposition(|p| p == var.name()) else {
            return internal_err!("Unbound lambda parameter {}", var.name());
        };
        if var.index() == width + i {
            return Ok(Transformed::no(expr));
        }
        return Ok(Transformed::yes(Arc::new(LambdaVariable::new(
            width + i,
            var.field().clone(),
        ))));
    }
    let depth = params.len();
    if let Some(lambda) = expr.downcast_ref::<LambdaExpr>() {
        params.extend_from_slice(lambda.params());
    }
    let result = expr.map_children(|child| rebind(child, width, params));
    params.truncate(depth);
    result
}
