//! `MATCH_RECOGNIZE`, after a source or as a pipe operator, in GoogleSQL's subset: one row for
//! each match, with the partition columns and the measures.
//!
//! The pass plans the clause in four steps over its input:
//!
//! 1. A projection with a window node computes the row's position in its partition,
//!    `ROW_NUMBER()` over the clause's partition and order, and one `BOOL` column for each pattern
//!    variable, `COALESCE(condition, FALSE)`, whose `PREV` and `NEXT` are `LAG` and `LEAD` over the
//!    same partition and order.
//! 2. The `MatchRecognize` node of avenger-datafusion-transforms runs the matcher, and outputs each
//!    row of each match with its match number and its variable, and one row without a variable
//!    for each empty match.
//! 3. A projection copies the input's columns for each pattern variable, so a name such as
//!    `b.price` reads columns of its own, and the pass tells which rows each aggregate reads.
//! 4. An aggregate grouped by the partition columns and the match number computes the measures:
//!    an aggregate of a variable's columns reads that variable's rows, by a `FILTER` on the row's
//!    variable, and another aggregate reads the rows of the match.
//!
//! The expressions of the clause plan in a [`Frame`], which tells the planning of names and calls
//! what the clause allows, with GoogleSQL's messages.

use avenger_datafusion_transforms::match_recognize::{
    self as node, Anchor, MatchRecognizeCall, Pattern, Program, Skip,
};
use avenger_sql_syntax::{
    ast::{self, AstNode, LiteralKind, PrefixOp},
    SyntaxElement, SyntaxKind, TextRange,
};
use datafusion::{
    arrow::datatypes::DataType,
    common::{
        tree_node::{Transformed, TreeNode, TreeNodeRecursion},
        Column, DFSchema, Result, ScalarValue,
    },
    functions::expr_fn::coalesce,
    functions_window::{
        lead_lag::{lag_udwf, lead_udwf},
        row_number::row_number_udwf,
    },
    logical_expr::{
        expr::{AggregateFunction, NullTreatment},
        utils::{find_aggregate_exprs, find_window_exprs},
        Case, Cast, Expr, ExprSchemable, LogicalPlan, LogicalPlanBuilder, SortExpr,
        WindowFunctionDefinition,
    },
};

use super::{
    expr::{direction, Scope, ARGUMENT, WHERE_MODIFIER},
    model::{match_recognize_part, Definition, MatchRecognizePart, PlaceKind},
    rows::{self, plan_name, Col, Item, RangeVar, Rows},
    Pass,
};
use crate::library::match_recognize::marker_args;

pub(crate) const PARTITION_CLAUSE: &str = "MATCH_RECOGNIZE PARTITION BY clause";
pub(crate) const ORDER_CLAUSE: &str = "MATCH_RECOGNIZE ORDER BY clause";
pub(crate) const DEFINE_CLAUSE: &str = "MATCH_RECOGNIZE DEFINE predicate";
pub(crate) const MEASURES_CLAUSE: &str = "MATCH_RECOGNIZE MEASURES clause";

/// The names of the columns of the node's match number and the row's variable, unless the input
/// has them.
const MATCH_NUMBER: &str = "$match_number";
const CLASSIFIER: &str = "$classifier";

/// A clause of a `MATCH_RECOGNIZE` whose expressions the pass plans.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Clause {
    /// `PARTITION BY` or `ORDER BY`.
    Keys,
    Define,
    Measures,
}

impl Clause {
    /// The clause as the model names it, for a clause whose functions only it takes.
    pub(crate) fn part(self) -> Option<MatchRecognizePart> {
        match self {
            Clause::Keys => None,
            Clause::Define => Some(MatchRecognizePart::Define),
            Clause::Measures => Some(MatchRecognizePart::Measures),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StreamMeasures {
    Batch,
    Completed,
    Live,
}

/// The clause of a `MATCH_RECOGNIZE` that the pass plans, at the depth of the queries that enclose
/// it, so a subquery of the clause is not in it.
#[derive(Clone)]
pub(crate) struct Frame {
    /// The number of enclosing scopes, `Pass::outers`, of the clause's expressions.
    pub depth: usize,
    pub clause: Clause,
    /// True when planning a `MATCH_RECOGNIZE` inside `CREATE EVENT STREAM`.
    pub stream: bool,
    /// True for `MEASURES` of a live event stream (`ALL ROWS PER MATCH`), where `CLASSIFIER()` and
    /// `MATCH_ROW_NUMBER()` may stand outside aggregates as well as inside them.
    pub live: bool,
    /// The clause as messages name it, such as `MATCH_RECOGNIZE DEFINE predicate`.
    pub name: &'static str,
    /// The pattern variables, as `DEFINE` spells them, and the ranges of their definitions.
    pub variables: Vec<(String, TextRange)>,
    /// In `MEASURES`, the copies of the input's columns for each variable, in the order of
    /// `variables`.
    pub copies: Vec<RangeVar>,
    /// In `MEASURES`, the partition columns, which a measure reads outside aggregates.
    pub groups: Vec<Column>,
    /// In `MEASURES`, the column of the row's position.
    pub position: Option<Column>,
    /// The fields of the input's value tables, which a variable doesn't read.
    pub value_fields: Vec<String>,
    /// In `MEASURES`, the `WHERE` modifiers of its aggregates, which select rows of the range of
    /// their aggregate and choose no range.
    pub modifiers: Vec<Expr>,
    /// Positive narrowings extracted from each `DEFINE` predicate, indexed by `variables`.
    pub var_narrowings: Vec<super::narrow::Narrowings>,
}

/// The rows that an aggregate of `MEASURES` reads: the match's, or a variable's.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Range {
    All,
    Variable(usize),
}

fn string(value: &str) -> Expr {
    Expr::Literal(ScalarValue::Utf8(Some(value.to_string())), None)
}

/// GoogleSQL's error for a column `name` that a measure reads outside aggregates.
fn unaggregated(name: &str) -> String {
    format!(
        "MATCH_RECOGNIZE MEASURES clause expression references column {name} which is neither grouped nor aggregated"
    )
}

/// The columns of the node's output that tell each row's match: its number, the row's position,
/// and the row's variable.
struct MatchColumns {
    number: Column,
    position: Column,
    classifier: Column,
    settlement: Option<Column>,
}

impl MatchColumns {
    fn contains(&self, column: &Column) -> bool {
        [&self.number, &self.position, &self.classifier].contains(&column)
            || self.settlement.as_ref() == Some(column)
    }
}

/// The input of the node, step 1: its plan, and its columns of the partition, of the position and
/// of each pattern variable.
struct Defined {
    plan: LogicalPlan,
    partition: Vec<Column>,
    position: Column,
    variables: Vec<Column>,
}

/// What the measures of a `MATCH_RECOGNIZE`, step 4, read of the clauses before them.
struct Matched<'a> {
    /// The depth of the clause's frame.
    depth: usize,
    variables: &'a [(String, TextRange)],
    var_narrowings: &'a [super::narrow::Narrowings],
    /// The copies of the input's columns for each variable, step 3.
    copies: Vec<RangeVar>,
    /// The planned partition expressions, their columns in the node's output, and their syntax.
    partition: &'a [Expr],
    partition_columns: Vec<Column>,
    partition_syntax: &'a [ast::Expr],
    columns: MatchColumns,
    /// The columns of the output, with the names that the syntax gives them.
    output_names: &'a [Col],
}

impl Pass<'_> {
    /// The frame of the clause whose expressions the pass plans, when it plans them directly,
    /// outside a subquery.
    pub(crate) fn mr_frame(&self) -> Option<&Frame> {
        (self.match_recognize.last()).filter(|frame| frame.depth == self.outers.len())
    }

    /// Records `modifier`, the `WHERE` modifier of an aggregate, when the pass plans `MEASURES`
    /// directly, so its columns choose no range.
    pub(crate) fn mr_modifier(&mut self, modifier: &Expr) {
        let depth = self.outers.len();
        if let Some(frame) = (self.match_recognize.last_mut())
            .filter(|frame| frame.depth == depth && frame.clause == Clause::Measures)
        {
            frame.modifiers.push(modifier.clone());
        }
    }

    /// The clause of the frame that the pass plans directly, `DEFINE` or `MEASURES`, which a
    /// subquery in it can't read the columns of.
    pub(crate) fn mr_correlated_clause(&self) -> Option<Clause> {
        (self.mr_frame())
            .map(|frame| frame.clause)
            .filter(|clause| *clause != Clause::Keys)
    }

