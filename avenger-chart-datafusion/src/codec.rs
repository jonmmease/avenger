//! The codec of the logical plans that build charts, for a host that sends a plan to where it
//! runs, such as a page. DataFusion's messages hold the plan, and the codec adds what they do not
//! know: the bound calls of marks, widgets, and compositions, the functions and the extension
//! nodes of the host that planned the plan, the tables that the plan scans, and a limit whose
//! count or offset is not a literal, as that of a variable that a run binds.
//!
//! A function with state travels as its name and the bytes of its state. A function without
//! state travels as its name alone, and decodes from the functions of the session that reads the
//! plan.

use std::{any::Any, fmt::Debug, sync::Arc};

use arrow::datatypes::SchemaRef;
use datafusion::{
    catalog::TableProvider,
    common::{
        exec_datafusion_err, not_impl_err,
        tree_node::{Transformed, TransformedResult, TreeNode},
        DFSchemaRef, DataFusionError, Result, TableReference,
    },
    execution::{config::SessionConfig, TaskContext},
    logical_expr::{
        expr_rewriter::NamePreserver, AggregateUDF, Expr, Extension, FetchType, Limit, LogicalPlan,
        ScalarUDF, SkipType, UserDefinedLogicalNode, UserDefinedLogicalNodeCore, WindowUDF,
    },
};
use datafusion_proto::{
    bytes::{
        logical_plan_from_bytes_with_extension_codec, logical_plan_to_bytes_with_extension_codec,
    },
    logical_plan::{from_proto::parse_expr, to_proto::serialize_expr, LogicalExtensionCodec},
    protobuf::LogicalExprNode,
};
use prost::Message;

use crate::functions::{CompositionInstance, MarkInstance};

/// The kinds of the bytes of a function's state, the first byte of each.
const MARK: u8 = 1;
const COMPOSITION: u8 = 2;
const HOST: u8 = 3;
// 4 was WIDGET.
const CHART_VALUE: u8 = 5;

/// The codec of the functions and the extension nodes that a host adds to its plans beyond
/// DataFusion's, such as the library and the transforms of avenger-sql. Each travels as the bytes
/// of its state, so a reader that knows the same host builds what the host planned. A host
/// leaves out the kinds that it adds none of.
pub trait HostCodec: Debug + Send + Sync {
    /// The host's name, such as `avenger-sql`, which a session's hosts hold once.
    fn name(&self) -> &str;

    /// The bytes of the state of `udf`, when it is one of the host's functions with state.
    fn encode_udf(&self, _udf: &ScalarUDF) -> Option<Result<Vec<u8>>> {
        None
    }

    /// The function named `name` with the state `bytes`, when it is one of the host's functions.
    fn decode_udf(&self, _name: &str, _bytes: &[u8]) -> Option<Result<Arc<ScalarUDF>>> {
        None
    }

    /// The bytes of the state of `udaf`, when it is one of the host's aggregate functions.
    fn encode_udaf(&self, _udaf: &AggregateUDF) -> Option<Result<Vec<u8>>> {
        None
    }

    /// The aggregate function named `name` with the state `bytes`, when it is one of the host's.
    fn decode_udaf(&self, _name: &str, _bytes: &[u8]) -> Option<Result<Arc<AggregateUDF>>> {
        None
    }

    /// The bytes of the state of `udwf`, when it is one of the host's window functions.
    fn encode_udwf(&self, _udwf: &WindowUDF) -> Option<Result<Vec<u8>>> {
        None
    }

    /// The window function named `name` with the state `bytes`, when it is one of the host's.
    fn decode_udwf(&self, _name: &str, _bytes: &[u8]) -> Option<Result<Arc<WindowUDF>>> {
        None
    }

    /// The bytes of `node` without its inputs, when it is one of the host's extension nodes.
    fn encode_node(&self, _node: &dyn UserDefinedLogicalNode) -> Option<Result<Vec<u8>>> {
        None
    }

    /// The expressions of `node` that travel beside its bytes, which the codec writes with the
    /// functions of the plan and gives back to [`HostCodec::decode_node`], for a node whose
    /// expressions can call any function. None for a node whose bytes hold what it needs.
    fn node_exprs(&self, _node: &dyn UserDefinedLogicalNode) -> Vec<Expr> {
        Vec::new()
    }

