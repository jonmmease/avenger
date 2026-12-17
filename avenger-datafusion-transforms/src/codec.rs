//! The transforms in a plan that travels, such as to a page: each function travels by its name
//! and the bytes of its state, and a [`TableFunctionNode`] by the bytes of the transform of each
//! of its partitions, its partition columns, and its schema, with its input as its child. A call
//! of `MATCH_RECOGNIZE`, and a call of `impute` whose values wait for the parameters of its plan,
//! travel as the calls, which a reader plans again. A front end that sends its plans, such as
//! avenger-sql, calls these from its codec.

use std::{collections::HashMap, sync::Arc};

use datafusion::{
    arrow::datatypes::{DataType, Field, Schema},
    common::{Column, DFSchema, DFSchemaRef, Result, ScalarValue, exec_datafusion_err},
    logical_expr::{AggregateUDF, Expr, LogicalPlan, ScalarUDF, UserDefinedLogicalNode, WindowUDF},
};
use datafusion_proto_common as protobuf;
use prost::Message;

use crate::{
    bin,
    impute::{self, Fill, GapKind, Gaps, ImputeCall, ImputeTransform, Named, Spec, Stat, Step},
    match_recognize::{self, Anchor, MatchRecognizeCall, Pattern, Skip},
    stack,
    table_function::{PartitionTransform, TableFunctionNode, TableTransform},
    timeunit::functions as timeunit,
    utils::{self, MakeStruct},
};

fn invalid(error: impl std::fmt::Display) -> datafusion::common::DataFusionError {
    exec_datafusion_err!("the bytes of a transform: {error}")
}

fn scalar(value: &ScalarValue) -> Result<protobuf::ScalarValue> {
    protobuf::ScalarValue::try_from(value).map_err(invalid)
}

fn value(proto: &protobuf::ScalarValue) -> Result<ScalarValue> {
    ScalarValue::try_from(proto).map_err(invalid)
}

fn values(values: &[ScalarValue]) -> Result<Vec<protobuf::ScalarValue>> {
    values.iter().map(scalar).collect()
}

fn scalars(protos: &[protobuf::ScalarValue]) -> Result<Vec<ScalarValue>> {
    protos.iter().map(value).collect()
}

fn indices(indices: &[usize]) -> Vec<u64> {
    indices.iter().map(|index| *index as u64).collect()
}

fn usizes(indices: &[u64]) -> Vec<usize> {
    indices.iter().map(|index| *index as usize).collect()
}

/// The transforms' scalar functions without state.
fn stateless_udfs() -> [Arc<ScalarUDF>; 4] {
    [
        Arc::new(bin::BIN_PARAMS.clone()),
        Arc::new(bin::BIN_APPLY.clone()),
        Arc::new(timeunit::TIMEUNIT.clone()),
        Arc::new(timeunit::APPLY.clone()),
    ]
}

/// A struct of a field, as `MakeStruct` makes it.
#[derive(Clone, PartialEq, Message)]
struct StructBytes {
    #[prost(message, optional, tag = "1")]
    fields: Option<protobuf::Schema>,
    #[prost(bool, tag = "2")]
    nullable: bool,
    #[prost(map = "string, string", tag = "3")]
    metadata: HashMap<String, String>,
}

/// The bytes of the state of `udf`, when it is one of the transforms' scalar functions.
pub fn encode_udf(udf: &ScalarUDF) -> Option<Result<Vec<u8>>> {
    let inner = udf.inner().as_ref() as &dyn std::any::Any;
    if let Some(make) = inner.downcast_ref::<MakeStruct>() {
        let schema = Schema::new(make.fields.clone());
        return Some(
            protobuf::Schema::try_from(&schema)
                .map_err(invalid)
                .map(|fields| {
                    StructBytes {
                        fields: Some(fields),
                        nullable: make.nullable,
                        metadata: make.metadata.clone().into_iter().collect(),
                    }
                    .encode_to_vec()
                }),
        );
    }
    (stateless_udfs().iter())
        .any(|function| function.name() == udf.name())
        .then(|| Ok(Vec::new()))
}

