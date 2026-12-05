//! A choice of one branch of a plan by a one-row selector, before the plan runs.
//!
//! [`if_node`] makes an [`IfNode`] of an input, a selector, and branches. Each branch reads the
//! rows of the input through a scan of [`leaf`] of the node's name, as the term of a recursion
//! reads its work table, so the input is one plan that every branch reads. The selector is a
//! query of one row and one `INT64` column: the number of the branch that runs, from 1.
//!
//! The node has no physical plan. Before a query planner gives a plan to DataFusion's physical
//! planner, it chooses: [`outermost`] finds the nodes of the plan and of its subqueries that no
//! branch of another node holds, the query planner plans and runs the selector of each, and
//! [`select`] reads the number of the branch from its row. [`choose`] then puts each selected
//! branch, with the input in place of each scan of its leaf, in the place of its node. The
//! selected branch can hold nodes of its own, and so can the input, so the query planner chooses
//! again until the plan holds no node. A node in a branch that is not selected is never chosen,
//! and its selector does not run.
//!
//! The logical optimizer sees the leaf as a scan of a table. It narrows the scan to the columns
//! that its branch reads, and pushes no filter of a branch into the input. The input keeps every
//! column, since the node needs every column of its inputs.

use std::any::Any;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use datafusion::arrow::array::{Array, AsArray};
use datafusion::arrow::datatypes::{DataType, Int64Type, SchemaRef};
use datafusion::catalog::{Session, TableProvider};
use datafusion::common::tree_node::{Transformed, TreeNodeRecursion};
use datafusion::common::{Column, DFSchema, DFSchemaRef, Result, internal_err, plan_err};
use datafusion::datasource::{TableType, provider_as_source, source_as_provider};
use datafusion::execution::TaskContext;
use datafusion::logical_expr::utils::conjunction;
use datafusion::logical_expr::{
    Expr, Extension, LogicalPlan, LogicalPlanBuilder, TableScan, UserDefinedLogicalNodeCore,
};
use datafusion::physical_plan::{ExecutionPlan, collect};

// ---------------------------------------------------------------------------------------
// The logical node
// ---------------------------------------------------------------------------------------

/// The choice of one of `branches` by `selector`. Each branch reads the rows of `input` through
/// a scan of the leaf of `name`.
///
/// The branches have the same names and types of columns, in the same order. The node has the
/// schema of the first branch, with each column nullable when the column of any branch is.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IfNode {
    pub name: String,
    pub input: LogicalPlan,
    pub selector: LogicalPlan,
    pub branches: Vec<LogicalPlan>,
    schema: DFSchemaRef,
}

/// The choice of one of `branches` by `selector`, whose branches read the rows of `input` through
/// a scan of [`leaf`] of `name`. `name` is unique in the plan, so that a node inside a branch
/// reads its own leaf.
pub fn if_node(
    name: &str,
    input: LogicalPlan,
    selector: LogicalPlan,
    branches: Vec<LogicalPlan>,
) -> Result<LogicalPlan> {
    let node = IfNode::try_new(name, input, selector, branches)?;
    Ok(LogicalPlan::Extension(Extension {
        node: Arc::new(node),
    }))
}

impl IfNode {
    fn try_new(
        name: &str,
        input: LogicalPlan,
        selector: LogicalPlan,
        branches: Vec<LogicalPlan>,
    ) -> Result<IfNode> {
        let Some(first) = branches.first() else {
            return plan_err!("the IF {name} has no branch");
        };
        let selector_fields = selector.schema().fields();
        if selector_fields.len() != 1 || selector_fields[0].data_type() != &DataType::Int64 {
            return plan_err!(
                "the selector of the IF {name} gives one INT64 column, the number of a branch"
            );
        }
        let fields = first.schema().fields();
        for (number, branch) in branches.iter().enumerate().skip(1) {
            let branch_fields = branch.schema().fields();
            if branch_fields.len() != fields.len() {
                return plan_err!(
                    "the branch {} of the IF {name} has {} columns, and its first branch has {}",
                    number + 1,
                    branch_fields.len(),
                    fields.len()
                );
            }
            for (field, branch_field) in fields.iter().zip(branch_fields) {
                if field.name() != branch_field.name()
                    || field.data_type() != branch_field.data_type()
                {
                    return plan_err!(
                        "the branch {} of the IF {name} has the column {} {}, where its first branch has {} {}",
                        number + 1,
                        branch_field.name(),
                        branch_field.data_type(),
                        field.name(),
                        field.data_type()
                    );
                }
            }
        }
        let schema = merged(&branches)?;
        Ok(IfNode {
            name: name.to_string(),
            input,
            selector,
            branches,
            schema,
        })
    }

