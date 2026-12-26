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

use avenger_datafusion_recursive::{data_schema, recursive, work_table, Depth};
use avenger_sql_syntax::{
    ast::{self, AstNode},
    SyntaxNode, TextRange,
};
use datafusion::{
    arrow::datatypes::DataType,
    common::{tree_node::TreeNodeRecursion, Column, DFSchema, ScalarValue},
    logical_expr::{lit, Expr, LogicalPlan, LogicalPlanBuilder},
};

use super::{
    build::cast,
    expr::Scope,
    query::alias_name,
    rows::{Col, Item, RangeVar, Rows},
    Pass, WithName,
};
use crate::{
    catalog::same_path,
    library::{form::coercion, Ty},
    project::pipe_with_scopes,
};

/// The name of the column of the depth in the node, which no column of a query has.
const DEPTH: &str = "$depth";

const FORM: &str = "Recursive query does not have the form <non-recursive-term> UNION [ALL|DISTINCT] <recursive-term> or the pipe form <non-recursive-term> |> UNION [ALL|DISTINCT] <recursive-term>";
const AGGREGATE: &str = "A subquery containing a recursive reference must not use DISTINCT, GROUP BY, or any aggregate function";
const ANALYTIC: &str =
    "A subquery containing a recursive reference must not use an analytic function";
const LIMIT: &str = "A query containing a recursive reference must not use a LIMIT clause";
const ORDER_BY: &str =
    "A subquery containing a recursive reference must not contain an ORDER BY clause";
pub(super) const SAMPLE: &str =
    "A subquery containing a recursive reference must not use the TABLESAMPLE operator";
pub(super) const CALL: &str = "A query containing a recursive reference must not be used as an argument to a table-valued function";
pub(super) const LEFT_JOIN: &str =
    "A query containing a recursive reference must not be used as the right operand of a LEFT JOIN";
pub(super) const RIGHT_JOIN: &str =
    "A query containing a recursive reference must not be used as the left operand of a RIGHT JOIN";
pub(super) const FULL_JOIN: &str =
    "A query containing a recursive reference must not be used as an operand of a FULL OUTER JOIN";
pub(super) const EXCEPT: &str =
    "A subquery containing a recursive reference must not be used as the right operand of EXCEPT";
pub(super) const DISTINCT: &str = "A subquery containing a recursive reference must not use INTERSECT, UNION, or EXCEPT with the DISTINCT modifier";

/// The depth of a recursion: the name of its column, where the name is defined, and its bounds.
struct DepthOf {
    name: String,
    definition: TextRange,
    lower: Expr,
    upper: Option<Expr>,
}

/// A recursion whose term the pass plans.
#[derive(Debug, Clone)]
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

/// The term of a recursion: a subpipeline, or a query in parentheses.
enum Term {
    Subpipeline(ast::Subpipeline),
    Query(ast::ParenQuery),
}

