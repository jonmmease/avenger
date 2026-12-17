//! One bounded invocation over all input batches, or one invocation of a generator.
use crate::{ValueType, MAX_BYTES};
use async_trait::async_trait;
use datafusion::{
    arrow::{
        array::{Array, ArrayRef, RecordBatch, RecordBatchOptions, UInt32Array},
        compute::{concat_batches, take, SortOptions},
        datatypes::{DataType, Field, Schema},
    },
    catalog::Session,
    common::{
        exec_err, plan_err,
        tree_node::{TreeNode, TreeNodeRecursion},
        Column, DFSchema, DFSchemaRef, ExprSchema, Result,
    },
    execution::{memory_pool::MemoryConsumer, SendableRecordBatchStream, TaskContext},
    logical_expr::{
        physical_planning_context::PhysicalPlanningContext, ColumnarValue, Expr, ExprSchemable,
        LogicalPlan, UserDefinedLogicalNode, UserDefinedLogicalNodeCore,
    },
    physical_expr::{
        EquivalenceProperties, LexOrdering, OrderingRequirements, PhysicalExpr, PhysicalSortExpr,
    },
    physical_plan::{
        execution_plan::{Boundedness, EmissionType},
        stream::RecordBatchStreamAdapter,
        ChildrenPropertiesMode, DisplayAs, DisplayFormatType, Distribution, ExecutionPlan,
        InputDistributionRequirements, Partitioning, PlanProperties, ReplaceChildrenOptions,
    },
    physical_planner::{ExtensionPlanner, PhysicalPlanner},
};
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use std::{
    any::Any,
    cmp::Ordering,
    fmt,
    hash::{Hash, Hasher},
    sync::Arc,
};

pub const MAX_ROWS: usize = 1_000_000;

/// A signature describes guest arguments in declaration order. Identifiers
/// supplied for output aliases are resolved by SQL and never cross the bridge.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Role {
    Rows,
    Scalar(ValueType),
    Column(ValueType),
    Columns(Vec<ValueType>),
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Layout {
    pub inputs: Vec<Role>,
    pub gather: bool,
    pub outputs: Vec<(String, ValueType)>,
}

#[derive(Debug)]
pub struct Reply {
    pub indices: Option<UInt32Array>,
    pub columns: Vec<ArrayRef>,
}

pub trait Function: fmt::Debug + Send + Sync {
    fn as_any(&self) -> &dyn Any;
    fn id(&self) -> String;
    fn validate(&self, layout: &Layout) -> Result<()>;
    /// Flatten selected groups, omit the row-count argument and keep scalar arguments scalar.
    fn invoke(
        &self,
        ctx: &TaskContext,
        layout: &Layout,
        rows: usize,
        values: &[ColumnarValue],
    ) -> Result<Reply>;
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Output {
    Forward(#[serde(with = "field_ref")] Column),
    Added(usize),
}

/// The materialized fields may be a subset of the logical result. Layout
/// still describes every component of a reply that needs validation.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Call {
    pub occurrence: u64,
    pub layout: Layout,
    pub output: Vec<(String, Output)>,
    pub order: Vec<(bool, bool)>,
}

#[derive(Clone, Debug)]
pub struct Node {
    pub function: Arc<dyn Function>,
    pub call: Call,
    input: Option<LogicalPlan>,
    args: Vec<Expr>,
    schema: DFSchemaRef,
}

impl Layout {
    pub fn values(&self) -> impl Iterator<Item = (&ValueType, bool)> {
        self.inputs.iter().flat_map(|r| {
            let (types, scalar): (&[ValueType], bool) = match r {
                Role::Rows => (&[], false),
                Role::Scalar(t) => (std::slice::from_ref(t), true),
                Role::Column(t) => (std::slice::from_ref(t), false),
                Role::Columns(types) => (types, false),
            };
            types.iter().map(move |t| (t, scalar))
        })
    }
}

impl Node {
    pub fn of(plan: &LogicalPlan) -> Option<&Self> {
        let LogicalPlan::Extension(ext) = plan else {
            return None;
        };
        ext.node.as_any().downcast_ref()
    }

    pub fn replace(&self, function: Arc<dyn Function>) -> Result<LogicalPlan> {
        Ok(LogicalPlan::Extension(
            datafusion::logical_expr::Extension {
                node: Arc::new(Self::try_new(
                    function,
                    self.call.clone(),
                    self.input.clone(),
                    self.args.clone(),
                )?),
            },
        ))
    }

