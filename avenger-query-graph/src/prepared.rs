//! Prepared plans: a node's plan after the analyzer and the optimizer, with the values of a run
//! as placeholders, which each run binds.

use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, Mutex},
};

use avenger_chart_datafusion::functions::simple_filter;
use avenger_selection::SelectionState;
use avenger_selection_datafusion::bind_selections;
use datafusion::{
    arrow::datatypes::{DataType, Field},
    common::{
        internal_err,
        metadata::ScalarAndMetadata,
        tree_node::{Transformed, TreeNode, TreeNodeRecursion},
        DFSchema, DataFusionError, ParamValues, Result, ScalarValue,
    },
    execution::SessionState,
    logical_expr::{
        expr::Placeholder,
        expr_rewriter::NamePreserver,
        simplify::{ExprSimplifyResult, SimplifyContext},
        Expr, ExprSchemable, Limit, LogicalPlan, LogicalPlanBuilder, ScalarUDF, Values, Volatility,
        WindowFunctionDefinition,
    },
    optimizer::simplify_expressions::ExprSimplifier,
};

use avenger_streaming::reuse::reusable;

use crate::{
    cut::cut_requests,
    graph::QueryNode,
    key::SelectionKey,
    reuse::Reuses,
    run::{projected, selection_key, Inputs},
    store::lock,
};

/// The number of prepared plans that a node keeps.
pub(crate) const ENTRIES: usize = 8;

/// The placeholder of the session-clock function `name` (`now`, `current_timestamp`,
/// `current_date`, `today`, `current_time`), or `None` for another function.
fn clock_placeholder(name: &str) -> Option<&'static str> {
    match name {
        "now" | "current_timestamp" => Some("$__avenger_query_graph_clock"),
        "current_date" | "today" => Some("$__avenger_query_graph_clock_date"),
        "current_time" => Some("$__avenger_query_graph_clock_time"),
        _ => None,
    }
}

/// How a run binds the parameters of a node, which the graph decides when it compiles the node.
#[derive(Clone, Debug, Default)]
pub(crate) struct Binding {
    /// The parameters that a run binds before the optimizer: those in a call of an aggregate
    /// or of a window function that rewrites its call in the optimizer, where it can need its
    /// arguments as literals, and those in an argument that a Wasm or a JavaScript function
    /// takes as a constant, which the planner reads.
    early: BTreeSet<String>,
    /// Whether the node prepares its plan. A node that calls a stable function other than a
    /// session-clock function does not, because the optimizer folds the call to its value for one
    /// run.
    prepares: bool,
}

impl Binding {
    /// The binding of the parameters `params` of the node whose plan is `plan`.
    pub fn of(plan: &LogicalPlan, params: &[String]) -> Result<Self> {
        let mut early = BTreeSet::new();
        let mut prepares = true;
        plan.apply_with_subqueries(|op| {
            let schema = std::cell::LazyCell::new(|| {
                datafusion::logical_expr::utils::merge_schema(&op.inputs())
            });
            op.apply_expressions(|expr| {
                expr.apply(|expr| {
                    if rewrites(expr) {
                        placeholders(expr, &mut early);
                    } else if let Expr::BinaryExpr(binary) = expr {
                        use datafusion::logical_expr::Operator;
                        if matches!(binary.op, Operator::And | Operator::Or)
                            && !expr.column_refs().is_empty()
                            && !simple_filter(expr, &schema)
                        {
                            let mut terms = Vec::new();
                            flatten_chain(expr, binary.op, &mut terms);
                            for term in terms {
                                if term.column_refs().is_empty() {
                                    placeholders(term, &mut early);
                                }
                            }
                        }
                    }
                    for constant in (avenger_sql_wasm_functions::constant_arguments(expr).iter())
                        .chain(&avenger_sql_js_functions::constant_arguments(expr))
                    {
                        placeholders(constant, &mut early);
                    }
                    if let Expr::ScalarFunction(call) = expr {
                        let stable = call.func.signature().volatility == Volatility::Stable;
                        let is_clock =
                            call.args.is_empty() && clock_placeholder(call.func.name()).is_some();
                        prepares &= !stable || is_clock;
                    }
                    Ok(TreeNodeRecursion::Continue)
                })
            })
        })?;
        early.retain(|id| params.contains(id));
        Ok(Self { early, prepares })
    }
}