/// The transforms' scalar function named `name` with the state `bytes`, when it is one of theirs.
pub fn decode_udf(name: &str, bytes: &[u8]) -> Option<Result<Arc<ScalarUDF>>> {
    if name == "__make_struct" || name == "__make_nullable_struct" {
        return Some((|| {
            let decoded = StructBytes::decode(bytes).map_err(invalid)?;
            let fields = decoded
                .fields
                .ok_or_else(|| invalid("a struct without fields"))?;
            let schema = Schema::try_from(&fields).map_err(invalid)?;
            let field = Field::new(
                "",
                DataType::Struct(schema.fields().clone()),
                decoded.nullable,
            )
            .with_metadata(decoded.metadata);
            Ok(Arc::new(utils::struct_udf(&field)))
        })());
    }
    (stateless_udfs().into_iter())
        .find(|function| function.name() == name)
        .map(Ok)
}

/// The bytes of the state of `udaf`, when it is one of the transforms' aggregate functions.
pub fn encode_udaf(udaf: &AggregateUDF) -> Option<Result<Vec<u8>>> {
    (udaf.name() == timeunit::CHOOSE.name()).then(|| Ok(Vec::new()))
}

/// The transforms' aggregate function named `name`, when it is one of theirs.
pub fn decode_udaf(name: &str, _bytes: &[u8]) -> Option<Result<Arc<AggregateUDF>>> {
    (name == timeunit::CHOOSE.name()).then(|| Ok(Arc::new(timeunit::CHOOSE.clone())))
}

/// The bytes of the state of `udwf`, when it is one of the transforms' window functions.
pub fn encode_udwf(udwf: &WindowUDF) -> Option<Result<Vec<u8>>> {
    let inner = udwf.inner().as_ref() as &dyn std::any::Any;
    inner
        .downcast_ref::<stack::StackWindow>()
        .map(|_| Ok(Vec::new()))
}

/// The transforms' window function named `name`, when it is one of theirs.
pub fn decode_udwf(name: &str, _bytes: &[u8]) -> Option<Result<Arc<WindowUDF>>> {
    let stack = stack::window();
    (name == stack.name()).then_some(Ok(stack))
}

/// The first byte of the bytes of a [`TableFunctionNode`].
const TABLE_FUNCTION: u8 = 1;

/// A [`TableFunctionNode`] without its input: its transform by its kind and its bytes, its
/// partition columns, its schema, and the names of the columns of its input, by whose positions
/// the transform reads them.
#[derive(Clone, PartialEq, Message)]
struct TableFunctionBytes {
    #[prost(string, tag = "1")]
    kind: String,
    #[prost(bytes = "vec", tag = "2")]
    transform: Vec<u8>,
    #[prost(message, repeated, tag = "3")]
    partition_by: Vec<protobuf::Column>,
    #[prost(message, optional, tag = "4")]
    schema: Option<protobuf::DfSchema>,
    #[prost(string, repeated, tag = "5")]
    input: Vec<String>,
}

const IMPUTE: &str = "impute";

/// The transform of a table function's node that a reader decoded: the transform of each
/// partition, as the node's planner made it where the plan was written, with the schema of its
/// result. Its arguments are bound into the transform, so it has none.
#[derive(Debug, Clone)]
struct Resolved {
    kind: String,
    bytes: Vec<u8>,
    transform: Arc<dyn PartitionTransform>,
    schema: DFSchemaRef,
    /// The names of the columns of the input, which the transform reads by position.
    input: Vec<String>,
}

impl PartialEq for Resolved {
    fn eq(&self, other: &Self) -> bool {
        self.kind == other.kind && self.bytes == other.bytes && self.input == other.input
    }
}

impl std::hash::Hash for Resolved {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (&self.kind, &self.bytes, &self.input).hash(state);
    }
}

/// The names of the columns of `schema`, in order.
fn names(schema: &DFSchema) -> Vec<String> {
    let fields = schema.fields().iter();
    fields.map(|field| field.name().clone()).collect()
}

impl TableTransform for Resolved {
    fn name(&self) -> &'static str {
        "Impute"
    }

    fn arguments(&self) -> Vec<Expr> {
        Vec::new()
    }

    fn with_arguments(&self, _arguments: Vec<Expr>) -> Result<Arc<dyn TableTransform>> {
        Ok(Arc::new(self.clone()))
    }

    fn schema(&self, _input: &DFSchema, _partition_by: &[Column]) -> Result<DFSchemaRef> {
        Ok(self.schema.clone())
    }

    fn partition_transform(&self, input: &DFSchema) -> Result<Arc<dyn PartitionTransform>> {
        // The transform reads its input's columns by position, so the input has the columns
        // that it had where the plan was written.
        if names(input) != self.input {
            return Err(invalid(format!(
                "a table function over the columns {:?}, which read {:?} where its plan was written",
                names(input),
                self.input
            )));
        }
        Ok(self.transform.clone())
    }

    fn fmt_for_explain(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{:?}", self.transform)
    }
}

