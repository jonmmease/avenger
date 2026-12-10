//! GoogleSQL's `GROUP ROWS`: subqueries that run once over the rows of each group of an
//! aggregate, with the value of each for the group.
//!
//! [`group_rows`] makes a [`GroupRowsNode`] of an input, the expressions of its group keys, and
//! subqueries. Each subquery reads the rows of the group through a scan of a [`leaf`], whose
//! columns are expressions of the subquery over the input, and reads the keys of the group through
//! a scan of the node's keys leaf, which holds one row. [`leaf_schema`] gives the schema of a
//! leaf, which its scan takes before the node is made. The node gives one row for each group, the
//! rows of one value of the keys, with `NULL` keys equal: the keys, then one column for each
//! subquery. Without keys, the input is one group, which the node gives over no rows too, as an
//! aggregate without `GROUP BY` does.
//!
//! A [`SubqueryKind::Scalar`] subquery gives its one row, `NULL` for no row, and an error for more
//! than one, and has one column. A [`SubqueryKind::Exists`] subquery gives whether it gave a row.
//! An `ARRAY` subquery is a scalar subquery of an `ARRAY_AGG` in the order of its rows, as
//! avenger-sql plans every `ARRAY` subquery, since the order of the rows of a plan does not reach
//! the node when the plan leaves out the columns of its order.
//!
//! A subquery runs again for each group, so a shared input of avenger-datafusion-shared inside it
//! that reads a leaf of the node is the input itself, which each reader computes for each group. A
//! volatile one is an error, since its readers would see different values. A shared input that
//! reads no leaf stays shared, and its readers read its one run again for each group.
//!
//! No filter above the node goes into its input, since a filter of the groups is not a filter of
//! the rows of a group. DataFusion's default for an extension node keeps a predicate that names a
//! column of the node above it, and avenger-datafusion-shared's `GuardedPushDownFilter`, in the
//! place of DataFusion's `push_down_filter`, keeps a predicate that names no column above it too.
//! [`LeafSubqueryJoins`] joins the uncorrelated scalar subqueries that read a leaf, which
//! DataFusion would run once before the node fills its leaves.
//! [`GroupRowsExtensionPlanner`] plans the node as a [`GroupRowsExec`], which reads one partition
//! of its input at a time, partitioned by the keys, and starts no task. For each group, it fills
//! the leaves, resets the plan of each subquery with DataFusion's `reset_plan_states`, and runs it.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use avenger_datafusion_shared::as_shared;
use datafusion::arrow::datatypes::{DataType, Field, Schema, SchemaRef};
use datafusion::catalog::{Session, TableProvider};
use datafusion::common::tree_node::{Transformed, TreeNode, TreeNodeRecursion};
use datafusion::common::{DFSchema, DFSchemaRef, Result, plan_err};
use datafusion::datasource::{TableType, provider_as_source, source_as_provider};
use datafusion::logical_expr::physical_planning_context::PhysicalPlanningContext;
use datafusion::logical_expr::{
    Expr, ExprSchemable, Extension, LogicalPlan, LogicalPlanBuilder, UserDefinedLogicalNode,
    UserDefinedLogicalNodeCore,
};
use datafusion::physical_plan::ExecutionPlan;
use datafusion::physical_planner::{ExtensionPlanner, PhysicalPlanner};

mod exec;
mod subquery_joins;

pub use exec::{GroupRowsExec, LeafExec, SubqueryExec};
pub use subquery_joins::LeafSubqueryJoins;

/// The error of a scalar subquery that gives more than one row, GoogleSQL's message.
pub const MORE_THAN_ONE_ELEMENT: &str = "Scalar subquery produced more than one element";

// ---------------------------------------------------------------------------------------
// The logical node
// ---------------------------------------------------------------------------------------

/// What a subquery over the rows of a group gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd)]
pub enum SubqueryKind {
    /// Its one row, `NULL` for no row, and an error for more than one.
    Scalar,
    /// Whether it gives a row.
    Exists,
}

impl fmt::Display for SubqueryKind {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(match self {
            SubqueryKind::Scalar => "scalar",
            SubqueryKind::Exists => "exists",
        })
    }
}

