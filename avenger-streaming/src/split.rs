//! The split of a query over the table of events: for each read of the events, the stateless
//! stages over it and the front that reduces their rows, and the downstream that reads the fronts'
//! outputs. The reads whose outputs are equal have one front.
//!
//! [`Fronts`](crate::Fronts) runs each frame's events through each read's stages once and applies
//! the rows that they keep to its front, whose output is a small table that it maintains.
//! The downstream is the rest of the query as a batch plan over those tables, which reads each
//! through a [`Slot`], so a join or a union of several fronts is downstream work. After every
//! frame, the result equals the batch plan of the whole query over every event so far. The fronts
//! take rows that only grow, as `events` does, so none of them needs a retraction:
//!
//! - an `AGGREGATE`, grouped or not, whose accumulators only add rows, and a `DISTINCT`, an
//!   aggregate grouped by every column without aggregates;
//! - an `ORDER BY ... LIMIT`, whose kept rows only leave when a new row takes their place;
//! - a `MATCH_RECOGNIZE` ordered by `seq`, whose matches before its settled frontier are final.
//!
//! A read of the events in a subquery of an expression that reads no row around it has its stages
//! and its front in the subquery. [`split`] gives the [`Reason`]s of a query of another shape,
//! which runs as its batch plan.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fmt,
    sync::Arc,
};

use crate::{expr_param_names, param_names};
use datafusion::{
    arrow::{
        array::{Array, ArrayRef, AsArray, RecordBatch, make_array},
        datatypes::{DataType, Field, Schema, SchemaRef},
    },
    common::{
        Column, DFSchema, DFSchemaRef, ScalarValue, TableReference,
        tree_node::{Transformed, TreeNode, TreeNodeRecursion},
    },
    datasource::{MemTable, TableProvider, provider_as_source, source_as_provider},
    logical_expr::{
        Between, BinaryExpr, Distinct, Expr, ExprSchemable, Limit, LogicalPlan, LogicalPlanBuilder,
        Operator, Projection, Sort, SortExpr, SubqueryAlias, TableScan, Volatility,
        utils::split_conjunction,
    },
    optimizer::simplify_expressions::{ExprSimplifier, SimplifyContext},
};

/// A condition of the stages of a front that bounds a column of `events`: a comparison, at the
/// top level of the condition of a `WHERE`, of `seq` or a timestamp column with a value. The
/// column reaches the `WHERE` from the scan without a change, through the projections and the
/// aliases under it. The value is an expression of literals, parameters, casts, arithmetic, and
/// functions whose value never changes, such as an interval, and it has the type of the column,
/// so the comparison casts neither side. The events of a part
/// of the log whose values of the column are all outside the bound give the front no row.
#[derive(Debug, Clone, PartialEq)]
pub struct Bound {
    /// The name of the column of `events`.
    pub column: String,
    /// The comparison, with the column on its left: `>=`, `>`, `=`, `<=`, or `<`.
    pub op: Operator,
    pub value: Expr,
}

impl Bound {
    /// Whether the bound leaves out the events before its value: a `>=`, a `>`, or an `=`. A
    /// front with such a bound, by a value near the latest events, reads few events of a log
    /// that grows.
    pub fn lower(&self) -> bool {
        matches!(self.op, Operator::GtEq | Operator::Gt | Operator::Eq)
    }
}

/// A query over `events`, split for a streaming runtime.
#[derive(Debug, Clone)]
pub struct Split {
    /// A front for each read of `events`, in the order of the plan, and one front for the reads
    /// whose outputs are equal nodes, as the reads of one view are.
    pub fronts: Vec<FrontSplit>,
    /// The rest of the query, which reads each front's output through its slot, and joins or
    /// unions the outputs of several fronts.
    pub downstream: LogicalPlan,
    /// The rest that a runtime of the fronts runs: the downstream, with the limited rows of each
    /// front that keeps its latest rows in the place of each `LIMIT` over the front's output.
    pub rest: LogicalPlan,
}

/// A read of `events`, or several with equal outputs: the stages over its scan, the front over
/// the stages, and the slot of the front's output.
#[derive(Debug, Clone)]
pub struct FrontSplit {
    /// The stages: the plan of the rows that reach the front, over the table `events`.
    pub stages: LogicalPlan,
    /// The scan of `events` in `stages`, which the fronts replace with a scan of each frame.
    pub scan: TableScan,
    pub front: Front,
    /// The node of the query whose rows are the front's output.
    pub output: LogicalPlan,
    /// The plan that replaces `output` in `downstream`: `slot.plan`, or intervening
    /// `Projection`/`SubqueryAlias` nodes between `Sort` and `Limit` re-rooted over `slot.plan`.
    pub(crate) replacement: LogicalPlan,
    /// The table of the front's output, which the downstream reads.
    pub slot: Slot,
    /// The latest rows of the front's output, for a front whose output keeps its final rows,
    /// such as `MATCH_RECOGNIZE`, for each distinct eligible `ORDER BY ... LIMIT` consumer in
    /// the downstream.
    pub latest: Vec<Latest>,
    /// Whether any read of `slot` in the downstream is not replaced by a `Latest` consumer
    /// (so the rest still reads the full output of the front through `slot`).
    pub reads_all: bool,
}

impl FrontSplit {
    /// The names of the parameters that the stages and the front read, without `$`.
    pub fn reads(&self) -> BTreeSet<String> {
        let mut names = param_names(&self.stages);
        names.extend(self.front_reads());
        names
    }

    /// The names of the parameters that the front reads, without its stages.
    fn front_reads(&self) -> BTreeSet<String> {
        let mut names = BTreeSet::new();
        match &self.front {
            Front::Aggregate { groups, aggregates } => {
                for expr in groups.iter().chain(aggregates) {
                    expr_param_names(expr, &mut names);
                }
            }
            Front::Limit { order, .. } => {
                for key in order {
                    expr_param_names(&key.expr, &mut names);
                }
            }
            Front::MatchRecognize(front) => {
                names.extend(param_names(&front.conditions));
                names.extend(param_names(&front.measures));
                for expr in &front.partition {
                    expr_param_names(expr, &mut names);
                }
            }
        }
        names
    }

    /// The names of the parameters that the stages read only in the values of lower bounds,
    /// and that the front does not read. A new value of such a parameter near the latest
    /// events builds a run that reads few events.
    pub fn lower_bound_reads(&self) -> BTreeSet<String> {
        let mut bounded: HashMap<String, usize> = HashMap::new();
        for bound in self.bounds().iter().filter(|bound| bound.lower()) {
            count_params(&bound.value, &mut bounded);
        }
        let mut all: HashMap<String, usize> = HashMap::new();
        let _ = self.stages.apply(|node| {
            node.apply_expressions(|expr| {
                count_params(expr, &mut all);
                Ok(TreeNodeRecursion::Continue)
            })
        });
        let front = self.front_reads();
        (bounded.into_iter())
            .filter(|(name, count)| all.get(name) == Some(count) && !front.contains(name))
            .map(|(name, _)| name)
            .collect()
    }

    /// The bounds of the stages: the conditions of their `WHERE`s that compare a column of
    /// `events` with a value. Every row that reaches the front passes each of them.
    pub fn bounds(&self) -> Vec<Bound> {
        let mut bounds = Vec::new();
        let _ = self.stages.apply(|node| {
            if let LogicalPlan::Filter(filter) = node {
                let conjuncts = split_conjunction(&filter.predicate);
                for conjunct in conjuncts {
                    bounds_of(conjunct, &filter.input, &mut bounds);
                }
            }
            Ok(TreeNodeRecursion::Continue)
        });
        bounds
    }
}

/// The row-wise stages and the `ORDER BY ... LIMIT` over a front's output, at each place where
/// the downstream reads the output. Over an output of final rows, which only accumulate, and open
/// rows, the limit's rows are the limit's rows of the first `skip + fetch` final rows in its
/// order and the open rows, so a runtime keeps those final rows instead of reading every final
/// row on each frame.
#[derive(Debug, Clone)]
pub struct Latest {
    /// The downstream's stages, which read the front's output through `input`.
    pub stages: LogicalPlan,
    /// Dedicated input slot for `stages`, kept separate from the front's own `slot` so mixed
    /// full-history + `Latest` plans never overwrite the full-history table.
    pub input: Slot,
    /// The first `skip + fetch` rows of the stages' rows that `candidates` holds, in the order.
    pub top: LogicalPlan,
    pub candidates: Slot,
    pub skip: usize,
    /// Each distinct `LIMIT` node of the downstream over the front's output, paired with the plan
    /// over `limited` that replaces it in the split's rest.
    pub(crate) limits: Vec<(LogicalPlan, LogicalPlan)>,
    /// The limit's rows, which the split's rest reads in the place of each of the limits.
    pub limited: Slot,
}