/// The first byte of the bytes of a call of `impute` whose values wait for the parameters of
/// its plan.
const IMPUTE_CALL: u8 = 2;

/// The first byte of the bytes of a call of `MATCH_RECOGNIZE`.
const MATCH_CALL: u8 = 3;

/// A call of `impute` with a placeholder among its values, as [`ImputeCall`] holds it: its
/// columns, and its named arguments with their expressions, which the plan that reads it binds.
#[derive(Clone, PartialEq, Message)]
struct ImputeCallBytes {
    #[prost(message, optional, tag = "1")]
    key: Option<protobuf::Column>,
    #[prost(message, repeated, tag = "2")]
    groups: Vec<protobuf::Column>,
    #[prost(message, optional, tag = "3")]
    value: Option<protobuf::Column>,
    #[prost(message, repeated, tag = "4")]
    named: Vec<NamedBytes>,
}

/// A named argument of a call of `impute`, as [`Named`] holds it.
#[derive(Clone, PartialEq, Message)]
struct NamedBytes {
    #[prost(string, tag = "1")]
    name: String,
    /// value, list, name, or columns.
    #[prost(string, tag = "2")]
    kind: String,
    /// The expression of a value, or the expressions of a list, each as DataFusion's message of
    /// an expression.
    #[prost(bytes = "vec", repeated, tag = "3")]
    exprs: Vec<Vec<u8>>,
    /// The name of a `flag`.
    #[prost(string, tag = "4")]
    text: String,
    /// The columns of a `partition_by`.
    #[prost(message, repeated, tag = "5")]
    columns: Vec<protobuf::Column>,
}

/// The bytes of the expression `expr` of a constant or of a placeholder.
fn expr_bytes(expr: &Expr) -> Result<Vec<u8>> {
    use datafusion_proto::logical_plan::{DefaultLogicalExtensionCodec, to_proto::serialize_expr};
    let node = serialize_expr(expr, &DefaultLogicalExtensionCodec {}).map_err(invalid)?;
    Ok(node.encode_to_vec())
}

/// The expression of `bytes`, which [`expr_bytes`] wrote.
fn expr_of(bytes: &[u8]) -> Result<Expr> {
    use datafusion::execution::TaskContext;
    use datafusion_proto::{
        logical_plan::{DefaultLogicalExtensionCodec, from_proto::parse_expr},
        protobuf::LogicalExprNode,
    };
    let node = LogicalExprNode::decode(bytes).map_err(invalid)?;
    parse_expr(
        &node,
        &TaskContext::default(),
        &DefaultLogicalExtensionCodec {},
    )
    .map_err(invalid)
}

/// The bytes of the call of `impute` of `node`, when a value of the call holds a placeholder: a
/// parameter that the plan has not bound, as a variable that a run of a page binds. The call
/// travels as it was planned, and the plan that reads it binds it.
fn impute_call_bytes(node: &TableFunctionNode) -> Option<Result<Vec<u8>>> {
    let transform = (node.transform.as_any()).downcast_ref::<ImputeTransform>()?;
    let exprs = transform
        .value_arguments
        .iter()
        .flat_map(|(_, _, named)| match named {
            Named::Value(expr) => std::slice::from_ref(expr),
            Named::List(list) => list.as_slice(),
            Named::Name(_) | Named::Columns(_) => &[],
        });
    let placeholder = |expr: &Expr| {
        use datafusion::common::tree_node::TreeNode;
        expr.exists(|expr| Ok(matches!(expr, Expr::Placeholder(_))))
            .unwrap_or(false)
    };
    if !exprs.clone().any(placeholder) {
        return None;
    }
    Some((|| {
        let mut named = Vec::new();
        for (_, name, arg) in &transform.value_arguments {
            let (kind, exprs) = match arg {
                Named::Value(expr) => ("value", vec![expr_bytes(expr)?]),
                Named::List(list) => ("list", list.iter().map(expr_bytes).collect::<Result<_>>()?),
                Named::Name(_) | Named::Columns(_) => continue,
            };
            named.push(NamedBytes {
                name: name.clone(),
                kind: kind.to_string(),
                exprs,
                ..NamedBytes::default()
            });
        }
        if let Some(flag) = &transform.flag {
            named.push(NamedBytes {
                name: "flag".to_string(),
                kind: "name".to_string(),
                text: flag.clone(),
                ..NamedBytes::default()
            });
        }
        if !node.partition_by.is_empty() {
            named.push(NamedBytes {
                name: "partition_by".to_string(),
                kind: "columns".to_string(),
                columns: node.partition_by.iter().map(Into::into).collect(),
                ..NamedBytes::default()
            });
        }
        let bytes = ImputeCallBytes {
            key: Some((&transform.key).into()),
            groups: transform.groupby.iter().map(Into::into).collect(),
            value: Some((&transform.val).into()),
            named,
        };
        let mut buf = vec![IMPUTE_CALL];
        bytes.encode(&mut buf).map_err(invalid)?;
        Ok(buf)
    })())
}