    /// A path that starts with a pattern variable, in `DEFINE` or `MEASURES`: a column of the
    /// variable's rows in an aggregate of `MEASURES`, and otherwise GoogleSQL's error. `None` for
    /// a path that doesn't start with one.
    pub(crate) fn pattern_variable_path(
        &mut self,
        names: &[String],
        refs: &[ast::NameRef],
        range: TextRange,
        scope: Scope,
    ) -> Option<Option<Expr>> {
        let frame = self.mr_frame()?;
        if frame.clause == Clause::Keys {
            return None;
        }
        let index =
            (frame.variables.iter()).position(|(name, _)| name.eq_ignore_ascii_case(&names[0]))?;
        let (name, definition) = frame.variables[index].clone();
        let clause = frame.clause;
        let var_narrow = frame.var_narrowings.get(index).cloned();
        let copies = frame.copies.get(index).cloned();
        let frame_fields = frame.value_fields.clone();
        self.use_name(
            refs[0].syntax().text_range(),
            Definition::RangeVariable {
                name: name.clone(),
                definition: Some(definition),
            },
        );
        let Some(column) = names.get(1).filter(|_| clause == Clause::Measures) else {
            let message = match clause {
                Clause::Define => "Cannot access columns through pattern variables.".to_string(),
                _ => format!(
                    "Pattern variable {} cannot be used as a value table",
                    names[0]
                ),
            };
            self.error(range, message);
            return Some(None);
        };
        // An aggregate of `MEASURES` reads the columns of a variable in its arguments and in its
        // `WHERE` modifier.
        if scope.clause == WHERE_MODIFIER {
            self.report(
                range,
                format!("Pattern variable {} cannot qualify a column of a WHERE modifier", names[0]),
            )
            .help("the condition reads the columns of each row of the aggregate's range, which its arguments choose, so write the column without the variable");
            return Some(None);
        }
        if clause == Clause::Define || scope.clause != ARGUMENT {
            self.error(range, "Cannot access columns through pattern variables.");
            return Some(None);
        }
        let copies = copies.expect("the copies of a variable of MEASURES");
        let found: Vec<&Col> = (copies.columns.iter())
            .filter(|col| col.named(column))
            .collect();
        let col = match found.as_slice() {
            [col] => (*col).clone(),
            [] => {
                let field = (frame_fields.iter()).any(|field| field.eq_ignore_ascii_case(column));
                let message = match field {
                    true => format!(
                        "Name {}.{column} is a value table field, but a column was expected",
                        names[0]
                    ),
                    false => format!("Name {column} not found inside {name}"),
                };
                self.error(refs[1].syntax().text_range(), message);
                return Some(None);
            }
            _ => {
                self.error(
                    refs[1].syntax().text_range(),
                    format!("Name {column} is ambiguous inside {}", names[0]),
                );
                return Some(None);
            }
        };
        let expr = Expr::Column(col.column.clone());
        if let Some(narrowings) = var_narrow.filter(|n| !n.is_empty()) {
            fn resolve_mr_narrowed(
                pass: &mut Pass<'_>,
                base_expr: Expr,
                names: &[String],
                refs: &[ast::NameRef],
                narrowings: &super::narrow::Narrowings,
                scope: Scope,
            ) -> Option<Expr> {
                let col_path = super::narrow::NarrowPath::from_names(names)?;
                if let Some((prefix, narrowing)) = narrowings.longest_prefix(&col_path) {
                    let prefix_len = prefix.len();
                    let reduced = narrowings.without_path_and_longer(prefix);
                    let base = resolve_mr_narrowed(
                        pass,
                        base_expr,
                        &names[..prefix_len],
                        &refs[..prefix_len],
                        &reduced,
                        scope,
                    )?;
                    let rest_names = &names[prefix_len..];
                    let rest_refs = &refs[prefix_len..];
                    if narrowing.variants.len() >= 2
                        && narrowing.origin_ty.is_tagged_union()
                        && !rest_names.is_empty()
                    {
                        let mut next = pass.union_shared_field(
                            base,
                            &narrowing.origin_ty,
                            Some(&narrowing.variants),
                            &rest_names[0],
                            rest_refs[0].syntax().text_range(),
                        )?;
                        for (field, name_ref) in rest_names[1..].iter().zip(rest_refs[1..].iter()) {
                            next =
                                pass.field(next, field, name_ref.syntax().text_range(), scope)?;
                        }
                        return Some(next);
                    }
                    let mut out = super::narrow::apply_narrowing(base, narrowing, false);
                    for (field, name_ref) in rest_names.iter().zip(rest_refs.iter()) {
                        out = pass.field(out, field, name_ref.syntax().text_range(), scope)?;
                    }
                    return Some(out);
                }
                let mut out = base_expr;
                for (field, name_ref) in names[1..].iter().zip(refs[1..].iter()) {
                    out = pass.field(out, field, name_ref.syntax().text_range(), scope)?;
                }
                Some(out)
            }
            return Some(resolve_mr_narrowed(
                self,
                expr,
                &names[1..],
                &refs[1..],
                &narrowings,
                scope,
            ));
        }
        let mut expr = expr;
        for (field, name_ref) in names.iter().zip(refs).skip(2) {
            match self.field(expr, field, name_ref.syntax().text_range(), scope) {
                Some(field) => expr = field,
                None => return Some(None),
            }
        }
        Some(Some(expr))
    }

    /// GoogleSQL's error for a column `expr` of the path `names` that a measure reads outside
    /// aggregates, when it isn't a partition column.
    pub(crate) fn mr_unaggregated(
        &self,
        expr: &Expr,
        names: &[String],
        scope: Scope,
    ) -> Option<String> {
        let frame = self.mr_frame()?;
        if frame.clause != Clause::Measures || scope.clause != MEASURES_CLAUSE {
            return None;
        }
        match expr {
            Expr::Column(column) if !frame.groups.contains(column) => {
                Some(unaggregated(&names.join(".")))
            }
            _ => None,
        }
    }

    /// Whether the call of `name` may plan where the pass is, or `false` after GoogleSQL's error:
    /// the functions of `MATCH_RECOGNIZE` in their clauses, and no window functions in the clause.
    pub(crate) fn mr_call_allowed(
        &mut self,
        name: &str,
        call: &ast::CallExpr,
        scope: Scope,
        safe: bool,
    ) -> bool {
        let range = call.syntax().text_range();
        let list = call.arg_list();
        let frame = self.mr_frame().map(|frame| (frame.clause, frame.name));
        let clause = frame.map(|(clause, _)| clause);
        // The clause that takes the function, by the model's rule, which an editor's places
        // follow too.
        let in_part = clause.and_then(Clause::part) == match_recognize_part(name);
        if let (Some((_, clause_name)), Some(_)) = (frame, call.over_clause()) {
            self.error(
                range,
                format!("Analytic function not allowed in {clause_name}"),
            );
            return false;
        }
        match name {
            "PREV" | "NEXT" => {
                if !in_part {
                    self.error(range, format!("function {name} must be directly inside a MATCH_RECOGNIZE's DEFINE clause, without any enclosing subquery"));
                    return false;
                }
                if safe {
                    self.error(
                        range,
                        format!("Function {name} does not support SAFE error mode"),
                    );
                    return false;
                }
                if list
                    .as_ref()
                    .is_some_and(|list| list.null_treatment().is_some())
                {
                    self.error(
                        range,
                        "IGNORE NULLS and RESPECT NULLS are not supported on scalar functions",
                    );
                    return false;
                }
                let offset = (list.iter())
                    .flat_map(|list| list.arguments())
                    .nth(1)
                    .and_then(|argument| match argument {
                        ast::Argument::Arg(arg) => arg.expr(),
                        _ => None,
                    });
                let window = if name == "PREV" { "LAG" } else { "LEAD" };
                let message = match &offset {
                    None => None,
                    Some(ast::Expr::Literal(literal)) => match literal.kind() {
                        Some(LiteralKind::Null) => {
                            Some(format!("Argument 2 to {name} must be non-NULL"))
                        }
                        _ => None,
                    },
                    Some(ast::Expr::ParamExpr(_)) => None,
                    Some(ast::Expr::PrefixExpr(prefix))
                        if prefix.operator() == Some(PrefixOp::Neg)
                            && matches!(prefix.expr(), Some(ast::Expr::Literal(ref l)) if l.kind() == Some(LiteralKind::Int)) =>
                    {
                        Some(format!(
                            "The offset to the function {window} must not be negative"
                        ))
                    }
                    Some(_) => Some(format!(
                        "Argument 2 to {name} must be a literal or query parameter"
                    )),
                };
                if let Some(message) = message {
                    let at = offset
                        .map(|offset| offset.syntax().text_range())
                        .unwrap_or(range);
                    self.error(at, message);
                    return false;
                }
                true
            }
            "FIRST" | "LAST" => {
                if !in_part {
                    self.error(range, format!("aggregate function {name} can only be used inside a MATCH_RECOGNIZE's MEASURES clause"));
                    return false;
                }
                if list
                    .as_ref()
                    .is_some_and(|list| list.distinct_kw().is_some())
                {
                    self.error(
                        range,
                        format!("Aggregate function {name} does not support DISTINCT in arguments"),
                    );
                    return false;
                }
                true
            }
            "MATCH_NUMBER" | "MATCH_ROW_NUMBER" | "CLASSIFIER" => {
                if !in_part {
                    let in_subquery = (self.match_recognize.iter()).any(|frame| {
                        frame.clause == Clause::Measures && frame.depth < self.outers.len()
                    });
                    let message = match in_subquery {
                        true => format!("{name} must be called directly from the MEASURES clause, not from a subquery"),
                        false => format!("function {name} can only be used inside a MATCH_RECOGNIZE's MEASURES clause"),
                    };
                    self.error(range, message);
                    return false;
                }
                if name != "MATCH_NUMBER"
                    && !self.mr_frame().is_some_and(|frame| frame.live)
                    && ![ARGUMENT, WHERE_MODIFIER].contains(&scope.clause)
                {
                    self.error(range, format!("Function {name} must be aggregated"));
                    return false;
                }
                true
            }
            "GROUPING" if clause == Some(Clause::Measures) => {
                self.error(
                    range,
                    "GROUPING must have an argument that exists within the group-by expression list.",
                );
                false
            }
            _ => true,
        }
    }

    /// The order and the `NULL`s of an aggregate of `MEASURES`: `FIRST` and `LAST` read the rows
    /// in their order without `NULL`s, and an aggregate that takes `ORDER BY` reads them in their
    /// order unless it orders them itself or takes `DISTINCT`.
    pub(crate) fn mr_aggregate_order(
        &self,
        name: &str,
        takes_order: bool,
        distinct: bool,
        order_by: Vec<SortExpr>,
        nulls: Option<NullTreatment>,
    ) -> (Vec<SortExpr>, Option<NullTreatment>) {
        let Some(position) = (self.mr_frame())
            .filter(|frame| frame.clause == Clause::Measures)
            .and_then(|frame| frame.position.clone())
        else {
            return (order_by, nulls);
        };
        let in_order = vec![SortExpr::new(Expr::Column(position), true, true)];
        match name {
            "FIRST" | "LAST" => (in_order, Some(NullTreatment::IgnoreNulls)),
            _ if takes_order && order_by.is_empty() && !distinct => (in_order, nulls),
            _ => (order_by, nulls),
        }
    }