    /// Expressions are the flattened arguments followed by the order keys.
    pub fn try_new(
        function: Arc<dyn Function>,
        call: Call,
        input: Option<LogicalPlan>,
        args: Vec<Expr>,
    ) -> Result<Self> {
        function.validate(&call.layout)?;
        let layout = &call.layout;
        if layout
            .inputs
            .iter()
            .filter(|r| matches!(r, Role::Rows))
            .count()
            != usize::from(input.is_some())
            || (input.is_none()
                && (layout.gather
                    || !call.order.is_empty()
                    || layout.inputs.iter().any(|r| !matches!(r, Role::Scalar(_)))))
            || (!layout.gather && layout.outputs.is_empty())
            || args.len() != layout.values().count() + call.order.len()
        {
            return plan_err!("Invalid external table call layout");
        }
        let empty = Arc::new(DFSchema::empty());
        let source = input.as_ref().map(LogicalPlan::schema).unwrap_or(&empty);
        for (expr, (ty, scalar)) in args.iter().zip(layout.values()) {
            let dt = expr.get_type(if scalar { &empty } else { source })?;
            if !ty.accepts(&dt) {
                return plan_err!("Invalid table argument type {dt} for {ty:?}");
            }
        }
        for key in &args[args.len() - call.order.len()..] {
            key.get_type(source)?;
        }
        let fields = call
            .output
            .iter()
            .map(|(name, out)| {
                if name.is_empty() {
                    return plan_err!("Empty external table output name");
                }
                match out {
                    Output::Forward(col) if layout.gather => {
                        let field = source.field_from_column(col)?;
                        gather::supported(field.data_type())?;
                        Ok(field.as_ref().clone().with_name(name.clone()))
                    }
                    Output::Added(i) if *i < layout.outputs.len() => {
                        Ok(Field::new(name, layout.outputs[*i].1.arrow(), true))
                    }
                    _ => plan_err!("Invalid external table projection"),
                }
            })
            .collect::<Result<Vec<_>>>()?;
        let schema = Arc::new(DFSchema::try_from(Schema::new(fields))?);
        Ok(Self {
            function,
            call,
            input,
            args,
            schema,
        })
    }
}

impl PartialEq for Node {
    fn eq(&self, other: &Self) -> bool {
        self.function.id() == other.function.id()
            && self.call == other.call
            && self.args == other.args
            && self.input == other.input
    }
}
impl Eq for Node {}
impl PartialOrd for Node {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        (self == other).then_some(Ordering::Equal)
    }
}
impl Hash for Node {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.function.id().hash(state);
        self.call.hash(state);
        self.args.hash(state);
        self.input.hash(state);
    }
}

impl UserDefinedLogicalNodeCore for Node {
    fn name(&self) -> &str {
        avenger_datafusion_shared::EXTERNAL_TABLE
    }
    fn inputs(&self) -> Vec<&LogicalPlan> {
        self.input.iter().collect()
    }
    fn schema(&self) -> &DFSchemaRef {
        &self.schema
    }
    fn expressions(&self) -> Vec<Expr> {
        self.args.clone()
    }
    fn fmt_for_explain(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(
            f,
            "ExternalTable: {}#{}",
            self.function.id(),
            self.call.occurrence
        )
    }
    fn with_exprs_and_inputs(&self, args: Vec<Expr>, mut inputs: Vec<LogicalPlan>) -> Result<Self> {
        if inputs.len() != usize::from(self.input.is_some()) {
            return plan_err!("Invalid external table input count");
        }
        Self::try_new(self.function.clone(), self.call.clone(), inputs.pop(), args)
    }
    fn necessary_children_exprs(&self, _: &[usize]) -> Option<Vec<Vec<usize>>> {
        let Some(input) = &self.input else {
            return Some(Vec::new());
        };
        let schema = input.schema();
        let mut columns = std::collections::BTreeSet::new();
        for (_, out) in &self.call.output {
            if let Output::Forward(col) = out {
                columns.insert(schema.maybe_index_of_column(col)?);
            }
        }
        for expr in &self.args {
            if !local_columns(expr) {
                return None;
            }
            for col in expr.column_refs() {
                columns.insert(schema.maybe_index_of_column(col)?);
            }
        }
        Some(vec![columns.into_iter().collect()])
    }
}
mod gather;