impl Latest {
    /// The names of the parameters that the stages and the order read, without `$`.
    pub fn reads(&self) -> BTreeSet<String> {
        let mut names = param_names(&self.stages);
        names.extend(param_names(&self.top));
        names
    }
}

/// The front of a streaming query, over the rows of the stages.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Front {
    /// An `AGGREGATE`: its output is the group values, then the aggregates, of each group, and
    /// one row without groups, also over no rows.
    Aggregate {
        groups: Vec<Expr>,
        aggregates: Vec<Expr>,
    },
    /// An `ORDER BY ... LIMIT`: its output is the rows from `skip` to `skip + fetch` in the order
    /// of `order`, whose last key is `seq`, so the order has no ties.
    Limit {
        order: Vec<SortExpr>,
        skip: usize,
        fetch: usize,
    },
    /// A `MATCH_RECOGNIZE` ordered by `seq`: its output is a row of measures for each match.
    MatchRecognize(Box<MatchFront>),
}

/// The pieces of a front of `MATCH_RECOGNIZE`, which a runtime runs on the rows that each needs.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MatchFront {
    /// The rows' positions and conditions: the window projection under the clause's node, over
    /// the stages' rows that `staged` holds.
    pub conditions: LogicalPlan,
    pub staged: Slot,
    /// The measures: the plan over the node's rows that `node_rows` holds, one for each row of
    /// each match and one for each empty match.
    pub measures: LogicalPlan,
    pub node_rows: Slot,
    pub call: avenger_datafusion_transforms::match_recognize::MatchRecognizeCall,
    /// The partition expressions, over the stages' rows.
    pub partition: Vec<Expr>,
    /// The column `seq` of the stages' rows, the clause's order.
    pub seq: Column,
    /// The most rows that a condition reads before its row, by `PREV`, and after it, by `NEXT`.
    pub back: usize,
    pub ahead: usize,
}

/// A cause for which a query over the events does not split, so it runs as its batch plan over
/// the whole log after each frame of events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reason {
    pub kind: Kind,
    /// The node of the plan that causes the reason, or `None` for a reason of the whole query
    /// or of a read without such a node.
    pub node: Option<Arc<LogicalPlan>>,
    /// The name under which the plan scans the events at the read of the reason, or `None`
    /// for a reason of the whole query.
    pub read: Option<TableReference>,
    /// The cause and its effect, with the function, the operator, or the placeholder that the
    /// reason names.
    pub message: String,
}

impl Reason {
    fn new(kind: Kind, node: Option<&LogicalPlan>, message: impl Into<String>) -> Reason {
        Reason {
            kind,
            node: node.cloned().map(Arc::new),
            read: None,
            message: effect(message.into()),
        }
    }
}

/// The name of the operator of `node`, as `Limit`: the start of its line in a plan's text.
fn operator_name(node: &LogicalPlan) -> String {
    let text = node.display().to_string();
    let name = text.split([':', ' ']).next().unwrap_or_default();
    name.to_string()
}

/// The message of a reason: its cause, and what it costs a query.
fn effect(cause: String) -> String {
    format!(
        "{cause}, so the query does not run incrementally: each frame of events reads every event again"
    )
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// The kind of a [`Reason`], which a host matches in place of the reason's text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    JavaScript,
    Wasm,
    /// Only row-wise operators stand over the read, so the result has a row for each event.
    NoFront,
    /// An `ORDER BY` over the read without a `LIMIT`.
    OrderWithoutLimit,
    /// An `OFFSET` over the read without a `LIMIT`.
    OffsetWithoutLimit,
    /// The last key of an `ORDER BY ... LIMIT` is not `seq`.
    OrderKey,
    /// A `LIMIT` or an `OFFSET` that is not a literal or a constant.
    LimitNotLiteral,
    /// A window function over the read, or `HAVING MAX` or `HAVING MIN`.
    Window,
    /// A join over the read, before a front.
    Join,
    /// A set operation over the read, before a front.
    SetOperation,
    /// An `AGGREGATE` with `ROLLUP`, `CUBE`, or `GROUPING SETS`.
    GroupingSets,
    /// A table function other than `MATCH_RECOGNIZE` over the read, before a front.
    TableFunction,
    /// An input that the query reads at several places, as a chart of several marks reads its
    /// rows, over the read, before a front.
    SharedInput,
    /// A row-wise operator before the front reads a subquery.
    StageSubquery,
    /// An expression of the front reads a subquery.
    FrontSubquery,
    /// The query calls a function whose value changes as time passes.
    ChangingFunction,
    /// A subquery that reads the events also reads a row of the query around it.
    CorrelatedRead,
    /// The stages or the front read a placeholder that takes no scalar value, as the state of
    /// a selection.
    SelectionState,
    /// A `MATCH_RECOGNIZE` whose `ORDER BY` is not `seq` ascending.
    MatchOrder,
    /// A `PREV` or a `NEXT` whose offset is not a literal or a constant.
    MatchOffset,
    /// A `MATCH_RECOGNIZE` whose plan the runtime does not read.
    MatchPlan,
    /// Another operator over the read, before a front.
    Operator,
}

/// Whether the result of a query that does not split grows by its nature, or the fronts do not
/// cover its shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Class {
    /// The result holds a row for each event, so no front bounds it.
    Grows,
    /// A shape that no front covers.
    Unsupported,
}