/// The node of the call of `impute` of `bytes` over `input`, planned as the call was.
fn impute_call_of(bytes: &[u8], input: &LogicalPlan) -> Result<Arc<dyn UserDefinedLogicalNode>> {
    let decoded = ImputeCallBytes::decode(bytes).map_err(invalid)?;
    let column = |column: Option<protobuf::Column>| {
        column.map(Column::from).ok_or_else(|| invalid("no column"))
    };
    let mut named = Vec::new();
    for arg in decoded.named {
        let exprs = || {
            arg.exprs
                .iter()
                .map(|bytes| expr_of(bytes))
                .collect::<Result<Vec<_>>>()
        };
        let value = match arg.kind.as_str() {
            "value" => match exprs()?.pop() {
                Some(expr) => Named::Value(expr),
                None => return Err(invalid("no expression of a value")),
            },
            "list" => Named::List(exprs()?),
            "name" => Named::Name(arg.text),
            "columns" => Named::Columns(arg.columns.iter().map(Column::from).collect()),
            kind => return Err(invalid(format!("the argument kind {kind}"))),
        };
        named.push((arg.name, value));
    }
    let call = ImputeCall {
        key: column(decoded.key)?,
        groups: decoded.groups.iter().map(Column::from).collect(),
        value: column(decoded.value)?,
        named,
    };
    match impute::plan(input.clone(), call).map_err(|error| invalid(error.message))? {
        LogicalPlan::Extension(extension) => Ok(extension.node),
        plan => Err(invalid(format!("a call of impute planned as {plan:?}"))),
    }
}

/// The bytes of `node` without its input, when it is a [`TableFunctionNode`]: its transform as
/// the transform of each partition, with the plan's parameters bound, or the call of an
/// `impute` whose values hold a parameter that the plan has not bound.
pub fn encode_node(node: &dyn UserDefinedLogicalNode) -> Option<Result<Vec<u8>>> {
    let node = node.as_any().downcast_ref::<TableFunctionNode>()?;
    if let Some(call) = impute_call_bytes(node) {
        return Some(call);
    }
    if let Some(call) = match_recognize::call_of(node) {
        return Some(match_call_bytes(&call));
    }
    Some((|| {
        let input = node.input.schema();
        let transform = node.transform.partition_transform(input)?;
        let (kind, transform) = transform_bytes(transform.as_ref())?;
        let bytes = TableFunctionBytes {
            kind: kind.to_string(),
            transform,
            partition_by: node.partition_by.iter().map(Into::into).collect(),
            schema: Some(protobuf::DfSchema::try_from(&node.schema).map_err(invalid)?),
            input: names(input),
        };
        let mut buf = vec![TABLE_FUNCTION];
        bytes.encode(&mut buf).map_err(invalid)?;
        Ok(buf)
    })())
}