    /// The bytes of the node without its inputs, which [`IfNode::from_bytes`] reads: its name.
    pub fn to_bytes(&self) -> Vec<u8> {
        self.name.as_bytes().to_vec()
    }

    /// The node of `bytes`, which [`IfNode::to_bytes`] wrote, over `inputs` in the order of
    /// [`UserDefinedLogicalNodeCore::inputs`]: the input, the selector, and the branches.
    pub fn from_bytes(bytes: &[u8], inputs: &[LogicalPlan]) -> Result<IfNode> {
        let Ok(name) = std::str::from_utf8(bytes) else {
            return plan_err!("the bytes of an IF hold a name that is not UTF-8");
        };
        let [input, selector, branches @ ..] = inputs else {
            return plan_err!("the inputs of an IF are its input, its selector, and its branches");
        };
        IfNode::try_new(name, input.clone(), selector.clone(), branches.to_vec())
    }
}

/// The schema of the first of `branches`, with each column nullable when the column of any
/// branch is. A filter above the node, such as `v IS NULL`, then holds for the rows of any branch.
fn merged(branches: &[LogicalPlan]) -> Result<DFSchemaRef> {
    let first = branches[0].schema();
    let fields = (0..first.fields().len())
        .map(|index| {
            let (qualifier, field) = first.qualified_field(index);
            let nullable =
                (branches.iter()).any(|branch| branch.schema().field(index).is_nullable());
            let field = field.as_ref().clone().with_nullable(nullable);
            (qualifier.cloned(), Arc::new(field))
        })
        .collect();
    Ok(Arc::new(DFSchema::new_with_metadata(
        fields,
        first.metadata().clone(),
    )?))
}

impl PartialOrd for IfNode {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        self.name.partial_cmp(&other.name)
    }
}

impl UserDefinedLogicalNodeCore for IfNode {
    fn name(&self) -> &str {
        "If"
    }
    fn inputs(&self) -> Vec<&LogicalPlan> {
        [&self.input, &self.selector]
            .into_iter()
            .chain(&self.branches)
            .collect()
    }
    fn schema(&self) -> &DFSchemaRef {
        &self.schema
    }
    fn expressions(&self) -> Vec<Expr> {
        Vec::new()
    }
    fn fmt_for_explain(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(
            f,
            "If: name={}, branches={}",
            self.name,
            self.branches.len()
        )
    }
    fn with_exprs_and_inputs(&self, _exprs: Vec<Expr>, inputs: Vec<LogicalPlan>) -> Result<Self> {
        let mut inputs = inputs.into_iter();
        let (Some(input), Some(selector)) = (inputs.next(), inputs.next()) else {
            return internal_err!("the IF {} has an input and a selector", self.name);
        };
        IfNode::try_new(&self.name, input, selector, inputs.collect())
    }
}

// ---------------------------------------------------------------------------------------
// The leaf
// ---------------------------------------------------------------------------------------

/// The table that the branches of a node read: the rows of its input. The optimizer sees a leaf
/// scan, and [`choose`] puts the input in the place of each scan, so the table never runs.
#[derive(Debug)]
struct Leaf {
    name: String,
    data: SchemaRef,
}