impl Kind {
    /// The name of the kind, which a diagnostic holds as its code.
    pub fn code(self) -> &'static str {
        match self {
            Kind::JavaScript => "javascript",
            Kind::Wasm => "wasm",
            Kind::NoFront => "no-front",
            Kind::OrderWithoutLimit => "order-without-limit",
            Kind::OffsetWithoutLimit => "offset-without-limit",
            Kind::OrderKey => "order-key",
            Kind::LimitNotLiteral => "limit-not-literal",
            Kind::Window => "window",
            Kind::Join => "join",
            Kind::SetOperation => "set-operation",
            Kind::GroupingSets => "grouping-sets",
            Kind::TableFunction => "table-function",
            Kind::SharedInput => "shared-input",
            Kind::StageSubquery => "stage-subquery",
            Kind::FrontSubquery => "front-subquery",
            Kind::ChangingFunction => "changing-function",
            Kind::CorrelatedRead => "correlated-read",
            Kind::SelectionState => "selection-state",
            Kind::MatchOrder => "match-order",
            Kind::MatchOffset => "match-offset",
            Kind::MatchPlan => "match-plan",
            Kind::Operator => "operator",
        }
    }

    /// The correction of a query with a reason of the kind.
    pub fn help(self) -> &'static str {
        match self {
            Kind::Wasm => "Evaluate Wasm over the full event window on each update.",
            Kind::JavaScript => "Evaluate JavaScript over the full event window on each update.",
            Kind::NoFront => {
                "End the read with AGGREGATE, DISTINCT, ORDER BY ... LIMIT, or MATCH_RECOGNIZE."
            }
            Kind::OrderWithoutLimit | Kind::OffsetWithoutLimit => "Add a LIMIT.",
            Kind::OrderKey => "Add seq as the last key.",
            Kind::LimitNotLiteral => "Write the count as a literal.",
            Kind::Window => {
                "For the row before or after, use PREV or NEXT in a MATCH_RECOGNIZE ordered by seq. A window over the result of a front runs incrementally."
            }
            Kind::Join => "Reduce the events first and join the result.",
            Kind::SetOperation => "Give each read its own reduction and combine the results.",
            Kind::GroupingSets => {
                "Write an AGGREGATE for each grouping and combine them with UNION ALL."
            }
            Kind::TableFunction => "Reduce the events first and apply the function to the result.",
            Kind::SharedInput => {
                "Reduce the events first, as with an AGGREGATE or a MATCH_RECOGNIZE in a local table, and read the result at several places."
            }
            Kind::StageSubquery | Kind::FrontSubquery => {
                "Read the subquery's value through a variable."
            }
            Kind::ChangingFunction => {
                "Read the time of an event from its ts, or read a variable that a statement with a schedule sets."
            }
            Kind::CorrelatedRead => {
                "Reduce the events in a statement of its own and join its result."
            }
            Kind::SelectionState => {
                "Reduce the events first and filter the result by the selection."
            }
            Kind::MatchOrder => "Order by seq.",
            Kind::MatchOffset => "Write the offset as a literal.",
            Kind::MatchPlan => {
                "Report this query: a MATCH_RECOGNIZE ordered by seq runs incrementally."
            }
            Kind::Operator => "Reduce the events first.",
        }
    }

    pub fn class(self) -> Class {
        match self {
            Kind::NoFront | Kind::OrderWithoutLimit | Kind::OffsetWithoutLimit => Class::Grows,
            _ => Class::Unsupported,
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

/// What a placeholder of a plan holds, which a caller of [`split`] tells by the placeholder's
/// name without `$`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Param {
    /// A value that does not change while the plan lives. The plan that runs holds it as a
    /// literal, so a count that must be a literal can be a constant. A caller that splits the
    /// plan before the value is known, as an analysis does, gets a front whose count is one in
    /// place of the value, and runs no such front.
    Constant,
    /// A scalar value that a run binds, which can change between runs.
    Value,
    /// A scalar value that a statement over the events or with a schedule of a period sets, so
    /// it changes at some frames.
    Frame,
    /// A scalar value that a statement with a schedule of each frame sets, so it changes at
    /// every frame.
    EachFrame,
    /// No scalar value, as the state of a selection.
    State,
}

impl Param {
    /// Whether the value changes with the frames of a session.
    pub fn changes(self) -> bool {
        matches!(self, Param::Frame | Param::EachFrame)
    }
}

fn reject<T>(kind: Kind, node: &LogicalPlan, message: impl Into<String>) -> Result<T, Reason> {
    Err(Reason::new(kind, Some(node), message))
}

/// A table that the fronts fill, and the plan that reads it under the names and qualifiers of the
/// output that it replaces.
#[derive(Debug, Clone)]
pub struct Slot {
    table: Arc<MemTable>,
    schema: SchemaRef,
    pub plan: LogicalPlan,
}

/// Two slots are equal when their plans are: they have one name and the columns of equal
/// outputs, and each has a table of its own.
impl PartialEq for Slot {
    fn eq(&self, other: &Slot) -> bool {
        self.plan == other.plan
    }
}

impl Eq for Slot {}

impl std::hash::Hash for Slot {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.plan.hash(state);
    }
}

impl Slot {
    /// The slot of the output `schema`, as the table `name`.
    pub fn new(name: &str, schema: &DFSchemaRef) -> Slot {
        let fields: Vec<Field> = (schema.fields().iter().enumerate())
            .map(|(i, f)| Field::new(format!("c{i}"), f.data_type().clone(), true))
            .collect();
        let arrow = Arc::new(Schema::new(fields));
        let table = Arc::new(MemTable::try_new(arrow.clone(), vec![vec![]]).expect("a table"));
        let exprs: Vec<Expr> = (schema.iter().enumerate())
            .map(|(i, (qualifier, field))| {
                let column = Expr::Column(Column::new(Some(name), format!("c{i}")));
                column.alias_qualified(qualifier.cloned(), field.name())
            })
            .collect();
        let plan = LogicalPlanBuilder::scan(name, provider_as_source(table.clone()), None)
            .and_then(|b| b.project(exprs))
            .and_then(|b| b.build())
            .expect("the plan of a slot");
        Slot {
            table,
            schema: arrow,
            plan,
        }
    }

    /// The table that the slot's plan scans.
    pub fn table(&self) -> Arc<dyn TableProvider> {
        self.table.clone()
    }

    /// A plan scanning the slot's table with the output qualifiers and names of `schema`.
    pub(crate) fn plan_for(&self, schema: &DFSchemaRef) -> LogicalPlan {
        let name = match &self.plan {
            LogicalPlan::Projection(projection) => match projection.input.as_ref() {
                LogicalPlan::TableScan(scan) => scan.table_name.clone(),
                _ => unreachable!("the slot's plan scans its table"),
            },
            _ => unreachable!("the slot's plan projects its table"),
        };
        let exprs: Vec<Expr> = (schema.iter().enumerate())
            .map(|(i, (qualifier, field))| {
                let column = Expr::Column(Column::new(Some(name.clone()), format!("c{i}")));
                column.alias_qualified(qualifier.cloned(), field.name())
            })
            .collect();
        LogicalPlanBuilder::scan(name, provider_as_source(self.table.clone()), None)
            .and_then(|b| b.project(exprs))
            .and_then(|b| b.build())
            .expect("the plan of a slot")
    }

    /// Replaces the rows with none. It waits for the scans that copy the table's rows, each of
    /// which holds the table's lock across no `await`.
    pub async fn set_empty(&self) {
        *self.table.batches[0].write().await = Vec::new();
    }

    /// Replaces the rows with `columns`, a batch of the replaced output's columns in order. It
    /// waits as [`Slot::set_empty`] does. The columns are compact, as [`compact`] makes them.
    pub async fn set(&self, columns: Vec<ArrayRef>) {
        self.set_compact(columns.into_iter().map(compact).collect())
            .await;
    }

    /// Replaces the rows with `columns`, as [`Slot::set`] does, where the columns are compact
    /// already.
    pub(crate) async fn set_compact(&self, columns: Vec<ArrayRef>) {
        let batch = RecordBatch::try_new(self.schema.clone(), columns).expect("the slot's columns");
        *self.table.batches[0].write().await = vec![batch];
    }
}

/// `column` without the buffers that its values do not need: a column of views holds the data
/// of its own values only, and not the buffers of the frames that its values came from, and a
/// column without a NULL has no validity buffer. The operators of a batch plan give such columns,
/// so a reader that encodes the rows of the rest, as a chart does, writes the bytes that it
/// writes of the batch plan's rows.
pub(crate) fn compact(column: ArrayRef) -> ArrayRef {
    let column: ArrayRef = match column.data_type() {
        DataType::Utf8View => Arc::new(column.as_string_view().gc()),
        DataType::BinaryView => Arc::new(column.as_binary_view().gc()),
        _ => column,
    };
    match column.nulls() {
        Some(nulls) if nulls.null_count() == 0 => {
            let data = column.to_data().into_builder().nulls(None);
            make_array(data.build().expect("the column without its validity"))
        }
        _ => column,
    }
}

/// Whether `plan` scans the table of events `events`, under any name, in its subqueries too.
pub fn reads_events(plan: &LogicalPlan, events: &Arc<dyn TableProvider>) -> bool {
    let mut found = false;
    let _ = plan.apply_with_subqueries(|node| {
        found |= scans(node, events);
        Ok(match found {
            true => TreeNodeRecursion::Stop,
            false => TreeNodeRecursion::Continue,
        })
    });
    found
}