#[derive(Debug)]
pub struct Planner;

#[derive(Debug)]
struct Exec {
    function: Arc<dyn Function>,
    call: Call,
    input: Option<Arc<dyn ExecutionPlan>>,
    forward: Vec<Option<usize>>,
    args: Vec<Arc<dyn PhysicalExpr>>,
    order: Option<LexOrdering>,
    properties: Arc<PlanProperties>,
}

#[async_trait]
impl ExtensionPlanner for Planner {
    async fn plan_extension(
        &self,
        _planner: &dyn PhysicalPlanner,
        node: &dyn UserDefinedLogicalNode,
        _logical: &[&LogicalPlan],
        inputs: &[Arc<dyn ExecutionPlan>],
        session: &dyn Session,
        _ctx: &PhysicalPlanningContext,
    ) -> Result<Option<Arc<dyn ExecutionPlan>>> {
        let Some(n) = node.as_any().downcast_ref::<Node>() else {
            return Ok(None);
        };
        let input = inputs.first().cloned();
        if inputs.len() != usize::from(n.input.is_some())
            || input
                .as_ref()
                .is_some_and(|p| p.properties().boundedness != Boundedness::Bounded)
        {
            return plan_err!("External table functions require a finite input");
        }
        let empty = Arc::new(DFSchema::empty());
        let source = n.input.as_ref().map(LogicalPlan::schema).unwrap_or(&empty);
        let mut args = n
            .args
            .iter()
            .map(|e| session.create_physical_expr(e.clone(), source))
            .collect::<Result<Vec<_>>>()?;
        let order = LexOrdering::new(
            args.split_off(args.len() - n.call.order.len())
                .into_iter()
                .zip(&n.call.order)
                .map(|(expr, &(asc, nulls_first))| {
                    PhysicalSortExpr::new(
                        expr,
                        SortOptions {
                            descending: !asc,
                            nulls_first,
                        },
                    )
                }),
        );
        let forward = n
            .call
            .output
            .iter()
            .map(|(_, field)| match field {
                Output::Forward(c) => source.index_of_column(c).map(Some),
                Output::Added(_) => Ok(None),
            })
            .collect::<Result<Vec<_>>>()?;
        let properties = Arc::new(PlanProperties::new(
            EquivalenceProperties::new(Arc::new(n.schema.as_arrow().clone())),
            Partitioning::UnknownPartitioning(1),
            EmissionType::Final,
            Boundedness::Bounded,
        ));
        Ok(Some(Arc::new(Exec {
            input,
            args,
            forward,
            order,
            properties,
            function: n.function.clone(),
            call: n.call.clone(),
        })))
    }
}

impl DisplayAs for Exec {
    fn fmt_as(&self, _: DisplayFormatType, f: &mut fmt::Formatter) -> fmt::Result {
        write!(
            f,
            "ExternalTableExec: {}#{}",
            self.function.id(),
            self.call.occurrence
        )
    }
}