    /// Use the ordinary name and type rules for DEFINE and MEASURES. Only
    /// the input of the measures is different: a stream already knows the
    /// position, final match ordinal and label of each contributing row.
    pub(super) fn stream_match(
        &mut self,
        rows: Rows,
        clause: &ast::MatchRecognizeClause,
        range: TextRange,
    ) -> Option<(Rows, avenger_streaming::declaration::Recognition)> {
        use avenger_streaming::declaration::{MatchOutput, Recognition};
        use datafusion::arrow::datatypes::Field;
        let (variables, conditions, ok) = self.mr_variables(clause);
        if !ok {
            return None;
        }
        let mut used = vec![false; variables.len()];
        let pattern = self.pattern(
            &clause.row_pattern()?.pattern_alternation()?,
            &variables,
            &mut used,
        )?;
        if let Some((name, at)) = variables
            .iter()
            .zip(&used)
            .find_map(|(v, u)| (!*u).then_some(v))
        {
            self.error(*at, format!("Pattern variable `{name}` is not used"));
            return None;
        }
        if let Err(e) =
            node::resume::validate(&pattern).and_then(|_| Program::compile(&pattern).map(|_| ()))
        {
            self.error(clause.row_pattern()?.syntax().text_range(), e);
            return None;
        }
        let partition_syntax: Vec<ast::Expr> = (clause.partition_by().into_iter())
            .flat_map(|p| p.exprs().collect::<Vec<_>>())
            .collect();
        let depth = self.outers.len();
        self.match_recognize.push(Frame {
            depth,
            clause: Clause::Keys,
            stream: true,
            live: false,
            name: PARTITION_CLAUSE,
            variables: variables.clone(),
            copies: vec![],
            groups: vec![],
            position: None,
            value_fields: vec![],
            modifiers: vec![],
            var_narrowings: vec![],
        });
        let (partition, _, keys_ok) = self.mr_keys(&rows, clause, &partition_syntax);
        let (flags, var_narrowings, cond_ok) =
            self.mr_conditions(&rows, &conditions, &[], &[], true);
        self.match_recognize.pop();
        if !keys_ok || !cond_ok {
            return None;
        }
        let input = rows.plan.clone()?;
        let mut chart_err = false;
        for (planned, expr) in partition.iter().zip(&partition_syntax) {
            if planned
                .to_field(input.schema())
                .ok()
                .and_then(|(_, field)| crate::library::form::Ty::of_field(&field))
                .is_some_and(|ty| super::generic::has_chart(&ty))
            {
                self.error(
                    expr.syntax().text_range(),
                    "PARTITION BY does not support CHART values",
                );
                chart_err = true;
            }
        }
        if chart_err {
            return None;
        }
        let partition_plan = if partition.is_empty() {
            None
        } else {
            let part_exprs = partition
                .iter()
                .enumerate()
                .map(|(i, e)| e.clone().alias(format!("$part{i}")))
                .collect::<Vec<_>>();
            let plan = stream_table(&input, vec![])
                .and_then(|plan| LogicalPlanBuilder::from(plan).project(part_exprs)?.build())
                .map_err(|e| self.datafusion_error(range, e))
                .ok()?;
            if let Err(e) = super::streams::check_ops(&plan) {
                self.error(
                    clause
                        .partition_by()
                        .map(|p| p.syntax().text_range())
                        .unwrap_or(range),
                    e,
                );
                return None;
            }
            Some(plan)
        };
        let mut previous: Vec<(usize, usize)> = vec![];
        let mut previous_fields: Vec<String> = vec![];
        let mut extra: Vec<Field> = vec![];
        let mut tests = vec![];
        for (i, flag) in flags.into_iter().enumerate() {
            if let Some(inner) = nested_navigation(&flag) {
                self.error(
                    range,
                    format!("function {inner} cannot be nested in another PREV() or NEXT() call"),
                );
                return None;
            }
            let result = flag
                .transform_up(|e| {
                    if marker_args(&e, "NEXT").is_some() {
                        return datafusion::common::plan_err!(
                            "NEXT needs future input. Use PREV(column) in a stream."
                        );
                    }
                    if let Some(args) = marker_args(&e, "PREV") {
                        use avenger_streaming::declaration::MAX_PREV_OFFSET;
                        let [first, second] = args else {
                            return datafusion::common::plan_err!(
                                "Use PREV on a single input column with an optional literal offset from 1 to {MAX_PREV_OFFSET}. Project expressions into a column before MATCH_RECOGNIZE."
                            );
                        };
                        let Expr::Column(c) = first else {
                            return datafusion::common::plan_err!(
                                "Use PREV on a single input column with an optional literal offset from 1 to {MAX_PREV_OFFSET}. Project expressions into a column before MATCH_RECOGNIZE."
                            );
                        };
                        let Expr::Literal(ScalarValue::Int64(Some(offset)), _) = second else {
                            return datafusion::common::plan_err!(
                                "PREV offset in an event stream must be an integer literal from 1 to {MAX_PREV_OFFSET}"
                            );
                        };
                        if !(1..=MAX_PREV_OFFSET as i64).contains(offset) {
                            return datafusion::common::plan_err!(
                                "PREV offset in an event stream must be an integer literal from 1 to {MAX_PREV_OFFSET}"
                            );
                        }
                        let offset = *offset as usize;
                        let index = input.schema().index_of_column(c)?;
                        let field = if let Some(pos) = previous
                            .iter()
                            .position(|&(col, off)| col == index && off == offset)
                        {
                            previous_fields[pos].clone()
                        } else {
                            let base = format!("$prev{index}_{offset}");
                            let name = unused_name_with_extra(input.schema(), &extra, &base);
                            previous.push((index, offset));
                            previous_fields.push(name.clone());
                            extra.push(
                                input
                                    .schema()
                                    .field(index)
                                    .as_ref()
                                    .clone()
                                    .with_name(&name)
                                    .with_nullable(true),
                            );
                            name
                        };
                        return Ok(Transformed::yes(Expr::Column(Column::from_name(field))));
                    }
                    Ok(Transformed::no(e))
                })
                .map_err(|e| self.datafusion_error(range, e))
                .ok()?;
            tests.push(result.data.alias(format!("$label{i}")));
        }
        let defined = stream_table(&input, extra)
            .and_then(|plan| LogicalPlanBuilder::from(plan).project(tests)?.build())
            .map_err(|e| self.datafusion_error(range, e))
            .ok()?;
        if let Err(e) = super::streams::check_ops(&defined) {
            self.error(range, e);
            return None;
        }
        let names = variables.iter().map(|(name, _)| name.clone()).collect();
        if clause.all_rows_per_match().is_some() {
            if let Err(e) = node::live::Live::new(&pattern) {
                let message = match e {
                    node::live::LiveError::Invalid(msg) => msg,
                    node::live::LiveError::NotPrefixClosed(v) => format!(
                        "ALL ROWS PER MATCH cannot end a match after `{}`. Make the rest of the pattern optional, or remove ALL ROWS PER MATCH to emit one row per completed match.",
                        variables[v].0
                    ),
                };
                self.error(clause.row_pattern()?.syntax().text_range(), message);
                return None;
            }
            let mut after = rows.clone();
            let mut fields = input
                .schema()
                .iter()
                .map(|(q, f)| (q.cloned(), f.clone()))
                .collect::<Vec<_>>();
            let measure_plan = match clause.measures() {
                None => None,
                Some(measures_clause) => {
                    let measures = measures_clause.measures().collect::<Vec<_>>();
                    let mut seen_names = std::collections::HashSet::new();
                    for measure in &measures {
                        let name_node = measure.name()?;
                        let label = name_node.text()?;
                        let at = name_node.syntax().text_range();
                        if label.eq_ignore_ascii_case("seq") {
                            self.error(at, "A stream assigns its own seq. Rename the measure.");
                            return None;
                        }
                        if rows.columns.iter().any(|c| c.named(&label)) {
                            self.error(
                                at,
                                format!("Measure `{label}` has the same name as an input column. Give it a fresh name."),
                            );
                            return None;
                        }
                        if !seen_names.insert(label.to_ascii_lowercase()) {
                            self.error(at, format!("Duplicate measure name `{label}`."));
                            return None;
                        }
                    }
                    let output_names = self.mr_output_names(&[], &measures);
                    let position = unused_name(input.schema(), "$position");
                    let number = unused_name(input.schema(), MATCH_NUMBER);
                    let classifier = unused_name(input.schema(), CLASSIFIER);
                    let plan = stream_table(
                        &input,
                        vec![
                            Field::new(&position, DataType::Int64, false),
                            Field::new(&number, DataType::Int64, false),
                            Field::new(&classifier, DataType::Utf8, false),
                        ],
                    )
                    .map_err(|e| self.datafusion_error(range, e))
                    .ok()?;
                    let (plan, copies) = self
                        .mr_copies(plan, &rows, &variables)
                        .map_err(|e| self.datafusion_error(range, e))
                        .ok()?;
                    let matched = Matched {
                        depth,
                        variables: &variables,
                        var_narrowings: &var_narrowings,
                        copies,
                        partition: &[],
                        partition_columns: vec![],
                        partition_syntax: &[],
                        columns: MatchColumns {
                            number: Column::from_name(number),
                            position: Column::from_name(position),
                            classifier: Column::from_name(classifier),
                            settlement: None,
                        },
                        output_names: &output_names,
                    };
                    let mut output = self.mr_measures(
                        &rows,
                        plan,
                        &measures,
                        &matched,
                        range,
                        StreamMeasures::Live,
                    )?;
                    let plan = output.plan.take()?;
                    for ((q, f), col) in plan.schema().iter().zip(output.columns) {
                        fields.push((q.cloned(), f.clone()));
                        after.columns.push(col);
                    }
                    Some(plan)
                }
            };
            after.plan = Some(LogicalPlan::EmptyRelation(
                datafusion::logical_expr::logical_plan::EmptyRelation {
                    produce_one_row: false,
                    schema: std::sync::Arc::new(
                        DFSchema::new_with_metadata(fields, Default::default())
                            .map_err(|e| self.datafusion_error(range, e))
                            .ok()?,
                    ),
                },
            ));
            after.vars = super::reshape::alias_var(clause.alias(), &after.columns);
            return Some((
                after,
                Recognition {
                    input,
                    partition: partition_plan,
                    defined,
                    previous,
                    names,
                    pattern,
                    output: MatchOutput::Live(measure_plan),
                },
            ));
        }
        let measures = clause.measures()?.measures().collect::<Vec<_>>();
        let output_names = self.mr_output_names(&partition_syntax, &measures);
        if partition_plan.is_some() {
            let part_names: Vec<&str> = output_names
                .iter()
                .take(partition_syntax.len())
                .map(|c| c.name.as_str())
                .filter(|n| !n.is_empty())
                .collect();
            let mut seen_measure_names = std::collections::HashSet::new();
            for measure in &measures {
                let name_node = measure.name()?;
                let label = name_node.text()?;
                let at = name_node.syntax().text_range();
                if part_names.iter().any(|p| p.eq_ignore_ascii_case(&label)) {
                    self.error(
                        at,
                        format!(
                            "Measure `{label}` has the same name as a PARTITION BY column. Give it a fresh name."
                        ),
                    );
                    return None;
                }
                if !seen_measure_names.insert(label.to_ascii_lowercase()) {
                    self.error(at, format!("Duplicate measure name `{label}`."));
                    return None;
                }
            }
        }
        let mut extra: Vec<Field> = vec![];
        let mut partition_columns: Vec<Column> = vec![];
        if let Some(part_plan) = &partition_plan {
            for (i, field) in part_plan.schema().fields().iter().enumerate() {
                let base = format!("$part{i}");
                let name = unused_name_with_extra(input.schema(), &extra, &base);
                partition_columns.push(Column::from_name(name.clone()));
                extra.push(field.as_ref().clone().with_name(&name));
            }
        }
        let position = unused_name_with_extra(input.schema(), &extra, "$position");
        extra.push(Field::new(&position, DataType::Int64, false));
        let number = unused_name_with_extra(input.schema(), &extra, MATCH_NUMBER);
        extra.push(Field::new(&number, DataType::Int64, false));
        let classifier = unused_name_with_extra(input.schema(), &extra, CLASSIFIER);
        extra.push(Field::new(&classifier, DataType::Utf8, false));
        let settlement = if partition_plan.is_some() {
            let name = unused_name_with_extra(input.schema(), &extra, "$settlement");
            extra.push(Field::new(&name, DataType::Int64, false));
            Some(Column::from_name(name))
        } else {
            None
        };
        let plan = stream_table(&input, extra)
            .map_err(|e| self.datafusion_error(range, e))
            .ok()?;
        let (plan, copies) = self
            .mr_copies(plan, &rows, &variables)
            .map_err(|e| self.datafusion_error(range, e))
            .ok()?;
        let matched = Matched {
            depth,
            variables: &variables,
            var_narrowings: &var_narrowings,
            copies,
            partition: &partition,
            partition_columns,
            partition_syntax: &partition_syntax,
            columns: MatchColumns {
                number: Column::from_name(number),
                position: Column::from_name(position),
                classifier: Column::from_name(classifier),
                settlement,
            },
            output_names: &output_names,
        };
        let mut output = self.mr_measures(
            &rows,
            plan,
            &measures,
            &matched,
            range,
            StreamMeasures::Completed,
        )?;
        let measures = output.plan.take()?;
        let fields = measures.schema().fields();
        let visible = fields.len() - 1;
        output.columns.truncate(visible);
        output.vars = super::reshape::alias_var(clause.alias(), &output.columns);
        output.plan = Some(LogicalPlan::EmptyRelation(
            datafusion::logical_expr::logical_plan::EmptyRelation {
                produce_one_row: false,
                schema: std::sync::Arc::new(
                    DFSchema::new_with_metadata(
                        measures
                            .schema()
                            .iter()
                            .take(visible)
                            .map(|(q, f)| (q.cloned(), f.clone()))
                            .collect(),
                        Default::default(),
                    )
                    .map_err(|e| self.datafusion_error(range, e))
                    .ok()?,
                ),
            },
        ));
        Some((
            output,
            Recognition {
                input,
                partition: partition_plan,
                defined,
                previous,
                names,
                pattern,
                output: MatchOutput::Completed(measures),
            },
        ))
    }