/// A scan of the leaf of the node `name`, with the qualifier `name`. `data` has the types of the
/// columns of the node's input, in their order, under names that are unique in it: [`choose`]
/// gives the columns of the input these names by their places.
pub fn leaf(name: &str, data: SchemaRef) -> Result<LogicalPlan> {
    LogicalPlanBuilder::scan(name, provider_as_source(leaf_provider(name, data)), None)?.build()
}

/// The provider of the leaf of the node `name`, whose rows have the schema `data`: what a codec
/// reads of a scan of it.
pub fn leaf_provider(name: &str, data: SchemaRef) -> Arc<dyn TableProvider> {
    Arc::new(Leaf {
        name: name.to_string(),
        data,
    })
}

/// The name of the node whose leaf `provider` is, when it is one: what a codec writes of a scan
/// of it.
pub fn leaf_name(provider: &dyn TableProvider) -> Option<&str> {
    let leaf = (provider as &dyn Any).downcast_ref::<Leaf>()?;
    Some(&leaf.name)
}

#[async_trait]
impl TableProvider for Leaf {
    fn schema(&self) -> SchemaRef {
        Arc::clone(&self.data)
    }

    fn table_type(&self) -> TableType {
        TableType::Temporary
    }

    async fn scan(
        &self,
        _state: &dyn Session,
        _projection: Option<&Vec<usize>>,
        _filters: &[Expr],
        _limit: Option<usize>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        internal_err!(
            "the leaf of the IF {} is planned outside its IF, which chooses before planning",
            self.name
        )
    }
}

// ---------------------------------------------------------------------------------------
// The choice
// ---------------------------------------------------------------------------------------

/// The node that `plan` is, when it is one.
fn as_if(plan: &LogicalPlan) -> Option<&IfNode> {
    match plan {
        LogicalPlan::Extension(extension) => extension.node.as_any().downcast_ref::<IfNode>(),
        _ => None,
    }
}

/// The nodes of `plan` and of its subqueries that no other node holds, in an input, a selector,
/// or a branch. The nodes of one name are copies of one node, as the reads of a `WITH` name are.
pub fn outermost(plan: &LogicalPlan) -> Result<Vec<IfNode>> {
    let mut found = Vec::new();
    plan.apply_with_subqueries(|plan| match as_if(plan) {
        Some(node) => {
            found.push(node.clone());
            Ok(TreeNodeRecursion::Jump)
        }
        None => Ok(TreeNodeRecursion::Continue),
    })?;
    Ok(found)
}

/// The index of the branch, from 0, that the plan of a selector selects when it runs: the number
/// in its one row, from 1. A selector of no row or of more rows, of a `NULL`, or of a number out of
/// the `branches` is an internal error, since the plan that holds the node makes its selector.
pub async fn select(
    selector: Arc<dyn ExecutionPlan>,
    context: Arc<TaskContext>,
    branches: usize,
) -> Result<usize> {
    let batches = collect(selector, context).await?;
    let mut rows = (batches.iter()).filter(|batch| batch.num_rows() > 0);
    let (Some(batch), None) = (rows.next(), rows.next()) else {
        return internal_err!("the selector of an IF gives other than one row");
    };
    if batch.num_rows() != 1 || batch.num_columns() != 1 {
        return internal_err!("the selector of an IF gives other than one row of one column");
    }
    let Some(numbers) = batch.column(0).as_primitive_opt::<Int64Type>() else {
        return internal_err!("the selector of an IF gives no INT64");
    };
    if numbers.is_null(0) {
        return internal_err!("the selector of an IF gives NULL");
    }
    let number = numbers.value(0);
    match usize::try_from(number) {
        Ok(number) if (1..=branches).contains(&number) => Ok(number - 1),
        _ => internal_err!("the selector of an IF selects the branch {number} of {branches}"),
    }
}