/// The split of `plan`, the plan of a query that reads `events`, its catalog's table of events,
/// or every reason for which it doesn't split. Each read of `events` has a front, which the
/// reads with equal outputs share, and the downstream reads the fronts' outputs. `param` tells
/// what each placeholder of the plan holds, by its name without `$`.
///
/// Each read that has no front gives one reason, of the first node over it that ends its stages
/// without one. A cause of the whole query gives one reason. The first reason is the one that
/// decides alone: the others tell what else the query needs to split.
///
/// A plan that reads no events is its own downstream, without a front.
pub fn split(
    plan: &LogicalPlan,
    events: &Arc<dyn TableProvider>,
    param: &dyn Fn(&str) -> Param,
) -> Result<Split, Vec<Reason>> {
    let mut reads = 0;
    let _ = plan.apply_with_subqueries(|node| {
        if scans(node, events) {
            reads += 1;
        }
        Ok(TreeNodeRecursion::Continue)
    });
    if reads == 0 {
        return Ok(Split {
            fronts: Vec::new(),
            downstream: plan.clone(),
            rest: plan.clone(),
        });
    }
    if avenger_sql_wasm_functions::contains_wasm(plan).unwrap_or(true) {
        return Err(vec![Reason::new(
            Kind::Wasm,
            None,
            "Wasm functions require batch evaluation",
        )]);
    }
    if avenger_sql_js_functions::contains_js(plan).unwrap_or(true) {
        return Err(vec![Reason::new(
            Kind::JavaScript,
            None,
            "JavaScript functions require batch evaluation",
        )]);
    }
    let mut reasons: Vec<Reason> = Vec::new();
    let mut paths = Vec::new();
    let is_scan = |node: &LogicalPlan| scans(node, events);
    paths_to(plan, &is_scan, &mut Vec::new(), &mut paths);
    // A subquery with a reference to the rows around it has no rows of its own, so a front in it
    // has none to keep.
    if paths.len() < reads {
        let uncorrelated: HashSet<TableReference> = (paths.iter())
            .filter_map(|path| match path.last() {
                Some(LogicalPlan::TableScan(scan)) => Some(scan.table_name.clone()),
                _ => None,
            })
            .collect();
        let mut correlated: Vec<TableReference> = Vec::new();
        let _ = plan.apply_with_subqueries(|node| {
            if scans(node, events)
                && let LogicalPlan::TableScan(scan) = node
                && !uncorrelated.contains(&scan.table_name)
                && !correlated.contains(&scan.table_name)
            {
                correlated.push(scan.table_name.clone());
            }
            Ok(TreeNodeRecursion::Continue)
        });
        let message =
            "A subquery that reads avenger.events also reads a row of the query around it";
        if correlated.is_empty() {
            reasons.push(Reason::new(Kind::CorrelatedRead, None, message));
        } else {
            for read in correlated {
                let mut reason = Reason::new(Kind::CorrelatedRead, None, message);
                reason.read = Some(read);
                reasons.push(reason);
            }
        }
    }
    // The analyzer names each scan of a table on its own, so the output nodes of two reads that
    // a query writes differ. The reads of one plan that a query holds at several places, as the
    // plan of a view, have equal output nodes, which hold the same rows: a front reads
    // no table but the events. They have one front, whose slot replaces each of them.
    let mut fronts: Vec<FrontSplit> = Vec::new();
    let mut replaced: Vec<LogicalPlan> = Vec::new();
    for path in &paths {
        let name = match fronts.len() {
            0 => "front".to_string(),
            n => format!("front_{n}"),
        };
        match front_of(path, &name, param) {
            Ok((front, node)) => {
                if !replaced.contains(&node) {
                    fronts.push(front);
                    replaced.push(node);
                }
            }
            Err(mut reason) => {
                if let Some(LogicalPlan::TableScan(scan)) = path.last() {
                    reason.read = Some(scan.table_name.clone());
                }
                // The reads under one node that ends their stages share its reason.
                let known = reasons.iter().any(|known| {
                    known.kind == reason.kind
                        && known.node == reason.node
                        && (known.node.is_some() || known.read == reason.read)
                });
                if !known {
                    reasons.push(reason);
                }
            }
        }
    }
    // A function whose value changes between calls, anywhere: a stream would read it at other
    // times than the batch plan does, and an optimized plan holds its value as a constant. A
    // stage that reads one has its reason already.
    if let Some((name, volatility, node)) = time_function(plan)
        && !(reasons.iter()).any(|reason| reason.kind == Kind::ChangingFunction)
    {
        let why = match volatility {
            Volatility::Volatile => "changes on each call",
            _ => "changes as time passes",
        };
        reasons.push(Reason::new(
            Kind::ChangingFunction,
            Some(&node),
            format!("The query reads the function {name}, whose value {why}"),
        ));
    }
    // A front holds the scalar values of its parameters, and a state is none.
    let state =
        |names: BTreeSet<String>| names.into_iter().find(|name| param(name) == Param::State);
    let state_reason = |name: String, read: Option<&TableScan>| Reason {
        kind: Kind::SelectionState,
        node: None,
        read: read.map(|scan| scan.table_name.clone()),
        message: effect(format!(
            "The front over avenger.events reads `${name}`, the state of a selection, which is no scalar value"
        )),
    };
    for front in &fronts {
        if let Some(name) = state(front.reads()) {
            reasons.push(state_reason(name, Some(&front.scan)));
        }
    }
    if !reasons.is_empty() {
        return Err(reasons);
    }
    let mut downstream = plan.clone();
    let mut targets = replaced;
    for i in 0..fronts.len() {
        let target = targets[i].clone();
        let with = fronts[i].replacement.clone();
        downstream = replace(&downstream, &target, &with);
        for later in &mut targets[i + 1..] {
            *later = replace(later, &target, &with);
        }
        for later in &mut fronts[i + 1..] {
            later.output = replace(&later.output, &target, &with);
            later.replacement = replace(&later.replacement, &target, &with);
        }
    }
    // A front of final rows keeps the latest ones by its own reads, whatever the other fronts.
    // The limits of a front hold no other front's output, since their stages are row-wise, so
    // the rest takes the limited rows of each front in turn.
    let mut rest = downstream.clone();
    for (index, front) in fronts.iter_mut().enumerate() {
        if !matches!(front.front, Front::MatchRecognize(_)) {
            continue;
        }
        let analysis = latest_of(&downstream, &front.slot, index, param);
        front.reads_all = analysis.reads_all;
        front.latest = analysis.latest;
    }
    let mut all_limits: Vec<(usize, usize, usize)> = Vec::new();
    for (fi, front) in fronts.iter().enumerate() {
        for (li, latest) in front.latest.iter().enumerate() {
            for ri in 0..latest.limits.len() {
                all_limits.push((fi, li, ri));
            }
        }
    }
    for idx in 0..all_limits.len() {
        let (fi, li, ri) = all_limits[idx];
        let (limit, replacement) = fronts[fi].latest[li].limits[ri].clone();
        rest = replace(&rest, &limit, &replacement);
        for &(nfi, nli, nri) in &all_limits[idx + 1..] {
            let (next_limit, next_replacement) = &mut fronts[nfi].latest[nli].limits[nri];
            *next_limit = replace(next_limit, &limit, &replacement);
            *next_replacement = replace(next_replacement, &limit, &replacement);
        }
    }
    Ok(Split {
        fronts,
        downstream,
        rest,
    })
}

