//! The `RECURSIVE UNION` pipe operator: the rows of its input, and the rows of its term, which
//! runs again on the rows of its last run until it gives none.
//!
//! The term is a subpipeline, whose operators run on the rows of the last run, or a query in
//! parentheses with an alias, which reads those rows by the alias as a table name. Its rows are a
//! scan of the work table of the recursion, which avenger-datafusion-recursive's executor binds
//! to the rows of each run. After the operator, the rows have the names of the input, and the
//! alias is their range variable.
//!
//! GoogleSQL limits what the term does with the rows of the last run, the reference: a term reads
//! it once, outside an expression subquery, and an operator over it doesn't aggregate, sort, limit,
//! or sample it. Each rule is an error at the reference, where GoogleSQL reports it, and the rows
//! of the operator fail, so a term gets one error of the rules.

use avenger_datafusion_recursive::{data_schema, recursive, work_table};
use avenger_sql_syntax::{
    ast::{self, AstNode},
    SyntaxNode, TextRange,
};
use datafusion::{
    common::{tree_node::TreeNodeRecursion, Column},
    logical_expr::{Expr, ExprSchemable, LogicalPlan, LogicalPlanBuilder},
};

use super::{
    build::cast,
    expr::Scope,
    query::alias_name,
    rows::{Col, Item, RangeVar, Rows},
    Pass, WithName,
};
use crate::library::{form::coercion, Ty};

/// The error of `WITH DEPTH`, which the syntax reads and the analysis does not run yet.
pub(super) const DEPTH_NOT_YET: &str = "avenger-sql runs no WITH DEPTH yet";

const AGGREGATE: &str = "A subquery containing a recursive reference must not use DISTINCT, GROUP BY, or any aggregate function";
const ANALYTIC: &str =
    "A subquery containing a recursive reference must not use an analytic function";
const LIMIT: &str = "A query containing a recursive reference must not use a LIMIT clause";
const ORDER_BY: &str =
    "A subquery containing a recursive reference must not contain an ORDER BY clause";
const SAMPLE: &str =
    "A subquery containing a recursive reference must not use the TABLESAMPLE operator";
const CALL: &str = "A query containing a recursive reference must not be used as an argument to a table-valued function";
pub(super) const LEFT_JOIN: &str =
    "A query containing a recursive reference must not be used as the right operand of a LEFT JOIN";
pub(super) const RIGHT_JOIN: &str =
    "A query containing a recursive reference must not be used as the left operand of a RIGHT JOIN";
pub(super) const FULL_JOIN: &str =
    "A query containing a recursive reference must not be used as an operand of a FULL OUTER JOIN";
pub(super) const EXCEPT: &str =
    "A subquery containing a recursive reference must not be used as the right operand of EXCEPT";
pub(super) const DISTINCT: &str = "A subquery containing a recursive reference must not use INTERSECT, UNION, or EXCEPT with the DISTINCT modifier";

/// A recursion whose term the pass plans.
#[derive(Debug)]
pub(super) struct Recursion {
    /// The alias of the operator.
    alias: Option<String>,
    /// The name of the work table, which no other table of the analysis has.
    work: String,
    /// Where the term reads the rows of the last run: the alias in a query, or the opening
    /// parenthesis of a subpipeline.
    read: Option<TextRange>,
    /// The depth of the expression subqueries around the operator.
    subqueries: usize,
}