impl ExecutionPlan for Exec {
    fn name(&self) -> &str {
        "ExternalTableExec"
    }
    fn properties(&self) -> &Arc<PlanProperties> {
        &self.properties
    }
    fn input_distribution_requirements(&self) -> InputDistributionRequirements {
        InputDistributionRequirements::new(
            self.input
                .iter()
                .map(|_| Distribution::SinglePartition)
                .collect(),
        )
    }
    fn required_input_ordering(&self) -> Vec<Option<OrderingRequirements>> {
        self.input
            .iter()
            .map(|_| self.order.clone().map(Into::into))
            .collect()
    }
    fn children(&self) -> Vec<&Arc<dyn ExecutionPlan>> {
        self.input.iter().collect()
    }
    fn apply_expressions(
        &self,
        f: &mut dyn FnMut(&Arc<dyn PhysicalExpr>) -> Result<TreeNodeRecursion>,
    ) -> Result<TreeNodeRecursion> {
        for expr in self.args.iter().chain(
            self.order
                .iter()
                .flat_map(|order| order.iter().map(|key| &key.expr)),
        ) {
            if f(expr)? == TreeNodeRecursion::Stop {
                return Ok(TreeNodeRecursion::Stop);
            }
        }
        Ok(TreeNodeRecursion::Continue)
    }
    fn with_new_children(
        self: Arc<Self>,
        children: Vec<Arc<dyn ExecutionPlan>>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        self.replace_children(
            children,
            ReplaceChildrenOptions::new(ChildrenPropertiesMode::Recompute),
        )
    }
    fn replace_children(
        self: Arc<Self>,
        mut children: Vec<Arc<dyn ExecutionPlan>>,
        _: ReplaceChildrenOptions,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        if children.len() != usize::from(self.input.is_some())
            || children
                .first()
                .zip(self.input.as_ref())
                .is_some_and(|(a, b)| {
                    a.schema() != b.schema() || a.properties().boundedness != Boundedness::Bounded
                })
        {
            return plan_err!("Invalid replacement input to external table function");
        }
        Ok(Arc::new(Self {
            input: children.pop(),
            args: self.args.clone(),
            order: self.order.clone(),
            properties: self.properties.clone(),
            function: self.function.clone(),
            call: self.call.clone(),
            forward: self.forward.clone(),
        }))
    }
    fn execute(
        &self,
        partition: usize,
        ctx: Arc<TaskContext>,
    ) -> Result<SendableRecordBatchStream> {
        if partition != 0 {
            return exec_err!("External table function has only one partition");
        }
        let input = self.input.clone();
        let schema = self.schema();
        let out = schema.clone();
        let function = self.function.clone();
        let call = self.call.clone();
        let args = self.args.clone();
        let forward = self.forward.clone();
        let stream = futures::stream::once(async move {
            let memory = MemoryConsumer::new(avenger_datafusion_shared::EXTERNAL_TABLE)
                .register(ctx.memory_pool());
            let mut batches = Vec::new();
            let mut rows = 0;
            let mut bytes = 0;
            let source = if let Some(plan) = input {
                if plan.properties().output_partitioning().partition_count() != 1 {
                    return exec_err!("Expected a single input partition");
                }
                let mut stream = plan.execute(0, ctx.clone())?;
                while let Some(batch) = stream.next().await {
                    let batch = batch?;
                    rows = limit(rows, batch.num_rows(), MAX_ROWS)?;
                    if batch.num_rows() == 0 {
                        continue;
                    }
                    for column in batch.columns() {
                        bytes = limit(bytes, gather::logical_bytes(column)?, MAX_BYTES)?;
                    }
                    memory.try_grow(batch.get_array_memory_size())?;
                    batches.push(batch);
                }
                let batch = if batches.len() == 1 {
                    batches.pop().unwrap()
                } else if plan.schema().fields().is_empty() {
                    empty(rows)?
                } else {
                    memory.try_grow(bytes.max(memory.size()))?;
                    concat_batches(&plan.schema(), &batches)?
                };
                drop(batches);
                memory.try_resize(batch.get_array_memory_size())?;
                batch
            } else {
                empty(0)?
            };
            let one = empty(1)?;
            let mut values = Vec::new();
            let mut sent = 0;
            for (arg, (_, scalar)) in args.iter().zip(call.layout.values()) {
                let value = arg.evaluate(if scalar { &one } else { &source })?;
                let value = if scalar {
                    let value = match value {
                        ColumnarValue::Scalar(v) => v,
                        ColumnarValue::Array(a) if a.len() == 1 => {
                            datafusion::common::ScalarValue::try_from_array(&a, 0)?
                        }
                        _ => return exec_err!("Expected one scalar table argument"),
                    };
                    sent = limit(sent, value.size(), MAX_BYTES)?;
                    memory.try_grow(value.size())?;
                    ColumnarValue::Scalar(value)
                } else {
                    let array = value.into_array(rows)?;
                    sent = limit(sent, gather::logical_bytes(&array)?, MAX_BYTES)?;
                    ColumnarValue::Array(array)
                };
                values.push(value);
            }
            // Direct reads already share storage with the retained input.
            for value in &values {
                if let ColumnarValue::Array(array) = value {
                    if !source.columns().iter().any(|a| Arc::ptr_eq(a, array)) {
                        memory.try_grow(array.get_array_memory_size())?;
                    }
                }
            }
            let reply = function.invoke(&ctx, &call.layout, rows, &values)?;
            let count = reply.validate(&call.layout, rows)?;
            let mut size = reply.bytes()?;
            if let Some(indices) = &reply.indices {
                for i in forward.iter().flatten() {
                    size = limit(
                        size,
                        gather::estimate(source.column(*i), indices)?,
                        MAX_BYTES,
                    )?;
                }
            }
            memory.try_grow(size)?;
            let columns = call
                .output
                .iter()
                .zip(&forward)
                .map(|((_, column), index)| match column {
                    Output::Forward(_) => take(
                        source.column(index.unwrap()).as_ref(),
                        reply.indices.as_ref().unwrap(),
                        None,
                    )
                    .map_err(Into::into),
                    Output::Added(i) => Ok(reply.columns[*i].clone()),
                })
                .collect::<Result<Vec<_>>>()?;
            Ok(RecordBatch::try_new_with_options(
                out,
                columns,
                &RecordBatchOptions::new().with_row_count(Some(count)),
            )?)
        });
        Ok(Box::pin(RecordBatchStreamAdapter::new(schema, stream)))
    }
}