/// The [`TableFunctionNode`] of `bytes` over its decoded input, the one of `inputs`, when
/// `bytes` are a table function's.
pub fn decode_node(
    bytes: &[u8],
    inputs: &[LogicalPlan],
) -> Option<Result<Arc<dyn UserDefinedLogicalNode>>> {
    if let Some((&IMPUTE_CALL, bytes)) = bytes.split_first() {
        let [input] = inputs else {
            return Some(Err(invalid("a call of impute has one input")));
        };
        return Some(impute_call_of(bytes, input));
    }
    if let Some((&MATCH_CALL, bytes)) = bytes.split_first() {
        let [input] = inputs else {
            return Some(Err(invalid("a call of MATCH_RECOGNIZE has one input")));
        };
        return Some(match_call_of(bytes, input));
    }
    let (&TABLE_FUNCTION, bytes) = bytes.split_first()? else {
        return None;
    };
    Some((|| {
        let decoded = TableFunctionBytes::decode(bytes).map_err(invalid)?;
        let [input] = inputs else {
            return Err(invalid(format!(
                "{} inputs of a table function",
                inputs.len()
            )));
        };
        let schema = decoded.schema.ok_or_else(|| invalid("no schema"))?;
        let schema = DFSchemaRef::try_from(schema).map_err(invalid)?;
        let transform: Arc<dyn PartitionTransform> = match decoded.kind.as_str() {
            IMPUTE => Arc::new(impute_of(&decoded.transform)?),
            kind => return Err(invalid(format!("the transform {kind}"))),
        };
        let resolved = Resolved {
            kind: decoded.kind,
            bytes: decoded.transform,
            transform,
            schema,
            input: decoded.input,
        };
        let partition_by = decoded.partition_by.iter().map(Column::from).collect();
        let node = TableFunctionNode::try_new(input.clone(), partition_by, Arc::new(resolved))?;
        Ok(Arc::new(node) as Arc<dyn UserDefinedLogicalNode>)
    })())
}

fn transform_bytes(transform: &dyn PartitionTransform) -> Result<(&'static str, Vec<u8>)> {
    let any = transform.as_any();
    if let Some(spec) = any.downcast_ref::<Spec>() {
        return Ok((IMPUTE, impute_bytes(spec)?));
    }
    Err(invalid(format!("no codec of the transform {transform:?}")))
}

/// What `impute` imputes, as [`Spec`] holds it.
#[derive(Clone, PartialEq, Message)]
struct ImputeBytes {
    #[prost(uint64, tag = "1")]
    key: u64,
    #[prost(uint64, repeated, tag = "2")]
    groups: Vec<u64>,
    #[prost(uint64, tag = "3")]
    val: u64,
    /// The value of `value =>`, or none for a statistic.
    #[prost(message, optional, tag = "4")]
    fill_value: Option<protobuf::ScalarValue>,
    /// The statistic of `method =>`: avg, median, min, or max.
    #[prost(string, tag = "5")]
    fill_stat: String,
    #[prost(bool, tag = "6")]
    framed: bool,
    #[prost(int64, optional, tag = "7")]
    frame_start: Option<i64>,
    #[prost(int64, optional, tag = "8")]
    frame_end: Option<i64>,
    #[prost(bool, tag = "9")]
    has_keys: bool,
    #[prost(message, repeated, tag = "10")]
    keys: Vec<protobuf::ScalarValue>,
    #[prost(message, repeated, tag = "11")]
    extra_keys: Vec<protobuf::ScalarValue>,
    #[prost(message, optional, tag = "12")]
    gaps: Option<GapsBytes>,
}

/// The gaps that `fill_gaps` fills, as [`Gaps`] holds them.
#[derive(Clone, PartialEq, Message)]
struct GapsBytes {
    /// time_unit, interval, date, or number.
    #[prost(string, tag = "1")]
    kind: String,
    #[prost(message, optional, tag = "2")]
    start: Option<protobuf::ScalarValue>,
    #[prost(message, optional, tag = "3")]
    end: Option<protobuf::ScalarValue>,
    #[prost(message, optional, tag = "4")]
    width: Option<protobuf::ScalarValue>,
    #[prost(string, optional, tag = "5")]
    unit: Option<String>,
}

const STATS: [(Stat, &str); 4] = [
    (Stat::Avg, "avg"),
    (Stat::Median, "median"),
    (Stat::Min, "min"),
    (Stat::Max, "max"),
];

const GAP_KINDS: [(GapKind, &str); 4] = [
    (GapKind::TimeUnit, "time_unit"),
    (GapKind::Interval, "interval"),
    (GapKind::Date, "date"),
    (GapKind::Number, "number"),
];