/// The parts of a recursive union: of the operator, or of the last `UNION` of a recursive query
/// of a pipe `WITH` or of a view, whose name is the alias.
struct Union {
    /// The range of the operator, where an error of DataFusion goes.
    range: TextRange,
    /// Where an error of the whole recursion goes: `RECURSIVE`, or the name of a recursive query.
    keyword: TextRange,
    /// The `UNION` keyword, where an error of the modifiers goes.
    union: Option<TextRange>,
    mode: Option<ast::SetOpMode>,
    by_name: Option<ast::ByName>,
    corresponding: Option<ast::Corresponding>,
    distinct: bool,
    depth: Option<ast::WithDepth>,
    term: Option<Term>,
    alias: Option<(String, TextRange)>,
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
        let term =
            (op.subpipeline().map(Term::Subpipeline)).or_else(|| op.paren_query().map(Term::Query));
        let union = Union {
            range,
            keyword: (op.recursive_kw()).map_or(range, |keyword| keyword.text_range()),
            union: op.union_kw().map(|keyword| keyword.text_range()),
            mode: op.set_op_mode(),
            by_name: op.by_name(),
            corresponding: op.corresponding(),
            distinct: op.distinct_kw().is_some(),
            depth: op.with_depth(),
            term,
            alias: alias_name(op.alias()),
        };
        self.recursion(rows, union)
    }

    /// The rows of `query`, a query of a pipe `WITH RECURSIVE` or of a recursive view that reads
    /// its own name `path`, defined at `definition`. Its last operator is a `UNION` with one
    /// argument, the term, which reads the name, and the source and the operators before the
    /// `UNION` are the base, which doesn't. Each other form is an error, and gives failed rows.
    pub(super) fn recursive_query(
        &mut self,
        query: &ast::Query,
        path: &[String],
        definition: TextRange,
        depth: Option<ast::WithDepth>,
    ) -> Rows {
        let failed = Rows::failed(Vec::new(), Vec::new());
        // A query in parentheses, alone, has the form of the query inside them.
        let mut query = query.clone();
        while query.pipe_operators().next().is_none() && query.alias().is_none() {
            let Some(inner) = query.paren_query().and_then(|paren| paren.query()) else {
                break;
            };
            query = inner;
        }
        let query = &query;
        let operators: Vec<ast::PipeOperator> = query.pipe_operators().collect();
        let union = match operators.last() {
            Some(ast::PipeOperator::PipeSetOperation(op)) if op.union_kw().is_some() => op,
            _ => {
                self.error(query.syntax().text_range(), FORM);
                return failed;
            }
        };
        let mut terms = union.paren_queries();
        let term = terms.next();
        if let Some(second) = terms.next() {
            self.error(
                second.syntax().text_range(),
                "The final UNION in a recursive query is the recursive term and must have only one query argument",
            );
            return failed;
        }
        let union_range = union.syntax().text_range();
        if let Some(read) = table_reads(self, query.syntax(), path)
            .into_iter()
            .find(|read| read.end() <= union_range.start())
        {
            self.error(
                read,
                "Recursive reference is not allowed in non-recursive UNION term",
            );
            return failed;
        }
        let with_names = self.with_names.len();
        let base = self.query_source(query);
        let base = self.operators(base, operators[..operators.len() - 1].iter().cloned());
        let input = base.clone();
        let union = Union {
            range: union_range,
            keyword: definition,
            union: union.union_kw().map(|keyword| keyword.text_range()),
            mode: union.set_op_mode(),
            by_name: union.by_name(),
            corresponding: union.corresponding(),
            distinct: union.distinct_kw().is_some(),
            depth,
            term: term.map(Term::Query),
            alias: Some((path.join("."), definition)),
        };
        let rows = self.recursion(base, union);
        self.record_operator(union_range, Some(&input), &rows);
        self.with_names.truncate(with_names);
        rows
    }

    /// The rows of the recursion of the base `rows` and the term of `union`.
    fn recursion(&mut self, rows: Rows, union: Union) -> Rows {
        let range = union.range;
        let mut ok = self.recursive_modifiers(&union);
        let depth = match &union.depth {
            Some(clause) => {
                let depth = self.depth(clause, &rows.columns);
                ok &= depth.is_some();
                depth
            }
            None => None,
        };
        let by_name = union.by_name.is_some() || union.corresponding.is_some();
        let alias = union.alias.clone();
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
                origins: col.origins.clone(),
                name: col.name.clone(),
                column: Column::new(Some(work.clone()), field),
                definition: col.definition,
                description: None,
                record: None,
                open_bound: col.open_bound.clone(),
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
        let (term, term_range) = match &union.term {
            Some(Term::Subpipeline(subpipeline)) => {
                let term_range = subpipeline.syntax().text_range();
                let at = (subpipeline.l_paren()).map_or(term_range, |paren| paren.text_range());
                self.recursions.last_mut().expect("the recursion").read = Some(at);
                let with_names = self.with_names.len();
                let rows = named(work_rows, alias.as_ref());
                let term = self.operators(rows, subpipeline.pipe_operators());
                self.with_names.truncate(with_names);
                (term, term_range)
            }
            Some(Term::Query(paren)) => {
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
            None => (Rows::failed(Vec::new(), Vec::new()), range),
        };
        let recursion = self.recursions.pop().expect("the recursion");
        if let (Some(alias), None) = (&recursion.alias, recursion.read) {
            if matches!(union.term, Some(Term::Query(_))) {
                self.error(
                    term_range,
                    format!("Recursive union subquery must contain a reference to the recursive input table {alias}"),
                );
                ok = false;
            }
        }
        let output: Vec<Col> = (base.columns.iter().zip(&fields))
            .map(|(col, field)| Col {
                origins: col.origins.clone(),
                name: col.name.clone(),
                column: Column::from_name(field),
                definition: col.definition,
                description: None,
                record: None,
                open_bound: col.open_bound.clone(),
            })
            .collect();
        let failed = || named(Rows::failed(output.clone(), Vec::new()), alias.as_ref());
        let (Some(base_plan), Some(term_plan), true) = (base_plan, term.plan.clone(), ok) else {
            return failed();
        };
        // DataFusion decorrelates no subquery through the node, so a recursion in an expression
        // subquery reads no column of the query around it.
        if !base_plan.all_out_ref_exprs().is_empty() || !term_plan.all_out_ref_exprs().is_empty() {
            self.error(
                union.keyword,
                "avenger-sql runs no recursive union that reads a column of an enclosing query",
            );
            return failed();
        }
        let Some(order) = self.term_order(&base, &term, &union, term_range) else {
            return failed();
        };
        // The term's columns in the types of the base's, under the names of the work table.
        let scope = Scope::of(&term, "pipe RECURSIVE UNION");
        let mut exprs = Vec::new();
        for (position, (index, field)) in order.iter().zip(&fields).enumerate() {
            let col = &term.columns[*index];
            let want_field = base_plan.schema().field(position);
            let want = want_field.data_type().clone();
            let have = term.ty(col).expect("a column of the plan");
            let what = match by_name {
                true => col.name.clone(),
                false => (position + 1).to_string(),
            };
            let (Some(want_ty), Some(have_ty)) = (Ty::of_field(want_field), term.sql_type(col))
            else {
                self.error(
                    term_range,
                    format!("Column {what} of the recursive term has the type {have}, and of the pipe input table {want}, which avenger-sql doesn't coerce"),
                );
                return failed();
            };
            if union.distinct
                && self
                    .interval_key(&want_ty, union.keyword, "RECURSIVE UNION DISTINCT")
                    .is_none()
            {
                return failed();
            }
            if coercion(&have_ty, false, &want_ty).is_none() {
                if have_ty.generalize() == want_ty.generalize() {
                    self.error(
                        term_range,
                        format!(
                            "Recursive column {what} must keep the INTERVAL family of its seed"
                        ),
                    );
                    return failed();
                }
                self.error(
                    term_range,
                    format!("Cannot coerce type ({have_ty}) of column {what} in the recursive term to type ({want_ty}) of column {what} in pipe input table"),
                );
                return failed();
            }
            // The node takes the layout of the base's column too, such as `Utf8View`.
            let value = (self.conform_to(Expr::Column(col.column.clone()), &want_ty, &want, scope))
                .expect("a typed column");
            exprs.push(value.alias(field));
        }
        let node_depth = (depth.as_ref()).map(|depth| Depth {
            column: DEPTH.to_string(),
            lower: depth.lower.clone(),
            upper: depth.upper.clone(),
        });
        let plan = LogicalPlanBuilder::from(term_plan)
            .project(exprs)
            .and_then(|b| b.build())
            .and_then(|term| recursive(work.table(), base_plan, term, union.distinct, node_depth));
        let plan = match plan {
            Ok(plan) => plan,
            Err(error) => {
                self.datafusion_error(range, error);
                return failed();
            }
        };
        let mut items: Vec<Item> = (output.iter())
            .map(|col| Item::Compute {
                name: col.name.clone(),
                expr: Expr::Column(col.column.clone()),
                definition: col.definition,
            })
            .collect();
        if let Some(depth) = &depth {
            items.push(Item::Compute {
                name: depth.name.clone(),
                expr: Expr::Column(Column::from_name(DEPTH)),
                definition: Some(depth.definition),
            });
        }
        let mut output = output;
        for (col, index) in output.iter_mut().zip(order) {
            col.merge_origins(&term.columns[index]);
        }
        let rows = self.projected(
            Rows::new(plan, output, Vec::new()),
            items,
            false,
            false,
            range,
        );
        let rows = match value && depth.is_none() {
            true => self.value_rows(rows, range),
            false => rows,
        };
        named(rows, alias.as_ref())
    }

    /// The depth of `clause`, whose column comes after `columns`, or `None` with an error.
    fn depth(&mut self, clause: &ast::WithDepth, columns: &[Col]) -> Option<DepthOf> {
        let at = clause.syntax().text_range();
        let (name, definition) = match alias_name(clause.alias()) {
            Some(alias) => alias,
            None => (
                "depth".to_string(),
                (clause.depth_kw()).map_or(at, |keyword| keyword.text_range()),
            ),
        };
        if (columns.iter()).any(|col| col.name.eq_ignore_ascii_case(&name)) {
            self.error(
                at,
                format!("WITH DEPTH modifier depth column is named '{name}' which collides with one of the existing names."),
            );
            return None;
        }
        let (lower, upper) = match (clause.depth_max(), clause.depth_between()) {
            (Some(max), _) => (lit(0i64), self.depth_bound(max.depth_bound())?),
            (_, Some(between)) => {
                let Some(lower) = self.depth_bound(between.lower())? else {
                    self.error(
                        at,
                        "The lower bound of WITH DEPTH is a number, not UNBOUNDED",
                    );
                    return None;
                };
                (lower, self.depth_bound(between.upper())?)
            }
            _ => (lit(0i64), None),
        };
        if let (
            Expr::Literal(ScalarValue::Int64(Some(lower)), _),
            Some(Expr::Literal(ScalarValue::Int64(Some(upper)), _)),
        ) = (&lower, &upper)
        {
            if upper < lower {
                self.error(
                    at,
                    format!("WITH DEPTH expects lower bound ({lower}) no larger than upper bound ({upper})"),
                );
                return None;
            }
        }
        Some(DepthOf {
            name,
            definition,
            lower,
            upper,
        })
    }

    /// The value of a bound of a depth, an `INT64`, or `None` for `UNBOUNDED`, or `None` outside
    /// with an error.
    fn depth_bound(&mut self, bound: Option<ast::DepthBound>) -> Option<Option<Expr>> {
        let bound = bound?;
        let Some(expr) = bound.expr() else {
            return Some(None);
        };
        let at = expr.syntax().text_range();
        let empty = DFSchema::empty();
        let scope = Scope::constant(&empty, "WITH DEPTH");
        let value = self.expr(&expr, scope)?;
        // A query parameter takes its type from its place.
        let value = match value {
            Expr::Placeholder(_) => cast(value, DataType::Int64),
            value => self.value_of_type(value, &DataType::Int64, at, scope)?,
        };
        Some(Some(value))
    }

    /// Whether the modifiers of `union` are those of a recursive union: `BY NAME` without a list,
    /// or `STRICT CORRESPONDING` without one, and no mode. Reports the others.
    fn recursive_modifiers(&mut self, union: &Union) -> bool {
        let mode = union.mode.as_ref();
        let at = (mode.map(|mode| mode.syntax().text_range())).or(union.union);
        let message = match (&union.by_name, &union.corresponding) {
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
        self.error(at.unwrap_or(union.range), message);
        false
    }

    /// The index of the term's column at each column of the base: by position, or by name, when
    /// the term has the names of the base. `None` with an error.
    fn term_order(
        &mut self,
        base: &Rows,
        term: &Rows,
        union: &Union,
        term_range: TextRange,
    ) -> Option<Vec<usize>> {
        let by_name = union.by_name.is_some() || union.corresponding.is_some();
        let text = match union.distinct {
            true => "UNION DISTINCT",
            false => "UNION ALL",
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
        let at = union.union.unwrap_or(term_range);
        let lower = |rows: &Rows| -> Vec<String> {
            (rows.columns.iter())
                .map(|col| col.name.to_ascii_lowercase())
                .collect()
        };
        let (base_names, term_names) = (lower(base), lower(term));
        for (rows, names, what) in [
            (base, &base_names, "pipe input table"),
            (term, &term_names, "pipe recursive term"),
        ] {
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
        let (mut want, mut found) = (base_names.clone(), term_names.clone());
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
        Some(
            (base_names.iter())
                .map(|name| {
                    (term_names.iter())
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
                // The leaf of a pipe `CASE` whose input holds the reference.
                let leaf = (self.if_references.iter().rev())
                    .find(|(leaf, _)| scan.table_name.table() == leaf);
                if let Some((_, read)) = leaf {
                    found = Some(*read);
                    return Ok(TreeNodeRecursion::Stop);
                }
            }
            Ok(TreeNodeRecursion::Continue)
        });
        found
    }

    /// The rows after the rule of the term of `operator`, whose input holds the reference at
    /// `at`, over its rows `rows`: an error where the operator aggregates, sorts, limits, or
    /// samples the reference, or calls a window function or a table function on it.
    pub(super) fn term_rule(
        &mut self,
        at: TextRange,
        operator: &ast::PipeOperator,
        rows: Rows,
    ) -> Rows {
        let message = match operator {
            ast::PipeOperator::PipeIf(_) => return rows,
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

/// The ranges of the paths of the tables that `node` reads in `FROM` and joins as `path`, without
/// the reads of a name of a pipe `WITH` inside `node` that hides `path`, as in GoogleSQL. The
/// alias of a recursive union hides no name here, as GoogleSQL takes a read of a name in the term
/// of a query of that name as a read of the query.
pub(super) fn table_reads(pass: &Pass, node: &SyntaxNode, path: &[String]) -> Vec<TextRange> {
    let hidden: Vec<TextRange> = (pipe_with_scopes(node).into_iter())
        .filter(|(names, _)| same_path(names, path))
        .map(|(_, scope)| scope)
        .collect();
    node.descendants()
        .filter_map(|n| {
            let read = if let Some(source) = ast::TableSource::cast(n.clone()) {
                source.path()?
            } else if let Some(arg) = ast::TableArg::cast(n.clone()) {
                arg.path()?
            } else {
                ast::NamedTableArg::cast(n)?.path()?
            };
            if !pass.selected(node, read.syntax()) {
                return None;
            }
            same_path(&read.names()?, path).then(|| read.range())
        })
        .filter(|read| !hidden.iter().any(|scope| scope.contains_range(*read)))
        .collect()
}

/// The names of the columns of the work table, by place: `$r1`, `$r2` and so on, which no column
/// of a query has, so the node's columns, which have no qualifier, never share the name of a
/// column with one.
fn field_names(columns: &[Col]) -> Vec<String> {
    (1..=columns.len()).map(|n| format!("$r{n}")).collect()
}