fn empty(rows: usize) -> Result<RecordBatch> {
    Ok(RecordBatch::try_new_with_options(
        Arc::new(Schema::empty()),
        Vec::new(),
        &RecordBatchOptions::new().with_row_count(Some(rows)),
    )?)
}

fn limit(current: usize, extra: usize, max: usize) -> Result<usize> {
    match current.checked_add(extra) {
        Some(n) if n <= max => Ok(n),
        _ => exec_err!("External table function exceeds limit of {max}"),
    }
}

impl Reply {
    fn bytes(&self) -> Result<usize> {
        let start = self
            .indices
            .as_ref()
            .map_or(0, Array::get_buffer_memory_size);
        self.columns
            .iter()
            .try_fold(limit(0, start, MAX_BYTES)?, |size, a| {
                limit(size, a.get_buffer_memory_size(), MAX_BYTES)
            })
    }
    pub fn validate(&self, layout: &Layout, rows: usize) -> Result<usize> {
        if self.indices.is_some() != layout.gather || self.columns.len() != layout.outputs.len() {
            return exec_err!("Unexpected external table result shape");
        }
        let count = match &self.indices {
            Some(map) => {
                limit(0, map.len(), MAX_ROWS)?;
                if map.null_count() != 0 || map.values().iter().any(|&n| n as usize >= rows) {
                    return exec_err!("Invalid source row index in external table result");
                }
                map.len()
            }
            None => self.columns.first().map_or(0, |a| a.len()),
        };
        limit(0, count, MAX_ROWS)?;
        self.bytes()?;
        for (array, (name, ty)) in self.columns.iter().zip(&layout.outputs) {
            if array.len() != count || *array.data_type() != ty.arrow() {
                return exec_err!("Invalid result column {name}");
            }
            array.to_data().validate_full()?;
        }
        Ok(count)
    }
}

mod field_ref {
    use super::*;
    use datafusion::common::TableReference;
    pub fn serialize<S: serde::Serializer>(
        c: &Column,
        s: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        let relation = c
            .relation
            .as_ref()
            .map(|r| (r.catalog(), r.schema(), r.table()));
        (relation, &c.name).serialize(s)
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        d: D,
    ) -> std::result::Result<Column, D::Error> {
        type Relation = (Option<String>, Option<String>, String);
        let (relation, name) = <(Option<Relation>, String)>::deserialize(d)?;
        let relation = match relation {
            Some((Some(c), Some(s), t)) => Some(TableReference::full(c, s, t)),
            Some((None, Some(s), t)) => Some(TableReference::partial(s, t)),
            Some((None, None, t)) => Some(TableReference::bare(t)),
            None => None,
            _ => {
                return Err(serde::de::Error::custom(
                    "invalid forwarded field qualifier",
                ))
            }
        };
        Ok(Column::new(relation, name))
    }
}

