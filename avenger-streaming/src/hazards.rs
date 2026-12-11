//! The hazards of a query over the events that splits: the costs of its fronts and of its rest
//! that grow with the session, or that a frame pays again, which the plan tells.
//!
//! A query with a [`Split`] runs incrementally, and a [`Hazard`] names a property of its plan
//! that still makes a frame cost more as the session goes on:
//!
//! - the rest keeps the first rows of an order over the matches of a `MATCH_RECOGNIZE`, and the
//!   front still keeps every match ([`HazardKind::LatestMissed`]);
//! - an event of a frequent type can start a match ([`HazardKind::MatchPerFrequentEvent`]), or
//!   no row closes a match that such events reach ([`HazardKind::MatchNeverSettles`]);
//! - a front reads a value that changes with the frames, at another place than the value of a
//!   lower bound ([`HazardKind::FrontReadsVariable`]);
//! - a lower bound of a front reads a value that changes at every frame
//!   ([`HazardKind::FrontBuildsEachFrame`]);
//! - a front groups the events by `seq` ([`HazardKind::GroupPerEvent`]);
//! - an operator of the rest has a physical plan that cannot run again
//!   ([`HazardKind::RestPlansEachFrame`]).
//!
//! The rules of the frequent events evaluate a condition for a row of a frequent type with what
//! the log writes for such a row: its `type`, and `NULL` for `button`, `key`, and `variable`,
//! which only the row of a variable holds. Every other
//! column has a value that the rule does not know, so the rules are conservative: a hazard
//! names what a session can meet, and a session without such events does not pay its cost.

use std::fmt;

use datafusion::{
    arrow::datatypes::DataType,
    common::{Column, ScalarValue, TableReference, tree_node::TreeNodeRecursion},
    logical_expr::{Expr, LogicalPlan, Operator},
};

use crate::{
    reuse::single_use,
    split::{Front, FrontSplit, MatchFront, Missed, Param, Split, is_seq, latest_of, replace},
};

/// The types of the events that a pointer writes many times a second.
pub const FREQUENT_TYPES: [&str; 2] = ["cursor_moved", "mouse_wheel"];

/// A cost of a query over the events that splits, which grows with the session or which each
/// frame pays again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hazard {
    pub kind: HazardKind,
    /// The name under which the plan scans the events at the read of the hazard's front.
    pub read: TableReference,
    /// The node of the query that the hazard concerns: the output of the front, or the operator
    /// of the rest with the outputs of the fronts in the place of their tables. `None` for a
    /// hazard of the stages.
    pub node: Option<LogicalPlan>,
    /// The operator of the rest as the rest holds it, over the tables of the fronts, for a
    /// hazard of the rest.
    pub rest: Option<LogicalPlan>,
    /// The cause and its cost.
    pub message: String,
}

impl fmt::Display for Hazard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

/// The kind of a [`Hazard`], with a stable name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum HazardKind {
    /// The rest keeps the first rows of an order over the matches of a `MATCH_RECOGNIZE` front,
    /// and the front keeps every match.
    LatestMissed,
    /// A row of a frequent type can start a match.
    MatchPerFrequentEvent,
    /// A match can end in a repetition without a most that every row meets.
    MatchNeverSettles,
    /// The stages or the front read a value that changes with the frames, at another place than
    /// the value of a lower bound.
    FrontReadsVariable,
    /// A lower bound of the stages reads a value that changes at every frame.
    FrontBuildsEachFrame,
    /// A front groups the events by `seq`.
    GroupPerEvent,
    /// An operator of the rest plans its physical plan at each frame.
    RestPlansEachFrame,
}