impl Pass<'_> {
    pub(super) fn recursive_union(
        &mut self,
        rows: Rows,
        op: &ast::PipeRecursiveUnion,
        range: TextRange,
    ) -> Rows {
        // The validation reports `RECURSIVE INTERSECT` and `RECURSIVE EXCEPT`.
        if op.intersect_kw().is_some() || op.except_kw().is_some() {
            return rows.fail();
        }
        let mut ok = true;
        if let Some(depth) = op.with_depth() {
            self.error(depth.syntax().text_range(), DEPTH_NOT_YET);
            ok = false;
        }
        ok &= self.recursive_modifiers(op);
        let by_name = op.by_name().is_some() || op.corresponding().is_some();
        let alias = alias_name(op.alias());
        let base = rows.unordered();
        let fields = field_names(&base.columns);
        let work = self.qualifiers.fresh("recursion");
        let base_plan = base.plan.clone().and_then(|plan| {
            let exprs = (base.columns.iter().zip(&fields))
                .map(|(col, field)| Expr::Column(col.column.clone()).alias(field));
            match LogicalPlanBuilder::from(plan)
                .project(exprs)
                .and_then(|b| b.build())
            {
                Ok(plan) => Some(plan),
                Err(error) => {
                    self.datafusion_error(range, error);
                    None
                }
            }
        });
        let columns: Vec<Col> = (base.columns.iter().zip(&fields))
            .map(|(col, field)| Col {
                name: col.name.clone(),
                column: Column::new(Some(work.clone()), field),
                definition: col.definition,
            })
            .collect();
        let scan = (base_plan.as_ref()).map(|plan| work_table(work.table(), data_schema(plan)));
        let work_rows = match scan {
            Some(Ok(scan)) => Rows::new(scan, columns.clone(), Vec::new()),
            Some(Err(error)) => {
                self.datafusion_error(range, error);
                Rows::failed(columns.clone(), Vec::new())
            }
            None => Rows::failed(columns.clone(), Vec::new()),
        };
        let value = base.value_var().is_some();
        let work_rows = match value {
            true => self.value_rows(work_rows, range),
            false => work_rows,
        };
        self.recursions.push(Recursion {
            alias: alias.as_ref().map(|(name, _)| name.clone()),
            work: work.table().to_string(),
            read: None,
            subqueries: self.subqueries,
        });
        let (term, term_range) = match (op.subpipeline(), op.paren_query()) {
            (Some(subpipeline), _) => {
                let term_range = subpipeline.syntax().text_range();
                let at = (subpipeline.l_paren()).map_or(term_range, |paren| paren.text_range());
                self.recursions.last_mut().expect("the recursion").read = Some(at);
                let with_names = self.with_names.len();
                let rows = named(work_rows, alias.as_ref());
                let term = self.operators(rows, subpipeline.pipe_operators());
                self.with_names.truncate(with_names);
                (term, term_range)
            }
            (None, Some(paren)) => {
                let term_range = paren.syntax().text_range();
                let with_names = self.with_names.len();
                match &alias {
                    Some((name, definition)) => self.with_names.push(WithName {
                        name: name.clone(),
                        definition: *definition,
                        rows: work_rows,
                        recursion: Some(self.recursions.len() - 1),
                    }),
                    None => {
                        self.error(
                            TextRange::empty(term_range.end()),
                            "The subquery input of RECURSIVE UNION must have an alias",
                        );
                        ok = false;
                    }
                }
                let term = match paren.query() {
                    Some(query) => self.query(&query),
                    None => Rows::failed(Vec::new(), Vec::new()),
                };
                self.with_names.truncate(with_names);
                (term, term_range)
            }
            _ => (Rows::failed(Vec::new(), Vec::new()), range),
        };
        let recursion = self.recursions.pop().expect("the recursion");
        if let (Some(alias), None) = (&recursion.alias, recursion.read) {
            if op.paren_query().is_some() {
                self.error(
                    term_range,
                    format!("Recursive union subquery must contain a reference to the recursive input table {alias}"),
                );
                ok = false;
            }
        }
        let output: Vec<Col> = (base.columns.iter().zip(&fields))
            .map(|(col, field)| Col {
                name: col.name.clone(),
                column: Column::from_name(field),
                definition: col.definition,
            })
            .collect();
        let failed = || named(Rows::failed(output.clone(), Vec::new()), alias.as_ref());
        let (Some(base_plan), Some(term_plan), true) = (base_plan, term.plan.clone(), ok) else {
            return failed();
        };
        // DataFusion decorrelates no subquery through the node, so a recursion in an expression
        // subquery reads no column of the query around it.
        if !base_plan.all_out_ref_exprs().is_empty() || !term_plan.all_out_ref_exprs().is_empty() {
            let at = (op.recursive_kw()).map_or(range, |keyword| keyword.text_range());
            self.error(
                at,
                "avenger-sql runs no recursive union that reads a column of an enclosing query",
            );
            return failed();
        }
        let Some(order) = self.term_order(&base, &term, by_name, op, term_range) else {
            return failed();
        };
        // The term's columns in the types of the base's, under the names of the work table.
        let scope = Scope::of(&term, "pipe RECURSIVE UNION");
        let mut exprs = Vec::new();
        for (position, (index, field)) in order.iter().zip(&fields).enumerate() {
            let col = &term.columns[*index];
            let want = base_plan.schema().field(position).data_type().clone();
            let have = term.ty(col).expect("a column of the plan");
            let what = match by_name {
                true => col.name.clone(),
                false => (position + 1).to_string(),
            };
            let (Some(want_ty), Some(have_ty)) = (Ty::of_arrow(&want), Ty::of_arrow(&have)) else {
                self.error(
                    term_range,
                    format!("Column {what} of the recursive term has the type {have}, and of the pipe input table {want}, which avenger-sql doesn't coerce"),
                );
                return failed();
            };
            if coercion(&have_ty, false, &want_ty).is_none() {
                self.error(
                    term_range,
                    format!("Cannot coerce type ({have_ty}) of column {what} in the recursive term to type ({want_ty}) of column {what} in pipe input table"),
                );
                return failed();
            }
            let value = (self.coerce_to(Expr::Column(col.column.clone()), &want_ty, scope))
                .expect("a typed column");
            // The node takes the layout of the base's column too, such as `Utf8View`.
            let value = match term.schema().and_then(|schema| value.get_type(schema).ok()) {
                Some(ty) if ty == want => value,
                _ => cast(value, want),
            };
            exprs.push(value.alias(field));
        }
        let distinct = op.distinct_kw().is_some();
        let plan = LogicalPlanBuilder::from(term_plan)
            .project(exprs)
            .and_then(|b| b.build())
            .and_then(|term| recursive(work.table(), base_plan, term, distinct, None));
        let plan = match plan {
            Ok(plan) => plan,
            Err(error) => {
                self.datafusion_error(range, error);
                return failed();
            }
        };
        let items = (output.iter())
            .map(|col| Item::Compute {
                name: col.name.clone(),
                expr: Expr::Column(col.column.clone()),
                definition: col.definition,
            })
            .collect();
        let rows = self.projected(
            Rows::new(plan, Vec::new(), Vec::new()),
            items,
            false,
            false,
            range,
        );
        let rows = match value {
            true => self.value_rows(rows, range),
            false => rows,
        };
        named(rows, alias.as_ref())
    }

    /// Whether the modifiers of `op` are those of a recursive union: `BY NAME` without a list,
    /// or `STRICT CORRESPONDING` without one, and no mode. Reports the others.
    fn recursive_modifiers(&mut self, op: &ast::PipeRecursiveUnion) -> bool {
        let mode = op.set_op_mode();
        let at = (mode.as_ref().map(|mode| mode.syntax().text_range()))
            .or_else(|| op.union_kw().map(|keyword| keyword.text_range()));
        let message = match (op.by_name(), op.corresponding()) {
            (_, Some(corresponding))
                if corresponding.strict_kw().is_none()
                    || corresponding.name_list().is_some()
                    || mode.is_some() =>
            {
                "Only STRICT CORRESPONDING is supported in recursive queries"
            }
            (Some(by_name), _) if by_name.name_list().is_some() || mode.is_some() => {
                "Only BY NAME is supported in recursive queries"
            }
            // The validation reports a mode without `BY NAME` or `CORRESPONDING`.
            (None, None) if mode.is_some() => return false,
            _ => return true,
        };
        self.error(at.unwrap_or_else(|| op.syntax().text_range()), message);
        false
    }

    /// The index of the term's column at each column of the base: by position, or by name, when
    /// the term has the names of the base. `None` with an error.
    fn term_order(
        &mut self,
        base: &Rows,
        term: &Rows,
        by_name: bool,
        op: &ast::PipeRecursiveUnion,
        term_range: TextRange,
    ) -> Option<Vec<usize>> {
        let text = match op.distinct_kw() {
            Some(_) => "UNION DISTINCT",
            None => "UNION ALL",
        };
        if !by_name {
            if term.columns.len() != base.columns.len() {
                let count = |n: usize| match n {
                    1 => "1 column".to_string(),
                    n => format!("{n} columns"),
                };
                self.error(
                    term_range,
                    format!(
                        "Queries in {text} have mismatched column count; pipe input table has {}, pipe recursive term has {}",
                        count(base.columns.len()),
                        count(term.columns.len())
                    ),
                );
                return None;
            }
            return Some((0..base.columns.len()).collect());
        }
        let at = (op.union_kw().map(|keyword| keyword.text_range())).unwrap_or(term_range);
        let lower = |rows: &Rows| -> Vec<String> {
            (rows.columns.iter())
                .map(|col| col.name.to_ascii_lowercase())
                .collect()
        };
        for (rows, what) in [(base, "pipe input table"), (term, "pipe recursive term")] {
            let names = lower(rows);
            if let Some(index) =
                (0..names.len()).find(|&index| names[..index].contains(&names[index]))
            {
                self.error(
                    at,
                    format!(
                        "Duplicate columns found when using BY NAME in set operations: {} in {what}",
                        rows.columns[index].name
                    ),
                );
                return None;
            }
        }
        let (mut want, mut found) = (lower(base), lower(term));
        want.sort();
        found.sort();
        if want != found {
            let shown = |rows: &Rows| -> String {
                let names: Vec<&str> = rows.columns.iter().map(|col| col.name.as_str()).collect();
                format!("[{}]", names.join(", "))
            };
            self.error(
                at,
                format!(
                    "BY NAME requires all input queries to have identical column names, but pipe input table has {} and pipe recursive term has {}",
                    shown(base),
                    shown(term)
                ),
            );
            return None;
        }
        let names = lower(term);
        Some(
            (lower(base).iter())
                .map(|name| {
                    names
                        .iter()
                        .position(|n| n == name)
                        .expect("a name of the term")
                })
                .collect(),
        )
    }

    /// `rows`, whose one column is a value, as a value table, as the input of a recursive union
    /// is one.
    fn value_rows(&mut self, rows: Rows, range: TextRange) -> Rows {
        if rows.columns.len() != 1 {
            return rows;
        }
        let (mut rows, fields) = self.with_value_fields(rows, range);
        rows.vars = vec![RangeVar {
            name: String::new(),
            definition: None,
            columns: fields,
            value: Some(rows.columns[0].column.clone()),
        }];
        rows
    }

    /// A read of the alias of the recursion at `index` at `range`, as a table name in its term.
    /// Reports a second read and a read in an expression subquery, and gives whether the read
    /// stands.
    pub(super) fn read_recursion(&mut self, index: usize, range: TextRange) -> bool {
        let subqueries = self.subqueries;
        let recursion = &mut self.recursions[index];
        let message = match (recursion.read, subqueries > recursion.subqueries) {
            (Some(_), _) => format!(
                "Multiple recursive references to table '{}' are not allowed",
                recursion.alias.as_deref().unwrap_or_default()
            ),
            (None, true) => {
                recursion.read = Some(range);
                "A recursive reference from inside an expression subquery is not allowed"
                    .to_string()
            }
            (None, false) => {
                recursion.read = Some(range);
                return true;
            }
        };
        self.error(range, message);
        false
    }

    /// Where the term reads the rows of the last run of a recursion whose term the pass plans,
    /// when `rows` hold them: the reference of the rules of the term.
    pub(super) fn reference(&self, rows: &Rows) -> Option<TextRange> {
        if self.recursions.is_empty() {
            return None;
        }
        let plan = rows.plan.as_ref()?;
        let mut found = None;
        let _ = plan.apply_with_subqueries(|node| {
            if let LogicalPlan::TableScan(scan) = node {
                let recursion = (self.recursions.iter().rev())
                    .find(|recursion| scan.table_name.table() == recursion.work);
                if let Some(recursion) = recursion {
                    found = recursion.read;
                    return Ok(TreeNodeRecursion::Stop);
                }
            }
            Ok(TreeNodeRecursion::Continue)
        });
        found
    }

    /// The rows after the rule of the term of `operator` over `rows`, which reports where the
    /// rows hold the reference and the operator aggregates, sorts, limits, or samples them, or
    /// calls a window function or a table function on them.
    pub(super) fn term_rule(
        &mut self,
        input: &Rows,
        operator: &ast::PipeOperator,
        rows: Rows,
    ) -> Rows {
        let Some(at) = self.reference(input) else {
            return rows;
        };
        let message = match operator {
            ast::PipeOperator::PipeAggregate(_) | ast::PipeOperator::PipeDistinct(_) => AGGREGATE,
            ast::PipeOperator::PipeSelect(op) if op.distinct_kw().is_some() => AGGREGATE,
            ast::PipeOperator::PipeLimit(_) => LIMIT,
            ast::PipeOperator::PipeOrderBy(_) => ORDER_BY,
            ast::PipeOperator::PipeSample(_) => SAMPLE,
            ast::PipeOperator::PipeCall(_) => CALL,
            _ if analytic(operator.syntax()) => ANALYTIC,
            _ => return rows,
        };
        self.error(at, message);
        rows.fail()
    }

    /// The rows of a sample of the source `input`, after the rule of the term.
    pub(super) fn sample_rule(&mut self, input: &Rows, rows: Rows) -> Rows {
        match self.reference(input) {
            Some(at) => {
                self.error(at, SAMPLE);
                rows.fail()
            }
            None => rows,
        }
    }
}