/// The front of the read of `events` at the end of `path`, the nodes from the plan's root down to
/// the scan, and the node of the front's output, which the slot of the table `name` replaces.
fn front_of(
    path: &[LogicalPlan],
    name: &str,
    param: &dyn Fn(&str) -> Param,
) -> Result<(FrontSplit, LogicalPlan), Reason> {
    let LogicalPlan::TableScan(scan) = path.last().expect("the scan") else {
        unreachable!("the path ends at the scan");
    };
    // The stages: the stateless operators right above the scan.
    let mut top = path.len() - 1;
    while top > 0 && stateless(&path[top - 1])? {
        top -= 1;
    }
    if top == 0 {
        return Err(Reason::new(
            Kind::NoFront,
            None,
            "This read of avenger.events has only row-wise operators over it, and its result grows with every event",
        ));
    }
    let stages = &path[top];
    if let Some((front, measures)) = match_recognize(path, top, param)? {
        let front = Front::MatchRecognize(Box::new(front));
        return Ok(front_split(name, stages, scan, front, &path[measures]));
    }
    let node = &path[top - 1];
    if let LogicalPlan::Extension(extension) = node {
        // An input that several places of the query read, each with its own operators.
        if extension.node.name() == "Shared" {
            return reject(
                Kind::SharedInput,
                node,
                "The query reads these rows at several places, as a chart of several marks does, and they come from avenger.events before a front reduces them",
            );
        }
        if extension
            .node
            .as_any()
            .is::<avenger_datafusion_transforms::table_function::TableFunctionNode>()
        {
            return reject(
                Kind::TableFunction,
                node,
                format!(
                    "The table function {} reads avenger.events before a front reduces them",
                    extension.node.name()
                ),
            );
        }
        return reject(
            Kind::Operator,
            node,
            format!(
                "The operator {} reads avenger.events before a front reduces them",
                extension.node.name()
            ),
        );
    }
    if has_subquery(node) {
        return reject(
            Kind::FrontSubquery,
            node,
            "The front over avenger.events reads a subquery",
        );
    }
    let (front, replaced) = match node {
        LogicalPlan::Aggregate(aggregate) => {
            if (aggregate.group_expr.iter()).any(|e| matches!(e, Expr::GroupingSet(_))) {
                return reject(
                    Kind::GroupingSets,
                    node,
                    "This AGGREGATE over avenger.events has ROLLUP, CUBE or GROUPING SETS",
                );
            }
            let front = Front::Aggregate {
                groups: aggregate.group_expr.clone(),
                aggregates: aggregate.aggr_expr.clone(),
            };
            (front, node)
        }
        LogicalPlan::Sort(sort) => {
            let sort_idx = top - 1;
            let mut above = sort_idx;
            while above > 0
                && matches!(
                    path[above - 1],
                    LogicalPlan::Projection(_) | LogicalPlan::SubqueryAlias(_)
                )
            {
                above -= 1;
            }
            let Some(LogicalPlan::Limit(limit)) = above.checked_sub(1).map(|i| &path[i]) else {
                return reject(
                    Kind::OrderWithoutLimit,
                    node,
                    "This ORDER BY over avenger.events has no LIMIT, and its result grows with every event",
                );
            };
            let limit_idx = above - 1;
            let (skip, fetch) = limits(limit, param)
                .map_err(|(kind, message)| Reason::new(kind, Some(&path[limit_idx]), message))?;
            let last_is_seq = (sort.expr.last()).is_some_and(|key| is_seq(&key.expr, stages));
            if !last_is_seq {
                return reject(
                    Kind::OrderKey,
                    node,
                    "The last key of this ORDER BY ... LIMIT over avenger.events is not seq, which gives ties no order of their own",
                );
            }
            let front = Front::Limit {
                order: sort.expr.clone(),
                skip,
                fetch,
            };
            let slot = Slot::new(name, node.schema());
            let replacement = re_root_chain(&path[limit_idx + 1..sort_idx], slot.plan.clone())
                .unwrap_or_else(|| slot.plan.clone());
            let split = FrontSplit {
                stages: stages.clone(),
                scan: scan.clone(),
                front,
                output: path[limit_idx].clone(),
                replacement,
                slot,
                latest: Vec::new(),
                reads_all: true,
            };
            return Ok((split, path[limit_idx].clone()));
        }
        // `DISTINCT` is an aggregate grouped by every column, without aggregates.
        LogicalPlan::Distinct(Distinct::All(_)) => {
            let front = Front::Aggregate {
                groups: stages
                    .schema()
                    .columns()
                    .into_iter()
                    .map(Expr::Column)
                    .collect(),
                aggregates: Vec::new(),
            };
            (front, node)
        }
        LogicalPlan::Window(_) => {
            return reject(
                Kind::Window,
                node,
                "This window reads every row of avenger.events",
            );
        }
        LogicalPlan::Join(_) => {
            return reject(
                Kind::Join,
                node,
                "This join reads avenger.events before a front reduces them",
            );
        }
        LogicalPlan::Union(_) => {
            return reject(
                Kind::SetOperation,
                node,
                "This set operation reads avenger.events before a front reduces them",
            );
        }
        other => {
            return reject(
                Kind::Operator,
                node,
                format!(
                    "The operator {} reads avenger.events before a front reduces them",
                    operator_name(other)
                ),
            );
        }
    };
    Ok(front_split(name, stages, scan, front, replaced))
}

/// Re-roots a chain of `Projection`/`SubqueryAlias` nodes (ordered from outer to inner, as in a
/// root-to-leaf path) onto `base`, whose schema matches the innermost node's input schema.
fn re_root_chain(chain: &[LogicalPlan], base: LogicalPlan) -> Option<LogicalPlan> {
    let mut cur = base;
    for node in chain.iter().rev() {
        cur = match node {
            LogicalPlan::Projection(projection) => LogicalPlan::Projection(
                Projection::try_new_with_schema(
                    projection.expr.clone(),
                    Arc::new(cur),
                    projection.schema.clone(),
                )
                .ok()?,
            ),
            LogicalPlan::SubqueryAlias(alias) => LogicalPlan::SubqueryAlias(
                SubqueryAlias::try_new(Arc::new(cur), alias.alias.clone()).ok()?,
            ),
            _ => return None,
        };
    }
    Some(cur)
}

/// The front `front` over `stages`, whose output is the node `replaced`, and that node.
fn front_split(
    name: &str,
    stages: &LogicalPlan,
    scan: &TableScan,
    front: Front,
    replaced: &LogicalPlan,
) -> (FrontSplit, LogicalPlan) {
    let slot = Slot::new(name, replaced.schema());
    let replacement = slot.plan.clone();
    let split = FrontSplit {
        stages: stages.clone(),
        scan: scan.clone(),
        front,
        output: replaced.clone(),
        replacement,
        slot,
        latest: Vec::new(),
        reads_all: true,
    };
    (split, replaced.clone())
}

/// The condition for which a downstream with an `ORDER BY ... LIMIT` over a front's output is
/// not the latest rows of that output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Missed {
    /// The limit is no literal.
    Limit,
    /// The stages or the order before the limit read the state of a selection.
    SelectionState,
    /// The stages or the order before the limit read a subquery.
    Subquery,
}

/// An `ORDER BY ... LIMIT` over a front's output that is not the latest rows of that output: its
/// `LIMIT`, and the condition that fails.
pub(crate) struct MissedOrder {
    pub limit: LogicalPlan,
    pub missed: Missed,
}

/// The result of analyzing all reads of a `MATCH_RECOGNIZE` front's slot in `downstream`.
pub(crate) struct LatestAnalysis {
    pub latest: Vec<Latest>,
    pub reads_all: bool,
    pub missed: Vec<MissedOrder>,
}

