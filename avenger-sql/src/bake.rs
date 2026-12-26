//! avenger-sql for a plan that bakes, which runs away from the session that planned it, such as in
//! a page: the host that encodes the library's functions, the transforms, the declarations of the
//! chart functions, and the extension nodes of avenger-sql's plans for avenger-chart-datafusion's
//! codec, the preparation of a plan with the values of its script's variables, and the session
//! in which baked plans run.

use std::{
    collections::{BTreeSet, HashMap},
    sync::Arc,
};

use avenger_chart_datafusion::{codec::HostCodec, functions::Combine};
use avenger_datafusion_group_rows::{self as group_rows, GroupRowsNode};
use avenger_datafusion_if::{leaf_name, leaf_provider, IfNode};
use avenger_datafusion_recursive::{work_table_name, work_table_provider, RecursiveNode};
use avenger_datafusion_shared::SharedNode;
use avenger_datafusion_transforms::codec as transforms;
use chrono::{DateTime, Utc};
use datafusion::arrow::datatypes::SchemaRef;
use datafusion::{
    catalog::TableProvider,
    common::{
        alias::AliasGenerator,
        config::ConfigOptions,
        exec_datafusion_err,
        tree_node::{Transformed, TransformedResult, TreeNode, TreeNodeRecursion},
        Result, ScalarValue,
    },
    execution::{FunctionRegistry, SessionState},
    logical_expr::{
        expr::Placeholder, expr_rewriter::NamePreserver, AggregateUDF, Expr, LogicalPlan,
        ScalarUDF, UserDefinedLogicalNode, UserDefinedLogicalNodeCore, WindowUDF,
    },
    optimizer::{simplify_expressions::SimplifyExpressions, Analyzer, Optimizer, OptimizerConfig},
    prelude::{SessionConfig, SessionContext},
};

/// The kinds of the bytes of an extension node, the first byte of each.
const SHARED: u8 = 1;
const TRANSFORM: u8 = 2;
const RECURSIVE: u8 = 3;
const IF: u8 = 4;
const GROUP_ROWS: u8 = 5;

/// The kinds of the bytes of a table, the first byte of each.
const WORK_TABLE: u8 = 1;
const LEAF: u8 = 2;
const GROUP_ROWS_LEAF: u8 = 3;

/// The host of avenger-sql's plans, which [`register`](crate::register) adds to a session.
pub fn host() -> Arc<dyn HostCodec> {
    Arc::new(Host)
}

#[derive(Debug)]
struct Host;

impl HostCodec for Host {
    fn name(&self) -> &str {
        "avenger-sql"
    }

    fn encode_udf(&self, udf: &ScalarUDF) -> Option<Result<Vec<u8>>> {
        (crate::library::codec::encode_udf(udf))
            .or_else(|| transforms::encode_udf(udf))
            .or_else(|| crate::functions::codec::encode_udf(udf))
    }

    fn decode_udf(&self, name: &str, bytes: &[u8]) -> Option<Result<Arc<ScalarUDF>>> {
        (crate::library::codec::decode_udf(name, bytes))
            .or_else(|| transforms::decode_udf(name, bytes))
            .or_else(|| crate::functions::codec::decode_udf(name, bytes))
    }

    fn encode_udaf(&self, udaf: &AggregateUDF) -> Option<Result<Vec<u8>>> {
        (crate::library::codec::encode_udaf(udaf))
            .or_else(|| transforms::encode_udaf(udaf))
            .or_else(|| crate::functions::codec::encode_udaf(udaf))
    }

    fn decode_udaf(&self, name: &str, bytes: &[u8]) -> Option<Result<Arc<AggregateUDF>>> {
        (crate::library::codec::decode_udaf(name, bytes))
            .or_else(|| transforms::decode_udaf(name, bytes))
            .or_else(|| crate::functions::codec::decode_udaf(name, bytes))
    }

    fn encode_udwf(&self, udwf: &WindowUDF) -> Option<Result<Vec<u8>>> {
        if udwf.name() == crate::library::nth::NAME {
            return Some(Ok(vec![]));
        }
        transforms::encode_udwf(udwf)
    }

    fn decode_udwf(&self, name: &str, bytes: &[u8]) -> Option<Result<Arc<WindowUDF>>> {
        if name == crate::library::nth::NAME {
            return Some(if bytes.is_empty() {
                Ok(crate::library::nth::function())
            } else {
                Err(exec_datafusion_err!("Invalid NTH_VALUE state"))
            });
        }
        transforms::decode_udwf(name, bytes)
    }

    fn encode_node(&self, node: &dyn UserDefinedLogicalNode) -> Option<Result<Vec<u8>>> {
        if let Some(shared) = node.as_any().downcast_ref::<SharedNode>() {
            let mut bytes = vec![SHARED];
            bytes.extend(shared.to_bytes());
            return Some(Ok(bytes));
        }
        if let Some(recursive) = node.as_any().downcast_ref::<RecursiveNode>() {
            return Some(
                recursive
                    .to_bytes()
                    .map(|node| [vec![RECURSIVE], node].concat()),
            );
        }
        if let Some(node) = node.as_any().downcast_ref::<IfNode>() {
            return Some(Ok([vec![IF], node.to_bytes()].concat()));
        }
        if let Some(node) = node.as_any().downcast_ref::<GroupRowsNode>() {
            return Some(Ok([vec![GROUP_ROWS], node.to_bytes()].concat()));
        }
        // A table function of the transforms, such as `impute`.
        let transform = transforms::encode_node(node)?;
        Some(transform.map(|transform| {
            let mut bytes = vec![TRANSFORM];
            bytes.extend(transform);
            bytes
        }))
    }

