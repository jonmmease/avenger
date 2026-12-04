//! Recursive queries: a base, and a term that reads the rows of the iteration before it until an
//! iteration gives no row, with the depth of each row, its bounds, and a limit of iterations.
//!
//! [`recursive`] makes a [`RecursiveNode`] of a base and a term, and the term reads the rows of
//! the iteration before it through a scan of [`work_table`]. The base gives the rows of the
//! iteration 0. Each later iteration runs the term over the rows that the iteration before it
//! gave, and the recursion ends when an iteration gives no row. With `DISTINCT`, a row that the
//! result already holds is left out, so it does not go to the next iteration either.
//!
//! A [`Depth`] adds a column of the number of the iteration of each row, after the columns of the
//! base. The term does not see the column, and `DISTINCT` does not compare it. Its upper bound is
//! the last iteration that runs, and its lower bound is the first iteration whose rows go out. The
//! rows of the iterations before the lower bound still go to the next iteration.
//!
//! A recursion runs at most [`ITERATION_LIMIT`] iterations after its base. It runs one more to
//! tell whether it ends there, and a row of that iteration ends the query with an error.
//!
//! The node blocks the pushdown of a filter into its inputs, since a filter of the rows that go
//! out is not a filter of the rows that go to the next iteration. [`RecursiveExtensionPlanner`]
//! plans the node as a [`RecursiveExec`], which runs one partition and starts no task, and resets
//! the term with DataFusion's `reset_plan_states` before each iteration, the first one too.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use datafusion::arrow::datatypes::{DataType, Field, Schema, SchemaRef};
use datafusion::catalog::{Session, TableProvider};
use datafusion::common::{DFSchema, DFSchemaRef, Result, plan_err};
use datafusion::datasource::{TableType, provider_as_source};
use datafusion::logical_expr::physical_planning_context::PhysicalPlanningContext;
use datafusion::logical_expr::{
    Expr, Extension, LogicalPlan, LogicalPlanBuilder, UserDefinedLogicalNode,
    UserDefinedLogicalNodeCore,
};
use datafusion::physical_plan::ExecutionPlan;
use datafusion::physical_planner::{ExtensionPlanner, PhysicalPlanner};

mod exec;

pub use exec::{RecursiveExec, WorkTableExec};

/// The most iterations of a recursion after its base. A row of the iteration after them ends the
/// query with an error.
pub const ITERATION_LIMIT: u64 = 500;

// ---------------------------------------------------------------------------------------
// The logical node
// ---------------------------------------------------------------------------------------

/// The depth of a recursion: the name of its column, and the first and the last iteration whose
/// rows go out. An upper bound of `None` is unbounded.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd)]
pub struct Depth {
    pub column: String,
    pub lower: u64,
    pub upper: Option<u64>,
}

impl Depth {
    /// The depth of every iteration, as `WITH DEPTH` without bounds gives it.
    pub fn unbounded(column: impl Into<String>) -> Depth {
        Depth {
            column: column.into(),
            lower: 0,
            upper: None,
        }
    }
}

impl fmt::Display for Depth {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{} BETWEEN {} AND ", self.column, self.lower)?;
        match self.upper {
            Some(upper) => write!(f, "{upper}"),
            None => f.write_str("UNBOUNDED"),
        }
    }
}

/// A recursion of a base and a term. The term reads the rows of the iteration before it through
/// a scan of the work table of `name`.
///
/// The rows of an iteration have the names and the types of the columns of the base, each column
/// nullable: the data schema, which the node fixes when it is made, and which the scan of its work
/// table reads. The rows that go out add the column of the depth, if any.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RecursiveNode {
    pub name: String,
    pub base: LogicalPlan,
    pub term: LogicalPlan,
    pub distinct: bool,
    pub depth: Option<Depth>,
    data: SchemaRef,
    schema: DFSchemaRef,
}

impl RecursiveNode {
    /// The schema of the rows of an iteration, which the work table holds.
    pub fn data_schema(&self) -> &SchemaRef {
        &self.data
    }
}

/// The schema of the rows of an iteration of a recursion over `base`: the names and the types of
/// the columns of `base`, each column nullable. The scan of the work table, which the term reads
/// before the node is made, takes it.
pub fn data_schema(base: &LogicalPlan) -> SchemaRef {
    let fields: Vec<Field> = (base.schema().fields().iter())
        .map(|field| field.as_ref().clone().with_nullable(true))
        .collect();
    Arc::new(Schema::new(fields))
}

/// A scan of the work table of the recursion `name`, whose rows have the schema `data`, as
/// [`data_schema`] gives it, and the qualifier `name`.
pub fn work_table(name: &str, data: SchemaRef) -> Result<LogicalPlan> {
    let provider = Arc::new(WorkTable {
        name: name.to_string(),
        data,
    });
    LogicalPlanBuilder::scan(name, provider_as_source(provider), None)?.build()
}