/// The latest rows of the output of the front at `index` of the split: extracts each eligible
/// `ORDER BY ... LIMIT` read of `slot` independently (accepting zero or more `Projection` or
/// `SubqueryAlias` nodes between `Sort` and `Limit`), grouping structurally equal
/// `(stages, sort, skip, fetch)` reads into one [`Latest`]. Any read that is not replaced by a
/// [`Latest`] sets `reads_all = true`; when every read is an ordered read and at least one is
/// ineligible, `missed` lists each ineligible `LIMIT` and its cause.
pub(crate) fn latest_of(
    downstream: &LogicalPlan,
    slot: &Slot,
    index: usize,
    param: &dyn Fn(&str) -> Param,
) -> LatestAnalysis {
    let mut paths = Vec::new();
    let is_slot = |node: &LogicalPlan| node == &slot.plan;
    paths_to(downstream, &is_slot, &mut Vec::new(), &mut paths);
    if paths.is_empty() {
        return LatestAnalysis {
            latest: Vec::new(),
            reads_all: false,
            missed: Vec::new(),
        };
    }

    struct Group {
        stages: LogicalPlan,
        sort_exprs: Vec<SortExpr>,
        skip: usize,
        fetch: usize,
        keep: usize,
        reads: Vec<(LogicalPlan, DFSchemaRef, Vec<LogicalPlan>)>,
    }

    let mut groups: Vec<Group> = Vec::new();
    let mut missed: Vec<MissedOrder> = Vec::new();
    let mut has_non_ordered = false;
    let mut reads_all = false;
    let push_missed = |missed: &mut Vec<MissedOrder>, limit: LogicalPlan, reason: Missed| {
        if !missed.iter().any(|existing| existing.limit == limit) {
            missed.push(MissedOrder {
                limit,
                missed: reason,
            });
        }
    };

    for path in &paths {
        let mut at = path.len() - 1;
        let mut subquery = false;
        while at > 0 {
            match stateless(&path[at - 1]) {
                Ok(true) => at -= 1,
                Err(reason) if reason.kind == Kind::StageSubquery => {
                    subquery = true;
                    at -= 1;
                }
                _ => break,
            }
        }
        let Some(sort_idx) = at.checked_sub(1) else {
            has_non_ordered = true;
            reads_all = true;
            continue;
        };
        let sort_node = &path[sort_idx];
        let LogicalPlan::Sort(sort) = sort_node else {
            has_non_ordered = true;
            reads_all = true;
            continue;
        };
        let mut above = sort_idx;
        while above > 0
            && matches!(
                path[above - 1],
                LogicalPlan::Projection(_) | LogicalPlan::SubqueryAlias(_)
            )
        {
            above -= 1;
        }
        let Some(limit_idx) = above.checked_sub(1) else {
            has_non_ordered = true;
            reads_all = true;
            continue;
        };
        let limit_node = &path[limit_idx];
        let LogicalPlan::Limit(limit) = limit_node else {
            has_non_ordered = true;
            reads_all = true;
            continue;
        };

        if subquery || has_subquery(sort_node) {
            reads_all = true;
            push_missed(&mut missed, limit_node.clone(), Missed::Subquery);
            continue;
        }
        let Ok((skip, fetch)) = limits(limit, param) else {
            reads_all = true;
            push_missed(&mut missed, limit_node.clone(), Missed::Limit);
            continue;
        };
        let Some(keep) = skip
            .checked_add(fetch)
            .filter(|&n| i64::try_from(n).is_ok())
        else {
            reads_all = true;
            push_missed(&mut missed, limit_node.clone(), Missed::Limit);
            continue;
        };
        let (stages, sort_exprs) = match canonical_plan(sort_node, &slot.plan) {
            Some(LogicalPlan::Sort(canonical_sort)) => {
                (canonical_sort.input.as_ref().clone(), canonical_sort.expr)
            }
            _ => (path[at].clone(), sort.expr.clone()),
        };
        let mut read_params = param_names(&stages);
        for key in &sort_exprs {
            expr_param_names(&key.expr, &mut read_params);
        }
        if read_params.iter().any(|name| param(name) == Param::State) {
            reads_all = true;
            push_missed(&mut missed, limit_node.clone(), Missed::SelectionState);
            continue;
        }

        let intervening = path[limit_idx + 1..sort_idx].to_vec();
        let sort_schema = sort_node.schema().clone();
        if let Some(group) = groups.iter_mut().find(|g| {
            g.stages == stages && g.sort_exprs == sort_exprs && g.skip == skip && g.fetch == fetch
        }) {
            if !group.reads.iter().any(|(node, _, _)| node == limit_node) {
                group
                    .reads
                    .push((limit_node.clone(), sort_schema, intervening));
            }
        } else {
            groups.push(Group {
                stages,
                sort_exprs,
                skip,
                fetch,
                keep,
                reads: vec![(limit_node.clone(), sort_schema, intervening)],
            });
        }
    }

    if has_non_ordered {
        missed.clear();
    }

    let mut latest = Vec::with_capacity(groups.len());
    for group in groups {
        let latest_index = latest.len();
        let name = |table: &str| match (index, latest_index) {
            (0, 0) => table.to_string(),
            (n, 0) => format!("{table}_{n}"),
            (n, m) => format!("{table}_{n}_{m}"),
        };
        let input = Slot::new(&name("latest_in"), slot.plan.schema());
        let stages = replace(&group.stages, &slot.plan, &input.plan);
        let candidates = Slot::new(&name("candidates"), stages.schema());
        let Ok(top) = LogicalPlanBuilder::from(candidates.plan.clone())
            .sort(group.sort_exprs)
            .and_then(|b| b.limit(0, Some(group.keep)))
            .and_then(|b| b.build())
        else {
            reads_all = true;
            continue;
        };
        let limited = Slot::new(&name("limited"), stages.schema());
        let mut limit_replacements: Vec<(LogicalPlan, LogicalPlan)> = Vec::new();
        let mut group_ok = true;
        for (limit_node, sort_schema, intervening) in group.reads {
            let base = if &sort_schema == limited.plan.schema() {
                limited.plan.clone()
            } else {
                limited.plan_for(&sort_schema)
            };
            let Some(replacement) = re_root_chain(&intervening, base) else {
                group_ok = false;
                break;
            };
            limit_replacements.push((limit_node, replacement));
        }
        if !group_ok {
            reads_all = true;
            continue;
        }
        latest.push(Latest {
            limits: limit_replacements,
            stages,
            input,
            top,
            candidates,
            skip: group.skip,
            limited,
        });
    }

    LatestAnalysis {
        latest,
        reads_all,
        missed,
    }
}

/// Normalizes a `Limit -> Sort -> stages -> slot` subplan by stripping `SubqueryAlias` wrappers
/// and pure qualifier-renaming projections and rewriting column references to the canonical child
/// schema, so structurally identical reads under different table aliases compare equal without
/// conflating column semantics.
fn canonical_plan(node: &LogicalPlan, slot: &LogicalPlan) -> Option<LogicalPlan> {
    if node == slot {
        return Some(slot.clone());
    }
    let rewrite = |expr: &Expr, from: &DFSchemaRef, to: &DFSchemaRef| -> Option<Expr> {
        let mut ok = true;
        let transformed = expr
            .clone()
            .transform(|e| match e {
                Expr::Column(column) => match from.index_of_column(&column) {
                    Ok(idx) => {
                        let (qualifier, field) = to.qualified_field(idx);
                        Ok(Transformed::yes(Expr::Column(Column::new(
                            qualifier.cloned(),
                            field.name(),
                        ))))
                    }
                    Err(_) => {
                        ok = false;
                        Ok(Transformed::no(Expr::Column(column)))
                    }
                },
                Expr::Alias(mut alias) if alias.relation.is_some() => {
                    alias.relation = None;
                    Ok(Transformed::yes(Expr::Alias(alias)))
                }
                other => Ok(Transformed::no(other)),
            })
            .ok()?;
        ok.then_some(transformed.data)
    };
    match node {
        LogicalPlan::SubqueryAlias(alias) => canonical_plan(&alias.input, slot),
        LogicalPlan::Filter(filter) => {
            let child = canonical_plan(&filter.input, slot)?;
            let predicate = rewrite(&filter.predicate, filter.input.schema(), child.schema())?;
            LogicalPlanBuilder::from(child)
                .filter(predicate)
                .ok()?
                .build()
                .ok()
        }
        LogicalPlan::Projection(projection) => {
            let child = canonical_plan(&projection.input, slot)?;
            let exprs: Vec<Expr> = (projection.expr.iter())
                .map(|expr| rewrite(expr, projection.input.schema(), child.schema()))
                .collect::<Option<_>>()?;
            let is_identity = exprs.len() == child.schema().fields().len()
                && exprs.iter().enumerate().all(|(i, expr)| {
                    let (qualifier, field) = child.schema().qualified_field(i);
                    let expected = Column::new(qualifier.cloned(), field.name());
                    match expr {
                        Expr::Column(col) => col == &expected,
                        Expr::Alias(alias) => {
                            alias.name == *field.name()
                                && alias.expr.as_ref() == &Expr::Column(expected)
                        }
                        _ => false,
                    }
                });
            if is_identity {
                return Some(child);
            }
            LogicalPlanBuilder::from(child)
                .project(exprs)
                .ok()?
                .build()
                .ok()
        }
        LogicalPlan::Sort(sort) => {
            let child = canonical_plan(&sort.input, slot)?;
            let exprs: Option<Vec<SortExpr>> = (sort.expr.iter())
                .map(|key| {
                    Some(SortExpr {
                        expr: rewrite(&key.expr, sort.input.schema(), child.schema())?,
                        asc: key.asc,
                        nulls_first: key.nulls_first,
                    })
                })
                .collect();
            Some(LogicalPlan::Sort(Sort {
                expr: exprs?,
                input: Arc::new(child),
                fetch: sort.fetch,
            }))
        }
        LogicalPlan::Limit(limit) => {
            let child = canonical_plan(&limit.input, slot)?;
            Some(LogicalPlan::Limit(Limit {
                skip: limit.skip.clone(),
                fetch: limit.fetch.clone(),
                input: Arc::new(child),
            }))
        }
        _ => None,
    }
}

/// The plans of the subqueries of the expressions of `node` that read no row around them. Each is
/// a plan of its own, which runs once for its query.
fn subqueries(node: &LogicalPlan) -> Vec<Arc<LogicalPlan>> {
    let mut plans = Vec::new();
    for expr in node.expressions() {
        let _ = expr.apply(|e| {
            let subquery = match e {
                Expr::ScalarSubquery(subquery) => Some(subquery),
                Expr::Exists(exists) => Some(&exists.subquery),
                Expr::InSubquery(in_subquery) => Some(&in_subquery.subquery),
                _ => None,
            };
            if let Some(subquery) = subquery
                && subquery.outer_ref_columns.is_empty()
            {
                plans.push(subquery.subquery.clone());
            }
            Ok(TreeNodeRecursion::Continue)
        });
    }
    plans
}