/// Flattens a nested chain of `op` (`And` or `Or`) into its operands.
fn flatten_chain<'a>(
    expr: &'a Expr,
    op: datafusion::logical_expr::Operator,
    out: &mut Vec<&'a Expr>,
) {
    match expr {
        Expr::BinaryExpr(binary) if binary.op == op => {
            flatten_chain(&binary.left, op, out);
            flatten_chain(&binary.right, op, out);
        }
        other => out.push(other),
    }
}

/// Whether `expr` is a call of an aggregate or of a window function that rewrites its call in
/// the optimizer: one with a `simplify`.
fn rewrites(expr: &Expr) -> bool {
    match expr {
        Expr::AggregateFunction(call) => call.func.simplify().is_some(),
        Expr::WindowFunction(call) => match &call.fun {
            WindowFunctionDefinition::AggregateUDF(func) => func.simplify().is_some(),
            WindowFunctionDefinition::WindowUDF(func) => func.simplify().is_some(),
        },
        _ => false,
    }
}

/// Add the ids of the placeholders of `expr` to `ids`.
fn placeholders(expr: &Expr, ids: &mut BTreeSet<String>) {
    let _ = expr.apply(|expr| {
        if let Expr::Placeholder(placeholder) = expr {
            ids.insert(placeholder.id.clone());
        }
        Ok(TreeNodeRecursion::Continue)
    });
}

/// What a prepared plan depends on, beside its node: the columns that its readers request, the
/// clauses of the selections that the node's own operators read, the values that the run binds
/// before the optimizer, and the types of the values that it binds after the optimizer, each in
/// the order of the node's parameters.
#[derive(PartialEq)]
struct Key {
    columns: Vec<usize>,
    selections: Vec<SelectionKey>,
    early: Vec<ScalarValue>,
    late: Vec<DataType>,
}

/// A prepared plan of a node.
pub(crate) struct Entry {
    key: Key,
    pub plan: LogicalPlan,
    /// The session-clock placeholders that the plan reads, paired with their UDFs.
    clocks: Vec<(String, Arc<ScalarUDF>)>,
    /// The columns that each cut's scan of the plan reads, by the position of the cut's input,
    /// as [`cut_requests`] gives them.
    pub cuts: Vec<Option<BTreeSet<usize>>>,
    /// The placeholders that a limit or an offset of the plan reads, whose values a reused plan
    /// takes as literals.
    pub limits: Vec<String>,
    /// Whether the node can reuse the physical plan of this plan, as [`reusable`] decides.
    pub reusable: bool,
    /// The physical plans that the node reuses for this plan.
    pub reuses: Arc<Reuses>,
    /// The error for which this prepared entry stopped reusing its physical plans, scoped to this
    /// entry so other keys of the same node continue reusing their plans.
    pub reuse_fell_back: Mutex<Option<String>>,
}

/// The prepared plans of a node, the latest used last, the error for which the node stopped
/// preparing its plan, and the errors for which entries stopped reusing their physical plans. A
/// clone holds none of them, as a node of another graph does.
#[derive(Default)]
pub(crate) struct Plans {
    entries: Arc<Mutex<Vec<Arc<Entry>>>>,
    fell_back: Mutex<Option<String>>,
    reuse_fallbacks: Arc<Mutex<Vec<String>>>,
}

impl Clone for Plans {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl std::fmt::Debug for Plans {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Plans")
    }
}

impl Plans {
    /// The error for which the node runs without a prepared plan, or else the errors for which
    /// entries stopped reusing their physical plans.
    pub fn fallbacks(&self) -> Vec<String> {
        if let Some(error) = lock(&self.fell_back).clone() {
            return vec![error];
        }
        lock(&self.reuse_fallbacks).clone()
    }

    /// Stop preparing the node's plan, because it failed to prepare with `error` where the plan
    /// that the run bound before the optimizer did not.
    pub fn fall_back(&self, error: &DataFusionError) {
        lock(&self.fell_back).get_or_insert_with(|| error.to_string());
        lock(&self.entries).clear();
    }

    fn find(&self, key: &Key) -> Option<Arc<Entry>> {
        let mut entries = lock(&self.entries);
        let position = entries.iter().position(|entry| entry.key == *key)?;
        let entry = entries.remove(position);
        entries.push(entry.clone());
        Some(entry)
    }