impl HazardKind {
    /// The name of the kind, which does not change between versions.
    pub fn code(self) -> &'static str {
        match self {
            HazardKind::LatestMissed => "latest-missed",
            HazardKind::MatchPerFrequentEvent => "match-per-frequent-event",
            HazardKind::MatchNeverSettles => "match-never-settles",
            HazardKind::FrontReadsVariable => "front-reads-variable",
            HazardKind::FrontBuildsEachFrame => "front-builds-each-frame",
            HazardKind::GroupPerEvent => "group-per-event",
            HazardKind::RestPlansEachFrame => "rest-plans-each-frame",
        }
    }

    /// The cost of the hazard in a few words, for a line that lists a read.
    pub fn summary(self) -> &'static str {
        match self {
            HazardKind::LatestMissed => "an ORDER BY ... LIMIT reads them all",
            HazardKind::MatchPerFrequentEvent => "a match for each pointer move",
            HazardKind::MatchNeverSettles => "a match that no row closes",
            HazardKind::FrontReadsVariable => "builds again for each new value",
            HazardKind::FrontBuildsEachFrame => "builds again at each frame",
            HazardKind::GroupPerEvent => "a group for each event",
            HazardKind::RestPlansEachFrame => "the rest plans again at each frame",
        }
    }

    /// The correction of a query with a hazard of the kind.
    pub fn help(self) -> &'static str {
        match self {
            HazardKind::LatestMissed => {
                "Read the matches under one ORDER BY ... LIMIT, as a temporary table that holds the order and the limit gives to each statement that reads it, and write the LIMIT as a literal. The front then keeps only the first matches of the order."
            }
            HazardKind::MatchPerFrequentEvent => {
                "Filter the frequent events out before MATCH_RECOGNIZE, as with `|> WHERE type IN ('mouse_down', 'mouse_up')`, or give the variable a condition on type, button or key that a pointer move does not meet."
            }
            HazardKind::MatchNeverSettles => {
                "Give the variable a condition that a later event does not meet, give the repetition a most, as in `{1,20}`, or filter the frequent events out before MATCH_RECOGNIZE."
            }
            HazardKind::FrontReadsVariable => {
                "Read the variable in an operator after the front, over the front's result, or reduce the events without it. A front can read such a variable as a lower bound of seq or of a timestamp of the events, as in `|> WHERE ts >= since`, which a new value builds from the latest events."
            }
            HazardKind::FrontBuildsEachFrame => {
                "Read the bound in an operator after the front, over the front's result, or give the statement that sets the variable a longer period, so the front builds again less often."
            }
            HazardKind::GroupPerEvent => {
                "Group by a key with few values. For the latest events, use ORDER BY seq DESC with a LIMIT."
            }
            HazardKind::RestPlansEachFrame => {
                "Move the operator to a statement that does not read avenger.events, or write the query without it: a CASE or IF expression in the place of a pipe IF, and one read of a table in the place of several."
            }
        }
    }
}

impl fmt::Display for HazardKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