    /// The extension node of `bytes`, which the host wrote, over the decoded `inputs`, with the
    /// decoded `exprs` that [`HostCodec::node_exprs`] gave.
    fn decode_node(
        &self,
        _bytes: &[u8],
        _exprs: Vec<Expr>,
        _inputs: &[LogicalPlan],
    ) -> Result<Arc<dyn UserDefinedLogicalNode>> {
        not_impl_err!("the host {} has no extension nodes", self.name())
    }

    /// The bytes of `table`, when it is one of the host's tables that a plan scans and that hold
    /// no rows of a source, such as the work table of a recursion.
    fn encode_table(&self, _table: &dyn TableProvider) -> Option<Result<Vec<u8>>> {
        None
    }

    /// The table of `bytes`, which the host wrote, with the schema `schema`.
    fn decode_table(&self, _bytes: &[u8], _schema: SchemaRef) -> Result<Arc<dyn TableProvider>> {
        not_impl_err!("the host {} has no tables", self.name())
    }
}

/// The hosts whose functions and nodes a session's plans hold. A session holds them as an
/// extension of its configuration, so the host that writes a plan and the session that reads it
/// find them.
#[derive(Clone, Debug, Default)]
pub struct Hosts(pub Vec<Arc<dyn HostCodec>>);

impl Hosts {
    /// The hosts with `host`, unless they hold a host of its name.
    pub fn with(mut self, host: Arc<dyn HostCodec>) -> Hosts {
        if !self.0.iter().any(|known| known.name() == host.name()) {
            self.0.push(host);
        }
        self
    }

    /// The hosts that `config` holds, or none.
    pub fn of(config: &SessionConfig) -> Hosts {
        (config.get_extension::<Hosts>())
            .map(|hosts| hosts.as_ref().clone())
            .unwrap_or_default()
    }
}

/// An extension node of a host: the host's name and the bytes that it wrote.
#[derive(Clone, PartialEq, Message)]
struct HostNode {
    #[prost(string, tag = "1")]
    host: String,
    #[prost(bytes = "vec", tag = "2")]
    bytes: Vec<u8>,
    /// The expressions that [`HostCodec::node_exprs`] gave.
    #[prost(message, repeated, tag = "3")]
    exprs: Vec<LogicalExprNode>,
}

fn invalid(error: impl std::fmt::Display) -> DataFusionError {
    exec_datafusion_err!("the bytes of a plan's extension: {error}")
}

/// The name that the codec writes in place of a host's for its own node, the limit of
/// [`WireLimit`]. No host has an empty name.
const OWN: &str = "";

/// A limit whose offset or count is not a literal, as the bytes of a plan hold it: DataFusion's
/// message of a limit holds two numbers, so a limit by an expression, such as the placeholder of
/// a variable that a run binds, travels as this node. Only the bytes of a plan hold it:
/// [`PlanCodec::encode`] writes it in place of the limit, and [`PlanCodec::decode`] gives the
/// limit back.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd)]
struct WireLimit {
    skip: Option<Expr>,
    fetch: Option<Expr>,
    input: LogicalPlan,
}

impl UserDefinedLogicalNodeCore for WireLimit {
    fn name(&self) -> &str {
        "Limit"
    }
    fn inputs(&self) -> Vec<&LogicalPlan> {
        vec![&self.input]
    }
    fn schema(&self) -> &DFSchemaRef {
        self.input.schema()
    }
    fn expressions(&self) -> Vec<Expr> {
        self.skip.iter().chain(&self.fetch).cloned().collect()
    }
    fn fmt_for_explain(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Limit: skip={:?}, fetch={:?}", self.skip, self.fetch)
    }
    fn with_exprs_and_inputs(&self, exprs: Vec<Expr>, inputs: Vec<LogicalPlan>) -> Result<Self> {
        let mut exprs = exprs.into_iter();
        Ok(WireLimit {
            skip: self.skip.as_ref().and_then(|_| exprs.next()),
            fetch: self.fetch.as_ref().and_then(|_| exprs.next()),
            input: inputs.into_iter().next().expect("the input of a limit"),
        })
    }
}

/// The offset and the count of a [`WireLimit`], each as DataFusion's message of an expression.
#[derive(Clone, PartialEq, Message)]
struct WireLimitExprs {
    #[prost(message, optional, tag = "1")]
    skip: Option<LogicalExprNode>,
    #[prost(message, optional, tag = "2")]
    fetch: Option<LogicalExprNode>,
}

/// Whether DataFusion's message of a limit holds `limit`: its offset and its count are literals.
fn is_literal(limit: &Limit) -> Result<bool> {
    let skip = matches!(limit.get_skip_type()?, SkipType::Literal(_));
    let fetch = matches!(limit.get_fetch_type()?, FetchType::Literal(_));
    Ok(skip && fetch)
}