/// A subquery over the rows of a group: the name of its column, its kind, and its plan, which
/// reads the rows of the group through a scan of the leaf `leaf`. The leaf's columns are
/// `columns`, expressions over the input of the node, with the names of their fields.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GroupSubquery {
    pub name: String,
    pub kind: SubqueryKind,
    pub leaf: String,
    pub columns: Vec<Expr>,
    pub plan: LogicalPlan,
}

/// The subqueries over the rows of each group of `input`, whose groups are the values of `keys`.
/// The subqueries read the keys of the group through a scan of the leaf `keys_leaf`, whose columns
/// are `keys`.
///
/// The schema of each leaf, which the node fixes when it is made, and which the scans of the leaf
/// read, is the schema that [`leaf_schema`] gives of its expressions.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GroupRowsNode {
    pub input: LogicalPlan,
    pub keys: Vec<Expr>,
    pub keys_leaf: String,
    pub subqueries: Vec<GroupSubquery>,
    keys_data: SchemaRef,
    data: Vec<SchemaRef>,
    schema: DFSchemaRef,
}

impl GroupRowsNode {
    /// The schema of the keys leaf.
    pub fn keys_schema(&self) -> &SchemaRef {
        &self.keys_data
    }

    /// The schema of the leaf of each subquery, in the order of the subqueries.
    pub fn leaf_schemas(&self) -> &[SchemaRef] {
        &self.data
    }
}

/// The schema of a leaf whose columns are `exprs` over `input`: the names and the types of their
/// fields, each nullable. Two columns of one name are an error.
pub fn leaf_schema(input: &DFSchema, exprs: &[Expr]) -> Result<SchemaRef> {
    let mut names = HashSet::new();
    let mut fields = Vec::with_capacity(exprs.len());
    for expr in exprs {
        let (_, field) = expr.to_field(input)?;
        if !names.insert(field.name().clone()) {
            return plan_err!(
                "two columns of a leaf of GROUP ROWS are named {}",
                field.name()
            );
        }
        fields.push(field.as_ref().clone().with_nullable(true));
    }
    Ok(Arc::new(Schema::new(fields)))
}

/// A scan of the leaf `name` of a [`GroupRowsNode`], whose rows have the schema `data`, as
/// [`leaf_schema`] gives it, and the qualifier `name`.
pub fn leaf(name: &str, data: SchemaRef) -> Result<LogicalPlan> {
    LogicalPlanBuilder::scan(name, provider_as_source(leaf_provider(name, data)), None)?.build()
}

/// The provider of the leaf `name`, whose rows have the schema `data`: what a codec reads of a scan
/// of it.
pub fn leaf_provider(name: &str, data: SchemaRef) -> Arc<dyn TableProvider> {
    Arc::new(Leaf {
        name: name.to_string(),
        data,
    })
}

/// The name of the leaf that `provider` is, when it is one: what a codec writes of a scan of it.
pub fn leaf_name(provider: &dyn TableProvider) -> Option<&str> {
    let leaf = (provider as &dyn std::any::Any).downcast_ref::<Leaf>()?;
    Some(&leaf.name)
}

/// The subqueries over the rows of each group of `input`, as [`GroupRowsNode`] holds them.
pub fn group_rows(
    input: LogicalPlan,
    keys: Vec<Expr>,
    keys_leaf: &str,
    subqueries: Vec<GroupSubquery>,
) -> Result<LogicalPlan> {
    let node = GroupRowsNode::try_new(input, keys, keys_leaf, subqueries)?;
    Ok(LogicalPlan::Extension(Extension {
        node: Arc::new(node),
    }))
}