    /// Keep `entry`, or the entry of its key that another run kept first.
    fn keep(&self, entry: Entry) -> Arc<Entry> {
        let mut entries = lock(&self.entries);
        if let Some(kept) = entries.iter().find(|kept| kept.key == entry.key) {
            return kept.clone();
        }
        if entries.len() == ENTRIES {
            entries.remove(0);
        }
        let entry = Arc::new(entry);
        entries.push(entry.clone());
        entry
    }
}

/// Whether `node` prepares its plan: its binding allows it, and its plan has not failed to
/// prepare.
pub(crate) fn prepares(node: &QueryNode) -> bool {
    node.binding.prepares && lock(&node.plans.fell_back).is_none()
}

/// A node's prepared plan with the values of a run, which the run binds into the plan or writes
/// into the cells of a reused physical plan.
pub(crate) struct Prepared {
    pub entry: Arc<Entry>,
    /// The values that the run binds after the optimizer, the clock's among them, by the ids of
    /// their placeholders.
    pub values: HashMap<String, ScalarAndMetadata>,
    /// Where the node records the errors for which entries stopped reusing their physical plans.
    pub reuse_fallbacks: Arc<Mutex<Vec<String>>>,
}

impl Prepared {
    /// The plan with the values of the run.
    pub fn bind(&self) -> Result<LogicalPlan> {
        // DataFusion's map of values names a placeholder without its `$`.
        let values: HashMap<String, ScalarAndMetadata> = (self.values.iter())
            .map(|(id, value)| (id[1..].to_string(), value.clone()))
            .collect();
        let plan = (self.entry.plan.clone()).with_param_values(ParamValues::Map(values))?;
        literal_limits(plan)
    }
}

/// The prepared plan of the columns `columns` of `node` for `inputs`, with the values of the run.
/// The plan is the optimizer's for every value that the run binds after it, so it can scan an
/// input that the plan of one value would not.
pub(crate) fn prepared(
    node: &QueryNode,
    columns: &BTreeSet<usize>,
    inputs: &Inputs,
    state: &SessionState,
) -> Result<Prepared> {
    let mut early = HashMap::new();
    let mut late = HashMap::new();
    let mut key = Key {
        columns: columns.iter().copied().collect(),
        selections: Vec::new(),
        early: Vec::new(),
        late: Vec::new(),
    };
    for id in &node.params {
        let value = inputs.params.get_placeholders_with_values(id)?;
        if node.binding.early.contains(id) {
            key.early.push(value.value.clone());
            early.insert(id.clone(), value);
        } else {
            key.late.push(value.value.data_type());
            late.insert(id.clone(), value);
        }
    }
    for read in &node.selections {
        (key.selections).push(selection_key(
            &inputs.selections,
            &read.parameter,
            &read.owners,
        )?);
    }
    let entry = match node.plans.find(&key) {
        Some(entry) => entry,
        None => {
            count_work!(prepare);
            let entry = prepare(node, columns, inputs, state, &early, &late, key)?;
            node.plans.keep(entry)
        }
    };
    let mut values = late;
    if !entry.clocks.is_empty() {
        let Some(start) = state.execution_props().query_execution_start_time else {
            return internal_err!("a run has no start time");
        };
        let simplify = SimplifyContext::builder()
            .with_config_options(state.config_options().clone())
            .with_query_execution_start_time(Some(start))
            .build();
        for (id, func) in &entry.clocks {
            match func.simplify(Vec::new(), &simplify)? {
                ExprSimplifyResult::Simplified(Expr::Literal(value, metadata)) => {
                    values.insert(id.clone(), ScalarAndMetadata::new(value, metadata));
                }
                _ => {
                    return internal_err!(
                        "clock function `{}` did not simplify to a literal",
                        func.name()
                    );
                }
            }
        }
    }
    Ok(Prepared {
        entry,
        values,
        reuse_fallbacks: node.plans.reuse_fallbacks.clone(),
    })
}

/// `plan` with the value of each limit and offset, which can be the cast of a value that the
/// run bound. The physical planner takes only a literal, which the optimizer gives it for a
/// value that it sees.
pub(crate) fn literal_limits(plan: LogicalPlan) -> Result<LogicalPlan> {
    let simplifier = ExprSimplifier::new(SimplifyContext::default());
    let value = |expr: Option<Box<Expr>>| {
        expr.map(|expr| simplifier.simplify(*expr).map(Box::new))
            .transpose()
    };
    let plan = plan.transform_up_with_subqueries(|plan| match plan {
        LogicalPlan::Limit(limit) => Ok(Transformed::yes(LogicalPlan::Limit(Limit {
            skip: value(limit.skip)?,
            fetch: value(limit.fetch)?,
            input: limit.input,
        }))),
        plan => Ok(Transformed::no(plan)),
    })?;
    Ok(plan.data)
}