/// Preserve nonliteral limits and chart literals, including in subqueries.
/// DataFusion serializes a literal without its field metadata. A folded chart
/// must still be a chart when the reader type-checks its parent expression.
fn for_wire(plan: LogicalPlan) -> Result<LogicalPlan> {
    plan.transform_up_with_subqueries(|plan| match plan {
        LogicalPlan::Limit(limit) if !is_literal(&limit)? => {
            let node = WireLimit {
                skip: limit.skip.map(|skip| *skip),
                fetch: limit.fetch.map(|fetch| *fetch),
                input: Arc::unwrap_or_clone(limit.input),
            };
            Ok(Transformed::yes(LogicalPlan::Extension(Extension {
                node: Arc::new(node),
            })))
        }
        plan => {
            let names = NamePreserver::new(&plan);
            plan.map_expressions(|expr| {
                let name = names.save(&expr);
                let wire = expr.transform_up(|expr| match expr {
                    Expr::Literal(value, Some(metadata))
                        if metadata
                            .inner()
                            .get("ARROW:extension:name")
                            .is_some_and(|s| s == avenger_chart::EXTENSION_NAME) =>
                    {
                        Ok(Transformed::yes(
                            crate::functions::CHART.call(vec![Expr::Literal(value, None)]),
                        ))
                    }
                    Expr::Literal(value, Some(metadata))
                        if !metadata.is_empty() && !value.data_type().is_null() => {
                        let meta: std::collections::HashMap<String, String> = metadata
                            .inner()
                            .iter()
                            .map(|(k, v)| (k.clone(), v.clone()))
                            .collect();
                        let field = datafusion::arrow::datatypes::Field::new(
                            "",
                            value.data_type(),
                            true,
                        )
                        .with_metadata(meta);
                        Ok(Transformed::yes(Expr::Cast(
                            datafusion::logical_expr::expr::Cast::new_from_field(
                                Box::new(Expr::Literal(value, None)),
                                Arc::new(field),
                            ),
                        )))
                    }
                    other => Ok(Transformed::no(other)),
                })?;
                Ok(wire.update_data(|expr| name.restore(expr)))
            })
        }
    })
    .data()
}

/// `plan` with the limit of each [`WireLimit`], in its subqueries too.
fn without_wire_limits(plan: LogicalPlan) -> Result<LogicalPlan> {
    plan.transform_up_with_subqueries(|plan| {
        let LogicalPlan::Extension(extension) = &plan else {
            return Ok(Transformed::no(plan));
        };
        let Some(node) = extension.node.as_any().downcast_ref::<WireLimit>() else {
            return Ok(Transformed::no(plan));
        };
        Ok(Transformed::yes(LogicalPlan::Limit(Limit {
            skip: node.skip.clone().map(Box::new),
            fetch: node.fetch.clone().map(Box::new),
            input: Arc::new(node.input.clone()),
        })))
    })
    .data()
}

/// The codec of a logical plan, with the functions and the nodes of `hosts`. A scan travels as
/// an index in the baked tables or the providers held by statements.
#[derive(Debug, Default)]
pub struct PlanCodec {
    hosts: Hosts,
    tables: Vec<Arc<dyn TableProvider>>,
    held: Vec<Arc<dyn TableProvider>>,
}

/// The first byte of a scan of a table that a graph holds between the ticks of its statements,
/// before the four bytes of the table's position among those tables.
const HELD: u8 = b'h';

impl PlanCodec {
    /// The codec of the plans that scan `tables`, with the functions and the nodes of `hosts`.
    pub fn new(hosts: Hosts, tables: Vec<Arc<dyn TableProvider>>) -> PlanCodec {
        PlanCodec {
            hosts,
            tables,
            held: Vec::new(),
        }
    }

    /// The codec with `held`, the tables that the graph of the plans' document holds between
    /// the ticks of its statements on a schedule: a writer's plans scan them, and a reader's
    /// plans scan the reader's own, by their positions.
    pub fn with_held(mut self, held: Vec<Arc<dyn TableProvider>>) -> PlanCodec {
        self.held = held;
        self
    }

    /// The bytes of `plan`.
    pub fn encode(&self, plan: &LogicalPlan) -> Result<Vec<u8>> {
        let plan = for_wire(plan.clone())?;
        Ok(logical_plan_to_bytes_with_extension_codec(&plan, self)?.to_vec())
    }