/// `plan` with the node `target` replaced by `with`, in its subqueries too.
pub(crate) fn replace(plan: &LogicalPlan, target: &LogicalPlan, with: &LogicalPlan) -> LogicalPlan {
    plan.clone()
        .transform_down_with_subqueries(|p| match &p == target {
            true => Ok(Transformed::new(
                with.clone(),
                true,
                TreeNodeRecursion::Jump,
            )),
            false => Ok(Transformed::no(p)),
        })
        .expect("a replacement")
        .data
}

/// The front of a `MATCH_RECOGNIZE` right over the stages at `path[top]`, and the index of its
/// measures in `path`, or `None` for another front. The pass plans the clause as windows of the
/// positions and of `PREV` and `NEXT`, a projection of the conditions, the clause's node, a
/// projection of the columns of each variable, an aggregate, and a projection of the measures.
fn match_recognize(
    path: &[LogicalPlan],
    top: usize,
    param: &dyn Fn(&str) -> Param,
) -> Result<Option<(MatchFront, usize)>, Reason> {
    let mut at = top;
    let mut windows = Vec::new();
    while at > 0 {
        let LogicalPlan::Window(window) = &path[at - 1] else {
            break;
        };
        windows.extend(window.window_expr.iter().cloned());
        at -= 1;
    }
    if windows.is_empty() || at < 2 {
        return Ok(None);
    }
    let conditions = &path[at - 1];
    let node = &path[at - 2];
    let LogicalPlan::Projection(_) = conditions else {
        return Ok(None);
    };
    let LogicalPlan::Extension(extension) = node else {
        return Ok(None);
    };
    let Some(call) = (extension.node.as_any())
        .downcast_ref::<avenger_datafusion_transforms::table_function::TableFunctionNode>()
        .and_then(avenger_datafusion_transforms::match_recognize::call_of)
    else {
        return Ok(None);
    };
    // The measures: the aggregate over the copies, under windows of HAVING MAX, and its
    // projection.
    let mut up = at - 2;
    let unexpected = || {
        reject(
            Kind::MatchPlan,
            node,
            "This MATCH_RECOGNIZE over avenger.events has a plan that the runtime does not read",
        )
    };
    if up == 0 || !matches!(path[up - 1], LogicalPlan::Projection(_)) {
        return unexpected();
    }
    up -= 1;
    while up > 0 && matches!(path[up - 1], LogicalPlan::Window(_)) {
        up -= 1;
    }
    if up < 2
        || !matches!(path[up - 1], LogicalPlan::Aggregate(_))
        || !matches!(path[up - 2], LogicalPlan::Projection(_))
    {
        return unexpected();
    }
    let measures = up - 2;
    if path[measures..top].iter().any(has_subquery) {
        return reject(
            Kind::FrontSubquery,
            node,
            "The front over avenger.events reads a subquery",
        );
    }
    // The order of the positions, and the reach of PREV and NEXT.
    let stages = &path[top];
    let (mut partition, mut seq, mut back, mut ahead) = (Vec::new(), None, 0, 0);
    for expr in &windows {
        let Expr::WindowFunction(function) = expr else {
            continue;
        };
        let offset = match function.params.args.get(1) {
            None => 1,
            Some(offset) => match count(offset, param) {
                Some(offset) => offset,
                None => {
                    return reject(
                        Kind::MatchOffset,
                        node,
                        "A PREV or NEXT of this MATCH_RECOGNIZE over avenger.events has an offset that is not a literal",
                    );
                }
            },
        };
        match function.fun.name() {
            "row_number" => {
                partition = function.params.partition_by.clone();
                seq = match function.params.order_by.as_slice() {
                    [key] if key.asc => match &key.expr {
                        Expr::Column(column) if is_seq(&key.expr, stages) => Some(column.clone()),
                        _ => None,
                    },
                    _ => None,
                };
            }
            "lag" => back = back.max(offset),
            "lead" => ahead = ahead.max(offset),
            _ => {}
        }
    }
    let Some(seq) = seq else {
        return reject(
            Kind::MatchOrder,
            node,
            "The ORDER BY of this MATCH_RECOGNIZE over avenger.events is not seq ascending, the order in which events arrive",
        );
    };
    let staged = Slot::new("staged", stages.schema());
    let node_rows = Slot::new("node_rows", node.schema());
    let front = MatchFront {
        conditions: replace(conditions, stages, &staged.plan),
        staged,
        measures: replace(&path[measures], node, &node_rows.plan),
        node_rows,
        call,
        partition,
        seq,
        back,
        ahead,
    };
    Ok(Some((front, measures)))
}

/// Whether `node` is a scan of the table `events`, under any name.
fn scans(node: &LogicalPlan, events: &Arc<dyn TableProvider>) -> bool {
    let LogicalPlan::TableScan(scan) = node else {
        return false;
    };
    match source_as_provider(&scan.source) {
        Ok(provider) => std::ptr::addr_eq(Arc::as_ptr(&provider), Arc::as_ptr(events)),
        Err(_) => false,
    }
}

/// The paths of nodes down to each node of `plan` that `is_target` holds for, after `prefix`, in
/// `out`. The path of a node in a subquery of an expression that reads no row around it starts
/// at the subquery, whose plan has its own stages and its own front, and the rest of the query
/// reads the front's output there.
fn paths_to(
    plan: &LogicalPlan,
    is_target: &dyn Fn(&LogicalPlan) -> bool,
    prefix: &mut Vec<LogicalPlan>,
    out: &mut Vec<Vec<LogicalPlan>>,
) {
    prefix.push(plan.clone());
    if is_target(plan) {
        out.push(prefix.clone());
    }
    for input in plan.inputs() {
        paths_to(input, is_target, prefix, out);
    }
    for subquery in subqueries(plan) {
        paths_to(&subquery, is_target, &mut Vec::new(), out);
    }
    prefix.pop();
}

/// Whether `node` is a stage: an operator that maps each row on its own. A stage that reads a
/// subquery or a function whose value can change between calls is an error, since a stream would
/// read it at another time than the batch plan does.
fn stateless(node: &LogicalPlan) -> Result<bool, Reason> {
    let exprs: Vec<&Expr> = match node {
        LogicalPlan::Projection(projection) => projection.expr.iter().collect(),
        LogicalPlan::Filter(filter) => vec![&filter.predicate],
        LogicalPlan::SubqueryAlias(_) => Vec::new(),
        _ => return Ok(false),
    };
    for expr in exprs {
        let mut found = None;
        expr.apply(|e| {
            match e {
                Expr::ScalarSubquery(_) | Expr::Exists(_) | Expr::InSubquery(_) => {
                    found = Some((Kind::StageSubquery, "a subquery".to_string()));
                }
                Expr::ScalarFunction(call)
                    if call.func.signature().volatility != Volatility::Immutable =>
                {
                    let what = format!("the function {}", call.func.name());
                    found = Some((Kind::ChangingFunction, what));
                }
                _ => {}
            }
            Ok(match found {
                Some(_) => TreeNodeRecursion::Stop,
                None => TreeNodeRecursion::Continue,
            })
        })
        .expect("a walk of an expression");
        if let Some((kind, what)) = found {
            return reject(
                kind,
                node,
                format!(
                    "An operator before the front over avenger.events reads {what}, whose value a stream reads at another time than the batch plan does"
                ),
            );
        }
    }
    Ok(true)
}

/// Whether `node`'s own expressions hold a subquery.
fn has_subquery(node: &LogicalPlan) -> bool {
    let mut found = false;
    let _ = node.apply_expressions(|expr| {
        found |= expr
            .exists(|e| {
                Ok(matches!(
                    e,
                    Expr::ScalarSubquery(_) | Expr::Exists(_) | Expr::InSubquery(_)
                ))
            })
            .unwrap_or(false);
        Ok(TreeNodeRecursion::Continue)
    });
    found
}