impl GroupRowsNode {
    pub fn try_new(
        input: LogicalPlan,
        keys: Vec<Expr>,
        keys_leaf: &str,
        subqueries: Vec<GroupSubquery>,
    ) -> Result<GroupRowsNode> {
        let leaves: Vec<&str> = std::iter::once(keys_leaf)
            .chain(subqueries.iter().map(|subquery| subquery.leaf.as_str()))
            .collect();
        let subqueries = (subqueries.iter())
            .map(|subquery| {
                Ok(GroupSubquery {
                    plan: unshare(subquery.plan.clone(), &leaves)?,
                    ..subquery.clone()
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let keys_data = leaf_schema(input.schema(), &keys)?;
        let data = (subqueries.iter())
            .map(|subquery| leaf_schema(input.schema(), &subquery.columns))
            .collect::<Result<Vec<_>>>()?;
        let mut fields = (keys.iter())
            .map(|key| key.to_field(input.schema()))
            .collect::<Result<Vec<_>>>()?;
        for subquery in &subqueries {
            fields.push((None, Arc::new(subquery_field(subquery)?)));
        }
        let schema = Arc::new(DFSchema::new_with_metadata(fields, HashMap::new())?);
        Ok(GroupRowsNode {
            input,
            keys,
            keys_leaf: keys_leaf.to_string(),
            subqueries,
            keys_data,
            data,
            schema,
        })
    }
}

impl GroupRowsNode {
    /// The bytes of the node without its inputs and its expressions, which a codec writes on
    /// their own: the name of the keys leaf, the number of keys, and for each subquery its name,
    /// its kind, its leaf, and the number of its columns.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        put_text(&mut bytes, &self.keys_leaf);
        bytes.extend((self.keys.len() as u32).to_le_bytes());
        bytes.extend((self.subqueries.len() as u32).to_le_bytes());
        for subquery in &self.subqueries {
            put_text(&mut bytes, &subquery.name);
            bytes.push(match subquery.kind {
                SubqueryKind::Scalar => 0,
                SubqueryKind::Exists => 1,
            });
            put_text(&mut bytes, &subquery.leaf);
            bytes.extend((subquery.columns.len() as u32).to_le_bytes());
        }
        bytes
    }

    /// The node of `bytes`, which [`GroupRowsNode::to_bytes`] wrote, with `exprs` and `inputs` in
    /// the order of [`UserDefinedLogicalNodeCore::expressions`] and
    /// [`UserDefinedLogicalNodeCore::inputs`].
    pub fn from_bytes(
        bytes: &[u8],
        exprs: Vec<Expr>,
        inputs: &[LogicalPlan],
    ) -> Result<GroupRowsNode> {
        let mut bytes = Bytes(bytes);
        let keys_leaf = bytes.text()?;
        let keys_len = bytes.number()?;
        let subqueries_len = bytes.number()?;
        let [input, plans @ ..] = inputs else {
            return plan_err!(
                "the inputs of GROUP ROWS are its input and the plans of its subqueries"
            );
        };
        if plans.len() != subqueries_len {
            return plan_err!(
                "the bytes of GROUP ROWS hold another number of subqueries than its inputs"
            );
        }
        let mut exprs = exprs.into_iter();
        let keys: Vec<Expr> = exprs.by_ref().take(keys_len).collect();
        let mut subqueries = Vec::with_capacity(subqueries_len);
        for plan in plans {
            let name = bytes.text()?;
            let kind = match bytes.byte()? {
                0 => SubqueryKind::Scalar,
                1 => SubqueryKind::Exists,
                _ => {
                    return plan_err!(
                        "the bytes of GROUP ROWS hold a kind of subquery that this build does not know"
                    );
                }
            };
            let leaf = bytes.text()?;
            let columns_len = bytes.number()?;
            let columns: Vec<Expr> = exprs.by_ref().take(columns_len).collect();
            if columns.len() != columns_len {
                return plan_err!("the bytes of GROUP ROWS hold more columns than its expressions");
            }
            subqueries.push(GroupSubquery {
                name,
                kind,
                leaf,
                columns,
                plan: plan.clone(),
            });
        }
        if keys.len() != keys_len || exprs.next().is_some() {
            return plan_err!(
                "the bytes of GROUP ROWS hold another number of expressions than the codec gave"
            );
        }
        GroupRowsNode::try_new(input.clone(), keys, &keys_leaf, subqueries)
    }
}

fn put_text(bytes: &mut Vec<u8>, text: &str) {
    bytes.extend((text.len() as u32).to_le_bytes());
    bytes.extend(text.as_bytes());
}

/// The bytes of a node that [`GroupRowsNode::from_bytes`] reads, from the start.
struct Bytes<'a>(&'a [u8]);

impl Bytes<'_> {
    fn take(&mut self, len: usize) -> Result<&[u8]> {
        if self.0.len() < len {
            return plan_err!("the bytes of GROUP ROWS end early");
        }
        let (taken, rest) = self.0.split_at(len);
        self.0 = rest;
        Ok(taken)
    }
    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn number(&mut self) -> Result<usize> {
        let bytes = <[u8; 4]>::try_from(self.take(4)?).expect("four bytes");
        Ok(u32::from_le_bytes(bytes) as usize)
    }
    fn text(&mut self) -> Result<String> {
        let len = self.number()?;
        match std::str::from_utf8(self.take(len)?) {
            Ok(text) => Ok(text.to_string()),
            Err(_) => plan_err!("the bytes of GROUP ROWS hold a name that is not UTF-8"),
        }
    }
}

/// `plan` with each shared input that reads one of `leaves` replaced by its input, since the plan
/// runs again for each group, and a shared input runs once.
fn unshare(plan: LogicalPlan, leaves: &[&str]) -> Result<LogicalPlan> {
    plan.transform_up_with_subqueries(|node| {
        let Some(shared) = as_shared(&node) else {
            return Ok(Transformed::no(node));
        };
        if !reads_leaf(&shared.input, leaves)? {
            return Ok(Transformed::no(node));
        }
        if shared
            .input
            .exists(|node| Ok(node.expressions().iter().any(Expr::is_volatile)))?
        {
            return plan_err!(
                "GROUP ROWS can't share a volatile input of the rows of a group between its readers"
            );
        }
        Ok(Transformed::yes(shared.input.clone()))
    })
    .map(|transformed| transformed.data)
}

/// Whether `plan` scans one of `leaves`, in its subqueries too.
pub(crate) fn reads_leaf(plan: &LogicalPlan, leaves: &[&str]) -> Result<bool> {
    let mut found = false;
    plan.apply_with_subqueries(|node| {
        let LogicalPlan::TableScan(scan) = node else {
            return Ok(TreeNodeRecursion::Continue);
        };
        let leaf = source_as_provider(&scan.source).ok();
        found = (leaf.as_deref().and_then(leaf_name)).is_some_and(|name| leaves.contains(&name));
        Ok(match found {
            true => TreeNodeRecursion::Stop,
            false => TreeNodeRecursion::Continue,
        })
    })?;
    Ok(found)
}

/// The field of the column of `subquery` in the rows of the node.
fn subquery_field(subquery: &GroupSubquery) -> Result<Field> {
    let columns = subquery.plan.schema().fields();
    let name = &subquery.name;
    Ok(match subquery.kind {
        SubqueryKind::Scalar if columns.len() == 1 => columns[0]
            .as_ref()
            .clone()
            .with_name(name)
            .with_nullable(true),
        SubqueryKind::Scalar => {
            return plan_err!(
                "the scalar subquery {name} over GROUP ROWS has {} columns, not one",
                columns.len()
            );
        }
        SubqueryKind::Exists => Field::new(name, DataType::Boolean, false),
    })
}

impl PartialOrd for GroupRowsNode {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        let names = |node: &GroupRowsNode| {
            (node.subqueries.iter())
                .map(|subquery| (subquery.name.clone(), subquery.kind, subquery.leaf.clone()))
                .collect::<Vec<_>>()
        };
        (&self.keys_leaf, names(self)).partial_cmp(&(&other.keys_leaf, names(other)))
    }
}