fn impute_bytes(spec: &Spec) -> Result<Vec<u8>> {
    let mut bytes = ImputeBytes {
        key: spec.key as u64,
        groups: indices(&spec.groups),
        val: spec.val as u64,
        has_keys: spec.keys.is_some(),
        keys: values(spec.keys.as_deref().unwrap_or_default())?,
        extra_keys: values(&spec.extra_keys)?,
        ..ImputeBytes::default()
    };
    match &spec.fill {
        Fill::Value(fill) => bytes.fill_value = Some(scalar(fill)?),
        Fill::Stat { stat, frame } => {
            bytes.fill_stat = (STATS.iter())
                .find(|(known, _)| known == stat)
                .map(|(_, name)| name.to_string())
                .expect("a statistic of STATS");
            bytes.framed = frame.is_some();
            if let Some((start, end)) = frame {
                (bytes.frame_start, bytes.frame_end) = (*start, *end);
            }
        }
    }
    if let Some(gaps) = &spec.gaps {
        let (width, unit) = match &gaps.step {
            Some(Step::Width(width)) => (Some(scalar(width)?), None),
            Some(Step::Unit(unit)) => (None, Some(unit.clone())),
            None => (None, None),
        };
        bytes.gaps = Some(GapsBytes {
            kind: (GAP_KINDS.iter())
                .find(|(known, _)| *known == gaps.kind)
                .map(|(_, name)| name.to_string())
                .expect("a kind of GAP_KINDS"),
            start: gaps.start.as_ref().map(scalar).transpose()?,
            end: gaps.end.as_ref().map(scalar).transpose()?,
            width,
            unit,
        });
    }
    Ok(bytes.encode_to_vec())
}

fn impute_of(bytes: &[u8]) -> Result<Spec> {
    let decoded = ImputeBytes::decode(bytes).map_err(invalid)?;
    let fill = match &decoded.fill_value {
        Some(fill) => Fill::Value(value(fill)?),
        None => Fill::Stat {
            stat: (STATS.iter())
                .find(|(_, name)| *name == decoded.fill_stat)
                .map(|(stat, _)| *stat)
                .ok_or_else(|| invalid(format!("the statistic {}", decoded.fill_stat)))?,
            frame: decoded
                .framed
                .then_some((decoded.frame_start, decoded.frame_end)),
        },
    };
    let gaps = match &decoded.gaps {
        Some(gaps) => Some(Gaps {
            kind: (GAP_KINDS.iter())
                .find(|(_, name)| *name == gaps.kind)
                .map(|(kind, _)| *kind)
                .ok_or_else(|| invalid(format!("the kind of gaps {}", gaps.kind)))?,
            start: gaps.start.as_ref().map(value).transpose()?,
            end: gaps.end.as_ref().map(value).transpose()?,
            step: match (&gaps.width, &gaps.unit) {
                (Some(width), _) => Some(Step::Width(value(width)?)),
                (None, Some(unit)) => Some(Step::Unit(unit.clone())),
                (None, None) => None,
            },
        }),
        None => None,
    };
    Ok(Spec {
        key: decoded.key as usize,
        groups: usizes(&decoded.groups),
        val: decoded.val as usize,
        fill,
        keys: decoded
            .has_keys
            .then(|| scalars(&decoded.keys))
            .transpose()?,
        extra_keys: scalars(&decoded.extra_keys)?,
        gaps,
    })
}

/// A call of `MATCH_RECOGNIZE`, as [`MatchRecognizeCall`] holds it.
#[derive(Clone, PartialEq, Message)]
struct MatchCallBytes {
    #[prost(message, repeated, tag = "1")]
    partition_by: Vec<protobuf::Column>,
    #[prost(message, optional, tag = "2")]
    position: Option<protobuf::Column>,
    #[prost(message, repeated, tag = "3")]
    variables: Vec<protobuf::Column>,
    #[prost(string, repeated, tag = "4")]
    names: Vec<String>,
    #[prost(message, optional, tag = "5")]
    pattern: Option<PatternBytes>,
    #[prost(bool, tag = "6")]
    skip_to_next_row: bool,
    #[prost(bool, tag = "7")]
    longest: bool,
    #[prost(string, tag = "8")]
    match_number: String,
    #[prost(string, tag = "9")]
    classifier: String,
}

/// A pattern of `MATCH_RECOGNIZE`, as [`Pattern`] holds it, by `kind`: empty, variable, start,
/// end, concat, alternation, or repeat. A concatenation and an alternation hold their parts,
/// and a repetition holds its body as its one part.
#[derive(Clone, PartialEq, Message)]
struct PatternBytes {
    #[prost(string, tag = "1")]
    kind: String,
    #[prost(uint64, tag = "2")]
    variable: u64,
    #[prost(message, repeated, tag = "3")]
    parts: Vec<PatternBytes>,
    #[prost(uint32, tag = "4")]
    min: u32,
    #[prost(uint32, optional, tag = "5")]
    max: Option<u32>,
    #[prost(bool, tag = "6")]
    greedy: bool,
}