/// The recursion of `base` and `term`, whose term reads the rows of the iteration before it
/// through a scan of [`work_table`] of `name`. The term has the number of columns of the base, in
/// their types.
pub fn recursive(
    name: &str,
    base: LogicalPlan,
    term: LogicalPlan,
    distinct: bool,
    depth: Option<Depth>,
) -> Result<LogicalPlan> {
    let data = data_schema(&base);
    let term_fields = term.schema().fields();
    if term_fields.len() != data.fields().len() {
        return plan_err!(
            "the term of the recursion {name} has {} columns, and its base has {}",
            term_fields.len(),
            data.fields().len()
        );
    }
    for (index, (field, term_field)) in data.fields().iter().zip(term_fields).enumerate() {
        if field.data_type() != term_field.data_type() {
            return plan_err!(
                "the column {} of the term of the recursion {name} is {}, and of its base {}",
                index + 1,
                term_field.data_type(),
                field.data_type()
            );
        }
    }
    let mut fields: Vec<Field> = (data.fields().iter())
        .map(|field| field.as_ref().clone())
        .collect();
    if let Some(depth) = &depth {
        if data
            .fields()
            .iter()
            .any(|field| *field.name() == depth.column)
        {
            return plan_err!(
                "the depth of the recursion {name} is named {}, as a column of its base",
                depth.column
            );
        }
        if depth.upper.is_some_and(|upper| upper < depth.lower) {
            return plan_err!(
                "the lower bound of the depth of the recursion {name} is above its upper bound"
            );
        }
        fields.push(Field::new(&depth.column, DataType::Int64, false));
    }
    let schema = Arc::new(DFSchema::try_from(Schema::new(fields))?);
    Ok(LogicalPlan::Extension(Extension {
        node: Arc::new(RecursiveNode {
            name: name.to_string(),
            base,
            term,
            distinct,
            depth,
            data,
            schema,
        }),
    }))
}

impl PartialOrd for RecursiveNode {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        (&self.name, self.distinct, &self.depth).partial_cmp(&(
            &other.name,
            other.distinct,
            &other.depth,
        ))
    }
}

impl UserDefinedLogicalNodeCore for RecursiveNode {
    fn name(&self) -> &str {
        "Recursive"
    }
    fn inputs(&self) -> Vec<&LogicalPlan> {
        vec![&self.base, &self.term]
    }
    fn schema(&self) -> &DFSchemaRef {
        &self.schema
    }
    fn expressions(&self) -> Vec<Expr> {
        vec![]
    }
    // A filter of the rows that go out is not a filter of the rows that go to the next iteration,
    // so no filter goes into the inputs.
    fn prevent_predicate_push_down_columns(&self) -> HashSet<String> {
        (self.schema.fields().iter())
            .map(|field| field.name().clone())
            .collect()
    }
    fn fmt_for_explain(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(
            f,
            "Recursive: name={}, distinct={}",
            self.name, self.distinct
        )?;
        if let Some(depth) = &self.depth {
            write!(f, ", depth={depth}")?;
        }
        Ok(())
    }
    // The data schema stays, and the executor gives the rows of each input its types.
    fn with_exprs_and_inputs(&self, _exprs: Vec<Expr>, inputs: Vec<LogicalPlan>) -> Result<Self> {
        let [base, term] =
            <[LogicalPlan; 2]>::try_from(inputs).expect("the base and the term of a recursion");
        Ok(Self {
            base,
            term,
            ..self.clone()
        })
    }
}

// ---------------------------------------------------------------------------------------
// The work table
// ---------------------------------------------------------------------------------------

/// The table that the term of a recursion reads: the rows of the iteration before it. The
/// optimizer sees a leaf scan, and the executor of the recursion binds each scan of its name to
/// its rows when it runs.
#[derive(Debug)]
struct WorkTable {
    name: String,
    data: SchemaRef,
}

#[async_trait]
impl TableProvider for WorkTable {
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
        Ok(Arc::new(WorkTableExec::try_new(
            self.name.clone(),
            Arc::clone(&self.data),
            projection.cloned(),
        )?))
    }
}

// ---------------------------------------------------------------------------------------
// Physical planning
// ---------------------------------------------------------------------------------------

/// Plans each [`RecursiveNode`] as a [`RecursiveExec`].
#[derive(Debug, Default)]
pub struct RecursiveExtensionPlanner;

#[async_trait]
impl ExtensionPlanner for RecursiveExtensionPlanner {
    async fn plan_extension(
        &self,
        _planner: &dyn PhysicalPlanner,
        node: &dyn UserDefinedLogicalNode,
        _logical_inputs: &[&LogicalPlan],
        physical_inputs: &[Arc<dyn ExecutionPlan>],
        _session: &dyn Session,
        _ctx: &PhysicalPlanningContext,
    ) -> Result<Option<Arc<dyn ExecutionPlan>>> {
        let Some(node) = node.as_any().downcast_ref::<RecursiveNode>() else {
            return Ok(None);
        };
        let [base, term] = physical_inputs else {
            return plan_err!("a recursion has a base and a term");
        };
        Ok(Some(Arc::new(RecursiveExec::try_new(
            node.name.clone(),
            Arc::clone(base),
            Arc::clone(term),
            node.distinct,
            node.depth.as_ref().map(|depth| (depth.lower, depth.upper)),
            Arc::clone(&node.data),
            Arc::new(node.schema.as_arrow().clone()),
        )?)))
    }
}