impl UserDefinedLogicalNodeCore for GroupRowsNode {
    fn name(&self) -> &str {
        "GroupRows"
    }
    /// The input, then the plan of each subquery.
    fn inputs(&self) -> Vec<&LogicalPlan> {
        std::iter::once(&self.input)
            .chain(self.subqueries.iter().map(|subquery| &subquery.plan))
            .collect()
    }
    fn schema(&self) -> &DFSchemaRef {
        &self.schema
    }
    /// The keys, then the columns of the leaf of each subquery.
    fn expressions(&self) -> Vec<Expr> {
        (self.keys.iter().cloned())
            .chain((self.subqueries.iter()).flat_map(|subquery| subquery.columns.iter().cloned()))
            .collect()
    }
    fn fmt_for_explain(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let keys: Vec<String> = self.keys.iter().map(ToString::to_string).collect();
        write!(
            f,
            "GroupRows: keys=[{}], keys_leaf={}",
            keys.join(", "),
            self.keys_leaf
        )?;
        for subquery in &self.subqueries {
            write!(
                f,
                ", {}={} over {}",
                subquery.name, subquery.kind, subquery.leaf
            )?;
        }
        Ok(())
    }
    // The schemas stay, and the executor gives the rows of each leaf its types.
    fn with_exprs_and_inputs(&self, exprs: Vec<Expr>, inputs: Vec<LogicalPlan>) -> Result<Self> {
        let mut inputs = inputs.into_iter();
        let input = inputs.next().expect("the input of GROUP ROWS");
        let mut exprs = exprs.into_iter();
        let keys = exprs.by_ref().take(self.keys.len()).collect();
        let subqueries = (self.subqueries.iter())
            .map(|subquery| GroupSubquery {
                columns: exprs.by_ref().take(subquery.columns.len()).collect(),
                plan: inputs
                    .next()
                    .expect("the plan of a subquery over GROUP ROWS"),
                ..subquery.clone()
            })
            .collect();
        Ok(Self {
            input,
            keys,
            subqueries,
            ..self.clone()
        })
    }
}