/// Compact spelling of an already resolved row pattern.
pub fn encode_pattern(pattern: &Pattern) -> Vec<u8> {
    pattern_bytes(pattern).encode_to_vec()
}

/// Restore only programs that can read the declared label vector.
pub fn decode_pattern(bytes: &[u8], labels: usize) -> Result<Pattern> {
    let pattern = pattern_of(&PatternBytes::decode(bytes).map_err(invalid)?)?;
    if pattern.max_variable().is_some_and(|v| v >= labels) {
        return Err(invalid("invalid label index"));
    }
    match_recognize::resume::validate(&pattern).map_err(invalid)?;
    match_recognize::Program::compile(&pattern).map_err(invalid)?;
    Ok(pattern)
}

fn pattern_bytes(pattern: &Pattern) -> PatternBytes {
    let of = |kind: &str| PatternBytes {
        kind: kind.to_string(),
        ..PatternBytes::default()
    };
    let parts = |parts: &[Pattern]| parts.iter().map(pattern_bytes).collect();
    match pattern {
        Pattern::Empty => of("empty"),
        Pattern::Variable(variable) => PatternBytes {
            variable: *variable as u64,
            ..of("variable")
        },
        Pattern::Anchor(Anchor::Start) => of("start"),
        Pattern::Anchor(Anchor::End) => of("end"),
        Pattern::Concat(patterns) => PatternBytes {
            parts: parts(patterns),
            ..of("concat")
        },
        Pattern::Alternation(patterns) => PatternBytes {
            parts: parts(patterns),
            ..of("alternation")
        },
        Pattern::Repeat {
            body,
            min,
            max,
            greedy,
        } => PatternBytes {
            parts: vec![pattern_bytes(body)],
            min: *min,
            max: *max,
            greedy: *greedy,
            ..of("repeat")
        },
    }
}

fn pattern_of(bytes: &PatternBytes) -> Result<Pattern> {
    let parts = || {
        bytes
            .parts
            .iter()
            .map(pattern_of)
            .collect::<Result<Vec<_>>>()
    };
    Ok(match bytes.kind.as_str() {
        "empty" => Pattern::Empty,
        "variable" => Pattern::Variable(bytes.variable as usize),
        "start" => Pattern::Anchor(Anchor::Start),
        "end" => Pattern::Anchor(Anchor::End),
        "concat" => Pattern::Concat(parts()?),
        "alternation" => Pattern::Alternation(parts()?),
        "repeat" => match parts()?.pop() {
            Some(body) => Pattern::Repeat {
                body: Box::new(body),
                min: bytes.min,
                max: bytes.max,
                greedy: bytes.greedy,
            },
            None => return Err(invalid("a repetition without a body")),
        },
        kind => return Err(invalid(format!("the pattern kind {kind}"))),
    })
}

/// The bytes of the call `call` of `MATCH_RECOGNIZE`. A node of `MATCH_RECOGNIZE` travels as
/// its call, and a reader plans the call again, so the reader's node is the node that the
/// writer planned, which a streaming runtime reads the call of.
fn match_call_bytes(call: &MatchRecognizeCall) -> Result<Vec<u8>> {
    let bytes = MatchCallBytes {
        partition_by: call.partition_by.iter().map(Into::into).collect(),
        position: Some((&call.position).into()),
        variables: call.variables.iter().map(Into::into).collect(),
        names: call.names.clone(),
        pattern: Some(pattern_bytes(&call.pattern)),
        skip_to_next_row: call.skip == Skip::ToNextRow,
        longest: call.longest,
        match_number: call.match_number.clone(),
        classifier: call.classifier.clone(),
    };
    let mut buf = vec![MATCH_CALL];
    bytes.encode(&mut buf).map_err(invalid)?;
    Ok(buf)
}