/// Keep the full wire contract while pruning unused host gathers. Only a
/// direct projection or aggregate supplies a complete set of output reads.
#[derive(Debug)]
pub struct Prune;
impl datafusion::optimizer::OptimizerRule for Prune {
    fn name(&self) -> &str {
        "prune_external_table"
    }
    fn apply_order(&self) -> Option<datafusion::optimizer::ApplyOrder> {
        Some(datafusion::optimizer::ApplyOrder::TopDown)
    }
    fn rewrite(
        &self,
        plan: LogicalPlan,
        _: &dyn datafusion::optimizer::OptimizerConfig,
    ) -> Result<datafusion::common::tree_node::Transformed<LogicalPlan>> {
        use datafusion::common::tree_node::Transformed;
        if !matches!(
            &plan,
            LogicalPlan::Projection(_) | LogicalPlan::Aggregate(_)
        ) {
            return Ok(Transformed::no(plan));
        }
        let inputs = plan.inputs();
        let Some(LogicalPlan::Extension(ext)) = inputs.first() else {
            return Ok(Transformed::no(plan));
        };
        let Some(n) = ext.node.as_any().downcast_ref::<Node>() else {
            return Ok(Transformed::no(plan));
        };
        let mut keep = std::collections::BTreeSet::new();
        for expr in plan.expressions() {
            if !local_columns(&expr) {
                return Ok(Transformed::no(plan));
            }
            for column in expr.column_refs() {
                let Some(i) = n.schema.maybe_index_of_column(column) else {
                    return Ok(Transformed::no(plan));
                };
                keep.insert(i);
            }
        }
        if keep.len() == n.call.output.len() {
            return Ok(Transformed::no(plan));
        }
        let mut call = n.call.clone();
        call.output = keep.iter().map(|i| n.call.output[*i].clone()).collect();
        let node = Node::try_new(n.function.clone(), call, n.input.clone(), n.args.clone())?;
        let child = LogicalPlan::Extension(datafusion::logical_expr::Extension {
            node: Arc::new(node),
        });
        Ok(Transformed::yes(
            plan.with_new_exprs(plan.expressions(), vec![child])?,
        ))
    }
}

fn local_columns(expr: &Expr) -> bool {
    !expr
        .exists(|e| {
            Ok(matches!(
                e,
                Expr::ScalarSubquery(_)
                    | Expr::InSubquery(_)
                    | Expr::Exists(_)
                    | Expr::OuterReferenceColumn(..)
            ))
        })
        .unwrap_or(true)
}

/// The declaration has no concrete widths, caller aliases or source ordinals.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Signature {
    pub inputs: Vec<(String, Input)>,
    pub gather: bool,
    pub outputs: Vec<(String, ValueType)>,
    /// The declared parameters and return clause, including defaults and exclusions.
    pub declaration: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Input {
    Rows,
    Column(Option<ValueType>),
    Columns(Option<ValueType>),
    Scalar(ValueType),
}
impl Signature {
    pub fn validate(&self, typed: bool) -> Result<()> {
        let mut left = 1024;
        let mut names = std::collections::HashSet::new();
        let mut sources = 0;
        let mut requires = self.gather;
        for (name, role) in &self.inputs {
            if name.is_empty() || !names.insert(name.to_ascii_lowercase()) {
                return plan_err!("Duplicate or unnamed table parameter");
            }
            let ty = match role {
                Input::Rows => {
                    sources += 1;
                    continue;
                }
                Input::Scalar(t) => Some(t),
                Input::Column(t) | Input::Columns(t) => {
                    requires = true;
                    t.as_ref()
                }
            };
            if let Some(ty) = ty {
                ty.validate(1, &mut left)?;
            } else if typed {
                return plan_err!("Wasm selectors require an explicit type");
            }
        }
        if self.inputs.len() > 1024
            || sources > 1
            || (requires && sources == 0)
            || (!self.gather && self.outputs.is_empty())
        {
            return plan_err!("Invalid external table signature");
        }
        names.clear();
        for (name, ty) in &self.outputs {
            if name.is_empty() || !names.insert(name.to_ascii_lowercase()) {
                return plan_err!("Duplicate or unnamed external result field {name}");
            }
            ty.validate(1, &mut left)?;
        }
        Ok(())
    }
    pub fn check(&self, layout: &Layout) -> Result<()> {
        let mut left = 1024;
        for (ty, _) in layout.values() {
            ty.validate(1, &mut left)?;
        }
        if self.gather != layout.gather
            || self.outputs != layout.outputs
            || self.inputs.len() != layout.inputs.len()
            || !self
                .inputs
                .iter()
                .zip(&layout.inputs)
                .all(|((_, expected), actual)| match (expected, actual) {
                    (Input::Rows, Role::Rows) => true,
                    (Input::Scalar(a), Role::Scalar(b)) => a == b,
                    (Input::Column(a), Role::Column(b)) => a.as_ref().is_none_or(|t| t == b),
                    (Input::Columns(a), Role::Columns(b)) => {
                        a.as_ref().is_none_or(|t| b.iter().all(|v| t == v))
                    }
                    _ => false,
                })
        {
            return plan_err!("External table layout does not match the declaration");
        }
        Ok(())
    }
}