// ---------------------------------------------------------------------------------------
// The leaves
// ---------------------------------------------------------------------------------------

/// A table that a subquery over the rows of a group reads: the rows of the group, or its keys.
/// The optimizer sees a leaf scan, and the executor of the node binds each scan of its name to
/// the rows of each group when it runs.
#[derive(Debug)]
struct Leaf {
    name: String,
    data: SchemaRef,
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
        projection: Option<&Vec<usize>>,
        _filters: &[Expr],
        _limit: Option<usize>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        Ok(Arc::new(LeafExec::try_new(
            self.name.clone(),
            Arc::clone(&self.data),
            projection.cloned(),
        )?))
    }
}

// ---------------------------------------------------------------------------------------
// Physical planning
// ---------------------------------------------------------------------------------------

/// Plans each [`GroupRowsNode`] as a [`GroupRowsExec`].
#[derive(Debug, Default)]
pub struct GroupRowsExtensionPlanner;

#[async_trait]
impl ExtensionPlanner for GroupRowsExtensionPlanner {
    async fn plan_extension(
        &self,
        planner: &dyn PhysicalPlanner,
        node: &dyn UserDefinedLogicalNode,
        _logical_inputs: &[&LogicalPlan],
        physical_inputs: &[Arc<dyn ExecutionPlan>],
        session: &dyn Session,
        ctx: &PhysicalPlanningContext,
    ) -> Result<Option<Arc<dyn ExecutionPlan>>> {
        let Some(node) = node.as_any().downcast_ref::<GroupRowsNode>() else {
            return Ok(None);
        };
        let Some((input, plans)) = physical_inputs.split_first() else {
            return plan_err!("GROUP ROWS has an input");
        };
        let input_schema = node.input.schema();
        let physical = |exprs: &[Expr]| {
            (exprs.iter())
                .map(|expr| planner.create_physical_expr(expr, input_schema, session, ctx))
                .collect::<Result<Vec<_>>>()
        };
        let subqueries = (node.subqueries.iter().zip(&node.data).zip(plans))
            .map(|((subquery, data), plan)| {
                Ok(SubqueryExec {
                    name: subquery.name.clone(),
                    kind: subquery.kind,
                    leaf: subquery.leaf.clone(),
                    columns: physical(&subquery.columns)?,
                    data: Arc::clone(data),
                    plan: Arc::clone(plan),
                })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Some(Arc::new(GroupRowsExec::try_new(
            Arc::clone(input),
            physical(&node.keys)?,
            node.keys_leaf.clone(),
            Arc::clone(&node.keys_data),
            subqueries,
            Arc::new(node.schema.as_arrow().clone()),
        )?)))
    }
}