    /// The rows of a `MATCH_RECOGNIZE` over `rows`.
    pub(super) fn match_recognize(
        &mut self,
        rows: Rows,
        clause: &ast::MatchRecognizeClause,
        range: TextRange,
    ) -> Rows {
        let rows = rows.unordered();
        let (variables, conditions, mut ok) = self.mr_variables(clause);
        let partition_syntax: Vec<ast::Expr> = (clause.partition_by().into_iter())
            .flat_map(|p| p.exprs().collect::<Vec<_>>())
            .collect();
        let measures: Vec<ast::Measure> = (clause.measures().into_iter())
            .flat_map(|m| m.measures().collect::<Vec<_>>())
            .collect();
        // The names of the output, for the model after an error.
        let output_names = self.mr_output_names(&partition_syntax, &measures);
        let failed = |columns: &[Col]| {
            let vars = super::reshape::alias_var(clause.alias(), columns);
            Rows::failed(columns.to_vec(), vars)
        };
        if let Some(live) = clause.all_rows_per_match() {
            self.error(
                live.syntax().text_range(),
                "ALL ROWS PER MATCH requires an event stream",
            );
            return failed(&output_names);
        }
        if clause.order_by().is_none() {
            let at = clause
                .measures()
                .map(|m| m.syntax().text_range())
                .unwrap_or(range);
            self.error(
                at,
                "Batch MATCH_RECOGNIZE requires ORDER BY before MEASURES",
            );
            return failed(&output_names);
        }
        // The pattern.
        let mut used = vec![false; variables.len()];
        let pattern = match clause.row_pattern().and_then(|p| p.pattern_alternation()) {
            Some(alternation) => self.pattern(&alternation, &variables, &mut used),
            None => None,
        };
        let Some(pattern) = pattern else {
            return failed(&output_names);
        };
        for ((name, at), used) in variables.iter().zip(&used) {
            if !used {
                self.error(
                    *at,
                    format!("Pattern variable `{name}` is defined but not used in the pattern"),
                );
                ok = false;
            }
        }
        if let Err(message) = Program::compile(&pattern) {
            let at = clause
                .row_pattern()
                .map(|p| p.syntax().text_range())
                .unwrap_or(range);
            self.error(at, message);
            ok = false;
        }
        let skip = match clause.after_match_skip() {
            Some(skip) if skip.to_kw().is_some() => Skip::ToNextRow,
            _ => Skip::PastLastRow,
        };
        let longest = self.mr_options(clause.options());
        // The partition, the order and `DEFINE`, over the rows of the input.
        let depth = self.outers.len();
        self.match_recognize.push(Frame {
            depth,
            clause: Clause::Keys,
            stream: false,
            live: false,
            name: PARTITION_CLAUSE,
            variables: variables.clone(),
            copies: Vec::new(),
            groups: Vec::new(),
            position: None,
            value_fields: Vec::new(),
            modifiers: Vec::new(),
            var_narrowings: Vec::new(),
        });
        let (partition, order, keys_ok) = self.mr_keys(&rows, clause, &partition_syntax);
        let (conditions, var_narrowings, conditions_ok) =
            self.mr_conditions(&rows, &conditions, &partition, &order, false);
        let frame = self.match_recognize.pop().expect("the frame");
        ok = ok && keys_ok && conditions_ok;
        if rows.plan.is_none() || !ok {
            // The measures, for the model of their names.
            self.mr_measures_names(&rows, &measures, frame);
            return failed(&output_names);
        }
        // 1. The position and the variables of each row.
        let Some(defined) = self.mr_defined(&rows, &partition, &order, conditions, range) else {
            return failed(&output_names);
        };
        // 2. The matches, whose columns of the match number and the row's variable take names
        // that the input's columns don't have.
        let match_number = unused_name(defined.plan.schema(), MATCH_NUMBER);
        let classifier = unused_name(defined.plan.schema(), CLASSIFIER);
        let call = MatchRecognizeCall {
            partition_by: defined.partition.clone(),
            position: defined.position.clone(),
            variables: defined.variables,
            names: variables.iter().map(|(name, _)| name.clone()).collect(),
            pattern,
            skip,
            longest,
            match_number: match_number.clone(),
            classifier: classifier.clone(),
        };
        let plan = match node::plan(defined.plan, call) {
            Ok(plan) => plan,
            Err(error) => {
                self.datafusion_error(range, error);
                return failed(&output_names);
            }
        };
        // 3. The copies of the input's columns for each variable.
        let (plan, copies) = match self.mr_copies(plan, &rows, &variables) {
            Ok(copied) => copied,
            Err(error) => {
                self.datafusion_error(range, error);
                return failed(&output_names);
            }
        };
        // 4. The measures, grouped by the partition and the match.
        let matched = Matched {
            depth,
            variables: &variables,
            var_narrowings: &var_narrowings,
            copies,
            partition: &partition,
            partition_columns: defined.partition,
            partition_syntax: &partition_syntax,
            columns: MatchColumns {
                number: Column::from_name(match_number),
                position: defined.position,
                classifier: Column::from_name(classifier),
                settlement: None,
            },
            output_names: &output_names,
        };
        match self.mr_measures(
            &rows,
            plan,
            &measures,
            &matched,
            range,
            StreamMeasures::Batch,
        ) {
            Some(rows) => {
                let vars = super::reshape::alias_var(clause.alias(), &rows.columns);
                Rows { vars, ..rows }
            }
            None => failed(&output_names),
        }
    }

    /// The pattern variables of `DEFINE`, each once, with their conditions, and whether they have
    /// no errors.
    fn mr_variables(
        &mut self,
        clause: &ast::MatchRecognizeClause,
    ) -> (Vec<(String, TextRange)>, Vec<Option<ast::Expr>>, bool) {
        let mut ok = true;
        let mut variables: Vec<(String, TextRange)> = Vec::new();
        let mut conditions: Vec<Option<ast::Expr>> = Vec::new();
        for definition in clause
            .define()
            .iter()
            .flat_map(|define| define.pattern_definitions())
        {
            let Some(name) = definition.name() else {
                ok = false;
                continue;
            };
            let Some(text) = name.text() else {
                ok = false;
                continue;
            };
            let at = name.syntax().text_range();
            if variables
                .iter()
                .any(|(other, _)| other.eq_ignore_ascii_case(&text))
            {
                self.error(
                    at,
                    format!("Pattern variable `{text}` is defined multiple times"),
                );
                ok = false;
                continue;
            }
            variables.push((text, at));
            conditions.push(definition.expr());
        }
        (variables, conditions, ok)
    }