    /// The plan of `bytes`, whose functions without state are the functions of `ctx`.
    pub fn decode(&self, bytes: &[u8], ctx: &TaskContext) -> Result<LogicalPlan> {
        without_wire_limits(logical_plan_from_bytes_with_extension_codec(
            bytes, ctx, self,
        )?)
    }
}

impl LogicalExtensionCodec for PlanCodec {
    fn try_decode(
        &self,
        buf: &[u8],
        inputs: &[LogicalPlan],
        ctx: &TaskContext,
    ) -> Result<Extension> {
        let decoded = HostNode::decode(buf).map_err(invalid)?;
        if decoded.host == OWN {
            let exprs = WireLimitExprs::decode(decoded.bytes.as_slice()).map_err(invalid)?;
            let parse = |expr: &Option<LogicalExprNode>| {
                (expr.as_ref())
                    .map(|expr| parse_expr(expr, ctx, self))
                    .transpose()
            };
            let [input] = inputs else {
                return Err(invalid("a limit has one input"));
            };
            let node = WireLimit {
                skip: parse(&exprs.skip)?,
                fetch: parse(&exprs.fetch)?,
                input: input.clone(),
            };
            return Ok(Extension {
                node: Arc::new(node),
            });
        }
        let Some(host) = (self.hosts.0.iter()).find(|host| host.name() == decoded.host) else {
            return not_impl_err!(
                "a node of the host {}, which the reader lacks",
                decoded.host
            );
        };
        let exprs = (decoded.exprs.iter())
            .map(|expr| parse_expr(expr, ctx, self))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Extension {
            node: host.decode_node(&decoded.bytes, exprs, inputs)?,
        })
    }

    fn try_encode(&self, node: &Extension, buf: &mut Vec<u8>) -> Result<()> {
        if let Some(limit) = node.node.as_any().downcast_ref::<WireLimit>() {
            let serialize = |expr: &Option<Expr>| {
                (expr.as_ref())
                    .map(|expr| serialize_expr(expr, self))
                    .transpose()
            };
            let exprs = WireLimitExprs {
                skip: serialize(&limit.skip)?,
                fetch: serialize(&limit.fetch)?,
            };
            let node = HostNode {
                host: OWN.to_string(),
                bytes: exprs.encode_to_vec(),
                exprs: Vec::new(),
            };
            return node.encode(buf).map_err(invalid);
        }
        let encoded = (self.hosts.0.iter()).find_map(|host| {
            let bytes = host.encode_node(node.node.as_ref())?;
            Some((host, bytes))
        });
        let Some((host, bytes)) = encoded else {
            return not_impl_err!("no host encodes the node {}", node.node.name());
        };
        let bytes = bytes?;
        let exprs = (host.node_exprs(node.node.as_ref()).iter())
            .map(|expr| serialize_expr(expr, self))
            .collect::<Result<Vec<_>, _>>()?;
        let host = host.name().to_string();
        HostNode { host, bytes, exprs }.encode(buf).map_err(invalid)
    }

    // A table travels as the four bytes of its position, or as `HOST` and the bytes that its
    // host wrote, which are more.
    fn try_decode_table_provider(
        &self,
        buf: &[u8],
        table_ref: &TableReference,
        schema: SchemaRef,
        _ctx: &TaskContext,
    ) -> Result<Arc<dyn TableProvider>> {
        if let Some((&HOST, bytes)) = buf.split_first().filter(|_| buf.len() != 4) {
            let decoded = HostNode::decode(bytes).map_err(invalid)?;
            let Some(host) = (self.hosts.0.iter()).find(|host| host.name() == decoded.host) else {
                return not_impl_err!(
                    "a table of the host {}, which the reader lacks",
                    decoded.host
                );
            };
            return host.decode_table(&decoded.bytes, schema);
        }
        if let Some((&HELD, position)) = buf.split_first().filter(|_| buf.len() == 5) {
            let position = <[u8; 4]>::try_from(position).map(u32::from_le_bytes);
            return match position.ok().and_then(|at| self.held.get(at as usize)) {
                Some(table) => Ok(table.clone()),
                None => Err(invalid(format!(
                    "the scan of {table_ref} reads a table that a graph holds between its ticks, and the reader has no such table"
                ))),
            };
        }
        let position = <[u8; 4]>::try_from(buf).map(u32::from_le_bytes);
        match position.ok().and_then(|at| self.tables.get(at as usize)) {
            Some(table) => Ok(table.clone()),
            None => Err(invalid(format!("no table for the scan of {table_ref}"))),
        }
    }

    fn try_encode_table_provider(
        &self,
        table_ref: &TableReference,
        node: Arc<dyn TableProvider>,
        buf: &mut Vec<u8>,
    ) -> Result<()> {
        if let Some(position) = (self.held.iter()).position(|table| Arc::ptr_eq(table, &node)) {
            buf.push(HELD);
            buf.extend((position as u32).to_le_bytes());
            return Ok(());
        }
        if let Some(position) = (self.tables.iter()).position(|table| Arc::ptr_eq(table, &node)) {
            buf.extend((position as u32).to_le_bytes());
            return Ok(());
        }
        let encoded = (self.hosts.0.iter()).find_map(|host| {
            let bytes = host.encode_table(node.as_ref())?;
            Some((host.name().to_string(), bytes))
        });
        let Some((host, bytes)) = encoded else {
            return not_impl_err!("the plan scans {table_ref}, which is not one of its tables");
        };
        buf.push(HOST);
        HostNode {
            host,
            bytes: bytes?,
            exprs: Vec::new(),
        }
        .encode(buf)
        .map_err(invalid)
    }

    fn try_decode_udf(&self, name: &str, buf: &[u8]) -> Result<Arc<ScalarUDF>> {
        if buf == [CHART_VALUE] && name == crate::functions::CHART.name() {
            return Ok(crate::functions::CHART.clone());
        }
        if let Some((&HOST, bytes)) = buf.split_first() {
            if let Some(udf) = (self.hosts.0.iter()).find_map(|host| host.decode_udf(name, bytes)) {
                return udf;
            }
        }
        not_impl_err!("the reader does not know the function {name}")
    }

    fn try_encode_udf(&self, node: &ScalarUDF, buf: &mut Vec<u8>) -> Result<()> {
        if (node.inner().as_ref() as &dyn Any).is::<crate::functions::ChartValue>() {
            buf.push(CHART_VALUE);
        } else if let Some(bytes) = (self.hosts.0.iter()).find_map(|host| host.encode_udf(node)) {
            buf.push(HOST);
            buf.extend(bytes?);
        }
        Ok(())
    }

    fn try_decode_udaf(&self, name: &str, buf: &[u8]) -> Result<Arc<AggregateUDF>> {
        match buf.split_first() {
            Some((&MARK, bytes)) => Ok(Arc::new(AggregateUDF::new_from_impl(
                MarkInstance::from_bytes(bytes)?,
            ))),
            Some((&COMPOSITION, bytes)) => Ok(Arc::new(AggregateUDF::new_from_impl(
                CompositionInstance::from_bytes(bytes)?,
            ))),
            Some((&HOST, bytes)) => (self.hosts.0.iter())
                .find_map(|host| host.decode_udaf(name, bytes))
                .unwrap_or_else(|| not_impl_err!("the reader does not know the aggregate {name}")),
            _ => not_impl_err!("the reader does not know the aggregate {name}"),
        }
    }

    fn try_encode_udaf(&self, node: &AggregateUDF, buf: &mut Vec<u8>) -> Result<()> {
        let inner = node.inner().as_ref() as &dyn Any;
        if let Some(mark) = inner.downcast_ref::<MarkInstance>() {
            buf.push(MARK);
            buf.extend(mark.to_bytes()?);
        } else if let Some(composition) = inner.downcast_ref::<CompositionInstance>() {
            buf.push(COMPOSITION);
            buf.extend(composition.to_bytes()?);
        } else if let Some(bytes) = (self.hosts.0.iter()).find_map(|host| host.encode_udaf(node)) {
            buf.push(HOST);
            buf.extend(bytes?);
        }
        Ok(())
    }

    fn try_decode_udwf(&self, name: &str, buf: &[u8]) -> Result<Arc<WindowUDF>> {
        if let Some((&HOST, bytes)) = buf.split_first() {
            if let Some(udwf) = (self.hosts.0.iter()).find_map(|host| host.decode_udwf(name, bytes))
            {
                return udwf;
            }
        }
        not_impl_err!("the reader does not know the window function {name}")
    }

    fn try_encode_udwf(&self, node: &WindowUDF, buf: &mut Vec<u8>) -> Result<()> {
        if let Some(bytes) = (self.hosts.0.iter()).find_map(|host| host.encode_udwf(node)) {
            buf.push(HOST);
            buf.extend(bytes?);
        }
        Ok(())
    }
}