/// The hazards of `split`, in the order of its fronts and then of its rest. `param` gives the
/// kind of each parameter of the plan, by its name without `$`.
pub fn hazards(split: &Split, param: &dyn Fn(&str) -> Param) -> Vec<Hazard> {
    let mut found = Vec::new();
    for front in &split.fronts {
        let hazard = |kind, node: Option<&LogicalPlan>, message: String| Hazard {
            kind,
            read: front.scan.table_name.clone(),
            node: node.cloned(),
            rest: None,
            message,
        };
        match &front.front {
            Front::MatchRecognize(matches) => {
                if let Some(message) = latest_missed(split, front, param) {
                    let (limit, message) = message;
                    let mut hazard = hazard(HazardKind::LatestMissed, None, message);
                    hazard.node = Some(restore(split, &limit));
                    hazard.rest = Some(limit);
                    found.push(hazard);
                }
                for (kind, message) in frequent(front, matches) {
                    found.push(hazard(kind, Some(&front.output), message));
                }
            }
            Front::Aggregate { groups, aggregates } => {
                let by_seq = |group: &Expr| {
                    let mut group = group;
                    while let Expr::Alias(alias) = group {
                        group = &alias.expr;
                    }
                    is_seq(group, &front.stages)
                };
                if groups.iter().any(by_seq) {
                    let operator = match aggregates.is_empty() {
                        true => "DISTINCT keeps",
                        false => "AGGREGATE groups the events by",
                    };
                    found.push(hazard(
                        HazardKind::GroupPerEvent,
                        Some(&front.output),
                        format!(
                            "This {operator} seq, so its front over avenger.events keeps a group for each event, and each change builds the output of every group"
                        ),
                    ));
                }
            }
            Front::Limit { .. } => {}
        }
        // A value that changes builds the front again. A front that reads the value only as a
        // lower bound builds again from the latest events, which costs a frame little unless
        // every frame has a new value.
        let bounds = front.lower_bound_reads();
        let quoted = |names: &[String]| {
            let names: Vec<String> = names.iter().map(|name| format!("`${name}`")).collect();
            names.join(" and ")
        };
        let changing: Vec<String> = (front.reads().into_iter())
            .filter(|name| param(name).changes() && !bounds.contains(name))
            .collect();
        if !changing.is_empty() {
            found.push(hazard(
                HazardKind::FrontReadsVariable,
                None,
                format!(
                    "The front of this read of avenger.events reads {}, which a statement over the events or with a schedule sets, so each new value builds the front again from every event",
                    quoted(&changing)
                ),
            ));
        }
        let each_frame: Vec<String> = (bounds.into_iter())
            .filter(|name| param(name) == Param::EachFrame)
            .collect();
        if !each_frame.is_empty() {
            found.push(hazard(
                HazardKind::FrontBuildsEachFrame,
                None,
                format!(
                    "A bound of the front of this read of avenger.events reads {}, which a statement sets at each frame, so each frame builds the front again and plans its stages",
                    quoted(&each_frame)
                ),
            ));
        }
        if let Some(latest) = &front.latest {
            let latest_changing: Vec<String> = (latest.reads().into_iter())
                .filter(|name| param(name).changes() && !changing.contains(name))
                .collect();
            if !latest_changing.is_empty() {
                let node = latest
                    .limits
                    .first()
                    .map(|(limit, _)| restore(split, limit));
                found.push(hazard(
                    HazardKind::FrontReadsVariable,
                    node.as_ref(),
                    format!(
                        "The stages or order before the LIMIT of this read of avenger.events read {}, which a statement over the events or with a schedule sets, so each new value scans every match again",
                        quoted(&latest_changing)
                    ),
                ));
            }
        }
    }
    // The operators of the rest over a front's table whose physical plans run once.
    let _ = split.rest.apply_with_subqueries(|node| {
        let Some(operator) = single_use(node) else {
            return Ok(TreeNodeRecursion::Continue);
        };
        let restored = restore(split, node);
        for front in &split.fronts {
            let reads_front = reads(node, &front.slot.plan)
                || front.latest.as_ref().is_some_and(|latest| {
                    latest
                        .limits
                        .iter()
                        .any(|(_, replacement)| reads(node, replacement))
                });
            if reads_front {
                found.push(Hazard {
                    kind: HazardKind::RestPlansEachFrame,
                    read: front.scan.table_name.clone(),
                    node: Some(restored.clone()),
                    rest: Some(node.clone()),
                    message: format!(
                        "This {operator} reads the result of a front over avenger.events, and its physical plan cannot run again, so each frame of events plans it again"
                    ),
                });
            }
        }
        Ok(TreeNodeRecursion::Continue)
    });
    found
}

/// Whether `plan` holds the node `target`, in its subqueries too.
fn reads(plan: &LogicalPlan, target: &LogicalPlan) -> bool {
    let mut found = false;
    let _ = plan.apply_with_subqueries(|node| {
        found |= node == target;
        Ok(match found {
            true => TreeNodeRecursion::Stop,
            false => TreeNodeRecursion::Continue,
        })
    });
    found
}

/// The node `node` of the rest as the query holds it: with the output of each front in the place
/// of its table.
fn restore(split: &Split, node: &LogicalPlan) -> LogicalPlan {
    (split.fronts.iter()).fold(node.clone(), |node, front| {
        let node = match &front.latest {
            Some(latest) => latest
                .limits
                .iter()
                .fold(node, |node, (limit, replacement)| {
                    replace(&node, replacement, limit)
                }),
            None => node,
        };
        replace(&node, &front.slot.plan, &front.output)
    })
}