/// `plan` with each outermost node whose name `chosen` maps to the index of a branch replaced by
/// that branch, with the node's input in place of each scan of its leaf. The branch gives the
/// names and the qualifiers of the node's columns, so the plan above it reads them.
pub fn choose(plan: LogicalPlan, chosen: &HashMap<String, usize>) -> Result<LogicalPlan> {
    plan.transform_down_with_subqueries(|plan| {
        let Some(node) = as_if(&plan) else {
            return Ok(Transformed::no(plan));
        };
        let Some(&index) = chosen.get(&node.name) else {
            return Ok(Transformed::no(plan));
        };
        let Some(branch) = node.branches.get(index) else {
            return internal_err!("the IF {} has no branch {}", node.name, index + 1);
        };
        let branch = substitute(branch.clone(), &node.name, &node.input)?;
        let branch = conform(branch, &node.schema)?;
        Ok(Transformed::new(branch, true, TreeNodeRecursion::Jump))
    })
    .map(|transformed| transformed.data)
}

/// `branch` with `input` in place of each scan of the leaf of the node `name`.
fn substitute(branch: LogicalPlan, name: &str, input: &LogicalPlan) -> Result<LogicalPlan> {
    branch
        .transform_up_with_subqueries(|plan| {
            let LogicalPlan::TableScan(scan) = &plan else {
                return Ok(Transformed::no(plan));
            };
            let Ok(provider) = source_as_provider(&scan.source) else {
                return Ok(Transformed::no(plan));
            };
            if leaf_name(provider.as_ref()) != Some(name) {
                return Ok(Transformed::no(plan));
            }
            Ok(Transformed::yes(scan_of(input, scan, &provider.schema())?))
        })
        .map(|transformed| transformed.data)
}

/// The rows of `input` in the place of `scan` of a leaf whose rows have the schema `data`: each
/// column of the input under the name of the leaf's column at its place, with the leaf's name as
/// the qualifier, and the filters, the projection, and the fetch that the optimizer gave the scan.
/// The names by place hold for an input whose columns share a name under different qualifiers.
fn scan_of(input: &LogicalPlan, scan: &TableScan, data: &SchemaRef) -> Result<LogicalPlan> {
    let schema = input.schema();
    if schema.fields().len() != data.fields().len()
        || (schema.fields().iter().zip(data.fields()))
            .any(|(field, leaf)| field.data_type() != leaf.data_type())
    {
        return internal_err!(
            "the leaf {} has other types of columns than the input of its IF",
            scan.table_name
        );
    }
    let renamed = (data.fields().iter().enumerate()).map(|(index, leaf)| {
        Expr::Column(Column::from(schema.qualified_field(index))).alias(leaf.name())
    });
    let mut builder = LogicalPlanBuilder::from(input.clone())
        .project(renamed)?
        .alias(scan.table_name.clone())?;
    if let Some(filter) = conjunction(scan.filters.clone()) {
        builder = builder.filter(filter)?;
    }
    if let Some(projection) = &scan.projection {
        let schema = Arc::clone(builder.schema());
        let columns = (projection.iter())
            .map(|&index| Expr::Column(Column::from(schema.qualified_field(index))));
        builder = builder.project(columns)?;
    }
    if let Some(fetch) = scan.fetch {
        builder = builder.limit(0, Some(fetch))?;
    }
    builder.build()
}

/// `branch` with the qualifiers and the names of `schema`, the schema of its node, when they
/// differ.
fn conform(branch: LogicalPlan, schema: &DFSchemaRef) -> Result<LogicalPlan> {
    let same = (0..schema.fields().len()).all(|index| {
        let (qualifier, field) = schema.qualified_field(index);
        let (branch_qualifier, branch_field) = branch.schema().qualified_field(index);
        qualifier == branch_qualifier && field.name() == branch_field.name()
    });
    if same {
        return Ok(branch);
    }
    let columns = (0..schema.fields().len())
        .map(|index| {
            let (qualifier, field) = schema.qualified_field(index);
            Expr::Column(Column::from(branch.schema().qualified_field(index)))
                .alias_qualified(qualifier.cloned(), field.name())
        })
        .collect::<Vec<_>>();
    LogicalPlanBuilder::from(branch).project(columns)?.build()
}