    /// The columns of the output, the partition's and the measures', with the names that the
    /// syntax gives them.
    fn mr_output_names(
        &self,
        partition_syntax: &[ast::Expr],
        measures: &[ast::Measure],
    ) -> Vec<Col> {
        let mut output_names: Vec<Col> = Vec::new();
        for expr in partition_syntax {
            let name = match expr {
                ast::Expr::PathExpr(path) => (path.path().and_then(|p| p.names()))
                    .and_then(|names| names.last().cloned())
                    .unwrap_or_default(),
                _ => String::new(),
            };
            output_names.push(self.syntax_col(&name));
        }
        for measure in measures {
            let name = (measure.name().and_then(|n| n.text())).unwrap_or_default();
            let mut col = self.syntax_col(&name);
            col.definition = measure.name().map(|n| n.syntax().text_range());
            output_names.push(col);
        }
        output_names
    }

    /// Whether `expr`, a key of `PARTITION BY` or `ORDER BY`, is an ordinal, which GoogleSQL
    /// rejects, after its error.
    fn mr_ordinal(&mut self, expr: &ast::Expr, clause: &str) -> bool {
        let ordinal =
            matches!(expr, ast::Expr::Literal(literal) if literal.kind() == Some(LiteralKind::Int));
        if ordinal {
            self.error(
                expr.syntax().text_range(),
                format!("Ordinals are not allowed in {clause}"),
            );
        }
        ordinal
    }

    /// The keys of `PARTITION BY` and `ORDER BY` over `rows`, in the frame of the clause, and
    /// whether they have no errors.
    fn mr_keys(
        &mut self,
        rows: &Rows,
        clause: &ast::MatchRecognizeClause,
        partition_syntax: &[ast::Expr],
    ) -> (Vec<Expr>, Vec<SortExpr>, bool) {
        let mut ok = true;
        let mut partition = Vec::new();
        for expr in partition_syntax {
            if self.mr_ordinal(expr, PARTITION_CLAUSE) {
                ok = false;
                continue;
            }
            let scope = Scope::of(rows, PARTITION_CLAUSE);
            self.place(
                expr.syntax().text_range(),
                PlaceKind::GroupKey,
                &scope,
                None,
            );
            match self.expr(expr, scope) {
                Some(planned)
                    if self.mr_local(&planned, expr)
                        && self
                            .check_key(
                                &planned,
                                scope,
                                expr.syntax().text_range(),
                                PARTITION_CLAUSE,
                            )
                            .is_some() =>
                {
                    partition.push(planned)
                }
                _ => ok = false,
            }
        }
        self.match_recognize.last_mut().expect("the frame").name = ORDER_CLAUSE;
        let mut order = Vec::new();
        for key in clause
            .order_by()
            .iter()
            .flat_map(|order| order.order_keys())
        {
            let Some(expr) = key.expr() else {
                ok = false;
                continue;
            };
            if self.mr_ordinal(&expr, ORDER_CLAUSE) {
                ok = false;
                continue;
            }
            let scope = Scope::of(rows, ORDER_CLAUSE);
            self.place(
                expr.syntax().text_range(),
                PlaceKind::OrderKey,
                &scope,
                None,
            );
            let Some(planned) = self.expr(&expr, scope).filter(|p| self.mr_local(p, &expr)) else {
                ok = false;
                continue;
            };
            if let Some(DataType::Struct(_)) = self.type_of(&planned, scope) {
                self.error(
                    expr.syntax().text_range(),
                    "Ordering by expressions of type STRUCT is not allowed",
                );
                ok = false;
                continue;
            }
            let (asc, nulls_first) = direction(&key);
            ok &= self
                .check_key(&planned, scope, expr.syntax().text_range(), ORDER_CLAUSE)
                .is_some();
            order.push(SortExpr::new(planned, asc, nulls_first));
        }
        (partition, order, ok)
    }