/// The `LIMIT` of the rest over an order of the matches of `front`, which keeps every match, and
/// the message of the condition that fails. `None` when the rest has no such order, or when the
/// front keeps only the latest matches.
fn latest_missed(
    split: &Split,
    front: &FrontSplit,
    param: &dyn Fn(&str) -> Param,
) -> Option<(LogicalPlan, String)> {
    if front.latest.is_some() {
        return None;
    }
    let Err(Some(order)) = latest_of(&split.downstream, &front.slot, 0, param) else {
        return None;
    };
    let limit = order.limit;
    let condition = match order.missed {
        Missed::DifferentLimits => {
            "the query reads the matches at several places, under orders or limits that differ"
        }
        Missed::Limit => "the LIMIT is not a literal",
        Missed::SelectionState => "the stages before the LIMIT read a selection",
        Missed::Subquery => "the stages or order before the LIMIT read a subquery",
    };
    Some((
        limit,
        format!(
            "This ORDER BY ... LIMIT keeps the first rows of the matches of a MATCH_RECOGNIZE over avenger.events, but {condition}, so the front keeps every match, and each change copies them all"
        ),
    ))
}

/// The hazards of the frequent events of the `MATCH_RECOGNIZE` front `matches` of `front`.
fn frequent(front: &FrontSplit, matches: &MatchFront) -> Vec<(HazardKind, String)> {
    let mut found = Vec::new();
    let call = &matches.call;
    let LogicalPlan::Projection(conditions) = &matches.conditions else {
        return found;
    };
    // The condition of each variable, over the rows of the windows under the conditions.
    let condition = |variable: usize| {
        let column = call.variables.get(variable)?;
        let mut fields = conditions.schema.fields().iter();
        let index = fields.position(|field| field.name() == &column.name)?;
        conditions.expr.get(index)
    };
    let row = |kind: &'static str| Row {
        kind,
        staged: &matches.staged.plan,
        stages: &front.stages,
    };
    // The frequent types whose rows pass the stages.
    let passing: Vec<&'static str> = (FREQUENT_TYPES.into_iter())
        .filter(|kind| row(kind).passes(&front.stages))
        .collect();
    if passing.is_empty() {
        return found;
    }
    let types = |kinds: &[&str]| {
        let kinds: Vec<String> = kinds.iter().map(|kind| format!("`{kind}`")).collect();
        kinds.join(" or ")
    };
    // A row that can start a match: one that can meet the condition of a variable of the first
    // row of a match at an arbitrary row (so `^` does not match every event).
    if call.pattern.matches_empty_unanchored() {
        found.push((
            HazardKind::MatchPerFrequentEvent,
            format!(
                "The pattern of this MATCH_RECOGNIZE matches without a row, and a {} event reaches it, so the front over avenger.events keeps a match for each such event",
                types(&passing)
            ),
        ));
    } else {
        let mut starts: Vec<(&str, Vec<&'static str>)> = Vec::new();
        for variable in call.pattern.first_variables_unanchored() {
            let kinds: Vec<&'static str> = (passing.iter().copied())
                .filter(|kind| match condition(variable) {
                    Some(expr) => row(kind).truth(expr, &conditions.input).can_be_true(),
                    None => true,
                })
                .collect();
            if let (false, Some(name)) = (kinds.is_empty(), call.names.get(variable)) {
                starts.push((name, kinds));
            }
        }
        if !starts.is_empty() {
            let names: Vec<String> = (starts.iter())
                .map(|(name, _)| format!("`{name}`"))
                .collect();
            let mut kinds: Vec<&str> = Vec::new();
            for kind in starts.iter().flat_map(|(_, kinds)| kinds) {
                if !kinds.contains(kind) {
                    kinds.push(kind);
                }
            }
            found.push((
                HazardKind::MatchPerFrequentEvent,
                format!(
                    "A {} event can start a match of this MATCH_RECOGNIZE at the pattern variable {}, so the front over avenger.events keeps a match for each such event",
                    types(&kinds),
                    names.join(" or ")
                ),
            ));
        }
    }
    // A match that no row closes: a greedy repetition without a most of a variable that every
    // row meets keeps a live attempt past any following variable to the end of the partition.
    let always = |variable: &usize| match condition(*variable) {
        Some(expr) => is_true(expr),
        None => true,
    };
    let open: Vec<String> = (call.pattern.unbounded_repeats().into_iter())
        .filter(always)
        .filter_map(|variable| call.names.get(variable))
        .map(|name| format!("`{name}`"))
        .collect();
    if !open.is_empty() {
        found.push((
            HazardKind::MatchNeverSettles,
            format!(
                "A match of this MATCH_RECOGNIZE has a repetition of {}, which every row meets, and a {} event reaches the pattern, so no row closes the match: the front over avenger.events keeps every row since the match started and reads them again at each frame",
                open.join(" or "),
                types(&passing)
            ),
        ));
    }
    found
}