/// The call of `MATCH_RECOGNIZE` of `bytes`.
fn match_call(bytes: &[u8]) -> Result<MatchRecognizeCall> {
    let decoded = MatchCallBytes::decode(bytes).map_err(invalid)?;
    let position = decoded.position.ok_or_else(|| invalid("no position"))?;
    let pattern = decoded.pattern.ok_or_else(|| invalid("no pattern"))?;
    Ok(MatchRecognizeCall {
        partition_by: decoded.partition_by.iter().map(Column::from).collect(),
        position: Column::from(position),
        variables: decoded.variables.iter().map(Column::from).collect(),
        names: decoded.names,
        pattern: pattern_of(&pattern)?,
        skip: match decoded.skip_to_next_row {
            true => Skip::ToNextRow,
            false => Skip::PastLastRow,
        },
        longest: decoded.longest,
        match_number: decoded.match_number,
        classifier: decoded.classifier,
    })
}

/// The node of the call of `MATCH_RECOGNIZE` of `bytes` over `input`, planned as the call was.
fn match_call_of(bytes: &[u8], input: &LogicalPlan) -> Result<Arc<dyn UserDefinedLogicalNode>> {
    match match_recognize::plan(input.clone(), match_call(bytes)?)? {
        LogicalPlan::Extension(extension) => Ok(extension.node),
        plan => Err(invalid(format!(
            "a call of MATCH_RECOGNIZE planned as {plan:?}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each kind of state decodes from its bytes into the state that encoded it.
    #[test]
    fn each_transform_decodes_from_its_bytes() {
        let specs = [
            Spec {
                key: 0,
                groups: vec![1, 2],
                val: 3,
                fill: Fill::Value(ScalarValue::Int64(Some(0))),
                keys: None,
                extra_keys: Vec::new(),
                gaps: None,
            },
            Spec {
                key: 2,
                groups: Vec::new(),
                val: 0,
                fill: Fill::Stat {
                    stat: Stat::Median,
                    frame: Some((Some(-2), None)),
                },
                keys: Some(vec![ScalarValue::from("a"), ScalarValue::from("b")]),
                extra_keys: vec![ScalarValue::from("c")],
                gaps: Some(Gaps {
                    kind: GapKind::Number,
                    start: Some(ScalarValue::Float64(Some(0.5))),
                    end: None,
                    step: Some(Step::Width(ScalarValue::Float64(Some(2.0)))),
                }),
            },
            Spec {
                key: 1,
                groups: vec![0],
                val: 2,
                fill: Fill::Stat {
                    stat: Stat::Avg,
                    frame: None,
                },
                keys: Some(Vec::new()),
                extra_keys: Vec::new(),
                gaps: Some(Gaps {
                    kind: GapKind::TimeUnit,
                    start: None,
                    end: None,
                    step: Some(Step::Unit("month".into())),
                }),
            },
        ];
        for spec in specs {
            let decoded = impute_of(&impute_bytes(&spec).unwrap()).unwrap();
            assert_eq!(format!("{decoded:?}"), format!("{spec:?}"));
        }
        let call = MatchRecognizeCall {
            partition_by: vec![Column::new(Some("t"), "inside")],
            position: Column::from_name("__position"),
            variables: vec![Column::from_name("__up"), Column::from_name("__down")],
            names: vec!["up".into(), "down".into()],
            pattern: Pattern::Concat(vec![
                Pattern::Anchor(Anchor::Start),
                Pattern::Repeat {
                    body: Box::new(Pattern::Alternation(vec![
                        Pattern::Variable(0),
                        Pattern::Empty,
                    ])),
                    min: 2,
                    max: None,
                    greedy: false,
                },
                Pattern::Repeat {
                    body: Box::new(Pattern::Variable(1)),
                    min: 0,
                    max: Some(3),
                    greedy: true,
                },
                Pattern::Anchor(Anchor::End),
            ]),
            skip: Skip::ToNextRow,
            longest: true,
            match_number: "__match".into(),
            classifier: "__classifier".into(),
        };
        let bytes = match_call_bytes(&call).unwrap();
        assert_eq!(bytes[0], MATCH_CALL);
        assert_eq!(match_call(&bytes[1..]).unwrap(), call);
        let field = Field::new(
            "",
            DataType::Struct(
                vec![
                    Field::new("start", DataType::Float64, false),
                    Field::new("end", DataType::Float64, true),
                ]
                .into(),
            ),
            true,
        )
        .with_metadata([("kind".to_string(), "bin".to_string())].into());
        let udf = utils::struct_udf(&field);
        let bytes = encode_udf(&udf).unwrap().unwrap();
        assert_eq!(*decode_udf(udf.name(), &bytes).unwrap().unwrap(), udf);
    }
}