/// The name and volatility of a function that `plan` reads, in its subqueries too, whose value
/// changes between calls, such as `now` or `random`, with the node that reads it.
fn time_function(plan: &LogicalPlan) -> Option<(String, Volatility, LogicalPlan)> {
    let mut found = None;
    let _ = plan.apply_with_subqueries(|node| {
        let _ = node.apply_expressions(|expr| {
            let _ = expr.apply(|e| {
                if let Expr::ScalarFunction(call) = e {
                    let volatility = call.func.signature().volatility;
                    if volatility != Volatility::Immutable {
                        found.get_or_insert_with(|| {
                            (call.func.name().to_string(), volatility, node.clone())
                        });
                        return Ok(TreeNodeRecursion::Stop);
                    }
                }
                Ok(TreeNodeRecursion::Continue)
            });
            Ok(match found.is_some() {
                true => TreeNodeRecursion::Stop,
                false => TreeNodeRecursion::Continue,
            })
        });
        Ok(match found.is_some() {
            true => TreeNodeRecursion::Stop,
            false => TreeNodeRecursion::Continue,
        })
    });
    found
}

/// The count that `expr` holds, for a literal or immutable constant expression that is no less
/// than zero. An expression over `Param::Constant` placeholders gives one in place of its value,
/// which the plan that runs holds as a literal.
fn count(expr: &Expr, param: &dyn Fn(&str) -> Param) -> Option<usize> {
    match expr {
        Expr::Literal(ScalarValue::Int64(Some(n)), _) => return usize::try_from(*n).ok(),
        Expr::Placeholder(placeholder)
            if param(placeholder.id.trim_start_matches('$')) == Param::Constant =>
        {
            return Some(1);
        }
        Expr::Cast(cast) => {
            if let Some(n) = count(&cast.expr, param) {
                return Some(n);
            }
        }
        Expr::Alias(alias) => return count(&alias.expr, param),
        _ => {}
    }
    let mut has_constant = false;
    let mut only_constants = true;
    let _ = expr.apply(|e| {
        match e {
            Expr::Literal(..)
            | Expr::Cast(_)
            | Expr::TryCast(_)
            | Expr::Alias(_)
            | Expr::Negative(_)
            | Expr::BinaryExpr(_)
            | Expr::Case(_) => {}
            Expr::Placeholder(placeholder)
                if param(placeholder.id.trim_start_matches('$')) == Param::Constant =>
            {
                has_constant = true;
            }
            Expr::ScalarFunction(call)
                if call.func.signature().volatility == Volatility::Immutable => {}
            _ => {
                only_constants = false;
                return Ok(TreeNodeRecursion::Stop);
            }
        }
        Ok(TreeNodeRecursion::Continue)
    });
    if !only_constants {
        return None;
    }
    if has_constant {
        return Some(1);
    }
    let simplified = ExprSimplifier::new(SimplifyContext::default())
        .simplify(expr.clone())
        .ok()?;
    match simplified {
        Expr::Literal(ScalarValue::Int64(Some(n)), _) => usize::try_from(n).ok(),
        _ => None,
    }
}

/// The skip and the fetch of `limit`, which are literals or constants, or the kind and the text
/// of the reason for which the limit bounds no front.
fn limits(
    limit: &Limit,
    param: &dyn Fn(&str) -> Param,
) -> Result<(usize, usize), (Kind, &'static str)> {
    let value = |expr: &Option<Box<Expr>>| match expr.as_deref() {
        None => Ok(None),
        Some(expr) => match count(expr, param) {
            Some(count) => Ok(Some(count)),
            None => Err((
                Kind::LimitNotLiteral,
                "This LIMIT or OFFSET over avenger.events is not a literal or a constant",
            )),
        },
    };
    let skip = value(&limit.skip)?.unwrap_or(0);
    let Some(fetch) = value(&limit.fetch)? else {
        return Err((
            Kind::OffsetWithoutLimit,
            "This OFFSET over avenger.events has no LIMIT, and its result grows with every event",
        ));
    };
    if skip
        .checked_add(fetch)
        .and_then(|n| i64::try_from(n).ok())
        .is_none()
    {
        return Err((
            Kind::LimitNotLiteral,
            "This LIMIT and OFFSET over avenger.events exceed the largest count",
        ));
    }
    Ok((skip, fetch))
}

/// Adds to `counts` the number of the places at which `expr` reads each parameter, by its name
/// without `$`.
fn count_params(expr: &Expr, counts: &mut HashMap<String, usize>) {
    let _ = expr.apply(|e| {
        if let Expr::Placeholder(placeholder) = e {
            let name = placeholder.id.trim_start_matches('$').to_string();
            *counts.entry(name).or_default() += 1;
        }
        Ok(TreeNodeRecursion::Continue)
    });
}

/// Appends any bounds that `conjunct`, a condition over the rows of `input`, expresses.
fn bounds_of(conjunct: &Expr, input: &LogicalPlan, out: &mut Vec<Bound>) {
    match conjunct {
        Expr::BinaryExpr(BinaryExpr { left, op, right }) => {
            let Some((column, op, value)) = (match source_column(left, input) {
                Some(column) => Some((column, *op, right)),
                None => source_column(right, input)
                    .zip(op.swap())
                    .map(|(column, op)| (column, op, left)),
            }) else {
                return;
            };
            out.extend(comparison_bound(column, op, value));
        }
        Expr::Between(Between {
            expr,
            negated: false,
            low,
            high,
        }) => {
            let Some(column) = source_column(expr, input) else {
                return;
            };
            out.extend(comparison_bound(column.clone(), Operator::GtEq, low));
            out.extend(comparison_bound(column, Operator::LtEq, high));
        }
        _ => {}
    }
}

/// The bound that `column <op> value` expresses, when `column` is `seq` (`Int64`) or a timestamp
/// column and `value` is a constant/parameter expression of the same type.
fn comparison_bound(column: (String, DataType), op: Operator, value: &Expr) -> Option<Bound> {
    let compares = matches!(
        op,
        Operator::GtEq | Operator::Gt | Operator::Eq | Operator::LtEq | Operator::Lt
    );
    let (name, data_type) = column;
    let bounded = (name == "seq" && data_type == DataType::Int64)
        || matches!(data_type, DataType::Timestamp(..));
    let other = value.exists(|e| {
        Ok(!match e {
            Expr::BinaryExpr(binary) => binary.op.is_numerical_operators(),
            Expr::ScalarFunction(call) => call.func.signature().volatility == Volatility::Immutable,
            Expr::Literal(..) | Expr::Placeholder(_) | Expr::Cast(_) | Expr::Negative(_) => true,
            _ => false,
        })
    });
    let literals = !other.unwrap_or(true);
    let typed = value.get_type(&DFSchema::empty()).ok() == Some(data_type);
    (compares && bounded && literals && typed).then(|| Bound {
        column: name,
        op,
        value: value.clone(),
    })
}

/// Whether `expr`, over the output of `stages`, is the column `seq` of `events`.
pub(crate) fn is_seq(expr: &Expr, stages: &LogicalPlan) -> bool {
    source_column(expr, stages).is_some_and(|(name, _)| name == "seq")
}

/// The name and the type of the column of `events` that `expr`, over the output of `stages`,
/// is, when each projection and alias of the stages passes the column without a change.
fn source_column(expr: &Expr, stages: &LogicalPlan) -> Option<(String, DataType)> {
    let Expr::Column(column) = expr else {
        return None;
    };
    let mut column = column.clone();
    let mut node = stages;
    loop {
        match node {
            LogicalPlan::TableScan(scan) => {
                let field = scan
                    .projected_schema
                    .field_with_unqualified_name(&column.name);
                let field = field.ok()?;
                return Some((column.name, field.data_type().clone()));
            }
            LogicalPlan::Projection(projection) => {
                let index = projection.schema.index_of_column(&column).ok()?;
                let mut source = &projection.expr[index];
                while let Expr::Alias(alias) = source {
                    source = alias.expr.as_ref();
                }
                let Expr::Column(next) = source else {
                    return None;
                };
                column = next.clone();
                node = projection.input.as_ref();
            }
            LogicalPlan::Filter(filter) => node = filter.input.as_ref(),
            LogicalPlan::SubqueryAlias(alias) => {
                let index = alias.schema.index_of_column(&column).ok()?;
                let (qualifier, field) = alias.input.schema().qualified_field(index);
                column = Column::new(qualifier.cloned(), field.name());
                node = alias.input.as_ref();
            }
            _ => return None,
        }
    }
}