/// The prepared plan of `key`: the node's plan with its selections bound, the values `early`
/// bound, each placeholder of `late` of the type of its value, and each call of `now()` as the
/// placeholder of the clock, after the analyzer and the optimizer.
fn prepare(
    node: &QueryNode,
    columns: &BTreeSet<usize>,
    inputs: &Inputs,
    state: &SessionState,
    early: &HashMap<String, ScalarAndMetadata>,
    late: &HashMap<String, ScalarAndMetadata>,
    key: Key,
) -> Result<Entry> {
    let states: Vec<(&str, &SelectionState)> = (inputs.selections.iter())
        .map(|(name, state)| (name.as_str(), state))
        .collect();
    let plan = bind_selections(projected(node, columns)?, &states)?;
    let mut clocks: Vec<(String, Arc<ScalarUDF>)> = Vec::new();
    let plan = plan
        .transform_up_with_subqueries(|plan| {
            let names = NamePreserver::new(&plan);
            let plan = plan.map_expressions(|expr| {
                let name = names.save(&expr);
                let bound = expr.transform_up(|expr| match expr {
                    Expr::Placeholder(Placeholder { id, field }) => {
                        if let Some(value) = early.get(&id) {
                            let (value, metadata) = value.clone().into_inner();
                            return Ok(Transformed::yes(Expr::Literal(value, metadata)));
                        }
                        let Some(value) = late.get(&id) else {
                            return Ok(Transformed::no(Expr::Placeholder(Placeholder {
                                id,
                                field,
                            })));
                        };
                        let typed = Field::new(&id, value.value.data_type(), true);
                        Ok(Transformed::yes(Expr::Placeholder(Placeholder {
                            id,
                            field: Some(Arc::new(typed)),
                        })))
                    }
                    Expr::ScalarFunction(call)
                        if call.args.is_empty()
                            && clock_placeholder(call.func.name()).is_some() =>
                    {
                        let placeholder_id =
                            clock_placeholder(call.func.name()).expect("clock placeholder");
                        let func = call.func.clone();
                        let kind = Expr::ScalarFunction(call).get_type(&DFSchema::empty())?;
                        let field = Field::new(placeholder_id, kind, false);
                        if !clocks.iter().any(|(known, _)| known == placeholder_id) {
                            clocks.push((placeholder_id.to_string(), func));
                        }
                        Ok(Transformed::yes(Expr::Placeholder(Placeholder {
                            id: placeholder_id.to_string(),
                            field: Some(Arc::new(field)),
                        })))
                    }
                    expr => Ok(Transformed::no(expr)),
                })?;
                Ok(bound.update_data(|expr| name.restore(expr)))
            })?;
            // The types of the placeholders change the types of the columns above them, as
            // DataFusion computes them again after it binds the values of a plan.
            plan.map_data(|plan| match plan {
                LogicalPlan::Values(Values { values, .. }) => {
                    LogicalPlanBuilder::values(values)?.build()
                }
                plan => plan.recompute_schema(),
            })
        })?
        .data;
    let plan = state.optimize(&plan)?;
    let cuts = cut_requests(&plan, node.inputs.len())?;
    let mut limits = BTreeSet::new();
    plan.apply_with_subqueries(|plan| {
        match plan {
            LogicalPlan::Limit(limit) => {
                for expr in limit.skip.iter().chain(&limit.fetch) {
                    placeholders(expr, &mut limits);
                }
            }
            LogicalPlan::Extension(extension) => {
                if let Some(recursive) = extension
                    .node
                    .as_any()
                    .downcast_ref::<avenger_datafusion_recursive::RecursiveNode>(
                ) {
                    if let Some(depth) = &recursive.depth {
                        for expr in std::iter::once(&depth.lower).chain(&depth.upper) {
                            placeholders(expr, &mut limits);
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(TreeNodeRecursion::Continue)
    })?;
    Ok(Entry {
        key,
        reusable: reusable(&plan)?,
        plan,
        clocks,
        cuts,
        limits: limits.into_iter().collect(),
        reuses: Arc::default(),
        reuse_fell_back: Mutex::new(None),
    })
}