    // The keys and the leaf columns of `GROUP ROWS`, which can call any function.
    fn node_exprs(&self, node: &dyn UserDefinedLogicalNode) -> Vec<Expr> {
        match node.as_any().downcast_ref::<GroupRowsNode>() {
            Some(node) => UserDefinedLogicalNodeCore::expressions(node),
            None => Vec::new(),
        }
    }

    fn decode_node(
        &self,
        bytes: &[u8],
        exprs: Vec<Expr>,
        inputs: &[LogicalPlan],
    ) -> Result<Arc<dyn UserDefinedLogicalNode>> {
        match (bytes.split_first(), inputs) {
            (Some((&SHARED, bytes)), [input]) => {
                Ok(Arc::new(SharedNode::from_bytes(bytes, input.clone())?))
            }
            (Some((&RECURSIVE, bytes)), [base, term]) => Ok(Arc::new(RecursiveNode::from_bytes(
                bytes,
                base.clone(),
                term.clone(),
            )?)),
            (Some((&IF, bytes)), inputs) => Ok(Arc::new(IfNode::from_bytes(bytes, inputs)?)),
            (Some((&GROUP_ROWS, bytes)), inputs) => {
                Ok(Arc::new(GroupRowsNode::from_bytes(bytes, exprs, inputs)?))
            }
            (Some((&TRANSFORM, bytes)), _) => match transforms::decode_node(bytes, inputs) {
                Some(node) => node,
                None => Err(exec_datafusion_err!(
                    "the bytes of a node of avenger-sql: a transform that this build does not know"
                )),
            },
            _ => Err(exec_datafusion_err!(
                "the bytes of a node of avenger-sql: a kind that this build does not know"
            )),
        }
    }

    // The work table of a recursion, the leaf of an `IF`, and a leaf of `GROUP ROWS`, by its kind
    // and its name.
    fn encode_table(&self, table: &dyn TableProvider) -> Option<Result<Vec<u8>>> {
        let (kind, name) = (work_table_name(table).map(|name| (WORK_TABLE, name)))
            .or_else(|| leaf_name(table).map(|name| (LEAF, name)))
            .or_else(|| group_rows::leaf_name(table).map(|name| (GROUP_ROWS_LEAF, name)))?;
        Some(Ok([&[kind], name.as_bytes()].concat()))
    }

    fn decode_table(&self, bytes: &[u8], schema: SchemaRef) -> Result<Arc<dyn TableProvider>> {
        let Some((&kind, name)) = bytes.split_first() else {
            return Err(exec_datafusion_err!(
                "the bytes of a table of avenger-sql: no kind"
            ));
        };
        let name = std::str::from_utf8(name).map_err(|_| {
            exec_datafusion_err!("the bytes of a table of avenger-sql: a name that is not UTF-8")
        })?;
        match kind {
            WORK_TABLE => Ok(work_table_provider(name, schema)),
            LEAF => Ok(leaf_provider(name, schema)),
            GROUP_ROWS_LEAF => Ok(group_rows::leaf_provider(name, schema)),
            _ => Err(exec_datafusion_err!(
                "the bytes of a table of avenger-sql: a kind that this build does not know"
            )),
        }
    }
}

/// What a plan that bakes holds in place of the placeholder of a variable.
#[derive(Clone, Debug, PartialEq)]
pub enum Bound {
    /// The value of the variable, as a constant of the plan: of a variable that no widget sets,
    /// whose value no run changes.
    Value(ScalarValue),
    /// The placeholder of the name, without its `$`, whose value each run of the plan binds: of
    /// a variable of the graph, which a widget sets, of a `SET` with a schedule, or of a `SET`
    /// whose value reads such a variable, the events, or the rows of a table with a schedule. A
    /// `DEFAULT` is computed once, so its value is a [`Bound::Value`].
    Placeholder(String),
}