    /// The conditions of `DEFINE` over `rows`, in the frame of the clause, with `PREV` and `NEXT`
    /// over `partition` in `order`, and whether they have no errors.
    fn mr_conditions(
        &mut self,
        rows: &Rows,
        conditions: &[Option<ast::Expr>],
        partition: &[Expr],
        order: &[SortExpr],
        stream: bool,
    ) -> (Vec<Expr>, Vec<super::narrow::Narrowings>, bool) {
        let frame = self.match_recognize.last_mut().expect("the frame");
        frame.clause = Clause::Define;
        frame.name = DEFINE_CLAUSE;
        let mut ok = true;
        let mut planned_conditions = Vec::new();
        let mut var_narrowings = Vec::new();
        for condition in conditions {
            let Some(condition) = condition else {
                var_narrowings.push(super::narrow::Narrowings::default());
                ok = false;
                continue;
            };
            let at = condition.syntax().text_range();
            let scope = Scope::of(rows, DEFINE_CLAUSE);
            self.place(at, PlaceKind::Define, &scope, None);
            let planned = self
                .expr(condition, scope)
                .filter(|planned| self.mr_local(planned, condition))
                .and_then(|planned| self.boolean(planned, at, DEFINE_CLAUSE, scope))
                .and_then(|planned| {
                    if stream {
                        Some(planned)
                    } else {
                        self.navigated(planned, partition, order, at)
                    }
                });
            match planned {
                Some(planned) => {
                    let (mut when_true, _) = self.extract_narrowings(condition, scope);
                    if !when_true.is_empty() {
                        // Mirror unambiguous range-var-qualified narrowings onto bare column names
                        // only when both resolve to the exact same physical `Column`.
                        let mut mirrored = when_true.clone();
                        for (path, n) in when_true.iter() {
                            for var in &rows.vars {
                                if var.value.is_some() || var.name.is_empty() {
                                    continue;
                                }
                                if path.root.eq_ignore_ascii_case(&var.name)
                                    && !path.fields.is_empty()
                                {
                                    let col_name = &path.fields[0];
                                    let mut rc_it = rows
                                        .columns
                                        .iter()
                                        .filter(|c| c.name.eq_ignore_ascii_case(col_name));
                                    let mut vc_it = var
                                        .columns
                                        .iter()
                                        .filter(|c| c.name.eq_ignore_ascii_case(col_name));
                                    if let (Some(rc), None, Some(vc), None) =
                                        (rc_it.next(), rc_it.next(), vc_it.next(), vc_it.next())
                                    {
                                        if rc.column == vc.column {
                                            let target = super::narrow::NarrowPath {
                                                root: col_name.clone(),
                                                fields: path.fields[1..].to_vec(),
                                            };
                                            mirrored = super::narrow::Narrowings::intersect(
                                                &mirrored,
                                                &super::narrow::Narrowings::single(
                                                    target,
                                                    n.clone(),
                                                ),
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        when_true = mirrored;
                    }
                    var_narrowings.push(when_true);
                    planned_conditions.push(planned);
                }
                None => {
                    var_narrowings.push(super::narrow::Narrowings::default());
                    ok = false;
                }
            }
        }
        (planned_conditions, var_narrowings, ok)
    }

    /// Step 1: the rows of `rows` with their partition's keys, their position in the partition,
    /// and the value of each condition, or `None` after an error.
    fn mr_defined(
        &mut self,
        rows: &Rows,
        partition: &[Expr],
        order: &[SortExpr],
        conditions: Vec<Expr>,
        range: TextRange,
    ) -> Option<Defined> {
        let visible = rows.columns.len();
        let mut items: Vec<Item> = rows.columns.iter().cloned().map(Item::Carry).collect();
        for (index, expr) in partition.iter().enumerate() {
            let carried = match expr {
                Expr::Column(column) => rows.columns.iter().find(|col| col.column == *column),
                _ => None,
            };
            items.push(match carried {
                Some(col) => Item::Carry(col.clone()),
                None => Item::Compute {
                    name: format!("$partition_by_col{}", index + 1),
                    expr: expr.clone(),
                    definition: None,
                },
            });
        }
        let row_number = super::build::window(
            WindowFunctionDefinition::WindowUDF(row_number_udwf()),
            Vec::new(),
            partition.to_vec(),
            order.to_vec(),
        );
        items.push(Item::Compute {
            name: "$position".to_string(),
            expr: Expr::Cast(Cast::new(Box::new(row_number), DataType::Int64)),
            definition: None,
        });
        let variables = conditions.len();
        for (index, condition) in conditions.into_iter().enumerate() {
            items.push(Item::Compute {
                name: format!("$define{}", index + 1),
                expr: coalesce(vec![
                    condition,
                    Expr::Literal(ScalarValue::Boolean(Some(false)), None),
                ]),
                definition: None,
            });
        }
        let defined = self.projected(rows.clone(), items, true, false, range);
        let plan = defined.plan.clone()?;
        let column_at = |index: usize| defined.columns[index].column.clone();
        let partitions = partition.len();
        Some(Defined {
            plan,
            partition: (visible..visible + partitions).map(column_at).collect(),
            position: column_at(visible + partitions),
            variables: (0..variables)
                .map(|index| column_at(visible + partitions + 1 + index))
                .collect(),
        })
    }

    /// Step 3: `plan`, the output of the node, with a copy of the columns of `rows` for each of
    /// `variables`, under a qualifier of its own, and the copies.
    fn mr_copies(
        &mut self,
        plan: LogicalPlan,
        rows: &Rows,
        variables: &[(String, TextRange)],
    ) -> Result<(LogicalPlan, Vec<RangeVar>)> {
        let mut exprs: Vec<Expr> = plan
            .schema()
            .columns()
            .into_iter()
            .map(Expr::Column)
            .collect();
        let mut copies = Vec::new();
        for (name, definition) in variables {
            let qualifier = self.qualifiers.fresh("_");
            let mut columns = Vec::new();
            for (index, col) in rows.columns.iter().enumerate() {
                // The input can have two columns of one name, as a join can.
                let field = format!("{}${index}", plan_name(&col.name, index));
                exprs.push(
                    Expr::Column(col.column.clone())
                        .alias_qualified(Some(qualifier.clone()), &field),
                );
                columns.push(Col {
                    origins: col.origins.clone(),
                    name: col.name.clone(),
                    column: Column::new(Some(qualifier.clone()), field),
                    definition: col.definition,
                    description: col.description.clone(),
                    record: col.record,
                    open_bound: col.open_bound.clone(),
                });
            }
            copies.push(RangeVar {
                name: name.clone(),
                definition: Some(*definition),
                columns,
                value: None,
            });
        }
        let plan = LogicalPlanBuilder::from(plan).project(exprs)?.build()?;
        Ok((plan, copies))
    }

    /// Step 4: the measures over `plan`, the matched rows with their copies, grouped by the
    /// partition and the match, as the rows of the clause, or `None` after an error.
    fn mr_measures(
        &mut self,
        rows: &Rows,
        plan: LogicalPlan,
        measures: &[ast::Measure],
        matched: &Matched,
        range: TextRange,
        mode: StreamMeasures,
    ) -> Option<Rows> {
        let columns = &matched.columns;
        let shadowed = |var: &RangeVar| {
            (matched.variables.iter()).any(|(name, _)| name.eq_ignore_ascii_case(&var.name))
        };
        let input = Rows {
            plan: Some(plan),
            columns: rows.columns.clone(),
            vars: (rows.vars.iter())
                .filter(|var| !shadowed(var))
                .cloned()
                .collect(),
            order: Vec::new(),
            hidden: Vec::new(),
        };
        // The groups, each once, as a partition column can repeat. Live streams also group by
        // position and classifier so bare `MATCH_ROW_NUMBER()` and `CLASSIFIER()` stay non-null
        // without creating accumulators.
        let mut groups: Vec<Expr> = Vec::new();
        let match_groups: Vec<&Column> = match mode {
            StreamMeasures::Live => vec![&columns.number, &columns.position, &columns.classifier],
            StreamMeasures::Batch | StreamMeasures::Completed => {
                let mut g = vec![&columns.number];
                if let Some(settlement) = &columns.settlement {
                    g.push(settlement);
                }
                g
            }
        };
        for column in matched
            .partition_columns
            .iter()
            .chain(match_groups.iter().copied())
        {
            let group = Expr::Column(column.clone());
            if !groups.contains(&group) {
                groups.push(group);
            }
        }
        // The group of each partition expression.
        let group_of: Vec<usize> = (matched.partition_columns.iter())
            .map(|column| {
                (groups.iter())
                    .position(|group| *group == Expr::Column(column.clone()))
                    .expect("the group of a partition column")
            })
            .collect();
        let mut group_columns = matched.partition_columns.clone();
        // A partition expression that is a column of the input reads as that column.
        for expr in matched.partition {
            if let Expr::Column(column) = expr {
                group_columns.push(column.clone());
            }
        }
        self.match_recognize.push(Frame {
            depth: matched.depth,
            clause: Clause::Measures,
            stream: mode != StreamMeasures::Batch,
            live: mode == StreamMeasures::Live,
            name: MEASURES_CLAUSE,
            variables: matched.variables.to_vec(),
            copies: matched.copies.clone(),
            groups: group_columns,
            position: Some(columns.position.clone()),
            value_fields: (rows.vars.iter())
                .filter(|var| var.value.is_some())
                .flat_map(|var| var.columns.iter().map(|col| col.name.clone()))
                .collect(),
            modifiers: Vec::new(),
            var_narrowings: matched.var_narrowings.to_vec(),
        });
        let mut ok = true;
        let mut planned_measures = Vec::new();
        for measure in measures {
            let Some(expr) = measure.expr() else {
                ok = false;
                continue;
            };
            let scope = Scope::of(&input, MEASURES_CLAUSE)
                .aggregates()
                .grouped(Some(&groups));
            self.place(
                measure.syntax().text_range(),
                PlaceKind::Measures,
                &scope,
                None,
            );
            match self.expr(&expr, scope) {
                Some(planned) if self.mr_local(&planned, &expr) => {
                    if mode != StreamMeasures::Batch {
                        let allowed = planned.apply(|e| {
                            match e {
                                Expr::AggregateFunction(a) => {
                                    let name = a.func.name().to_ascii_lowercase();
                                    if !matches!(
                                        name.as_str(),
                                        "min"
                                            | "max"
                                            | "count"
                                            | "sum"
                                            | "avg"
                                            | "first_value"
                                            | "last_value"
                                            | "first"
                                            | "last"
                                    ) {
                                        return datafusion::common::plan_err!(
                                            "Use FIRST, LAST, COUNT, COUNTIF, MIN, MAX, SUM or AVG in stream measures, found {}",
                                            a.func.name()
                                        );
                                    }
                                    let ordered_ok = matches!(
                                        name.as_str(),
                                        "first_value" | "last_value" | "first" | "last"
                                    ) || (a.params.order_by.is_empty()
                                        && a.params.null_treatment.is_none());
                                    if a.params.distinct
                                        || !ordered_ok
                                        || (a.params.filter.is_some() && name != "count")
                                    {
                                        return datafusion::common::plan_err!(
                                            "Use FIRST, LAST, COUNT, COUNTIF, MIN, MAX, SUM or AVG without modifiers in stream measures."
                                        );
                                    }
                                }
                                Expr::ScalarFunction(f)
                                    if f.func.signature().volatility
                                        != datafusion::logical_expr::Volatility::Immutable =>
                                {
                                    return datafusion::common::plan_err!(
                                        "Use immutable expressions in stream measures"
                                    );
                                }
                                Expr::Placeholder(p) if p.id.starts_with("$__avenger_panel") => {}
                                Expr::Placeholder(_)
                                | Expr::ScalarVariable(..)
                                | Expr::ScalarSubquery(_)
                                | Expr::Exists(_)
                                | Expr::InSubquery(_)
                                | Expr::WindowFunction(_)
                                | Expr::Unnest(_) => {
                                    return datafusion::common::plan_err!(
                                        "Stream measures cannot read changing state, subqueries, or windows"
                                    );
                                }
                                _ => (),
                            }
                            Ok(TreeNodeRecursion::Continue)
                        });
                        if let Err(err) = allowed {
                            self.datafusion_error(expr.syntax().text_range(), err);
                            ok = false;
                            continue;
                        }
                    }
                    planned_measures.push((planned, expr.syntax().text_range()))
                }
                _ => ok = false,
            }
        }
        let frame = self.match_recognize.pop().expect("the frame of MEASURES");
        if !ok {
            return None;
        }
        let modifiers: Vec<Expr> = (frame.modifiers.into_iter())
            .map(|modifier| of_match(modifier, columns))
            .collect();
        let mut items_exprs = Vec::new();
        for (expr, at) in planned_measures {
            let expr = of_match(expr, columns);
            let ranged = self.ranged(
                expr,
                &matched.copies,
                matched.variables,
                &modifiers,
                columns,
                at,
            );
            match ranged {
                Some(expr) => items_exprs.push((expr, at)),
                None => ok = false,
            }
        }
        if !ok {
            return None;
        }
        let plan = input.plan.clone()?;
        // The windows of `HAVING MAX` and `HAVING MIN`, before the aggregate.
        let windows = find_window_exprs(items_exprs.iter().map(|(expr, _)| expr));
        let plan = match windows.is_empty() {
            true => Ok(plan),
            false => LogicalPlanBuilder::window_plan(plan, windows.clone()),
        };
        let rebased: Result<Vec<Expr>> = (items_exprs.iter())
            .map(|(expr, _)| rows::rebase(expr.clone(), &windows))
            .collect();
        let (plan, measure_exprs) = match (plan, rebased) {
            (Ok(plan), Ok(exprs)) => (plan, exprs),
            (Err(error), _) | (_, Err(error)) => {
                self.datafusion_error(range, error);
                return None;
            }
        };
        let aggregates = find_aggregate_exprs(&measure_exprs);
        let (aliased_aggregates, agg_aliases) = rows::alias_exprs(&aggregates, "__mr_agg_");
        let plan = LogicalPlanBuilder::from(plan)
            .aggregate(groups.clone(), aliased_aggregates)
            .and_then(|b| b.build());
        let plan: LogicalPlan = match plan {
            Ok(plan) => plan,
            Err(error) => {
                self.datafusion_error(range, error);
                return None;
            }
        };
        let output = plan.schema().columns();
        let mut grouped: Vec<(Expr, Column)> =
            groups.iter().cloned().zip(output.iter().cloned()).collect();
        for (expr, group) in matched.partition.iter().zip(&group_of) {
            if let Expr::Column(_) = expr {
                grouped.push((expr.clone(), output[*group].clone()));
            }
        }
        let partitions = matched.partition.len();
        let mut projection = Vec::new();
        for (index, col) in matched.output_names.iter().take(partitions).enumerate() {
            projection.push(Item::Compute {
                name: col.name.clone(),
                expr: Expr::Column(output[group_of[index]].clone()),
                definition: (matched.partition_syntax.get(index)).map(|e| e.syntax().text_range()),
            });
        }
        for ((expr, at), col) in measure_exprs
            .into_iter()
            .zip(&items_exprs)
            .map(|(e, (_, at))| (e, *at))
            .zip(matched.output_names.iter().skip(partitions))
        {
            let rebased = rows::rebase_aliased(expr, &agg_aliases)
                .and_then(|expr| super::query::regroup(expr, &grouped));
            let rebased = match rebased {
                Ok(expr) => expr,
                Err(error) => {
                    self.datafusion_error(at, error);
                    return None;
                }
            };
            if let Some(column) = (rebased.column_refs().into_iter()).find(|c| !output.contains(c))
            {
                self.error(at, unaggregated(&column.name));
                return None;
            }
            projection.push(Item::Compute {
                name: col.name.clone(),
                expr: rebased,
                definition: col.definition,
            });
        }
        if mode == StreamMeasures::Completed {
            let ordinal = columns.settlement.as_ref().unwrap_or(&columns.number);
            let ordinal_idx = groups
                .iter()
                .position(|group| *group == Expr::Column(ordinal.clone()))
                .expect("the group of the stream ordinal");
            projection.push(Item::Compute {
                name: "$stream_ordinal".into(),
                expr: Expr::Column(output[ordinal_idx].clone()),
                definition: None,
            });
        }
        Some(self.projected(
            Rows::new(plan, Vec::new(), Vec::new()),
            projection,
            false,
            false,
            range,
        ))
    }

    /// Plans the measures after an error in the clauses before them, so the model resolves their
    /// names, over the input's columns.
    fn mr_measures_names(&mut self, rows: &Rows, measures: &[ast::Measure], frame: Frame) {
        let copies = (frame.variables.iter())
            .map(|(name, definition)| RangeVar {
                name: name.clone(),
                definition: Some(*definition),
                columns: rows.columns.clone(),
                value: None,
            })
            .collect();
        let failed = Rows::failed(rows.columns.clone(), rows.vars.clone());
        self.match_recognize.push(Frame {
            clause: Clause::Measures,
            name: MEASURES_CLAUSE,
            copies,
            ..frame
        });
        for measure in measures {
            if let Some(expr) = measure.expr() {
                let scope = Scope::of(&failed, MEASURES_CLAUSE).aggregates();
                let errors = self.diagnostics.len();
                self.expr(&expr, scope);
                // The errors of names without a plan would repeat the clause's error.
                self.diagnostics.truncate(errors);
            }
        }
        self.match_recognize.pop();
    }

    /// Whether `planned`, the plan of `expr`, reads only the clause's input, or `false` after an
    /// error for a column of an enclosing query, whose correlation DataFusion can't plan through
    /// the clause's node.
    fn mr_local(&mut self, planned: &Expr, expr: &ast::Expr) -> bool {
        let outer = planned
            .exists(|e| Ok(matches!(e, Expr::OuterReferenceColumn(..))))
            .unwrap_or(false);
        if outer {
            self.error(
                expr.syntax().text_range(),
                "avenger-sql doesn't plan a MATCH_RECOGNIZE that reads a column of an enclosing query",
            );
        }
        !outer
    }

    /// `use_longest_match` of `OPTIONS`, or `false`, with GoogleSQL's errors.
    fn mr_options(&mut self, options: Option<ast::Options>) -> bool {
        let mut longest = None;
        for entry in options.iter().flat_map(|options| options.option_entries()) {
            let Some(name) = entry.name().and_then(|name| name.text()) else {
                continue;
            };
            let at = entry.syntax().text_range();
            if !name.eq_ignore_ascii_case("use_longest_match") {
                self.error(at, format!("Unrecognized MATCH_RECOGNIZE option `{name}`"));
                continue;
            }
            if longest.is_some() {
                self.error(
                    at,
                    "MATCH_RECOGNIZE option `use_longest_match` cannot be specified multiple times",
                );
                continue;
            }
            longest = Some(false);
            let Some(value) = entry.expr() else {
                continue;
            };
            let value_at = value.syntax().text_range();
            let empty = DFSchema::empty();
            let scope = constant_scope(&empty, "MATCH_RECOGNIZE OPTIONS");
            let Some(planned) = self.expr(&value, scope) else {
                continue;
            };
            let ty = self.type_of(&planned, scope);
            if !matches!(ty, Some(DataType::Boolean) | Some(DataType::Null)) {
                let name = ty
                    .map(|ty| crate::types::googlesql_name(&ty))
                    .unwrap_or_default();
                self.error(value_at, format!("MATCH_RECOGNIZE option `use_longest_match` requires a boolean value, but found {name}"));
                continue;
            }
            let literal = match &planned {
                Expr::Cast(cast) => cast.expr.as_ref(),
                other => other,
            };
            match literal {
                Expr::Literal(ScalarValue::Boolean(Some(value)), _) => longest = Some(*value),
                Expr::Literal(_, _) => self.error(value_at, "MATCH_RECOGNIZE option `use_longest_match` cannot be NULL"),
                Expr::Placeholder(_) => self.error(value_at, "avenger-sql takes a BOOL literal as the option `use_longest_match`, not a query parameter"),
                _ => self.error(value_at, "MATCH_RECOGNIZE option `use_longest_match` requires a boolean literal or parameter"),
            }
        }
        longest.unwrap_or(false)
    }

    /// The pattern of `alternation`, whose variables are those of `variables`, marking each that
    /// it uses in `used`, or `None` after an error.
    fn pattern(
        &mut self,
        alternation: &ast::PatternAlternation,
        variables: &[(String, TextRange)],
        used: &mut [bool],
    ) -> Option<Pattern> {
        let mut alternatives = Vec::new();
        let mut current = Pattern::Empty;
        let mut ok = true;
        for element in alternation.syntax().children_with_tokens() {
            match element {
                SyntaxElement::Node(node) => {
                    if let Some(sequence) = ast::PatternSequence::cast(node) {
                        match self.sequence(&sequence, variables, used) {
                            Some(pattern) => current = pattern,
                            None => ok = false,
                        }
                    }
                }
                SyntaxElement::Token(token) => match token.kind() {
                    SyntaxKind::BIT_OR => {
                        alternatives.push(std::mem::replace(&mut current, Pattern::Empty))
                    }
                    // `||` is an empty alternative between two others.
                    SyntaxKind::CONCAT => {
                        alternatives.push(std::mem::replace(&mut current, Pattern::Empty));
                        alternatives.push(Pattern::Empty);
                    }
                    _ => {}
                },
            }
        }
        alternatives.push(current);
        if !ok {
            return None;
        }
        Some(match alternatives.len() {
            1 => alternatives.pop().expect("an alternative"),
            _ => Pattern::Alternation(alternatives),
        })
    }

    fn sequence(
        &mut self,
        sequence: &ast::PatternSequence,
        variables: &[(String, TextRange)],
        used: &mut [bool],
    ) -> Option<Pattern> {
        let mut parts = Vec::new();
        let mut ok = true;
        for term in sequence.pattern_terms() {
            let (pattern, quantifier) = match term {
                ast::PatternTerm::PatternVariable(variable) => {
                    let Some(name_ref) = variable.name_ref() else {
                        ok = false;
                        continue;
                    };
                    let Some(name) = name_ref.text() else {
                        ok = false;
                        continue;
                    };
                    let at = name_ref.syntax().text_range();
                    let Some(index) = variables
                        .iter()
                        .position(|(v, _)| v.eq_ignore_ascii_case(&name))
                    else {
                        self.error(
                            at,
                            format!(
                                "Pattern variable `{name}` is not defined in the DEFINE clause"
                            ),
                        );
                        ok = false;
                        continue;
                    };
                    used[index] = true;
                    let (defined, definition) = &variables[index];
                    self.use_name(
                        at,
                        Definition::RangeVariable {
                            name: defined.clone(),
                            definition: Some(*definition),
                        },
                    );
                    (Some(Pattern::Variable(index)), variable.quantifier())
                }
                ast::PatternTerm::PatternGroup(group) => {
                    let inner = match group.pattern_alternation() {
                        Some(alternation) => self.pattern(&alternation, variables, used),
                        None => Some(Pattern::Empty),
                    };
                    (inner, group.quantifier())
                }
                ast::PatternTerm::PatternAnchor(anchor) => {
                    let anchor = match anchor.caret() {
                        Some(_) => Anchor::Start,
                        None => Anchor::End,
                    };
                    (Some(Pattern::Anchor(anchor)), None)
                }
            };
            let Some(pattern) = pattern else {
                ok = false;
                continue;
            };
            match quantifier {
                Some(quantifier) => match self.quantified(pattern, &quantifier) {
                    Some(pattern) => parts.push(pattern),
                    None => ok = false,
                },
                None => parts.push(pattern),
            }
        }
        if !ok {
            return None;
        }
        Some(match parts.len() {
            0 => Pattern::Empty,
            1 => parts.pop().expect("a part"),
            _ => Pattern::Concat(parts),
        })
    }

    /// `body` with `quantifier`.
    fn quantified(&mut self, body: Pattern, quantifier: &ast::Quantifier) -> Option<Pattern> {
        let at = quantifier.syntax().text_range();
        let tokens: Vec<SyntaxKind> = (quantifier.syntax().children_with_tokens())
            .filter_map(|element| element.into_token())
            .map(|token| token.kind())
            .filter(|kind| *kind != SyntaxKind::WHITESPACE && *kind != SyntaxKind::COMMENT)
            .collect();
        let questions = tokens
            .iter()
            .filter(|kind| **kind == SyntaxKind::POSITIONAL)
            .count();
        let (min, max, reluctant) = match tokens.first() {
            Some(SyntaxKind::POSITIONAL) => (0, Some(1), questions > 1),
            Some(SyntaxKind::STAR) => (0, None, questions > 0),
            Some(SyntaxKind::PLUS) => (1, None, questions > 0),
            Some(SyntaxKind::L_BRACE) => {
                let min = match quantifier.quantifier_min().and_then(|m| m.expr()) {
                    Some(expr) => self.bound(&expr)?,
                    None => 0,
                };
                let max = match (
                    quantifier.comma(),
                    quantifier.quantifier_max().and_then(|m| m.expr()),
                ) {
                    (None, _) => Some(min),
                    (Some(_), Some(expr)) => Some(self.bound(&expr)?),
                    (Some(_), None) => None,
                };
                if max.is_some_and(|max| max < min) {
                    self.error(
                        at,
                        "Quantifier upper bound cannot be smaller than the lower bound",
                    );
                    return None;
                }
                (min, max, questions > 0)
            }
            _ => return None,
        };
        Some(Pattern::Repeat {
            body: Box::new(body),
            min,
            max,
            greedy: !reluctant,
        })
    }

    /// A bound of a quantifier, an `INT64` literal.
    fn bound(&mut self, expr: &ast::Expr) -> Option<u32> {
        let at = expr.syntax().text_range();
        let empty = DFSchema::empty();
        let planned = self.expr(expr, constant_scope(&empty, "MATCH_RECOGNIZE PATTERN"))?;
        match planned {
            Expr::Literal(ScalarValue::Int64(Some(value)), _) if value < 0 => {
                self.error(at, "Negative quantifier bound value is not allowed");
                None
            }
            Expr::Literal(ScalarValue::Int64(Some(value)), _) => match u32::try_from(value) {
                Ok(value) if (value as usize) < node::MAX_INSTRUCTIONS => Some(value),
                _ => {
                    self.error(at, format!("The PATTERN of MATCH_RECOGNIZE compiles to more than {} instructions; write fewer or smaller bounded quantifiers", node::MAX_INSTRUCTIONS));
                    None
                }
            },
            Expr::Placeholder(_) => {
                self.error(at, "avenger-sql takes INT64 literals as the bounds of a quantifier, not query parameters");
                None
            }
            _ => {
                self.error(
                    at,
                    "A quantifier bound must be an INT64 literal or query parameter",
                );
                None
            }
        }
    }

    /// `condition` with each `PREV` and `NEXT` as `LAG` and `LEAD` over `partition` in `order`, or
    /// `None` after GoogleSQL's error for one in another.
    fn navigated(
        &mut self,
        condition: Expr,
        partition: &[Expr],
        order: &[SortExpr],
        at: TextRange,
    ) -> Option<Expr> {
        if let Some(inner) = nested_navigation(&condition) {
            self.error(
                at,
                format!("function {inner} cannot be nested in another PREV() or NEXT() call"),
            );
            return None;
        }
        let transformed = condition.transform_up(|e| {
            for (name, udwf) in [("PREV", lag_udwf()), ("NEXT", lead_udwf())] {
                if let Some(args) = marker_args(&e, name) {
                    let window = super::build::window(
                        WindowFunctionDefinition::WindowUDF(udwf),
                        args.to_vec(),
                        partition.to_vec(),
                        order.to_vec(),
                    );
                    return Ok(Transformed::yes(window));
                }
            }
            Ok(Transformed::no(e))
        });
        match transformed {
            Ok(transformed) => Some(transformed.data),
            Err(error) => {
                self.datafusion_error(at, error);
                None
            }
        }
    }

    /// `expr`, a measure, with each aggregate reading the rows of its range: the rows of one
    /// variable when it reads that variable's columns, and the rows of the match otherwise, or
    /// `None` after GoogleSQL's error for an aggregate of two ranges. The columns of `modifiers`,
    /// the `WHERE` modifiers of the aggregates, choose no range, as in GoogleSQL.
    fn ranged(
        &mut self,
        expr: Expr,
        copies: &[RangeVar],
        variables: &[(String, TextRange)],
        modifiers: &[Expr],
        columns: &MatchColumns,
        at: TextRange,
    ) -> Option<Expr> {
        let classifier = &columns.classifier;
        let range_of = |column: &Column| -> Option<Range> {
            if columns.contains(column) {
                return None;
            }
            match copies
                .iter()
                .position(|var| var.columns.iter().any(|col| col.column == *column))
            {
                Some(index) => Some(Range::Variable(index)),
                None => Some(Range::All),
            }
        };
        let name = |range: Range| match range {
            Range::All => "all input rows".to_string(),
            Range::Variable(index) => format!("pattern variable {}", variables[index].0),
        };
        let mut error = None;
        let transformed = expr.transform_down(|e| {
            let Expr::AggregateFunction(aggregate) = &e else {
                return Ok(Transformed::no(e));
            };
            let mut range: Option<Range> = None;
            let mut parts: Vec<&Expr> = aggregate.params.args.iter().collect();
            parts.extend(aggregate.params.order_by.iter().map(|key| &key.expr));
            if let Some(filter) = &aggregate.params.filter {
                parts.push(filter);
            }
            for part in parts {
                let _ = part.apply(|e| {
                    if modifiers.contains(e) {
                        return Ok(TreeNodeRecursion::Jump);
                    }
                    if let Expr::Column(column) = e {
                        if let Some(found) = range_of(column) {
                            match range {
                                None => range = Some(found),
                                Some(current) if current != found && error.is_none() => {
                                    error = Some(format!(
                                        "Column access ranges over {} in an expression that already ranges over a {}",
                                        name(found),
                                        name(current)
                                    ));
                                }
                                _ => {}
                            }
                        }
                    }
                    Ok(TreeNodeRecursion::Continue)
                });
            }
            let condition = match range {
                Some(Range::Variable(index)) => {
                    Expr::Column(classifier.clone()).eq(string(&variables[index].0))
                }
                _ => Expr::Column(classifier.clone()).is_not_null(),
            };
            let mut aggregate: AggregateFunction = aggregate.clone();
            let filter = match aggregate.params.filter.take() {
                Some(filter) => scoped(*filter, &condition)?.and(condition),
                None => condition,
            };
            aggregate.params.filter = Some(Box::new(filter));
            Ok(Transformed::new(
                Expr::AggregateFunction(aggregate),
                true,
                TreeNodeRecursion::Jump,
            ))
        });
        if let Some(message) = error {
            self.error(at, message);
            return None;
        }
        match transformed {
            Ok(transformed) => Some(transformed.data),
            Err(error) => {
                self.datafusion_error(at, error);
                None
            }
        }
    }
}

/// `filter`, the filter of an aggregate, with the windows of its `HAVING MAX` or `HAVING MIN`
/// over the rows of `condition` only.
fn scoped(filter: Expr, condition: &Expr) -> Result<Expr> {
    filter
        .transform_up(|e| match e {
            Expr::WindowFunction(mut window) => {
                window.params.args = (window.params.args.into_iter())
                    .map(|arg| {
                        Expr::Case(Case::new(
                            None,
                            vec![(Box::new(condition.clone()), Box::new(arg))],
                            None,
                        ))
                    })
                    .collect();
                Ok(Transformed::new(
                    Expr::WindowFunction(window),
                    true,
                    TreeNodeRecursion::Jump,
                ))
            }
            e => Ok(Transformed::no(e)),
        })
        .map(|t| t.data)
}

/// `expr` with `MATCH_NUMBER()`, `MATCH_ROW_NUMBER()` and `CLASSIFIER()` as their columns.
fn of_match(expr: Expr, columns: &MatchColumns) -> Expr {
    expr.transform_up(|e| {
        for (name, column) in [
            ("MATCH_NUMBER", &columns.number),
            ("MATCH_ROW_NUMBER", &columns.position),
            ("CLASSIFIER", &columns.classifier),
        ] {
            if marker_args(&e, name).is_some() {
                return Ok(Transformed::yes(Expr::Column(column.clone())));
            }
        }
        Ok(Transformed::no(e))
    })
    .map(|t| t.data)
    .expect("the columns of a match")
}

/// Returns the inner function name when a `PREV` or `NEXT` call is nested inside another.
fn nested_navigation(condition: &Expr) -> Option<&'static str> {
    let mut nested = None;
    let _ = condition.apply(|e| {
        for outer in ["PREV", "NEXT"] {
            if let Some(args) = marker_args(e, outer) {
                for inner in ["PREV", "NEXT"] {
                    let found = args.iter().any(|arg| {
                        arg.exists(|e| Ok(marker_args(e, inner).is_some()))
                            .unwrap_or(false)
                    });
                    if found {
                        nested = Some(inner);
                    }
                }
            }
        }
        Ok(TreeNodeRecursion::Continue)
    });
    nested
}

/// `base`, or `base` with the first number that makes it a name that `schema` doesn't have.
fn unused_name(schema: &DFSchema, base: &str) -> String {
    unused_name_with_extra(schema, &[], base)
}

/// `base`, or `base` with the first number that makes it a name that neither `schema` nor `extra` has.
fn unused_name_with_extra(
    schema: &DFSchema,
    extra: &[datafusion::arrow::datatypes::Field],
    base: &str,
) -> String {
    let taken = |name: &str| {
        schema.fields().iter().any(|f| f.name() == name) || extra.iter().any(|f| f.name() == name)
    };
    (1..)
        .map(|n| match n {
            1 => base.to_string(),
            n => format!("{base}_{n}"),
        })
        .find(|name| !taken(name))
        .expect("an unused name")
}

/// The scope of a constant of the clause, such as a bound of a quantifier.
fn constant_scope<'s>(empty: &'s DFSchema, clause: &'static str) -> Scope<'s> {
    Scope {
        columns: &[],
        vars: &[],
        schema: Some(empty),
        clause,
        aggregates: false,
        windows: false,
        groups: Some(&[]),
        having_inputs: None,
        marked: false,
        raster_cell: false,
        restyle_allowed: false,
        narrowings: None,
    }
}

/// A schema-only scan with unique physical fields and the original SQL
/// qualifications restored on top. The runtime supplies its batches.
fn stream_table(
    input: &LogicalPlan,
    extra: Vec<datafusion::arrow::datatypes::Field>,
) -> Result<LogicalPlan> {
    use datafusion::{
        arrow::datatypes::Schema,
        datasource::{empty::EmptyTable, provider_as_source},
    };
    use std::sync::Arc;
    let columns = input
        .schema()
        .columns()
        .into_iter()
        .chain(extra.iter().map(|f| Column::from_name(f.name())));
    let fields = input
        .schema()
        .fields()
        .iter()
        .map(|f| f.as_ref().clone())
        .chain(extra.iter().cloned())
        .enumerate()
        .map(|(i, f)| f.with_name(format!("c{i}")))
        .collect::<Vec<_>>();
    let table = Arc::new(EmptyTable::new(Arc::new(Schema::new(fields))));
    let builder = LogicalPlanBuilder::scan("_matched", provider_as_source(table), None)?;
    let projected = columns.enumerate().map(|(i, c)| {
        Expr::Column(Column::new(Some("_matched"), format!("c{i}")))
            .alias_qualified(c.relation, c.name)
    });
    builder.project(projected)?.build()
}