/// Whether `node` calls a window function outside the queries that it holds.
fn analytic(node: &SyntaxNode) -> bool {
    node.descendants()
        .filter(|over| ast::OverClause::can_cast(over.kind()))
        .any(|over| {
            over.ancestors().take_while(|a| a != node).all(|a| {
                !ast::ParenQuery::can_cast(a.kind()) && !ast::Subpipeline::can_cast(a.kind())
            })
        })
}

/// `rows` with the range variable of `alias`: the alias of a value table names its value, and
/// rows without an alias keep the value of a value table only.
fn named(mut rows: Rows, alias: Option<&(String, TextRange)>) -> Rows {
    let value = rows.value_var().cloned();
    rows.vars = match (alias, value) {
        (Some((name, definition)), Some(var)) => {
            rows.columns[0].name = name.clone();
            vec![RangeVar {
                name: name.clone(),
                definition: Some(*definition),
                ..var
            }]
        }
        (None, Some(var)) => vec![var],
        (Some((name, definition)), None) => vec![RangeVar {
            name: name.clone(),
            definition: Some(*definition),
            columns: rows.columns.clone(),
            value: None,
        }],
        (None, None) => Vec::new(),
    };
    rows
}

/// The names of the columns of the work table, by place: `$r1`, `$r2` and so on, which no column
/// of a query has, so the node's columns, which have no qualifier, never share the name of a
/// column with one.
fn field_names(columns: &[Col]) -> Vec<String> {
    (1..=columns.len()).map(|n| format!("$r{n}")).collect()
}