/// Whether `expr` is the literal `TRUE`, under aliases and as the first value of a `COALESCE`,
/// which the condition of a variable is.
fn is_true(expr: &Expr) -> bool {
    match expr {
        Expr::Alias(alias) => is_true(&alias.expr),
        Expr::ScalarFunction(call) if call.func.name() == "coalesce" => {
            call.args.first().is_some_and(is_true)
        }
        Expr::Literal(ScalarValue::Boolean(Some(true)), _) => true,
        _ => false,
    }
}

/// The results that a condition can have for a row, as SQL's three values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Truth {
    yes: bool,
    no: bool,
    null: bool,
}

impl Truth {
    const TRUE: Truth = Truth::of(true, false, false);
    const FALSE: Truth = Truth::of(false, true, false);
    const NULL: Truth = Truth::of(false, false, true);
    /// A condition that the rule cannot decide.
    const UNKNOWN: Truth = Truth::of(true, true, true);

    const fn of(yes: bool, no: bool, null: bool) -> Truth {
        Truth { yes, no, null }
    }

    fn is(value: bool) -> Truth {
        match value {
            true => Truth::TRUE,
            false => Truth::FALSE,
        }
    }

    /// Whether a row can meet the condition: a filter keeps the row, and a variable takes it.
    fn can_be_true(self) -> bool {
        self.yes
    }

    fn not(self) -> Truth {
        Truth::of(self.no, self.yes, self.null)
    }

    fn and(self, other: Truth) -> Truth {
        Truth::of(
            self.yes && other.yes,
            self.no || other.no,
            (self.null && (other.yes || other.null)) || (other.null && self.yes),
        )
    }

    fn or(self, other: Truth) -> Truth {
        self.not().and(other.not()).not()
    }

    fn eq_value(self, other: Truth) -> Truth {
        Truth::of(
            (self.yes && other.yes) || (self.no && other.no),
            (self.yes && other.no) || (self.no && other.yes),
            self.null || other.null,
        )
    }
}

/// The value of an expression for a row, as far as the rule follows it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Value {
    Null,
    Text(String),
    Truth(Truth),
    Unknown,
}

impl Value {
    fn truth(self) -> Truth {
        match self {
            Value::Null => Truth::NULL,
            Value::Truth(truth) => truth,
            Value::Text(_) | Value::Unknown => Truth::UNKNOWN,
        }
    }

    /// Whether the value is `NULL`.
    fn is_null(&self) -> Truth {
        match self {
            Value::Null => Truth::TRUE,
            Value::Text(_) => Truth::FALSE,
            Value::Truth(truth) => Truth::of(truth.null, truth.yes || truth.no, false),
            Value::Unknown => Truth::of(true, true, false),
        }
    }
}

/// A row of the events of a frequent type, of which the rule knows the type and the columns that
/// the log leaves `NULL`.
struct Row<'a> {
    kind: &'static str,
    /// The table of the stages' rows, which the conditions of a `MATCH_RECOGNIZE` read, and
    /// the stages.
    staged: &'a LogicalPlan,
    stages: &'a LogicalPlan,
}