/// `plan` with what `variables` gives in place of each placeholder that it names, by the id of
/// the placeholder with its `$`. A placeholder that it does not name stays, as that of the state
/// of a selection.
fn bind(plan: LogicalPlan, variables: &HashMap<String, Bound>) -> Result<LogicalPlan> {
    if variables.is_empty() {
        return Ok(plan);
    }
    plan.transform_up_with_subqueries(|plan| {
        let names = NamePreserver::new(&plan);
        plan.map_expressions(|expr| {
            let name = names.save(&expr);
            let bound = expr.transform_up(|expr| {
                let Expr::Placeholder(Placeholder { id, field }) = &expr else {
                    return Ok(Transformed::no(expr));
                };
                Ok(match variables.get(id) {
                    Some(Bound::Value(value)) => {
                        if let Some(f) = field.as_ref().filter(|f| crate::types::has_extension(f)) {
                            Transformed::yes(crate::library::form::cast_to_field(
                                Expr::Literal(value.clone(), None),
                                f,
                            ))
                        } else {
                            let meta = field
                                .as_ref()
                                .filter(|f| !f.metadata().is_empty())
                                .map(|f| f.metadata().clone().into());
                            Transformed::yes(Expr::Literal(value.clone(), meta))
                        }
                    }
                    Some(Bound::Placeholder(name)) => {
                        Transformed::yes(Expr::Placeholder(Placeholder {
                            id: format!("${name}"),
                            field: field.clone(),
                        }))
                    }
                    None => Transformed::no(expr),
                })
            })?;
            Ok(bound.update_data(|expr| name.restore(expr)))
        })
    })
    .data()
}

/// The names of the placeholders of variables that `plan` holds, in its subqueries too, without
/// their `$`: after [`bake_plan`], those of the variables and the values that a run binds.
pub fn variable_placeholders(plan: &LogicalPlan) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    plan.apply_with_subqueries(|plan| {
        plan.apply_expressions(|expr| {
            expr.apply(|expr| {
                if let Expr::Placeholder(Placeholder { id, .. }) = expr {
                    if crate::analysis::is_variable_placeholder(id) {
                        names.insert(id.trim_start_matches('$').to_string());
                    }
                }
                Ok(TreeNodeRecursion::Continue)
            })
        })
    })
    .expect("the walk does not fail");
    names
}

/// `plan`, an unoptimized plan of `state`, as a host sends it: with what `variables` gives in
/// place of the placeholders of the script's variables, by the ids of the placeholders, then
/// analyzed, and with its expressions simplified. The simplification binds each call of a mark,
/// a widget, and a composition to its aggregate, which holds the call's options as its state,
/// and folds the constants of the calls' arguments. So the plan holds no declaration or
/// constructor of avenger-sql's chart functions unless a call still needs a variable to bind.
/// For example, a variable in a mark title keeps the declaration until the run supplies its
/// value. A simple row filter can stay parameterized on the bound mark.
///
/// The rest of the optimizer does not run. It would move a filter by a selection, whose
/// `selected` call names no column until a state binds it, and drop the columns that the
/// selection tests.
pub fn bake_plan(
    plan: LogicalPlan,
    variables: &HashMap<String, Bound>,
    state: &SessionState,
) -> Result<LogicalPlan> {
    let analyzed = bind_plan(plan, variables, state)?;
    Optimizer::with_rules(vec![Arc::new(SimplifyExpressions::new())]).optimize(
        analyzed,
        &Timeless(state),
        |_, _| {},
    )
}

/// Bind a plan without constant folding. A guarded operand can fail if the
/// optimizer evaluates a constant before its guard has run.
pub fn bind_plan(
    plan: LogicalPlan,
    variables: &HashMap<String, Bound>,
    state: &SessionState,
) -> Result<LogicalPlan> {
    let plan = bind(plan, variables)?;
    // The analyzer's rules without its function rewrites, one of which fails a plan that still
    // holds a `selected` call. The session of a baked plan applies the rewrites after it binds.
    let analyzer = Analyzer::with_rules(state.analyzer().rules.clone());
    analyzer.execute_and_check(plan, state.config_options(), |_, _| {})
}

/// The configuration of `state` for the optimizer, without the time of a query's start. So the
/// simplification of a baked plan keeps each read of the clock, such as `CURRENT_TIMESTAMP()`,
/// as a call, and the plan has the time of each of its runs, and not the time of its bake.
struct Timeless<'a>(&'a SessionState);

impl OptimizerConfig for Timeless<'_> {
    fn query_execution_start_time(&self) -> Option<DateTime<Utc>> {
        None
    }

    fn alias_generator(&self) -> &Arc<AliasGenerator> {
        self.0.alias_generator()
    }

    fn options(&self) -> Arc<ConfigOptions> {
        self.0.options()
    }

    fn function_registry(&self) -> Option<&dyn FunctionRegistry> {
        self.0.function_registry()
    }
}

/// The session in which the baked plans that a host sent run, and in which the host checks that
/// they plan: one partition, DataFusion's functions, the scalar compositions, and the planner, the
/// rules, and the host of [`register`](crate::register). A function with state reaches the session
/// through the plan's codec. Array lambdas decode by name and require the
/// higher-order functions registered by this session.
pub fn baked_session() -> Result<SessionContext> {
    let ctx = SessionContext::new_with_config(SessionConfig::new().with_target_partitions(1));
    crate::register(&ctx)?;
    ctx.register_udf(crate::functions::action::udf(false));
    ctx.register_udf(crate::functions::action::udf(true));
    ctx.register_udf(crate::functions::text_box::udf());
    ctx.register_udf(crate::functions::listbox::udf());
    ctx.register_udf(crate::functions::text_field::udf());
    ctx.register_udf(avenger_chart_datafusion::functions::item());
    for function in Combine::all() {
        ctx.register_udf(function.as_ref().clone());
    }
    Ok(ctx)
}