impl Row<'_> {
    /// Whether the row can pass the filters of `stages`, down to the scan of the events.
    fn passes(&self, stages: &LogicalPlan) -> bool {
        let mut node = stages;
        loop {
            if let LogicalPlan::Filter(filter) = node
                && !self.truth(&filter.predicate, &filter.input).can_be_true()
            {
                return false;
            }
            match node.inputs().as_slice() {
                [input] => node = input,
                _ => return true,
            }
        }
    }

    /// The results that the condition `expr` over the rows of `input` can have for the row.
    fn truth(&self, expr: &Expr, input: &LogicalPlan) -> Truth {
        self.value(expr, input).truth()
    }

    /// The value of `expr` over the rows of `input` for the row.
    fn value(&self, expr: &Expr, input: &LogicalPlan) -> Value {
        let value = |expr: &Expr| self.value(expr, input);
        let truth = |expr: &Expr| self.truth(expr, input);
        match expr {
            Expr::Alias(alias) => value(&alias.expr),
            Expr::Literal(literal, _) => match literal {
                literal if literal.is_null() => Value::Null,
                ScalarValue::Utf8(Some(text))
                | ScalarValue::LargeUtf8(Some(text))
                | ScalarValue::Utf8View(Some(text)) => Value::Text(text.clone()),
                ScalarValue::Boolean(Some(value)) => Value::Truth(Truth::is(*value)),
                _ => Value::Unknown,
            },
            Expr::Column(column) => self.column(column, input),
            // A cast keeps `NULL` as `NULL`, a text as text for string targets, and a boolean
            // as boolean for `Boolean`.
            Expr::Cast(cast) => Self::cast_value(value(&cast.expr), cast.field.data_type()),
            Expr::TryCast(cast) => Self::cast_value(value(&cast.expr), cast.field.data_type()),
            Expr::Not(inner) => Value::Truth(truth(inner).not()),
            Expr::IsNull(inner) => Value::Truth(value(inner).is_null()),
            Expr::IsNotNull(inner) => Value::Truth(value(inner).is_null().not()),
            Expr::IsTrue(inner) => {
                let inner = truth(inner);
                Value::Truth(Truth::of(inner.yes, inner.no || inner.null, false))
            }
            Expr::IsNotTrue(inner) => {
                let inner = truth(inner);
                Value::Truth(Truth::of(inner.no || inner.null, inner.yes, false))
            }
            Expr::IsFalse(inner) => {
                let inner = truth(inner);
                Value::Truth(Truth::of(inner.no, inner.yes || inner.null, false))
            }
            Expr::IsNotFalse(inner) => {
                let inner = truth(inner);
                Value::Truth(Truth::of(inner.yes || inner.null, inner.no, false))
            }
            Expr::BinaryExpr(binary) => match binary.op {
                Operator::And => Value::Truth(truth(&binary.left).and(truth(&binary.right))),
                Operator::Or => Value::Truth(truth(&binary.left).or(truth(&binary.right))),
                Operator::Eq | Operator::NotEq => {
                    let equal = match (value(&binary.left), value(&binary.right)) {
                        (Value::Null, _) | (_, Value::Null) => Truth::NULL,
                        (Value::Text(left), Value::Text(right)) => Truth::is(left == right),
                        (Value::Truth(left), Value::Truth(right)) => left.eq_value(right),
                        _ => Truth::UNKNOWN,
                    };
                    Value::Truth(match binary.op {
                        Operator::Eq => equal,
                        _ => equal.not(),
                    })
                }
                Operator::Lt | Operator::LtEq | Operator::Gt | Operator::GtEq => {
                    match (value(&binary.left), value(&binary.right)) {
                        (Value::Null, _) | (_, Value::Null) => Value::Null,
                        _ => Value::Unknown,
                    }
                }
                _ => Value::Unknown,
            },
            Expr::InList(list) => {
                let found = match value(&list.expr) {
                    Value::Null => Truth::NULL,
                    Value::Text(text) => {
                        let items: Vec<Value> = list.list.iter().map(value).collect();
                        if items.contains(&Value::Text(text)) {
                            Truth::TRUE
                        } else if (items.iter())
                            .any(|item| matches!(item, Value::Unknown | Value::Truth(_)))
                        {
                            Truth::UNKNOWN
                        } else if items.contains(&Value::Null) {
                            Truth::NULL
                        } else {
                            Truth::FALSE
                        }
                    }
                    _ => Truth::UNKNOWN,
                };
                Value::Truth(match list.negated {
                    true => found.not(),
                    false => found,
                })
            }
            // The first value that is not `NULL`.
            Expr::ScalarFunction(call) if call.func.name() == "coalesce" => {
                (call.args.iter().rev()).fold(Value::Null, |rest, arg| match value(arg) {
                    Value::Null => rest,
                    Value::Truth(first) if first.null => {
                        let rest = rest.truth();
                        Value::Truth(Truth::of(
                            first.yes || rest.yes,
                            first.no || rest.no,
                            rest.null,
                        ))
                    }
                    first => first,
                })
            }
            _ => Value::Unknown,
        }
    }

    /// The result of casting `value` to `target`.
    fn cast_value(value: Value, target: &DataType) -> Value {
        match value {
            Value::Null => Value::Null,
            Value::Text(text)
                if matches!(
                    target,
                    DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View
                ) =>
            {
                Value::Text(text)
            }
            Value::Truth(truth) if matches!(target, DataType::Boolean) => Value::Truth(truth),
            _ => Value::Unknown,
        }
    }

    /// The value of the column `column` of the rows of `node` for the row: the rule follows the
    /// column through the stages to the column of the events.
    fn column(&self, column: &Column, node: &LogicalPlan) -> Value {
        // The conditions of a `MATCH_RECOGNIZE` read the stages' rows through their table.
        if node == self.staged {
            let Ok(index) = node.schema().index_of_column(column) else {
                return Value::Unknown;
            };
            let (qualifier, field) = self.stages.schema().qualified_field(index);
            let column = Column::new(qualifier.cloned(), field.name());
            return self.column(&column, self.stages);
        }
        match node {
            LogicalPlan::TableScan(_) => match column.name.as_str() {
                "type" => Value::Text(self.kind.to_string()),
                "button" | "key" | "variable" => Value::Null,
                _ => Value::Unknown,
            },
            LogicalPlan::Projection(projection) => {
                match projection.schema.index_of_column(column) {
                    Ok(index) => self.value(&projection.expr[index], &projection.input),
                    Err(_) => Value::Unknown,
                }
            }
            LogicalPlan::Filter(filter) => self.column(column, &filter.input),
            LogicalPlan::SubqueryAlias(alias) => match alias.schema.index_of_column(column) {
                Ok(index) => {
                    let (qualifier, field) = alias.input.schema().qualified_field(index);
                    let column = Column::new(qualifier.cloned(), field.name());
                    self.column(&column, &alias.input)
                }
                Err(_) => Value::Unknown,
            },
            // A column of the input of a window: a column that the window computes, as the
            // row before of `PREV`, has a value that the rule does not know.
            LogicalPlan::Window(window) => match window.input.schema().index_of_column(column) {
                Ok(_) => self.column(column, &window.input),
                Err(_) => Value::Unknown,
            },
            _ => Value::Unknown,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Truth;

    #[test]
    fn the_three_values_follow_sql() {
        let (yes, no, null) = (Truth::TRUE, Truth::FALSE, Truth::NULL);
        assert_eq!(no.and(null), no);
        assert_eq!(yes.and(null), null);
        assert_eq!(null.and(null), null);
        assert_eq!(yes.or(null), yes);
        assert_eq!(no.or(null), null);
        assert_eq!(null.not(), null);
        // A condition that the rule cannot decide, with `NULL`, is never true.
        let unknown = Truth::UNKNOWN;
        assert!(!unknown.and(null).can_be_true());
        assert!(unknown.or(null).can_be_true());
        assert!(unknown.and(yes).can_be_true());
        assert!(!unknown.and(no).can_be_true());
        // Equality on booleans follows SQL three-valued logic.
        assert_eq!(yes.eq_value(yes), yes);
        assert_eq!(no.eq_value(no), yes);
        assert_eq!(yes.eq_value(no), no);
        assert_eq!(no.eq_value(yes), no);
        assert_eq!(yes.eq_value(null), null);
        assert_eq!(no.eq_value(null), null);
        assert_eq!(unknown.eq_value(no), unknown);
    }
}
