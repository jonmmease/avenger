//! Queries: the sources of a `FROM` clause, and the pipe operators, each a step over the rows of
//! the operators before it.

use std::{collections::HashSet, sync::Arc};

use avenger_sql_syntax::{
    ast::{self, AstNode, LiteralKind},
    TextRange,
};
use datafusion::{
    arrow::datatypes::DataType,
    common::{
        tree_node::{Transformed, TreeNode},
        Column, DFSchema, ExprSchema, JoinType, NullEquality, Result, ScalarValue,
    },
    datasource::provider_as_source,
    functions::{
        core::expr_fn::{get_field, named_struct},
        string::expr_fn::lower,
    },
    functions_aggregate::count::count_all,
    logical_expr::{
        lit,
        utils::{find_aggregate_exprs, find_window_exprs, grouping_set_to_exprlist},
        Aggregate, Expr, ExprSchemable, GroupingSet, LogicalPlan, LogicalPlanBuilder, SortExpr,
    },
};

use super::{
    build::{cast, int},
    expr::{direction, inferred_name, Scope, AGGREGATE_ITEMS},
    group_rows,
    lifting::{self, Lifting},
    model::{Definition, PlaceKind},
    narrow, print, recursive,
    rows::{self, plan_name, Col, Item, RangeVar, Rows},
    Pass,
};
use avenger_datafusion_shared::shared;

use crate::{
    catalog::{
        column_options, same_path, ColumnOptions, InformationSchema, Reference, Table,
        INFORMATION_SCHEMA,
    },
    library::{
        form::supertype,
        search::{closest_name, did_you_mean},
        Ty,
    },
};

/// A kind of join.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Inner,
    Left,
    Right,
    Full,
    Cross,
}

impl Kind {
    fn join_type(self) -> JoinType {
        match self {
            Kind::Inner | Kind::Cross => JoinType::Inner,
            Kind::Left => JoinType::Left,
            Kind::Right => JoinType::Right,
            Kind::Full => JoinType::Full,
        }
    }
}

/// The name and the range of an alias, when it has a name.
pub(super) fn alias_name(alias: Option<ast::Alias>) -> Option<(String, TextRange)> {
    let name = alias?.name()?;
    Some((name.text()?, name.syntax().text_range()))
}

/// The name of an item with the alias `alias` of the expression `expr`, and the range of the text
/// that defines it: the alias, or the expression without one.
fn output_name(alias: Option<ast::Alias>, expr: Option<&ast::Expr>) -> (String, Option<TextRange>) {
    match alias_name(alias) {
        Some((name, range)) => (name, Some(range)),
        None => (
            expr.map(inferred_name).unwrap_or_default(),
            expr.map(|expr| expr.syntax().text_range()),
        ),
    }
}

/// The sort of an item's suffix, `ASC` or `DESC` with `NULLS FIRST` or `NULLS LAST`, or `ASC` for
/// a group item of `GROUP AND ORDER BY` without one.
fn suffix(suffix: Option<ast::OrderSuffix>, ascending: bool) -> Option<(bool, bool)> {
    let Some(suffix) = suffix else {
        return ascending.then_some((true, true));
    };
    let asc = suffix.desc_kw().is_none();
    let given =
        suffix.asc_kw().is_some() || suffix.desc_kw().is_some() || suffix.nulls_kw().is_some();
    if !given && !ascending {
        return None;
    }
    let nulls_first = match (suffix.first_kw(), suffix.last_kw()) {
        (Some(_), _) => true,
        (_, Some(_)) => false,
        _ => asc,
    };
    Some((asc, nulls_first))
}

/// A placeholder of an item whose expression failed, which keeps its name for the model.
fn unknown() -> Expr {
    Expr::Literal(ScalarValue::Null, None)
}

impl Pass<'_> {
    /// The rows of `query`, before its result's sort.
    pub(super) fn query(&mut self, query: &ast::Query) -> Rows {
        self.query_with_narrowing(query).0
    }

    /// The rows of `query` together with the active pipe narrowings at its exit.
    pub(super) fn query_with_narrowing(
        &mut self,
        query: &ast::Query,
    ) -> (Rows, narrow::Narrowings) {
        // The names of the pipe `WITH`s of the query are in scope until its end.
        let with_names = self.with_names.len();
        self.narrowing_stack.push(narrow::Narrowings::default());
        let rows = self.query_rows(query);
        let narrowings = self.narrowing_stack.pop().unwrap_or_default();
        self.with_names.truncate(with_names);
        (rows, narrowings)
    }

    /// The rows of `query` with any surviving pipe narrowings materialized at a relation boundary.
    pub(super) fn query_materialized(&mut self, query: &ast::Query, range: TextRange) -> Rows {
        let (rows, narrowings) = self.query_with_narrowing(query);
        self.materialize_narrowed_columns(rows, &narrowings, range)
    }

    fn query_rows(&mut self, query: &ast::Query) -> Rows {
        let rows = self.query_source(query);
        self.operators(rows, query.pipe_operators())
    }

    /// The rows of the `FROM` clause or the query in parentheses that `query` starts with.
    pub(super) fn query_source(&mut self, query: &ast::Query) -> Rows {
        match (query.from_clause(), query.paren_query()) {
            (Some(from), _) => {
                let rows = self.source_of(from.source());
                self.record_operator(from.syntax().text_range(), None, &rows);
                rows
            }
            (None, Some(paren)) => {
                let rows = self.subquery(&paren, query.alias(), true);
                self.record_operator(paren.syntax().text_range(), None, &rows);
                rows
            }
            (None, None)
                if matches!(
                    query.pipe_operators().next(),
                    Some(ast::PipeOperator::PipeSelect(_))
                ) =>
            {
                self.one_row()
            }
            _ => Rows::failed(Vec::new(), Vec::new()),
        }
    }

    /// The rows of `rows` after the pipe operators `operators`.
    pub(super) fn operators(
        &mut self,
        mut rows: Rows,
        operators: impl Iterator<Item = ast::PipeOperator>,
    ) -> Rows {
        for operator in operators {
            let input = rows.clone();
            rows = self.pipe(rows, &operator);
            self.record_operator(operator.syntax().text_range(), Some(&input), &rows);
            if let Some(narrow) = self.narrowing_stack.last_mut() {
                if !narrow.is_empty() {
                    shadow_pipe_operator_narrowings(narrow, &operator, &input, &rows);
                }
            }
        }
        rows
    }

    /// The rows of `rows` after the pipe operator `operator`, and the rule of the term of a
    /// recursion when the rows hold its reference.
    fn pipe(&mut self, rows: Rows, operator: &ast::PipeOperator) -> Rows {
        let reference = self.reference(&rows);
        let output = self.pipe_operator(rows, operator);
        match reference {
            Some(at) => self.term_rule(at, operator, output),
            None => output,
        }
    }

    fn pipe_operator(&mut self, rows: Rows, operator: &ast::PipeOperator) -> Rows {
        let range = operator.syntax().text_range();
        match operator {
            ast::PipeOperator::PipeWhere(op) => self.pipe_where(rows, op),
            ast::PipeOperator::PipeSelect(op) => {
                let rows = self.select(rows, op.select_entries(), op.window_clause(), false, range);
                let rows = match op.distinct_kw() {
                    Some(_) => self.distinct(rows, range),
                    None => rows,
                };
                match op.select_as() {
                    Some(select_as) => self.value_table(rows, &select_as, range),
                    None => rows,
                }
            }
            ast::PipeOperator::PipeExtend(op) => {
                self.select(rows, op.select_entries(), op.window_clause(), true, range)
            }
            ast::PipeOperator::PipeSet(op) => self.set(rows, op, range),
            ast::PipeOperator::PipeDrop(op) => self.drop(rows, op),
            ast::PipeOperator::PipeRename(op) => self.rename(rows, op, range),
            ast::PipeOperator::PipeAs(op) => {
                let Some((name, definition)) = op
                    .name()
                    .and_then(|name| Some((name.text()?, name.syntax().text_range())))
                else {
                    return rows;
                };
                // The alias of a value table names its value, as a `FROM` alias does, and the
                // value's fields stay names.
                let (columns, value) = match rows.value_var() {
                    Some(var) => (var.columns.clone(), var.value.clone()),
                    None => (rows.columns.clone(), None),
                };
                let mut rows = rows;
                if value.is_some() {
                    rows.columns[0].name = name.clone();
                }
                Rows {
                    vars: vec![RangeVar {
                        name,
                        definition: Some(definition),
                        columns,
                        value,
                    }],
                    ..rows
                }
            }
            ast::PipeOperator::PipeAggregate(op) => self.aggregate(rows, op, range),
            ast::PipeOperator::PipeDistinct(_) => self.distinct(rows, range),
            ast::PipeOperator::PipeOrderBy(op) => self.order_by(rows, op, range),
            ast::PipeOperator::PipeLimit(op) => self.limit(rows, op, range),
            ast::PipeOperator::PipeJoin(op) => {
                self.join_source(rows, op.source(), op.join_op(), op.join_condition(), range)
            }
            ast::PipeOperator::PipeWith(op) => self.pipe_with(rows, op),
            ast::PipeOperator::PipeSetOperation(op) => self.set_operation(rows, op, range),
            ast::PipeOperator::PipeSample(op) => match op.sample_clause() {
                Some(clause) => self.sample(rows, &clause, range),
                None => rows.fail(),
            },
            ast::PipeOperator::PipeMatchRecognize(op) => match op.match_recognize_clause() {
                Some(clause) => self.match_recognize(rows, &clause, range),
                None => rows.fail(),
            },
            ast::PipeOperator::PipePivot(op) => match op.pivot_clause() {
                Some(clause) => self.pivot(rows, &clause, range),
                None => rows.fail(),
            },
            ast::PipeOperator::PipeUnpivot(op) => match op.unpivot_clause() {
                Some(clause) => self.unpivot(rows, &clause, range),
                None => rows.fail(),
            },
            ast::PipeOperator::PipeCall(op) => self.pipe_call(rows, op, range),
            ast::PipeOperator::PipeRecursiveUnion(op) => self.recursive_union(rows, op, range),
            ast::PipeOperator::PipeCase(op) => self.pipe_case(rows, op, range),
            ast::PipeOperator::PipeMatch(op) => self.pipe_match(rows, op, range),
            ast::PipeOperator::PipeIf(op) => self.pipe_if(rows, op, range),
        }
    }

    /// The rows of `rows` as a value table, by `AS STRUCT`, whose value is the struct of the
    /// columns, or `AS VALUE`, whose value is its one column. The fields of a struct value
    /// resolve as names, as those of an `UNNEST` of structs do.
    fn value_table(&mut self, rows: Rows, select_as: &ast::SelectAs, range: TextRange) -> Rows {
        let at = select_as.syntax().text_range();
        if rows.plan.is_none() {
            return rows;
        }
        if rows.columns.iter().any(Col::selector_only) {
            self.error(
                at,
                "Select input fields with local aliases before building a value table",
            );
            return rows.fail();
        }
        let columns = rows.columns.clone();
        let (value, fields) = match select_as.struct_kw() {
            Some(_) => {
                let args = (columns.iter().enumerate())
                    .flat_map(|(index, col)| {
                        let name = match col.name.is_empty() {
                            true => format!("_field_{}", index + 1),
                            false => col.name.clone(),
                        };
                        [
                            Expr::Literal(ScalarValue::Utf8(Some(name)), None),
                            Expr::Column(col.column.clone()),
                        ]
                    })
                    .collect();
                let value = named_struct(args);
                (value, columns.clone())
            }
            None => {
                let [column] = columns.as_slice() else {
                    self.error(at, "SELECT AS VALUE query must have exactly one column");
                    return rows.fail();
                };
                (Expr::Column(column.column.clone()), Vec::new())
            }
        };
        let mut items = vec![Item::Compute {
            name: String::new(),
            expr: value,
            definition: Some(at),
        }];
        items.extend(fields.iter().cloned().map(Item::Carry));
        let mut table = self.projected(rows, items, false, true, range);
        if table.plan.is_none() {
            return table;
        }
        let mut values = table.columns.split_off(1);
        // A value of a struct type that `AS VALUE` gives has its fields as names too.
        if fields.is_empty() {
            (table, values) = self.with_value_fields(table, range);
        }
        let value = table.columns[0].clone();
        table.vars = vec![RangeVar {
            name: String::new(),
            definition: Some(at),
            columns: values,
            value: Some(value.column),
        }];
        table
    }

    /// `rows`, whose first column is a value, with a hidden column for each field of the value
    /// when it is a struct, and those columns.
    pub(super) fn with_value_fields(&mut self, rows: Rows, range: TextRange) -> (Rows, Vec<Col>) {
        let value = rows.columns[0].clone();
        let fields = match rows
            .schema()
            .map(|schema| Expr::Column(value.column.clone()).get_type(schema))
        {
            Some(Ok(datafusion::arrow::datatypes::DataType::Struct(fields))) => fields,
            _ => return (rows, Vec::new()),
        };
        let mut items: Vec<Item> = vec![Item::Carry(value.clone())];
        for field in fields.iter() {
            items.push(Item::Compute {
                name: field.name().clone(),
                expr: get_field(Expr::Column(value.column.clone()), field.name().as_str()),
                definition: value.definition,
            });
        }
        let mut projected = self.projected(rows, items, false, true, range);
        let fields = projected.columns.split_off(1);
        (projected, fields)
    }

    /// The rows of a projection, or after DataFusion's error, the columns of `items` without a
    /// plan.
    pub(super) fn projected(
        &mut self,
        rows: Rows,
        items: Vec<Item>,
        vars: bool,
        order: bool,
        range: TextRange,
    ) -> Rows {
        let columns = items.iter().map(Item::col).collect();
        let fallback = match vars {
            true => rows.vars.clone(),
            false => Vec::new(),
        };
        match rows::project(&mut self.qualifiers, rows, items, vars, order) {
            Ok(rows) => rows,
            Err(error) => {
                self.datafusion_error(range, error);
                Rows::failed(columns, fallback)
            }
        }
    }

    /// The rows of a plan that DataFusion built, or after its error, `fallback`.
    pub(super) fn built(&mut self, result: Result<Rows>, range: TextRange, fallback: Rows) -> Rows {
        match result {
            Ok(rows) => rows,
            Err(error) => {
                self.datafusion_error(range, error);
                fallback
            }
        }
    }

    // --- Sources ---

    /// The rows of `source`, which the tree lacks after a syntax error.
    fn source_of(&mut self, source: Option<ast::Source>) -> Rows {
        match source {
            Some(source) => self.source(&source),
            None => Rows::failed(Vec::new(), Vec::new()),
        }
    }

    pub(super) fn source(&mut self, source: &ast::Source) -> Rows {
        let range = source.syntax().text_range();
        match source {
            ast::Source::TableSource(table) => self.table(table),
            ast::Source::SubquerySource(subquery) => {
                if subquery.lateral_kw().is_some() {
                    self.error(
                        range,
                        "LATERAL can only be used on the right side of a join",
                    );
                }
                match subquery.paren_query() {
                    Some(paren) => self.subquery(&paren, subquery.alias(), false),
                    None => Rows::failed(Vec::new(), Vec::new()),
                }
            }
            ast::Source::ParenJoin(paren) => self.source_of(paren.source()),
            ast::Source::Join(join) => {
                let left = self.source_of(join.lhs());
                self.join_source(
                    left,
                    join.rhs(),
                    join.join_op(),
                    join.join_condition(),
                    range,
                )
            }
            ast::Source::MatchRecognizeSource(source) => {
                let inner = source.source();
                let rows = match &inner {
                    Some(inner) => self.source(inner),
                    None => Rows::failed(Vec::new(), Vec::new()),
                };
                let message = match &inner {
                    Some(ast::Source::UnnestSource(_)) => {
                        Some("MATCH_RECOGNIZE is not allowed with array scans")
                    }
                    Some(
                        ast::Source::MatchRecognizeSource(_)
                        | ast::Source::PivotSource(_)
                        | ast::Source::UnpivotSource(_)
                        | ast::Source::SampleSource(_),
                    ) => Some("Unsupported combination of table operators. The only allowed combination is PIVOT/UNPIVOT followed by TABLESAMPLE."),
                    _ => None,
                };
                if let Some(message) = message {
                    self.error(range, message);
                    return rows.fail();
                }
                match source.match_recognize_clause() {
                    Some(clause) => self.match_recognize(rows, &clause, range),
                    None => rows.fail(),
                }
            }
            ast::Source::PivotSource(source) => {
                let rows = self.source_of(source.source());
                match source.pivot_clause() {
                    Some(clause) => self.pivot(rows, &clause, range),
                    None => rows.fail(),
                }
            }
            ast::Source::UnpivotSource(source) => {
                let rows = self.source_of(source.source());
                match source.unpivot_clause() {
                    Some(clause) => self.unpivot(rows, &clause, range),
                    None => rows.fail(),
                }
            }
            ast::Source::SampleSource(source) => {
                let rows = self.source_of(source.source());
                let reference = self.reference(&rows);
                let sampled = match source.sample_clause() {
                    Some(clause) => self.sample(rows, &clause, range),
                    None => rows.fail(),
                };
                // The rule of the term of a recursion: a sample doesn't take its reference.
                match reference {
                    Some(at) => {
                        self.error(at, recursive::SAMPLE);
                        sampled.fail()
                    }
                    None => sampled,
                }
            }
            ast::Source::UnnestSource(unnest) => {
                let one = self.one_row();
                self.unnest_onto(one, unnest, false, range)
            }
            ast::Source::TvfSource(source) => self.table_function(source),
            ast::Source::GroupRowsSource(source) => self.group_rows_source(source),
        }
    }

    /// Resolve the common WITH scope of a FROM source and a TABLE argument.
    pub(super) fn with_table(
        &mut self,
        names: &[String],
        path_range: TextRange,
        name: String,
        definition: TextRange,
    ) -> Option<Rows> {
        // A name of a pipe `WITH` is one name, and the name of a recursive view, in its own
        // query, is the path of the view.
        let found = (self.with_names.iter().rev())
            .find(|with| match names {
                [single] => with.name.eq_ignore_ascii_case(single),
                _ => with.recursion.is_some() && with.name.eq_ignore_ascii_case(&names.join(".")),
            })
            .cloned();
        if let Some(with) = found {
            self.use_name(
                path_range,
                Definition::Query {
                    name: with.name.clone(),
                    definition: Some(with.definition),
                },
            );
            let read = match with.recursion {
                Some(index) => self.read_recursion(index, path_range),
                None => true,
            };
            let rows = self.close(with.rows, Some((name, definition)), false, path_range);
            return Some(match read {
                true => rows,
                false => rows.fail(),
            });
        }
        None
    }

    /// A table of the catalog, with the range variable of its alias or its name.
    fn table(&mut self, source: &ast::TableSource) -> Rows {
        let Some(path) = source.path() else {
            return Rows::failed(Vec::new(), Vec::new());
        };
        let path_range = path.syntax().text_range();
        let Some(names) = path.names() else {
            return Rows::failed(Vec::new(), Vec::new());
        };
        if source.lateral_kw().is_some() {
            self.error(
                path_range,
                "LATERAL takes a query in parentheses or a table function call",
            );
        }
        if let Some(offset) = source.with_offset() {
            self.error(
                offset.syntax().text_range(),
                "WITH OFFSET can only be used with array scans",
            );
        }
        let (name, definition) = alias_name(source.alias())
            .unwrap_or_else(|| (names.last().cloned().unwrap_or_default(), path_range));
        if let Some(rows) = self.with_table(&names, path_range, name.clone(), definition) {
            return rows;
        }
        // The rows of a table with a schedule as the latest tick began, whose name stands
        // after `avenger.previous`.
        let table_range = match path.name_refs().nth(2) {
            Some(first) => TextRange::new(first.syntax().text_range().start(), path_range.end()),
            None => path_range,
        };
        if let Some(rows) =
            self.previous_table(&names, path_range, table_range, name.clone(), definition)
        {
            return rows;
        }
        if let Some(table) = self.temp_table(&names, path_range) {
            return self.close(table.rows, Some((name, definition)), false, path_range);
        }
        if names.len() == 1
            && (self.in_stream_param(&names[0]).is_some()
                || self.out_stream_param(&names[0]).is_some())
            || self
                .read_table(&names.join("."))
                .and_then(|n| self.stream_named(&n))
                .is_some()
        {
            self.error(
                path_range,
                format!(
                    "Stream `{}` cannot be scanned directly here. Use FROM STREAM_NEW({}) in SET, CREATE TABLE, or INSERT INTO (or materialize it in a CREATE TABLE for views and queries).",
                    names.join("."),
                    names.join(".")
                ),
            );
            return Rows::failed(vec![], vec![]);
        }
        self.stored_table(&names, path_range, name, definition)
    }

    /// The rows of a read of `avenger.previous.table` at `path_range`, with the range variable
    /// `name`: the rows that the temporary table `table` with a schedule held when the latest
    /// tick began, by its stand-in, wherever the read stands. `table_range` is the range of
    /// the table's name in the path. `None` for another path.
    pub(super) fn previous_table(
        &mut self,
        names: &[String],
        path_range: TextRange,
        table_range: TextRange,
        name: String,
        definition: TextRange,
    ) -> Option<Rows> {
        if names.len() < 3 || !same_path(&names[..2], &super::PREVIOUS.map(String::from)) {
            return None;
        }
        let wanted = self.scheduled_name(&names[2..].join("."));
        let found = (self.scheduled.iter())
            .find(|table| table.name.eq_ignore_ascii_case(&wanted))
            .cloned();
        let Some(table) = found else {
            let is_view = self.view_names.contains(&wanted.to_ascii_lowercase());
            let unscheduled =
                (self.temp_tables.iter()).any(|table| table.name.eq_ignore_ascii_case(&wanted));
            let message = if is_view {
                format!(
                    "Views do not materialize snapshots, so `avenger.previous.{wanted}` is not available. Use `CREATE TABLE {wanted} (...) AS (...)` instead."
                )
            } else if unscheduled {
                format!(
                    "`{wanted}` needs a column list for its previous rows. Declare the columns before AS."
                )
            } else {
                format!(
                    "No typed temporary table has the name `{wanted}`. Declare it with CREATE TABLE {wanted} (x INT64) AS (...)."
                )
            };
            self.error(path_range, message);
            return Some(Rows::failed(Vec::new(), Vec::new()));
        };
        self.use_name(
            table_range,
            Definition::Query {
                name: table.name.clone(),
                definition: Some(table.definition),
            },
        );
        if !table.typed {
            return Some(Rows::failed(Vec::new(), Vec::new()));
        }
        Some(self.scan_rows(table.previous, &table.options, name, definition, path_range))
    }

    /// The rows of the stored table at `names`, with the range variable `name`: a table that an
    /// earlier statement of a data script defines, a table of the catalog, or the built-in table
    /// [`super::ONE_ROW`], which none of them names. A table that a later statement of a data
    /// script defines, or another table that the catalog doesn't hold, is an error. A path of
    /// three names whose first name is the project's catalog names the table of its other two
    /// names, and a path of three names with another first name in a project is an error.
    pub(super) fn stored_table(
        &mut self,
        names: &[String],
        path_range: TextRange,
        name: String,
        definition: TextRange,
    ) -> Rows {
        if !self.module_context.is_empty()
            && same_path(names, &super::EVENTS.map(String::from))
            && self.relations.iter().any(|r| r.visiting)
        {
            self.error(
                path_range,
                "A module table or view cannot depend on runtime events",
            );
            return Rows::failed(vec![], vec![]);
        }
        if let Some(rows) = self.read_relation(names, path_range, name.clone(), definition) {
            return rows;
        }
        if let [.., schema, _] = names {
            if schema.eq_ignore_ascii_case(INFORMATION_SCHEMA) {
                return self.information_schema(names, path_range, name, definition);
            }
        }
        if same_path(names, &super::EVENTS.map(String::from)) {
            let mut diagnostic=super::Diagnostic::new(path_range,
                "avenger.events is a stream. Use FROM STREAM_NEW(avenger.events) in a variable SET, typed CREATE TABLE, or INSERT INTO, or start a CREATE STREAM with FROM avenger.events.");
            diagnostic.code = Some(super::DiagnosticCode::Events("raw-stream"));
            self.diagnostics.push(diagnostic);
            return Rows::failed(vec![], vec![]);
        }
        if matches!(names, [schema, table] if schema.eq_ignore_ascii_case("avenger")
            && table.eq_ignore_ascii_case("new_events"))
        {
            self.error(
                path_range,
                "Use FROM STREAM_NEW(avenger.events) to read new input rows.",
            );
            return Rows::failed(vec![], vec![]);
        }
        // A table with a schedule that no temporary table of the statements above names: the
        // read stands in the query of the table, or above its statement.
        let wanted = self.scheduled_name(&names.join("."));
        let scheduled = (self.scheduled.iter())
            .find(|table| table.name.eq_ignore_ascii_case(&wanted))
            .cloned();
        if let Some(table) = scheduled {
            let here = self.statement;
            // An option of the schedule of the table reads the rows that the table holds:
            // after a run of the statement, those of that run.
            if table.statement == here && self.option && table.typed {
                self.use_name(
                    path_range,
                    Definition::Query {
                        name: table.name.clone(),
                        definition: Some(table.definition),
                    },
                );
                return self.scan_rows(table.now, &table.options, name, definition, path_range);
            }
            let message = match table.statement.cmp(&here) {
                // The statement of the table has an error already.
                std::cmp::Ordering::Less => None,
                std::cmp::Ordering::Equal => Some(format!(
                    "`{0}` is the table of this statement, which has a schedule: its query \
                     reads the rows that the table held when the latest tick began, as \
                     `avenger.previous.{0}`",
                    table.name
                )),
                std::cmp::Ordering::Greater => Some(format!(
                    "`{0}` is a table with a schedule whose statement is below this read: \
                     read the rows that it held when the latest tick began, as \
                     `avenger.previous.{0}`, or move the read below the statement",
                    table.name
                )),
            };
            if !table.typed {
                return Rows::failed(Vec::new(), Vec::new());
            }
            if let Some(message) = message {
                self.error(path_range, message);
            }
            let rows = self.scan_rows(table.now, &table.options, name, definition, path_range);
            return Rows::failed(rows.columns, rows.vars);
        }
        let defined = (self.data_tables.iter_mut().rev())
            .find(|table| same_path(&table.names, names))
            .map(|table| {
                table.read = true;
                table.clone()
            });
        if let Some(defined) = defined {
            let Some(table) = defined.table else {
                // The statement that defines it has an error already, and its syntax gives its
                // columns.
                let qualifier = self.qualifiers.fresh(&name);
                let columns: Vec<Col> = (defined.columns.iter())
                    .map(|column| {
                        let options = column_options(&defined.options, column);
                        Col {
                            origins: Vec::new(),
                            name: column.clone(),
                            column: Column::new(Some(qualifier.clone()), column),
                            definition: Some(path_range),
                            description: described(options),
                            record: self.column_record(options, path_range),
                            open_bound: None,
                        }
                    })
                    .collect();
                let vars = vec![RangeVar {
                    name,
                    definition: Some(definition),
                    columns: columns.clone(),
                    value: None,
                }];
                return Rows::failed(columns, vars);
            };
            let options = defined.options;
            return self.scan_table(table, &options, path_range, name, definition);
        }
        if (self.later_tables.iter()).any(|later| same_path(later, names)) {
            self.error(
                path_range,
                format!(
                    "Table {} is defined by a later statement of this script, and a statement reads only the tables of the statements before it",
                    names.join(".")
                ),
            );
            return Rows::failed(Vec::new(), Vec::new());
        }
        self.reads.push(Reference {
            names: names.to_vec(),
            range: path_range,
        });
        match self.catalog.table(names) {
            Some(table) => {
                let options = (self.catalog.definition(names))
                    .map(|definition| definition.columns)
                    .unwrap_or_default();
                self.scan_table(table, &options, path_range, name, definition)
            }
            // The built-in table of one row and no columns, which every other table of its
            // name comes before.
            None if matches!(names, [single] if single.eq_ignore_ascii_case(super::ONE_ROW)) => {
                self.use_name(
                    path_range,
                    Definition::Table {
                        names: vec![super::ONE_ROW.to_string()],
                    },
                );
                let one = self.one_row();
                self.close(one, Some((name, definition)), false, path_range)
            }
            None => {
                self.error(path_range, format!("Table not found: {}", names.join(".")));
                Rows::failed(Vec::new(), Vec::new())
            }
        }
    }

    /// Raw producer input and unread readers share the event schema and instance bindings.
    pub(super) fn events_table(
        &mut self,
        path_range: TextRange,
        name: String,
        definition: TextRange,
        unread: bool,
    ) -> Rows {
        if self.tooltip_ctx.is_some() {
            self.error(
                path_range,
                "A tooltip content expression cannot read `avenger.events`",
            );
        }
        use avenger_chart::events;
        let provider = Arc::new(datafusion::datasource::empty::EmptyTable::new(
            avenger_streaming::EventQueue::numbered_schema(&events::schema())
                .expect("raw input has no seq field"),
        ));
        let provider: Arc<dyn datafusion::catalog::TableProvider> = if unread {
            Arc::new(super::NewEvents::new(provider))
        } else {
            provider
        };
        self.use_name(
            path_range,
            Definition::Table {
                names: super::EVENTS.map(String::from).to_vec(),
            },
        );
        let qualifier = self.qualifiers.fresh(&name);
        let col = |column: &str| Col {
            origins: Vec::new(),
            name: column.to_string(),
            column: Column::new(Some(qualifier.clone()), column),
            definition: Some(path_range),
            description: None,
            record: None,
            open_bound: None,
        };
        let field = |name: &str| Expr::Column(Column::new(Some(qualifier.clone()), name));
        let scoped_text = |col: &str, focused: bool| {
            let expr = if !self.instances.is_empty() {
                self.event_name(field(col), &qualifier, focused)
            } else {
                field(col)
            };
            datafusion::logical_expr::cast(expr, DataType::Utf8View)
        };
        let mark_id = scoped_text(events::MARK_ID, false);
        let focused = scoped_text(events::FOCUSED, true);
        let event_expr = super::events::event_union_expr(&qualifier, mark_id, focused);
        let mut columns: Vec<Col> = vec![
            col(avenger_streaming::SEQ),
            col(events::TS),
            col(events::CONSUMED),
            col(events::POPUP_SESSION),
            col("event"),
        ];
        let mut exprs: Vec<Expr> = vec![
            field(avenger_streaming::SEQ),
            field(events::TS),
            field(events::CONSUMED),
            datafusion::logical_expr::cast(field(events::POPUP_SESSION), DataType::Utf8View)
                .alias_qualified(Some(qualifier.clone()), events::POPUP_SESSION),
            event_expr.alias_qualified(Some(qualifier.clone()), "event"),
        ];
        // Match the declaring scope before projecting its local ids. The
        // script and other components continue to receive the real raw input.
        let owner = self.instance.map_or("", |i| self.instances[i].id.as_str());
        let actions = field(events::ACTION_OWNER);
        let own = self.local_event(
            &qualifier,
            events::PANEL,
            actions.clone().eq(lit(owner.to_owned())),
        );
        let delivery = actions.is_null().or(own);
        let rows_of = [
            Some(delivery),
            self.instance_key_rows(&qualifier),
            Some(self.tool_input_rows(&qualifier)),
        ]
        .into_iter()
        .flatten()
        .reduce(Expr::and);
        // The fields of the marks that the statement names, as casts of the text of the log.
        for (column, value) in self.struct_columns(&qualifier) {
            columns.push(col(column.name()));
            exprs.push(value.alias_qualified(Some(qualifier.clone()), column.name()));
        }
        let plan = LogicalPlanBuilder::scan(qualifier.clone(), provider_as_source(provider), None)
            .and_then(|builder| match rows_of {
                Some(predicate) => builder.filter(predicate),
                None => Ok(builder),
            })
            .and_then(|builder| builder.project(exprs))
            .and_then(|builder| builder.build());
        let plan = match plan {
            Ok(plan) => plan,
            Err(error) => {
                self.datafusion_error(path_range, error);
                return Rows::failed(Vec::new(), Vec::new());
            }
        };
        let vars = vec![RangeVar {
            name,
            definition: Some(definition),
            columns: columns.clone(),
            value: None,
        }];
        Rows::new(plan, columns, vars)
    }
    /// Recipients travel with the input. An event log can cross several
    /// resizes before a stream reads it. A cancellation caused by hiding one
    /// tool ends only that tool's gesture, even for raw empty-space listeners.
    fn tool_input_rows(&self, qualifier: &datafusion::common::TableReference) -> Expr {
        use avenger_chart::events;
        use datafusion::functions_nested::expr_fn::array_position;
        let log = |name: &str| Expr::Column(Column::new(Some(qualifier.clone()), name));
        let target = log(events::CANCEL_TOOL);
        let Some(instance) = self
            .instance
            .map(|i| &self.instances[i])
            .filter(|i| i.definition.as_ref().is_some_and(|d| d.is_tool()))
        else {
            return target.is_null();
        };
        let key = self.tool_key(&instance.id);
        let recipients = log(events::TOOL_RECIPIENTS);
        let allowed =
            recipients
                .clone()
                .is_null()
                .or(array_position(recipients, key.clone(), lit(1_i64)).is_not_null());
        target.clone().is_null().and(allowed).or(target.eq(key))
    }

    /// Route on the qualified occurrence before projecting names into the reader's scope.
    fn instance_key_rows(&self, qualifier: &datafusion::common::TableReference) -> Option<Expr> {
        use avenger_chart::events::{self, types};
        let instance = &self.instances[self.instance?];
        let log = |name: &str| Expr::Column(Column::new(Some(qualifier.clone()), name));
        let of = |names: &[&str], negated: bool| {
            let names = names.iter().map(|name| lit(*name)).collect();
            log(events::TYPE).in_list(names, negated)
        };
        let others = of(&super::component::KEYBOARD_TYPES, true);
        let focusable = instance
            .definition
            .as_ref()
            .is_some_and(|component| component.focus != avenger_chart::proto::Focus::None);
        if !focusable {
            return Some(others);
        }
        let id = lit(instance.id.clone());
        let keys = of(&[types::KEY_PRESS, types::KEY_RELEASE], false)
            .and(log(events::CANCELED_KEY).is_false())
            .and(log(events::FOCUSED).eq(id.clone()));
        let focus = of(&[types::FOCUS, types::BLUR], false).and(log(events::MARK_ID).eq(id));
        Some(
            others
                .or(self.local_event(qualifier, events::FOCUS_PANEL, keys))
                .or(self.local_event(qualifier, events::PANEL, focus)),
        )
    }

    /// The script sees the public root. A body sees itself as '.', an immediate
    /// part by its local name, and its own marks and widgets by their declared IDs.
    fn event_name(
        &self,
        logged: Expr,
        qualifier: &datafusion::common::TableReference,
        focused: bool,
    ) -> Expr {
        use avenger_chart::events::{self, types};
        use datafusion::functions::expr_fn::{starts_with, substr};
        let panel = if focused {
            events::FOCUS_PANEL
        } else {
            events::PANEL
        };
        let inside = |id: &str| starts_with(logged.clone(), lit(format!("{id}.")));
        let matches = |id: &str| logged.clone().eq(lit(id.to_owned())).or(inside(id));
        let Some(instance) = self.instance else {
            let mut roots = self.instances.iter().filter(|part| part.parent.is_none());
            let Some(first) = roots.next() else {
                return logged;
            };
            let mut case =
                datafusion::logical_expr::when(matches(&first.id), lit(first.id.clone()));
            for root in roots {
                case.when(matches(&root.id), lit(root.id.clone()));
            }
            return case
                .otherwise(logged.clone())
                .expect("event names are strings");
        };
        let id = &self.instances[instance].id;
        let local = |expr| self.local_event(qualifier, panel, expr);
        let mut own = logged.clone().eq(lit(id.clone()));
        if !focused {
            let ty = Expr::Column(Column::new(Some(qualifier.clone()), events::TYPE));
            own = own.and(ty.in_list(vec![lit(types::FOCUS), lit(types::BLUR)], false));
        }
        let mut case = datafusion::logical_expr::when(local(own), lit("."));
        for part in self.instances.iter().filter(|p| p.parent == Some(instance)) {
            case.when(local(matches(&part.id)), lit(part.local.clone()));
        }
        let start = lit(id.chars().count() as i64 + 2);
        case.when(local(inside(id)), substr(logged, start));
        case.end().expect("event names are strings")
    }

    /// The rows of the table of `INFORMATION_SCHEMA` at `names`, a path whose name before the
    /// last is the schema's, with the range variable `name`: of the whole project for
    /// `INFORMATION_SCHEMA.X`, and of one schema for `schema.INFORMATION_SCHEMA.X`, each with
    /// the project's catalog `catalog` first or not. Only a catalog of `avenger query` holds the
    /// tables, and every other script reads none.
    fn information_schema(
        &mut self,
        names: &[String],

        path_range: TextRange,
        name: String,
        definition: TextRange,
    ) -> Rows {
        let scope = match names {
            [_, _] => Some(None),
            [module @ .., _, _] => Some(Some(module.join("."))),
            _ => None,
        };
        let InformationSchema { tables, schemas } = self.catalog.information_schema();
        let path = names.join(".");
        if tables.is_empty() {
            self.report(
                path_range,
                format!("{path} is a table of the definitions of the project, which only a query of `avenger query` reads"),
            )
            .help(format!(
                "Run `avenger query \"FROM {path}\"` to read it. A chart script, a module, a cell, and `avenger query -f` read the project's tables, and not its definitions"
            ));
            return Rows::failed(Vec::new(), Vec::new());
        }
        let view = &names[names.len() - 1];
        let views: Vec<String> = (tables.iter())
            .filter_map(|table| table.names.last().cloned())
            .collect();
        let table = (tables.into_iter()).find(|table| {
            table
                .names
                .last()
                .is_some_and(|last| last.eq_ignore_ascii_case(view))
        });
        let (Some(scope), Some(table)) = (scope, table) else {
            self.report(path_range, format!("Table not found: {path}"))
                .help(format!(
                    "The tables of INFORMATION_SCHEMA are {}, at INFORMATION_SCHEMA.TABLE for the whole project, or at module.INFORMATION_SCHEMA.TABLE for one module",
                    views.join(", ")
                ));
            return Rows::failed(Vec::new(), Vec::new());
        };
        // A schema of the project's rows, or a module: no other schema has rows.
        if let Some(scope) = &scope {
            if !schemas
                .iter()
                .any(|schema| schema.eq_ignore_ascii_case(scope))
            {
                let closest = closest_name(scope, schemas.iter().map(String::as_str));
                let message = format!("Module not found: {scope}");
                self.report(path_range, did_you_mean(message, closest))
                    .help(format!(
                        "The qualifier of INFORMATION_SCHEMA must name a module, and INFORMATION_SCHEMA.{view} reads the whole project"
                    ));
                return Rows::failed(Vec::new(), Vec::new());
            }
        }
        let rows = self.scan_table(table, &[], path_range, name, definition);
        // The first column is always the module name. Its value must match the
        // scope's, without regard to case.
        let (Some(scope), Some(column)) = (scope, rows.columns.first()) else {
            return rows;
        };
        let predicate = lower(Expr::Column(column.column.clone())).eq(lit(scope.to_lowercase()));
        match rows::filter(rows, predicate) {
            Ok(rows) => rows,
            Err(error) => {
                self.datafusion_error(path_range, error);
                Rows::failed(Vec::new(), Vec::new())
            }
        }
    }

    /// The rows of a scan of `table`, read at `path_range`, with the range variable `name`, whose
    /// columns have the options `options`.
    pub(super) fn scan_table(
        &mut self,
        table: Table,
        options: &[ColumnOptions],
        path_range: TextRange,
        name: String,
        definition: TextRange,
    ) -> Rows {
        self.use_name(
            path_range,
            Definition::Table {
                names: table.names.clone(),
            },
        );
        self.scan_rows(table.provider, options, name, definition, path_range)
    }

    /// The rows of a scan of the table `provider`, read at `path_range`, with the range
    /// variable `name`, whose columns have the options `options`: their descriptions, and the
    /// records of their titles and the options of their channels.
    pub(super) fn scan_rows(
        &mut self,
        provider: std::sync::Arc<dyn datafusion::catalog::TableProvider>,
        options: &[ColumnOptions],
        name: String,
        definition: TextRange,
        path_range: TextRange,
    ) -> Rows {
        let schema = provider.schema();
        // The graph codec reads a dotted qualifier as a schema and table.
        // Keep the qualified instance name on the provider and range variable
        // but use a single identifier for the internal scan.
        let qualifier = self
            .qualifiers
            .fresh(if name.contains('.') { "_" } else { &name });
        let plan = LogicalPlanBuilder::scan(qualifier.clone(), provider_as_source(provider), None)
            .and_then(|builder| {
                use crate::library::{interval, structure};
                if !schema
                    .fields()
                    .iter()
                    .any(|f| interval::canonical(f.data_type()).is_some())
                {
                    return Ok(builder);
                }
                builder.project(schema.fields().iter().map(|field| {
                    let col = Expr::Column(Column::new(Some(qualifier.clone()), field.name()));
                    match interval::canonical(field.data_type()) {
                        Some(ty) => structure::positional(col, ty)
                            .alias_qualified(Some(qualifier.clone()), field.name()),
                        None => col,
                    }
                }))
            })
            .and_then(|builder| builder.build());
        let plan = match plan {
            Ok(plan) => plan,
            Err(error) => {
                self.datafusion_error(path_range, error);
                return Rows::failed(Vec::new(), Vec::new());
            }
        };
        let columns: Vec<Col> = (schema.fields().iter())
            .map(|field| {
                let options = column_options(options, field.name());
                Col {
                    origins: Vec::new(),
                    name: field.name().clone(),
                    column: Column::new(Some(qualifier.clone()), field.name()),
                    definition: Some(path_range),
                    description: described(options),
                    record: self.column_record(options, path_range),
                    open_bound: None,
                }
            })
            .collect();
        let vars = vec![RangeVar {
            name,
            definition: Some(definition),
            columns: columns.clone(),
            value: None,
        }];
        Rows::new(plan, columns, vars)
    }

    /// The rows of a query in parentheses, as a source with the range variable of its alias. The
    /// rows keep their order when `ordered` holds, for a query that starts with one.
    fn subquery(
        &mut self,
        paren: &ast::ParenQuery,
        alias: Option<ast::Alias>,
        ordered: bool,
    ) -> Rows {
        let range = paren.syntax().text_range();
        let inner = match paren.query() {
            Some(query) => self.query_materialized(&query, range),
            None => Rows::failed(Vec::new(), Vec::new()),
        };
        self.close(inner, alias_name(alias), ordered, range)
    }

    /// Project any surviving output column that still carries a compile-time narrowing overlay
    /// onto its narrowed physical type at a relation boundary (`CREATE STREAM`, CTE, or subquery).
    pub(super) fn materialize_narrowed_columns(
        &mut self,
        rows: Rows,
        narrowings: &narrow::Narrowings,
        range: TextRange,
    ) -> Rows {
        if narrowings.is_empty() {
            return rows;
        }
        let Some(plan) = rows.plan.clone() else {
            return rows;
        };
        let schema = plan.schema().clone();
        let mut to_narrow: std::collections::HashMap<Column, narrow::Narrowing> =
            std::collections::HashMap::new();
        for col in &rows.columns {
            let mut found = None;
            let unique_name = !col.name.is_empty()
                && rows
                    .columns
                    .iter()
                    .filter(|c| c.name.eq_ignore_ascii_case(&col.name))
                    .count()
                    == 1;
            if unique_name {
                let path = narrow::NarrowPath {
                    root: col.name.to_ascii_lowercase(),
                    fields: Vec::new(),
                };
                found = narrowings.get(&path);
            }
            if found.is_none() && !col.name.is_empty() {
                for var in &rows.vars {
                    if var.value.is_some() || var.name.is_empty() {
                        continue;
                    }
                    if var.columns.iter().any(|c| c.column == col.column) {
                        let path = narrow::NarrowPath {
                            root: var.name.to_ascii_lowercase(),
                            fields: vec![col.name.to_ascii_lowercase()],
                        };
                        if let Some(n) = narrowings.get(&path) {
                            found = Some(n);
                            break;
                        }
                    }
                }
            }
            if let Some(n) = found.filter(|n| {
                schema
                    .field_from_column(&col.column)
                    .ok()
                    .and_then(|f| crate::library::Ty::of_field(f))
                    .is_some_and(|ty| {
                        crate::library::form::same_type(&ty, &n.origin_ty)
                            && !crate::library::form::same_type(&ty, &n.narrowed_ty)
                    })
            }) {
                to_narrow.insert(col.column.clone(), n.clone());
            }
        }
        if to_narrow.is_empty() {
            return rows;
        }
        // Project every schema column so hidden ORDER BY sort keys, `rows.hidden`, and
        // `value_var` columns stay intact.
        let exprs: Vec<Expr> = plan
            .schema()
            .columns()
            .into_iter()
            .map(|col| {
                let base = Expr::Column(col.clone());
                match to_narrow.get(&col) {
                    Some(n) => narrow::apply_narrowing(base, n, false)
                        .alias_qualified(col.relation.clone(), &col.name),
                    None => base,
                }
            })
            .collect();
        match LogicalPlanBuilder::from(plan)
            .project(exprs)
            .and_then(|b| b.build())
        {
            Ok(plan) => Rows {
                plan: Some(plan),
                ..rows
            },
            Err(error) => {
                self.datafusion_error(range, error);
                rows.fail()
            }
        }
    }

    /// The rows of a query, `inner`, as a source: its visible columns under a qualifier of their
    /// own, with the range variable of `alias`. The rows keep their order when `ordered` holds.
    pub(super) fn close(
        &mut self,
        inner: Rows,
        alias: Option<(String, TextRange)>,
        ordered: bool,
        range: TextRange,
    ) -> Rows {
        let base = alias.as_ref().map_or("_", |(name, _)| name.as_str());
        let qualifier = self.qualifiers.fresh(base);
        let mut names = HashSet::new();
        let mut exprs = Vec::new();
        // The visible columns, and a value table's fields, which stay names of the source.
        let value_fields = inner.value_var().map(|var| var.columns.clone());
        let fields = value_fields.as_deref().unwrap_or_default();
        let mut columns = Vec::new();
        for (index, col) in inner.columns.iter().chain(fields).enumerate() {
            let field = plan_name(&col.name, index);
            let qualifier = match names.insert(field.clone()) {
                true => qualifier.clone(),
                false => self.qualifiers.fresh(base),
            };
            exprs.push(
                Expr::Column(col.column.clone()).alias_qualified(Some(qualifier.clone()), &field),
            );
            columns.push(Col {
                origins: col.origins.clone(),
                name: col.name.clone(),
                column: Column::new(Some(qualifier), field),
                definition: col.definition,
                description: col.description.clone(),
                record: col.record,
                open_bound: col.open_bound.clone(),
            });
        }
        let fields = columns.split_off(inner.columns.len());
        let vars = match (&alias, value_fields) {
            // The alias of a value table names its value, as a `FROM` alias does.
            (alias, Some(_)) => {
                if let Some((name, _)) = alias {
                    columns[0].name = name.clone();
                }
                vec![RangeVar {
                    name: alias
                        .as_ref()
                        .map_or(String::new(), |(name, _)| name.clone()),
                    definition: alias.as_ref().map(|(_, definition)| *definition),
                    columns: fields,
                    value: Some(columns[0].column.clone()),
                }]
            }
            (Some((name, definition)), None) => vec![RangeVar {
                name: name.clone(),
                definition: Some(*definition),
                columns: columns.clone(),
                value: None,
            }],
            (None, None) => Vec::new(),
        };
        let order = match ordered {
            true => inner.order.clone(),
            false => Vec::new(),
        };
        // The columns of the order's keys and hygienic hidden columns, each once.
        let mut keys = HashSet::new();
        for column in order
            .iter()
            .flat_map(|key| key.expr.column_refs())
            .chain(inner.hidden.iter())
        {
            if keys.insert(column) {
                exprs.push(Expr::Column(column.clone()));
            }
        }
        let Some(plan) = inner.plan else {
            return Rows::failed(columns, vars);
        };
        let plan = LogicalPlanBuilder::from(plan)
            .project(exprs)
            .and_then(|b| b.build());
        match plan {
            Ok(plan) => Rows {
                order,
                hidden: inner.hidden,
                ..Rows::new(plan, columns, vars)
            },
            Err(error) => {
                self.datafusion_error(range, error);
                Rows::failed(columns, vars)
            }
        }
    }

    /// The join of `left` and `right` by the operator `op` on `condition`.
    pub(super) fn join(
        &mut self,
        left: Rows,
        right: Rows,
        op: Option<ast::JoinOp>,
        condition: Option<ast::JoinCondition>,
        range: TextRange,
    ) -> Rows {
        let (left, right) = (left.unordered(), right.unordered());
        let kind = match &op {
            Some(op) if op.comma().is_some() || op.cross_kw().is_some() => Kind::Cross,
            Some(op) if op.left_kw().is_some() => Kind::Left,
            Some(op) if op.right_kw().is_some() => Kind::Right,
            Some(op) if op.full_kw().is_some() => Kind::Full,
            _ => Kind::Inner,
        };
        let mut columns = left.columns.clone();
        columns.extend(right.columns.iter().cloned());
        let mut vars = left.vars.clone();
        let mut ok = true;
        // The rules of the term of a recursion: the reference stays on the side whose rows the
        // join keeps.
        let rule = match kind {
            Kind::Left => self.reference(&right).map(|at| (at, recursive::LEFT_JOIN)),
            Kind::Right => self.reference(&left).map(|at| (at, recursive::RIGHT_JOIN)),
            Kind::Full => (self.reference(&left).or_else(|| self.reference(&right)))
                .map(|at| (at, recursive::FULL_JOIN)),
            Kind::Inner | Kind::Cross => None,
        };
        if let Some((at, message)) = rule {
            self.error(at, message);
            ok = false;
        }
        for var in &right.vars {
            if vars.iter().any(|v| v.name.eq_ignore_ascii_case(&var.name)) {
                self.error(
                    var.definition.unwrap_or(range),
                    format!("Duplicate table alias {} in the same FROM clause", var.name),
                );
                ok = false;
            }
            vars.push(var.clone());
        }
        if let Some(natural) = op.as_ref().and_then(|op| op.natural_kw()) {
            self.error(natural.text_range(), "Natural join not supported");
            ok = false;
        }
        let schema = match (&left.plan, &right.plan) {
            (Some(l), Some(r)) => l.schema().join(r.schema()).ok(),
            _ => None,
        };
        let mut hidden = left.hidden.clone();
        hidden.extend(right.hidden.clone());
        match (kind, &condition) {
            (Kind::Cross, _) => {
                let (Some(l), Some(r), true) = (left.plan, right.plan, ok) else {
                    return Rows::failed(columns, vars);
                };
                let plan = LogicalPlanBuilder::from(l)
                    .cross_join(r)
                    .and_then(|b| b.build());
                let fallback = Rows::failed(columns.clone(), vars.clone());
                self.built(
                    plan.map(|plan| Rows {
                        hidden,
                        ..Rows::new(plan, columns, vars)
                    }),
                    range,
                    fallback,
                )
            }
            (_, None) => {
                self.error(
                    range,
                    "A JOIN needs an ON or a USING clause, or is a CROSS JOIN",
                );
                Rows::failed(columns, vars)
            }
            (_, Some(ast::JoinCondition::OnCondition(on))) => {
                let saved_narrowing = self.narrowing_stack.clone();
                if let Some(frame) = self.narrowing_stack.last_mut() {
                    let right_roots: Vec<&str> = right
                        .columns
                        .iter()
                        .map(|c| c.name.as_str())
                        .chain(right.vars.iter().map(|v| v.name.as_str()))
                        .filter(|s| !s.is_empty())
                        .collect();
                    frame.shadow(right_roots);
                }
                let condition = {
                    let scope = Scope {
                        columns: &columns,
                        vars: &vars,
                        schema: schema.as_ref(),
                        clause: "JOIN ON clause",
                        aggregates: false,
                        windows: false,
                        groups: Some(&[]),
                        having_inputs: None,
                        marked: false,
                        raster_cell: false,
                        restyle_allowed: false,
                        narrowings: None,
                    };
                    self.place(on.syntax().text_range(), PlaceKind::Filter, &scope, None);
                    on.expr()
                        .and_then(|expr| self.condition(&expr, scope, "JOIN ON clause"))
                };
                self.narrowing_stack = saved_narrowing;
                let (Some(l), Some(r), Some(condition), true) =
                    (left.plan, right.plan, condition, ok)
                else {
                    return Rows::failed(columns, vars);
                };
                let plan = LogicalPlanBuilder::from(l)
                    .join_on(r, kind.join_type(), [condition])
                    .and_then(|b| b.build());
                let fallback = Rows::failed(columns.clone(), vars.clone());
                self.built(
                    plan.map(|plan| Rows {
                        hidden,
                        ..Rows::new(plan, columns, vars)
                    }),
                    range,
                    fallback,
                )
            }
            (_, Some(ast::JoinCondition::UsingCondition(using))) => {
                self.using(left, right, kind, using, vars, ok, range)
            }
        }
    }

    /// The join of `left` and `right` on the columns of `USING`, with each key once, first: the
    /// left key of an inner or a left join, the right key of a right join, and the first key that
    /// isn't `NULL` of a full join, in the common type of the keys.
    #[allow(clippy::too_many_arguments)]
    fn using(
        &mut self,
        left: Rows,
        right: Rows,
        kind: Kind,
        using: &ast::UsingCondition,
        vars: Vec<RangeVar>,
        mut ok: bool,
        range: TextRange,
    ) -> Rows {
        let mut keys: Vec<(Col, Col, TextRange)> = Vec::new();
        if let Some(list) = using.name_list() {
            self.place_without_scope(list.syntax().text_range(), PlaceKind::ColumnList);
        }
        let cols = left
            .columns
            .iter()
            .chain(&right.columns)
            .collect::<Vec<_>>();
        let Some(names) = using
            .name_list()
            .and_then(|list| self.column_names(list, &cols, true))
        else {
            return left.fail();
        };
        if names.is_empty() {
            self.error(using.range(), "USING needs at least one column");
            return left.fail();
        }
        for (name, at, selected) in names {
            let side = |rows: &Rows| -> Vec<Col> {
                (rows.columns.iter())
                    .filter(|col| {
                        col.name.eq_ignore_ascii_case(&name)
                            && (selected.is_some() || !col.selector_only())
                    })
                    .cloned()
                    .collect()
            };
            let (l, r) = (side(&left), side(&right));
            match (l.as_slice(), r.as_slice()) {
                ([l], [r]) => {
                    let info = Self::column_info(l, &left.vars, left.schema());
                    self.use_name(at, Definition::Column(info));
                    keys.push((l.clone(), r.clone(), at));
                }
                ([], _) => {
                    self.error(
                        at,
                        format!("Column {name} in USING clause not found on left side of join"),
                    );
                    ok = false;
                }
                (_, []) => {
                    self.error(
                        at,
                        format!("Column {name} in USING clause not found on right side of join"),
                    );
                    ok = false;
                }
                _ => {
                    self.error(at, format!("Column {name} in USING clause is ambiguous"));
                    ok = false;
                }
            }
        }
        let is_key = |col: &Col, side: usize| {
            keys.iter().any(|key| match side {
                0 => key.0.column == col.column,
                _ => key.1.column == col.column,
            })
        };
        let mut columns: Vec<Col> = keys.iter().map(|(l, _, _)| l.clone()).collect();
        columns.extend(left.columns.iter().filter(|col| !is_key(col, 0)).cloned());
        columns.extend(right.columns.iter().filter(|col| !is_key(col, 1)).cloned());
        let (Some(l), Some(r), true) = (left.plan.clone(), right.plan.clone(), ok) else {
            return Rows::failed(columns, vars);
        };
        // The equalities of the keys, in their common types.
        let schema = match l.schema().join(r.schema()) {
            Ok(schema) => schema,
            Err(error) => {
                self.datafusion_error(range, error);
                return Rows::failed(columns, vars);
            }
        };
        let type_of =
            |col: &Col| -> Option<Ty> { Ty::of_field(schema.field_from_column(&col.column).ok()?) };
        let mut conditions = Vec::new();
        let mut items = Vec::new();
        for (lk, rk, at) in &keys {
            let (Some(lt), Some(rt)) = (type_of(lk), type_of(rk)) else {
                return Rows::failed(columns, vars);
            };
            let Some(ty) = supertype(&[(lt.clone(), false), (rt.clone(), false)]) else {
                self.error(
                    *at,
                    format!("Column {} in USING has incompatible types on either side of the join: {lt} and {rt}", lk.name),
                );
                return Rows::failed(columns, vars);
            };
            if self.interval_key(&ty, *at, "JOIN USING").is_none() {
                return Rows::failed(columns, vars);
            }
            let side = |col: &Col| -> Expr {
                let expr = Expr::Column(col.column.clone());
                match schema.field_from_column(&col.column) {
                    Ok(field) if crate::library::exact_field(field, &ty) => expr,
                    _ => ty.cast(expr),
                }
            };
            let (le, re) = (side(lk), side(rk));
            conditions.push(le.clone().eq(re.clone()));
            let key = match kind {
                Kind::Right => (rk, re),
                Kind::Full => {
                    let coalesced = datafusion::functions::core::expr_fn::coalesce(vec![le, re]);
                    items.push(Item::Compute {
                        name: lk.name.clone(),
                        expr: coalesced,
                        definition: lk.definition,
                    });
                    continue;
                }
                _ => (lk, le),
            };
            items.push(match &key.1 {
                Expr::Column(column) if *column == key.0.column => Item::Carry(Col {
                    name: lk.name.clone(),
                    ..key.0.clone()
                }),
                expr => Item::Compute {
                    name: lk.name.clone(),
                    expr: expr.clone(),
                    definition: lk.definition,
                },
            });
        }
        let condition = conditions.into_iter().reduce(Expr::and);
        let plan = LogicalPlanBuilder::from(l)
            .join_on(r, kind.join_type(), condition)
            .and_then(|b| b.build());
        let plan = match plan {
            Ok(plan) => plan,
            Err(error) => {
                self.datafusion_error(range, error);
                return Rows::failed(columns, vars);
            }
        };
        items.extend(columns[keys.len()..].iter().cloned().map(Item::Carry));
        let mut hidden = left.hidden;
        hidden.extend(right.hidden);
        let joined = Rows {
            hidden,
            ..Rows::new(plan, Vec::new(), vars)
        };
        let mut output = self.projected(joined, items, true, false, range);
        for (col, (left, right, _)) in output.columns.iter_mut().zip(keys) {
            col.origins = left.origins;
            col.merge_origins(&right);
        }
        output
    }

    // --- Pipe operators ---

    fn pipe_where(&mut self, rows: Rows, op: &ast::PipeWhere) -> Rows {
        {
            let scope = Scope::of(&rows, "pipe WHERE clause").windows();
            self.place(op.syntax().text_range(), PlaceKind::Filter, &scope, None);
        }
        let Some(condition) = op.condition() else {
            return rows.fail();
        };
        let at = condition.syntax().text_range();
        // A condition can call window functions, which compute over the rows before the filter.
        let scope = Scope::of(&rows, "pipe WHERE clause").windows();
        let predicate = self.condition(&condition, scope, "WHERE clause");
        let (Some(predicate), true) = (predicate, rows.plan.is_some()) else {
            return rows.fail();
        };
        let (when_true, _) = self.extract_narrowings(&condition, scope);
        if !when_true.is_empty() {
            let mut mirrored = when_true.clone();
            fn unique_col<'a>(cols: &'a [Col], name: &str) -> Option<&'a Col> {
                let mut m = cols.iter().filter(|c| c.name.eq_ignore_ascii_case(name));
                match (m.next(), m.next()) {
                    (Some(c), None) => Some(c),
                    _ => None,
                }
            }
            let var_names: std::collections::HashSet<String> = rows
                .vars
                .iter()
                .filter(|v| !v.name.is_empty())
                .map(|v| v.name.to_ascii_lowercase())
                .collect();
            for (path, narrowing) in when_true.iter() {
                // Mirror unqualified column narrowings onto owning table range variables only
                // when both sides uniquely resolve to the exact same physical `Column`.
                for var in &rows.vars {
                    if var.value.is_some() || var.name.is_empty() {
                        continue;
                    }
                    let var_lc = var.name.to_ascii_lowercase();
                    if !var_names.contains(&path.root) {
                        if let (Some(rc), Some(vc)) = (
                            unique_col(&rows.columns, &path.root),
                            unique_col(&var.columns, &path.root),
                        ) {
                            if rc.column == vc.column {
                                let target = path.prefixed(var_lc.clone());
                                mirrored = narrow::Narrowings::intersect(
                                    &mirrored,
                                    &narrow::Narrowings::single(target, narrowing.clone()),
                                );
                            }
                        }
                    } else if path.root == var_lc && !path.fields.is_empty() {
                        let col_name = &path.fields[0];
                        if let (Some(rc), Some(vc)) = (
                            unique_col(&rows.columns, col_name),
                            unique_col(&var.columns, col_name),
                        ) {
                            if rc.column == vc.column {
                                let target = narrow::NarrowPath {
                                    root: col_name.clone(),
                                    fields: path.fields[1..].to_vec(),
                                };
                                mirrored = narrow::Narrowings::intersect(
                                    &mirrored,
                                    &narrow::Narrowings::single(target, narrowing.clone()),
                                );
                            }
                        }
                    }
                }
            }
            if let Some(frame) = self.narrowing_stack.last_mut() {
                *frame = narrow::Narrowings::intersect(frame, &mirrored);
            }
        }
        let fallback = rows.clone().fail();
        self.built(rows::filter(rows, predicate), at, fallback)
    }

    /// The rows of a pipe `SELECT`, or of a pipe `EXTEND` when `extend`, which adds its items to
    /// the columns and keeps the range variables.
    fn result_name(
        &mut self,
        alias: Option<ast::Alias>,
        expr: Option<&ast::Expr>,
    ) -> (String, Option<TextRange>) {
        if let Some(name) = alias.as_ref().and_then(|a| a.column_alias()) {
            return (
                self.column_alias(&name).unwrap_or_default(),
                Some(name.range()),
            );
        }
        output_name(alias, expr)
    }

    fn select(
        &mut self,
        rows: Rows,
        entries: ast::AstChildren<ast::SelectEntry>,
        window: Option<ast::WindowClause>,
        extend: bool,
        range: TextRange,
    ) -> Rows {
        let clause = match extend {
            true => "pipe EXTEND",
            false => "pipe SELECT",
        };
        let mut ok = true;
        // The named windows, each of which can add to one before it.
        let outer = std::mem::take(&mut self.windows);
        for named in window.iter().flat_map(|window| window.named_windows()) {
            let Some(name) = named.name().and_then(|name| name.text()) else {
                ok = false;
                continue;
            };
            let at = named.syntax().text_range();
            self.place(at, PlaceKind::OrderKey, &Scope::of(&rows, clause), None);
            let syntax = match (named.name_ref(), named.window_spec()) {
                (Some(base), _) => self.named_window(&base),
                (None, Some(spec)) => self.extend_window(&spec, at),
                (None, None) => None,
            };
            match syntax {
                Some(syntax) => self.windows.push((name, syntax)),
                None => ok = false,
            }
        }
        let mut items: Vec<Item> = match extend {
            true => rows.columns.iter().cloned().map(Item::Carry).collect(),
            false => Vec::new(),
        };
        // The record that the value of an item carries, by the item's place.
        let mut records: Vec<(usize, usize)> = Vec::new();
        let mut selected_origins = Vec::new();
        let mut projected_bounds: Vec<(usize, crate::library::Ty)> = Vec::new();
        let mut local_names = Vec::new();
        let scope = Scope::of(&rows, clause).windows();
        self.place(range, PlaceKind::SelectItem, &scope, None);
        for entry in entries {
            match entry {
                ast::SelectEntry::SelectItem(item) => {
                    let expr = item.expr();
                    if let Some(e) = expr.as_ref().filter(|e| self.read_selector(e)) {
                        if self.plural(e) && item.alias().is_some() {
                            self.error(e.range(), "COLUMNS cannot take a single alias");
                            ok = false;
                            continue;
                        }
                        let Some(selected) = self.selected_items(e, scope) else {
                            ok = false;
                            continue;
                        };
                        let selector_bound = self.expr_open_bound(e, scope);
                        for item_sel in selected {
                            let (name, definition) = if item.alias().is_some() {
                                self.result_name(item.alias(), Some(e))
                            } else {
                                (item_sel.name, Some(e.range()))
                            };
                            if let Some(bound) = selector_bound.clone().or(item_sel.open_bound) {
                                projected_bounds.push((items.len(), bound));
                            }
                            if let Some(record) = item_sel.record {
                                records.push((items.len(), record));
                            }
                            let source = match &item_sel.expr {
                                Expr::Cast(c) => &*c.expr,
                                other => other,
                            };
                            let mut set_origin = false;
                            if let Expr::Column(column) = source {
                                if let Some(c) = rows.columns.iter().find(|c| c.column == *column) {
                                    let origins = c.projected_origins(
                                        &name,
                                        item.alias().is_some_and(|a| a.name().is_some()),
                                    );
                                    selected_origins.push((items.len(), origins));
                                    set_origin = true;
                                }
                            }
                            if !set_origin {
                                if let Some(origin) = item_sel.origin {
                                    selected_origins.push((items.len(), vec![origin]));
                                }
                            }
                            if extend
                                && item.alias().and_then(|a| a.column_alias()).is_some()
                                && items.iter().any(|i| i.name().eq_ignore_ascii_case(&name))
                            {
                                self.error(
                                    item.range(),
                                    format!("Duplicate column {name} in EXTEND"),
                                );
                                ok = false;
                            }
                            items.push(Item::Compute {
                                name,
                                expr: item_sel.expr,
                                definition,
                            });
                        }
                        continue;
                    }
                    let (name, definition) = self.result_name(item.alias(), expr.as_ref());
                    if extend
                        && item.alias().and_then(|a| a.column_alias()).is_some()
                        && items.iter().any(|i| i.name().eq_ignore_ascii_case(&name))
                    {
                        self.error(item.range(), format!("Duplicate column {name} in EXTEND"));
                        ok = false;
                    }
                    if item.alias().is_some_and(|alias| alias.name().is_some()) {
                        local_names.push(items.len());
                    }
                    let record = (expr.as_ref()).and_then(|expr| self.record_of(expr, scope));
                    records.extend(record.map(|record| (items.len(), record)));
                    if let Some(bound) = expr
                        .as_ref()
                        .and_then(|expr| self.expr_open_bound(expr, scope))
                    {
                        projected_bounds.push((items.len(), bound));
                    }
                    let planned = expr.and_then(|expr| self.expr(&expr, scope));
                    items.push(match planned {
                        Some(Expr::Column(column)) if column.name == name => Item::Carry(Col {
                            origins: rows
                                .columns
                                .iter()
                                .find(|c| c.column == column)
                                .map(|c| c.origins.clone())
                                .unwrap_or_default(),
                            description: rows::carried_description(
                                &rows.columns,
                                &rows.vars,
                                &Expr::Column(column.clone()),
                            ),
                            record: None,
                            open_bound: rows
                                .columns
                                .iter()
                                .find(|c| c.column == column)
                                .and_then(|c| c.open_bound.clone()),
                            name,
                            column,
                            definition,
                        }),
                        Some(expr) => Item::Compute {
                            name,
                            expr,
                            definition,
                        },
                        None => {
                            ok = false;
                            Item::Compute {
                                name,
                                expr: unknown(),
                                definition,
                            }
                        }
                    });
                }
                ast::SelectEntry::Wildcard(wildcard) => match self.wildcard(&wildcard, scope) {
                    Some(expanded) => {
                        for (item, origins) in expanded {
                            if let Some(origins) = origins {
                                selected_origins.push((items.len(), origins));
                            } else if matches!(item, Item::Compute { .. }) {
                                selected_origins.push((items.len(), Vec::new()));
                            }
                            items.push(item);
                        }
                    }
                    None => ok = false,
                },
            }
        }
        self.windows = outer;
        if !ok {
            let vars = match extend {
                true => rows.vars,
                false => Vec::new(),
            };
            return Rows::failed(items.iter().map(Item::col).collect(), vars);
        }
        if items.is_empty() {
            self.error(range, "A projection needs at least one column");
            return rows.fail();
        }
        let mut rows = self.projected(rows, items, extend, true, range);
        for place in local_names {
            if let Some(col) = rows.columns.get_mut(place) {
                col.origins = col.projected_origins(&col.name, true);
            }
        }
        for (place, origins) in selected_origins {
            if let Some(col) = rows.columns.get_mut(place) {
                col.origins = origins;
            }
        }
        for (place, record) in records {
            if let Some(col) = rows.columns.get_mut(place) {
                col.record.get_or_insert(record);
            }
        }
        for (place, bound) in projected_bounds {
            if let Some(col) = rows.columns.get_mut(place) {
                col.open_bound = Some(bound);
            }
        }
        rows
    }

    /// The items of a wildcard: `*`, or `t.*` of a range variable, without the columns of its
    /// `EXCEPT` and with the expressions of its `REPLACE`.
    fn wildcard(
        &mut self,
        wildcard: &ast::Wildcard,
        scope: Scope,
    ) -> Option<Vec<(Item, Option<Vec<rows::InputColumn>>)>> {
        let range = wildcard.syntax().text_range();
        let items: Vec<Item> = match (wildcard.expr(), wildcard.path()) {
            // `expression.*` of a struct.
            (Some(expr), _) => {
                if let Some(bound) = self
                    .expr_open_bound(&expr, scope)
                    .filter(|b| matches!(b, crate::library::Ty::OpenStruct(_)))
                {
                    self.error(
                        expr.syntax().text_range(),
                        format!("Dot-star is not supported on open struct bound {bound}"),
                    );
                    return None;
                }
                let base = self.expr(&expr, scope)?;
                self.struct_items(base, expr.syntax().text_range(), range, scope)?
            }
            // The value of a value table gives its fields, as GoogleSQL's `*` does, and a value
            // that isn't a struct gives itself.
            (None, None) => (scope.columns.iter())
                .flat_map(|col| {
                    let value = (scope.vars.iter()).find(|var| {
                        var.value.as_ref() == Some(&col.column) && !var.columns.is_empty()
                    });
                    match value {
                        Some(var) => var.columns.clone(),
                        None => vec![col.clone()],
                    }
                })
                .map(Item::Carry)
                .collect(),
            (None, Some(path)) => {
                let names = path.names()?;
                let refs: Vec<ast::NameRef> = path.name_refs().collect();
                let var = match names.as_slice() {
                    [name] => scope
                        .vars
                        .iter()
                        .find(|var| var.name.eq_ignore_ascii_case(name)),
                    _ => None,
                };
                match var {
                    Some(var) => {
                        self.use_name(
                            refs[0].syntax().text_range(),
                            Definition::RangeVariable {
                                name: var.name.clone(),
                                definition: var.definition,
                            },
                        );
                        var.columns.iter().cloned().map(Item::Carry).collect()
                    }
                    // A struct's fields, each a column.
                    None => {
                        let base = self.path(&path, scope)?;
                        self.struct_items(base, path.syntax().text_range(), range, scope)?
                    }
                }
            }
        };
        self.except_replace(items, wildcard, scope)
    }

    /// The items of the fields of the struct `base`, at `at`, each a column named after its
    /// field.
    fn struct_items(
        &mut self,
        base: Expr,
        at: TextRange,
        range: TextRange,
        scope: Scope,
    ) -> Option<Vec<Item>> {
        let base_field = self.field_of(&base, scope)?;
        if crate::types::is_union(&base_field) {
            self.error(
                at,
                format!(
                    "Dot-star is not supported for union type {}",
                    crate::types::field_name(&base_field)
                ),
            );
            return None;
        }
        let ty = base_field.data_type().clone();
        let datafusion::arrow::datatypes::DataType::Struct(fields) = &ty else {
            self.error(
                at,
                format!(
                    "Dot-star is not supported for type {}",
                    crate::types::field_name(&base_field)
                ),
            );
            return None;
        };
        let items = (fields.iter())
            .map(|field| Item::Compute {
                name: field.name().clone(),
                expr: crate::library::form::preserve_field(
                    get_field(base.clone(), field.name().as_str()),
                    field,
                ),
                definition: Some(range),
            })
            .collect();
        Some(items)
    }

    /// `items` of a wildcard without the columns of its `EXCEPT`, and with the expressions of its
    /// `REPLACE`, which `scope` plans.
    fn except_replace(
        &mut self,
        items: Vec<Item>,
        wildcard: &ast::Wildcard,
        scope: Scope,
    ) -> Option<Vec<(Item, Option<Vec<rows::InputColumn>>)>> {
        let mut items: Vec<(Item, Option<Vec<rows::InputColumn>>)> =
            items.into_iter().map(|item| (item, None)).collect();
        let mut ok = true;
        if let Some(except) = wildcard.except_list() {
            let visible = items.iter().map(|(item, _)| item.col()).collect::<Vec<_>>();
            for (name, at, selected) in self.column_names(
                except.name_list()?,
                &visible.iter().collect::<Vec<_>>(),
                false,
            )? {
                let before = items.len();
                items.retain(|(item, _)| match &selected {
                    Some(column) => item.col().column != *column,
                    None => !item.named(&name),
                });
                if items.len() == before {
                    self.error(
                        at,
                        format!("Column {name} in SELECT * EXCEPT list does not exist"),
                    );
                    ok = false;
                }
            }
        }

        if let Some(replace) = wildcard.replace_list() {
            let base_cols: Vec<Col> = items.iter().map(|(it, _)| it.col()).collect();
            let base_refs: Vec<&Col> = base_cols.iter().collect();
            let mut replaced = HashSet::new();
            for item in replace.replace_items() {
                let expr_node = item.expr();
                let planned = expr_node.as_ref().and_then(|expr| self.expr(expr, scope));
                if let Some(name_node) = item.name() {
                    let Some(name) = name_node.text() else {
                        ok = false;
                        continue;
                    };
                    let position = base_cols.iter().position(|col| col.named(&name));
                    let Some(position) = position else {
                        self.error(
                            name_node.syntax().text_range(),
                            format!("Column {name} in SELECT * REPLACE list does not exist"),
                        );
                        ok = false;
                        continue;
                    };
                    if !replaced.insert(position) {
                        self.error(
                            name_node.syntax().text_range(),
                            format!(
                                "Column {name} is replaced more than once in SELECT * REPLACE list"
                            ),
                        );
                        ok = false;
                        continue;
                    }
                    let Some(expr) = planned else {
                        ok = false;
                        continue;
                    };
                    let original = base_cols[position].name.clone();
                    items[position] = (
                        Item::Compute {
                            name: original,
                            expr,
                            definition: Some(name_node.syntax().text_range()),
                        },
                        Some(Vec::new()),
                    );
                } else if let Some(alias) = item.column_alias() {
                    let Some((position, resolved)) =
                        self.resolve_single_column_alias(&alias, &base_refs)
                    else {
                        ok = false;
                        continue;
                    };
                    if !replaced.insert(position) {
                        self.error(
                            alias.range(),
                            format!(
                                "Column {} is replaced more than once in SELECT * REPLACE list",
                                resolved.col.name
                            ),
                        );
                        ok = false;
                        continue;
                    }
                    let coerced = match (planned, resolved.ty, expr_node.as_ref()) {
                        (Some(expr), Some(ty), Some(node)) => {
                            let target = if ty.contains_open_struct() {
                                scope
                                    .schema
                                    .and_then(|s| {
                                        s.field_from_column(&base_cols[position].column).ok()
                                    })
                                    .and_then(|f| Ty::of_field(f))
                            } else {
                                Some(ty)
                            };
                            match target {
                                Some(target) => self.value_of(expr, &target, node.range(), scope),
                                None => Some(expr),
                            }
                        }
                        (expr, _, _) => expr,
                    };
                    let Some(expr) = coerced else {
                        ok = false;
                        continue;
                    };
                    let original = base_cols[position].name.clone();
                    items[position] = (
                        Item::Compute {
                            name: original,
                            expr,
                            definition: Some(alias.range()),
                        },
                        Some(resolved.col.origins),
                    );
                } else {
                    ok = false;
                }
            }
        }
        ok.then_some(items)
    }

    /// The index of the one column of `rows` named `name`, or `None` with an error at `at`.
    fn unique_column(
        &mut self,
        rows: &Rows,
        name: &str,
        at: TextRange,
        clause: &str,
    ) -> Option<usize> {
        let found: Vec<usize> = (rows.columns.iter().enumerate())
            .filter(|(_, col)| col.named(name))
            .map(|(index, _)| index)
            .collect();
        match found.as_slice() {
            [index] => {
                let info = Self::column_info(&rows.columns[*index], &rows.vars, rows.schema());
                self.use_name(at, Definition::Column(info));
                Some(*index)
            }
            [] => {
                self.error(at, format!("Column {name} in {clause} does not exist"));
                None
            }
            _ => {
                self.error(at, format!("Column name {name} in {clause} is ambiguous"));
                None
            }
        }
    }

    /// The rows of a pipe `SET`: each assignment replaces a column in its place. The range
    /// variables keep the values before it.
    fn set(&mut self, rows: Rows, op: &ast::PipeSet, range: TextRange) -> Rows {
        {
            let scope = Scope::of(&rows, "pipe SET").windows();
            self.place(range, PlaceKind::SelectItem, &scope, None);
        }
        struct FieldUpdates {
            at: TextRange,
            is_selector: bool,
            paths: Vec<crate::library::replace::Path>,
            args: Vec<Expr>,
        }

        let mut items: Vec<Item> = rows.columns.iter().cloned().map(Item::Carry).collect();
        let mut assigned = HashSet::new();
        let mut field_updates: std::collections::BTreeMap<usize, FieldUpdates> =
            std::collections::BTreeMap::new();
        let mut assigned_origins: Vec<(usize, Vec<rows::InputColumn>)> = Vec::new();
        let mut ok = true;
        let col_refs: Vec<&Col> = rows.columns.iter().collect();
        for assignment in op.assignments() {
            let Some(value) = assignment.expr() else {
                ok = false;
                continue;
            };
            let scope = Scope::of(&rows, "pipe SET").windows();
            let mut planned = self.expr(&value, scope);
            let (index, name, at, ty, is_selector) = if let Some(target) = assignment.name_ref() {
                let at = target.syntax().text_range();
                let Some(name) = target.text() else {
                    ok = false;
                    continue;
                };
                let Some(index) = self.unique_column(&rows, &name, at, "pipe SET") else {
                    ok = false;
                    continue;
                };
                (index, name, at, None, false)
            } else if let Some(alias) = assignment.column_alias() {
                let at = alias.range();
                let Some((index, resolved)) = self.resolve_single_column_alias(&alias, &col_refs)
                else {
                    ok = false;
                    continue;
                };
                (index, resolved.col.name, at, resolved.ty, true)
            } else {
                ok = false;
                continue;
            };
            if let Some(field_path) = assignment.field_path() {
                if assigned.contains(&index) {
                    self.error(
                        at,
                        format!("Column {name} is assigned both directly and by field in pipe SET"),
                    );
                    ok = false;
                    continue;
                }
                let col = &rows.columns[index];
                let Some(root_field) = rows
                    .schema()
                    .and_then(|s| s.field_from_column(&col.column).ok().cloned())
                else {
                    ok = false;
                    continue;
                };
                if crate::types::is_union(&root_field)
                    || !matches!(
                        root_field.data_type(),
                        datafusion::arrow::datatypes::DataType::Struct(_)
                    )
                {
                    self.error(
                        at,
                        format!(
                            "Cannot assign field on non-STRUCT column {name} of type {}",
                            crate::types::field_name(&root_field)
                        ),
                    );
                    ok = false;
                    continue;
                }
                let entry = field_updates.entry(index).or_insert_with(|| FieldUpdates {
                    at,
                    is_selector,
                    paths: Vec::new(),
                    args: vec![Expr::Column(col.column.clone())],
                });
                entry.is_selector |= is_selector;
                self.model.field_bases.push(super::FieldBase {
                    range: at,
                    ty: root_field.as_ref().clone(),
                });
                let parts: Vec<ast::NameRef> = field_path.name_refs().collect();
                let bound = ty.as_ref().or(rows.columns[index].open_bound.as_ref());
                let Some((resolved_path, field)) = self.resolve_replace_path(
                    &root_field,
                    field_path.range(),
                    &parts,
                    &entry.paths,
                    bound,
                    "pipe SET",
                ) else {
                    ok = false;
                    continue;
                };
                let target_ty = Ty::of_field(&field);
                let planned = self.typed_child(
                    &value,
                    target_ty.as_ref().map(super::expr::Expected::ty),
                    scope,
                );
                let Some(coerced) = planned.and_then(|expr| {
                    self.coerce_replacement_value(expr, &field, value.range(), scope)
                }) else {
                    ok = false;
                    continue;
                };
                entry.paths.push(resolved_path);
                entry.args.push(coerced);
                continue;
            }
            if field_updates.contains_key(&index) {
                self.error(
                    at,
                    format!("Column {name} is assigned both directly and by field in pipe SET"),
                );
                ok = false;
                continue;
            }
            if !assigned.insert(index) {
                self.error(
                    at,
                    format!("Column {name} is assigned more than once in pipe SET"),
                );
                ok = false;
                continue;
            }
            if let Some(ty) = ty {
                let target_ty = if ty.contains_open_struct() {
                    rows.sql_type(&rows.columns[index])
                } else {
                    Some(ty)
                };
                if let Some(target_ty) = target_ty {
                    planned = planned
                        .and_then(|expr| self.value_of(expr, &target_ty, value.range(), scope));
                }
            }
            assigned_origins.push((
                index,
                if is_selector {
                    rows.columns[index].origins.clone()
                } else {
                    Vec::new()
                },
            ));
            let col = &rows.columns[index];
            items[index] = Item::Compute {
                name: col.name.clone(),
                expr: planned.unwrap_or_else(|| {
                    ok = false;
                    unknown()
                }),
                definition: Some(at),
            };
        }
        if !ok {
            return rows.fail();
        }
        let mut assigned_bounds: Vec<(usize, crate::library::Ty)> = Vec::new();
        for (index, updates) in field_updates {
            if let Some(bound) = rows.columns[index].open_bound.clone() {
                assigned_bounds.push((index, bound));
            }
            assigned_origins.push((
                index,
                if updates.is_selector {
                    rows.columns[index].origins.clone()
                } else {
                    Vec::new()
                },
            ));
            let col = &rows.columns[index];
            items[index] = Item::Compute {
                name: col.name.clone(),
                expr: crate::library::replace::udf(updates.paths).call(updates.args),
                definition: Some(updates.at),
            };
        }
        let mut rows = self.projected(rows, items, true, true, range);
        for (index, origins) in assigned_origins {
            if let Some(col) = rows.columns.get_mut(index) {
                col.origins = origins;
            }
        }
        for (index, bound) in assigned_bounds {
            if let Some(col) = rows.columns.get_mut(index) {
                col.open_bound = Some(bound);
            }
        }
        rows
    }

    /// The rows of a pipe `DROP`: the rows without the named columns, which the range variables
    /// keep.
    fn drop(&mut self, mut rows: Rows, op: &ast::PipeDrop) -> Rows {
        let mut ok = true;
        for node in op.syntax().children() {
            if let Some(name_ref) = ast::NameRef::cast(node.clone()) {
                let at = name_ref.syntax().text_range();
                let Some(name) = name_ref.text() else {
                    ok = false;
                    continue;
                };
                let found: Vec<Col> = (rows.columns.iter())
                    .filter(|col| col.named(&name))
                    .cloned()
                    .collect();
                match found.first() {
                    Some(col) => {
                        let info = Self::column_info(col, &rows.vars, rows.schema());
                        self.use_name(at, Definition::Column(info));
                        rows.columns.retain(|col| !col.named(&name));
                    }
                    None => {
                        self.error(at, format!("Column {name} in pipe DROP does not exist"));
                        ok = false;
                    }
                }
            } else if let Some(alias) = ast::ColumnAlias::cast(node) {
                let col_refs: Vec<&Col> = rows.columns.iter().collect();
                let Some(resolved) =
                    self.resolve_column_alias_in(&alias, &col_refs, rows.schema(), true, false)
                else {
                    ok = false;
                    continue;
                };
                let dropped: HashSet<Column> = resolved.into_iter().map(|r| r.col.column).collect();
                rows.columns.retain(|col| !dropped.contains(&col.column));
                rows.hidden.retain(|col| !dropped.contains(col));
            }
        }
        match ok {
            true => rows,
            false => rows.fail(),
        }
    }

    /// The rows of a pipe `RENAME`: each named column takes its new name in its place.
    fn rename(&mut self, rows: Rows, op: &ast::PipeRename, range: TextRange) -> Rows {
        let mut items: Vec<Item> = rows.columns.iter().cloned().map(Item::Carry).collect();
        let mut renamed = HashSet::new();
        let mut renamed_origins: Vec<(usize, Vec<rows::InputColumn>)> = Vec::new();
        let mut ok = true;
        let col_refs: Vec<&Col> = rows.columns.iter().collect();
        for item in op.rename_items() {
            let (Some(source), Some(target)) = (item.source(), item.target()) else {
                ok = false;
                continue;
            };
            let (index, name, at) = match source {
                ast::RenameSource::Name(from) => {
                    let Some(name) = from.text() else {
                        ok = false;
                        continue;
                    };
                    let at = from.syntax().text_range();
                    let Some(index) = self.unique_column(&rows, &name, at, "pipe RENAME") else {
                        ok = false;
                        continue;
                    };
                    (index, name, at)
                }
                ast::RenameSource::Selector(alias) => {
                    let at = alias.range();
                    let Some((index, resolved)) =
                        self.resolve_single_column_alias(&alias, &col_refs)
                    else {
                        ok = false;
                        continue;
                    };
                    (index, resolved.col.name, at)
                }
            };
            let (new, to_range, local_alias) = match target {
                ast::RenameTarget::Name(to) => {
                    let Some(new) = to.text() else {
                        ok = false;
                        continue;
                    };
                    (new, to.syntax().text_range(), true)
                }
                ast::RenameTarget::Alias(alias) => {
                    let Some(new) = self.column_alias(&alias) else {
                        ok = false;
                        continue;
                    };
                    (new, alias.range(), false)
                }
            };
            if !renamed.insert(index) {
                self.error(
                    at,
                    format!("Column {name} is renamed more than once in pipe RENAME"),
                );
                ok = false;
                continue;
            }
            renamed_origins.push((
                index,
                rows.columns[index].projected_origins(&new, local_alias),
            ));
            items[index] = Item::Compute {
                name: new,
                expr: Expr::Column(rows.columns[index].column.clone()),
                definition: Some(to_range),
            };
        }
        if !ok {
            return rows.fail();
        }
        let mut rows = self.projected(rows, items, true, true, range);
        for (index, origins) in renamed_origins {
            if let Some(col) = rows.columns.get_mut(index) {
                col.origins = origins;
            }
        }
        rows
    }

    /// The rows of a pipe `DISTINCT`, or of `SELECT DISTINCT`: one row for each distinct row of
    /// the columns, without an order. A range variable keeps its columns among them.
    fn distinct(&mut self, rows: Rows, range: TextRange) -> Rows {
        let vars = rows.vars.clone();
        let items = rows.columns.iter().cloned().map(Item::Carry).collect();
        let projected = self.projected(rows, items, false, false, range);
        let visible: HashSet<Column> = (projected.columns.iter())
            .map(|col| col.column.clone())
            .collect();
        let vars: Vec<RangeVar> = (vars.into_iter())
            .map(|var| RangeVar {
                columns: (var.columns.into_iter())
                    .filter(|col| visible.contains(&col.column))
                    .collect(),
                ..var
            })
            .collect();
        let Some(plan) = projected.plan.clone() else {
            return Rows::failed(projected.columns, vars);
        };
        for field in plan.schema().fields() {
            if Ty::of_field(field)
                .is_some_and(|ty| self.interval_key(&ty, range, "DISTINCT").is_none())
            {
                return Rows::failed(projected.columns, vars);
            }
        }
        let plan = LogicalPlanBuilder::from(plan)
            .distinct()
            .and_then(|b| b.build());
        let fallback = Rows::failed(projected.columns.clone(), vars.clone());
        self.built(
            plan.map(|plan| Rows::new(plan, projected.columns, vars)),
            range,
            fallback,
        )
    }

    /// The rows of a pipe `ORDER BY`: the keys replace the order. An integer literal is the
    /// position of a column, from 1.
    fn order_by(&mut self, rows: Rows, op: &ast::PipeOrderBy, range: TextRange) -> Rows {
        {
            let scope = Scope::of(&rows, "pipe ORDER BY clause").windows();
            self.place(range, PlaceKind::OrderKey, &scope, None);
        }
        let Some(order) = op.order_by() else {
            return rows.fail();
        };
        let mut keys = Vec::new();
        let mut ok = true;
        for key in order.order_keys() {
            let Some(expr) = key.expr() else {
                ok = false;
                continue;
            };
            let at = expr.syntax().text_range();
            let (asc, nulls_first) = direction(&key);
            if self.plural(&expr) {
                let scope = Scope::of(&rows, "pipe ORDER BY clause").windows();
                let Some(values) = self.selected_items(&expr, scope) else {
                    return rows.fail();
                };
                for item in values {
                    ok &= self.check_key(&item.expr, scope, at, "ORDER BY").is_some();
                    keys.push(SortExpr::new(item.expr, asc, nulls_first));
                }
                continue;
            }
            let planned = match &expr {
                ast::Expr::Literal(literal) if literal.kind() == Some(LiteralKind::Int) => {
                    let position = literal.int_value().unwrap_or(0) as usize;
                    match position
                        .checked_sub(1)
                        .and_then(|index| rows.columns.get(index))
                    {
                        Some(col) if col.passthrough() => {
                            self.error(at, "Use a column selector to order a table argument");
                            None
                        }
                        Some(col) => Some(Expr::Column(col.column.clone())),
                        None => {
                            self.error(
                                at,
                                format!("ORDER BY column number exceeds input table column count: {position} vs {}", rows.columns.len()),
                            );
                            None
                        }
                    }
                }
                _ => self.expr(&expr, Scope::of(&rows, "pipe ORDER BY clause").windows()),
            };
            match planned {
                Some(expr) => {
                    ok &= self
                        .check_key(
                            &expr,
                            Scope::of(&rows, "pipe ORDER BY clause"),
                            at,
                            "ORDER BY",
                        )
                        .is_some();
                    keys.push(SortExpr::new(expr, asc, nulls_first));
                }
                None => ok = false,
            }
        }
        if !ok {
            return rows.fail();
        }
        let fallback = rows.clone().fail();
        if keys.is_empty() {
            return rows;
        }
        let result = rows::order_by(&mut self.qualifiers, rows, keys);
        self.built(result, range, fallback)
    }

    /// The rows of a pipe `LIMIT`, whose count and offset are `INT64` constants.
    fn limit(&mut self, rows: Rows, op: &ast::PipeLimit, range: TextRange) -> Rows {
        self.place_without_scope(range, PlaceKind::Constant);
        let fetch = op.count().and_then(|count| self.constant(&count));
        let skip = match op.limit_offset() {
            Some(offset) => offset
                .expr()
                .and_then(|offset| self.constant(&offset))
                .map(Some),
            None => Some(None),
        };
        let (Some(fetch), Some(skip)) = (fetch, skip) else {
            return rows.fail();
        };
        let fallback = rows.clone().fail();
        let result = rows::limit(rows, skip, Some(fetch));
        self.built(result, range, fallback)
    }

    /// The `INT64` constant of a `LIMIT` or an `OFFSET`: a literal or a query parameter, which
    /// reads no columns.
    pub(super) fn constant(&mut self, expr: &ast::Expr) -> Option<Expr> {
        let at = expr.syntax().text_range();
        let empty = DFSchema::empty();
        let scope = Scope::constant(&empty, "LIMIT");
        let planned = self.expr(expr, scope)?;
        match &planned {
            Expr::Literal(ScalarValue::Int64(Some(value)), _) if *value >= 0 => Some(planned),
            Expr::Literal(ScalarValue::Int64(Some(_)), _) => {
                self.error(at, "LIMIT and OFFSET take a non-negative integer");
                None
            }
            Expr::Placeholder(_) => {
                Some(cast(planned, datafusion::arrow::datatypes::DataType::Int64))
            }
            _ => {
                let name = match planned.get_type(&empty) {
                    Ok(ty) => crate::types::googlesql_name(&ty),
                    Err(_) => "an expression".into(),
                };
                self.error(
                    at,
                    format!(
                        "LIMIT ... OFFSET ... expects an INT64 literal or parameter, got {name}"
                    ),
                );
                None
            }
        }
    }

    /// Adds the group expression `expr` to `groups`, once, and returns its index.
    fn group_output(
        &mut self,
        rows: &Rows,
        groups: &mut Vec<Output>,
        expr: Option<ast::Expr>,
        alias: Option<ast::Alias>,
        order: Option<(bool, bool)>,
        range: TextRange,
    ) -> usize {
        let local_alias = alias.as_ref().is_some_and(|a| a.name().is_some());
        let (name, definition) = self.result_name(alias, expr.as_ref());
        let scope = Scope::of(rows, "GROUP BY");
        let planned = expr
            .and_then(|expr| self.expr(&expr, scope))
            .filter(|expr| self.check_key(expr, scope, range, "GROUP BY").is_some());
        if let Some(planned) = &planned {
            if let Some(index) = groups.iter().position(|g| g.expr.as_ref() == Some(planned)) {
                return index;
            }
        }
        groups.push(Output {
            local_alias,
            expr: planned,
            name,
            definition,
            order,
            range,
            record: None,
            raster_axes: None,
        });
        groups.len() - 1
    }

    /// The rows of `rows` expanded for the grouping sets of `item_sets`, of the group expressions
    /// `groups`: a copy of each row for each grouping set, with the number of the set and each
    /// group expression, `NULL` outside the set.
    fn expand_grouping_sets(
        &mut self,
        rows: Rows,
        groups: &[Expr],
        item_sets: &[Vec<Vec<usize>>],
    ) -> Result<(Rows, Option<Expanded>)> {
        let sets = cross_sets(item_sets);
        let Some(plan) = rows.plan.clone() else {
            return Ok((rows, None));
        };
        let number = |n: usize| int(n as i64);
        let qualifier = self.qualifiers.fresh("$set");
        let numbers =
            LogicalPlanBuilder::values((0..sets.len()).map(|n| vec![number(n)]).collect())?
                .project(vec![Expr::Column(Column::from_name("column1"))
                    .alias_qualified(Some(qualifier.clone()), "$set")])?
                .build()?;
        let crossed = LogicalPlanBuilder::from(plan)
            .cross_join(numbers)?
            .build()?;
        let set = Expr::Column(Column::new(Some(qualifier.clone()), "$set"));
        let mut exprs: Vec<Expr> = (crossed.schema().columns().into_iter())
            .map(Expr::Column)
            .collect();
        let mut keys = vec![set.clone()];
        for (index, group) in groups.iter().enumerate() {
            let within: Vec<Expr> = (sets.iter().enumerate())
                .filter(|(_, members)| members.contains(&index))
                .map(|(n, _)| number(n))
                .collect();
            let name = format!("$group{}", index + 1);
            let masked = match within.is_empty() {
                true => cast(
                    Expr::Literal(ScalarValue::Null, None),
                    group.get_type(crossed.schema())?,
                ),
                false => datafusion::logical_expr::when(
                    set.clone().in_list(within, false),
                    group.clone(),
                )
                .end()?,
            };
            exprs.push(masked.alias_qualified(Some(qualifier.clone()), &name));
            keys.push(Expr::Column(Column::new(Some(qualifier.clone()), name)));
        }
        let plan = LogicalPlanBuilder::from(crossed).project(exprs)?.build()?;
        let rows = Rows {
            plan: Some(plan),
            ..rows
        };
        Ok((rows, Some(Expanded { keys, sets })))
    }

    /// Each subquery plans its own grouping sets. SQL functions can shadow the aliases.
    fn needs_having_window(&self, node: &avenger_sql_syntax::SyntaxNode) -> bool {
        if ast::Query::can_cast(node.kind()) {
            return false;
        }
        if ast::HavingClause::can_cast(node.kind()) {
            return true;
        }
        if let Some(names) = ast::CallExpr::cast(node.clone()).and_then(|call| call.path()?.names())
        {
            if matches!(names.as_slice(), [name] if name.eq_ignore_ascii_case("rasterize") || name.eq_ignore_ascii_case("geo_rasterize"))
                && self.temp_function(&names).is_none()
            {
                return false;
            }
            if matches!(names.as_slice(), [name] if crate::library::is_by(name))
                && self.temp_function(&names).is_none()
            {
                return true;
            }
        }
        node.children()
            .any(|child| self.needs_having_window(&child))
    }

    /// The rows of a pipe `AGGREGATE`: one row for each group of the group items, with the group
    /// columns, then the items, each an expression over aggregate functions and the group items.
    /// A suffix `ASC` or `DESC`, or `GROUP AND ORDER BY`, orders the rows by its item: the group
    /// items first, then the items.
    fn aggregate(&mut self, rows: Rows, op: &ast::PipeAggregate, range: TextRange) -> Rows {
        {
            let scope = Scope::of(&rows, "pipe AGGREGATE").aggregates();
            self.place(range, PlaceKind::AggregateItem, &scope, None);
            if let Some(group_by) = op.group_by() {
                let scope = Scope::of(&rows, "GROUP BY");
                self.place(
                    group_by.syntax().text_range(),
                    PlaceKind::GroupKey,
                    &scope,
                    None,
                );
            }
        }
        let rows = rows.unordered();
        // The mark calls of the items whose channels compute statistics, which the items record.
        let first_lifting = self.liftings.len();
        let group_by = op.group_by();
        let ascending = group_by
            .as_ref()
            .is_some_and(|group| group.and_kw().is_some());
        let mut ok = true;
        // The group expressions, each once, and for each grouping item, its sets of them: one set
        // of one expression for a group item, and the sets of a `ROLLUP`, a `CUBE`, `GROUPING
        // SETS` or `()`.
        let mut groups: Vec<Output> = Vec::new();
        let mut item_sets: Vec<Vec<Vec<usize>>> = Vec::new();
        let mut grouping = false;
        for item in group_by.iter().flat_map(|group| group.grouping_items()) {
            let item_range = item.syntax().text_range();
            match item {
                ast::GroupingItem::GroupItem(item) => {
                    let expr = item.expr();
                    if let Some(ast::Expr::Literal(literal)) = &expr {
                        if literal.kind() == Some(LiteralKind::Int) {
                            self.error(
                                item_range,
                                "GROUP BY ordinal not allowed in pipe AGGREGATE",
                            );
                            ok = false;
                            continue;
                        }
                    }
                    let order = suffix(item.order_suffix(), ascending);
                    if let Some(e) = expr.as_ref().filter(|e| self.read_selector(e)) {
                        if self.plural(e) && item.alias().is_some() {
                            self.error(item_range, "COLUMNS cannot take a single alias");
                            ok = false;
                            continue;
                        }
                        let scope = Scope::of(&rows, "GROUP BY");
                        let Some(values) = self.selected_items(e, scope) else {
                            ok = false;
                            continue;
                        };
                        for item_sel in values {
                            let (input, expr, record) =
                                (item_sel.name, item_sel.expr, item_sel.record);
                            ok &= self
                                .check_key(&expr, scope, item_range, "GROUP BY")
                                .is_some();
                            let (name, definition) = if item.alias().is_some() {
                                self.result_name(item.alias(), Some(e))
                            } else {
                                (input, Some(item_range))
                            };
                            let index = groups
                                .iter()
                                .position(|g| g.expr.as_ref() == Some(&expr))
                                .unwrap_or_else(|| {
                                    groups.push(Output {
                                        local_alias: item
                                            .alias()
                                            .is_some_and(|a| a.name().is_some()),
                                        expr: Some(expr),
                                        name,
                                        definition,
                                        order,
                                        range: item_range,
                                        record,
                                        raster_axes: None,
                                    });
                                    groups.len() - 1
                                });
                            item_sets.push(vec![vec![index]]);
                        }
                        continue;
                    }
                    let index = self.group_output(
                        &rows,
                        &mut groups,
                        expr,
                        item.alias(),
                        order,
                        item_range,
                    );
                    item_sets.push(vec![vec![index]]);
                }
                ast::GroupingItem::GroupingEmpty(_) => {
                    grouping = true;
                    item_sets.push(vec![Vec::new()]);
                }
                ast::GroupingItem::Rollup(rollup) => {
                    grouping = true;
                    let order = ascending.then_some((true, true));
                    let indices: Vec<usize> = (rollup.exprs())
                        .map(|expr| {
                            let at = expr.syntax().text_range();
                            self.group_output(&rows, &mut groups, Some(expr), None, order, at)
                        })
                        .collect();
                    item_sets.push(rollup_sets(&indices));
                }
                ast::GroupingItem::Cube(cube) => {
                    grouping = true;
                    let order = ascending.then_some((true, true));
                    let indices: Vec<usize> = (cube.exprs())
                        .map(|expr| {
                            let at = expr.syntax().text_range();
                            self.group_output(&rows, &mut groups, Some(expr), None, order, at)
                        })
                        .collect();
                    item_sets.push(cube_sets(&indices));
                }
                ast::GroupingItem::GroupingSets(sets) => {
                    grouping = true;
                    let order = ascending.then_some((true, true));
                    let mut all = Vec::new();
                    for set in sets.grouping_sets() {
                        let mut add = |pass: &mut Self, expr: ast::Expr| {
                            let at = expr.syntax().text_range();
                            pass.group_output(&rows, &mut groups, Some(expr), None, order, at)
                        };
                        match set {
                            ast::GroupingSet::GroupingEmpty(_) => all.push(Vec::new()),
                            ast::GroupingSet::Rollup(rollup) => {
                                let indices: Vec<usize> =
                                    rollup.exprs().map(|expr| add(self, expr)).collect();
                                all.extend(rollup_sets(&indices));
                            }
                            ast::GroupingSet::Cube(cube) => {
                                let indices: Vec<usize> =
                                    cube.exprs().map(|expr| add(self, expr)).collect();
                                all.extend(cube_sets(&indices));
                            }
                            // `(a, b)` is a set of two expressions.
                            ast::GroupingSet::Expr(ast::Expr::TupleExpr(tuple)) => {
                                let indices = tuple.exprs().map(|expr| add(self, expr)).collect();
                                all.push(indices);
                            }
                            ast::GroupingSet::Expr(expr) => {
                                let index = add(self, expr);
                                all.push(vec![index]);
                            }
                        }
                    }
                    item_sets.push(all);
                }
            }
        }
        // A repeated component evaluates a complete aggregate on the rows
        // of each key, even when its selection leaves no rows in that panel.
        let mut rows = rows;
        let mut panel_fields = Vec::new();
        if !groups.is_empty() && self.instance.is_none() {
            let roots = op
                .aggregate_items()
                .flat_map(|item| {
                    item.syntax()
                        .descendants()
                        .filter_map(ast::CallExpr::cast)
                        .collect::<Vec<_>>()
                })
                .filter(|call| self.is_component_call(call))
                .filter_map(|call| self.call_instance(&call))
                .collect::<Vec<_>>();
            if !roots.is_empty() {
                if grouping {
                    self.report(
                        group_by.as_ref().expect("grouping item").syntax().text_range(),
                        "Repeated components and tools do not support ROLLUP, CUBE or GROUPING SETS",
                    )
                    .help("Group by named panel columns and compute totals in a separate query");
                    return rows.fail();
                }
                let keys = groups
                    .iter()
                    .map(|g| (g.name.clone(), g.expr.clone()))
                    .collect::<Vec<_>>();
                let Some(fields) = self.panel_rows(roots, &mut rows, &keys, range) else {
                    return rows.fail();
                };
                panel_fields = fields;
            }
        }
        // Each panel runs an ungrouped aggregate. Its key still belongs to
        // the output, including any ordering applied after joining the panels.
        let output_groups = groups;
        let groups = &output_groups[panel_fields.len()..];
        let group_keys: Vec<Expr> = groups.iter().filter_map(|g| g.expr.clone()).collect();
        // A key that is a column of the input, as it is, keeps the column's description.
        let group_descriptions: Vec<Option<Arc<str>>> = (groups.iter())
            .map(|group| {
                (group.expr.as_ref())
                    .and_then(|expr| rows::carried_description(&rows.columns, &rows.vars, expr))
            })
            .collect();
        let group_records: Vec<Option<usize>> = (groups.iter())
            .map(|group| {
                (group.expr.as_ref())
                    .and_then(|expr| rows::carried_record(&rows.columns, &rows.vars, expr))
            })
            .collect();
        // `HAVING MAX` and `HAVING MIN` take the extreme of each grouping set over its own keys,
        // so the rows of grouping sets expand to a copy for each set.
        let having = grouping
            && op
                .aggregate_items()
                .any(|item| self.needs_having_window(item.syntax()));
        let (rows, expanded) = match having && group_keys.len() == groups.len() {
            true => match self.expand_grouping_sets(rows.clone(), &group_keys, &item_sets) {
                Ok(expansion) => expansion,
                Err(error) => {
                    self.datafusion_error(range, error);
                    return rows.fail();
                }
            },
            false => (rows, None),
        };
        // The group keys over which `HAVING MAX` and `HAVING MIN` find their extremes.
        let item_keys = match &expanded {
            Some(expanded) => Some(expanded.keys.as_slice()),
            None => (!grouping).then_some(group_keys.as_slice()),
        };
        // The subqueries of the items over `GROUP ROWS` read the rows of the input.
        let frame_keys = groups.iter().map(|group| group.expr.clone()).collect();
        self.begin_group_rows(&rows, frame_keys);
        let inputs = std::cell::RefCell::new(Vec::new());
        let item_scope = |clause| Scope {
            having_inputs: (!grouping).then_some(&inputs),
            ..Scope::of(&rows, clause).aggregates().grouped(item_keys)
        };
        let saved_raster_domains = self.raster_domains.replace(Vec::new());
        let mut lod_group_names = Vec::new();
        let mut lod_group_exprs = Vec::new();
        let mut lod_group_cols = Vec::new();
        for (i, group) in groups.iter().enumerate() {
            let Some(expr) = group.expr.clone() else {
                continue;
            };
            let definition = if !group.local_alias {
                match &expr {
                    Expr::Column(c) => rows
                        .columns
                        .iter()
                        .chain(rows.vars.iter().flat_map(|v| &v.columns))
                        .find(|col| col.column == *c)
                        .and_then(|col| col.definition)
                        .or(group.definition),
                    _ => group.definition,
                }
            } else {
                group.definition
            };
            let ty = rows
                .plan
                .as_ref()
                .and_then(|plan| expr.to_field(plan.schema()).ok())
                .map(|(_, field)| (*field).clone());
            lod_group_names.push(group.name.clone());
            lod_group_exprs.push(expr);
            lod_group_cols.push(super::Column {
                name: group.name.clone(),
                qualifiers: Vec::new(),
                definition,
                ty,
                description: group_descriptions[i].as_deref().map(str::to_string),
            });
        }
        let saved_lod = self.begin_lod(
            lod_group_names.clone(),
            lod_group_exprs.clone(),
            lod_group_cols,
            !panel_fields.is_empty(),
        );
        let mut items = Vec::new();
        for item in op.aggregate_items() {
            let item_range = item.syntax().text_range();
            let expr = item.expr();
            // `expression.*` of an aggregate's struct: an item for each field.
            if let Some(wildcard) = item.wildcard() {
                let scope = item_scope("pipe AGGREGATE");
                let fields = expr
                    .as_ref()
                    .and_then(|expr| self.expr(expr, scope))
                    .and_then(|base| self.struct_items(base, item_range, item_range, scope))
                    .and_then(|fields| self.except_replace(fields, &wildcard, scope));
                let Some(fields) = fields else {
                    ok = false;
                    continue;
                };
                for (field, _) in fields {
                    let Item::Compute {
                        name,
                        expr,
                        definition,
                    } = field
                    else {
                        continue;
                    };
                    items.push(Output {
                        local_alias: false,
                        expr: Some(expr),
                        name,
                        definition,
                        order: None,
                        range: item_range,
                        record: None,
                        raster_axes: None,
                    });
                }
                continue;
            }
            let (name, definition) = self.result_name(item.alias(), expr.as_ref());
            let scope = item_scope(AGGREGATE_ITEMS);
            let record = (expr.as_ref()).and_then(|expr| self.record_of(expr, scope));
            let raster_axes = (expr.as_ref()).and_then(|expr| self.raster_axes_of(expr, scope));
            let planned = expr.and_then(|expr| self.expr(&expr, scope));
            if let (Some(expr), Some(order)) = (&planned, item.order_suffix()) {
                self.check_key(
                    expr,
                    scope,
                    order.syntax().text_range(),
                    "AGGREGATE ordering",
                );
            }
            items.push(Output {
                local_alias: item.alias().is_some_and(|a| a.name().is_some()),
                expr: planned,
                name,
                definition,
                order: suffix(item.order_suffix(), false),
                range: item_range,
                record,
                raster_axes,
            });
        }
        let raster_domains =
            std::mem::replace(&mut self.raster_domains, saved_raster_domains).unwrap_or_default();
        let mut lods = self.end_lod(saved_lod);
        let mut coarser_lods = Vec::new();
        if !lods.is_empty() {
            if grouping {
                for lod in &lods {
                    self.error(
                        lod.clause_range,
                        "Inline GROUP BY in aggregate calls cannot be combined with GROUPING SETS, ROLLUP, or CUBE",
                    );
                }
                ok = false;
            } else {
                let mut base_map = std::collections::HashMap::new();
                for lod in &mut lods {
                    if !self.resolve_pipe_grain(lod, &lod_group_names, &lod_group_exprs) {
                        ok = false;
                        continue;
                    }
                    match lod.resolved {
                        Some(super::lod::ResolvedGrain::Base) => {
                            match super::lod::patch_lod_having(lod.agg_expr.clone(), &group_keys) {
                                Ok(patched) => {
                                    base_map.insert(lod.placeholder_id.clone(), patched);
                                }
                                Err(error) => {
                                    self.datafusion_error(lod.clause_range, error);
                                    ok = false;
                                }
                            }
                        }
                        Some(super::lod::ResolvedGrain::Coarser(_)) => {
                            coarser_lods.push(lod.clone());
                        }
                        None => {}
                    }
                }
                if !base_map.is_empty() {
                    for item in &mut items {
                        if let Some(expr) = item.expr.take() {
                            match super::lod::substitute_placeholders(expr, &base_map) {
                                Ok(expr) => item.expr = Some(expr),
                                Err(error) => {
                                    self.datafusion_error(item.range, error);
                                    ok = false;
                                }
                            }
                        }
                    }
                }
            }
        }
        // Hoist auto-fitted `rasterize(...)` axis domains to a single shared 1-row aggregate
        // qualifier, replacing temporary placeholders in the items immediately so none escape.
        let dom_alias = (!raster_domains.is_empty()).then(|| {
            let alias = self
                .qualifiers
                .fresh("__raster_domains")
                .table()
                .to_string();
            for item in &mut items {
                let Some(expr) = item.expr.take() else {
                    continue;
                };
                let replaced = expr.transform_up(|expr| match expr {
                    Expr::Placeholder(ref p) => {
                        if let Some(entry) = raster_domains
                            .iter()
                            .find(|entry| entry.placeholder_id == p.id)
                        {
                            Ok(Transformed::yes(Expr::Column(Column::new(
                                Some(alias.clone()),
                                entry.column_name.clone(),
                            ))))
                        } else {
                            Ok(Transformed::no(expr))
                        }
                    }
                    other => Ok(Transformed::no(other)),
                });
                item.expr = replaced.ok().map(|replaced| replaced.data);
            }
            alias
        });
        // Each subquery over `GROUP ROWS` reads a column of the node of the subqueries, which
        // joins the aggregate by the keys.
        let frame = self.end_group_rows();
        let group_alias = match frame.subqueries.is_empty() {
            true => None,
            false => {
                let alias = self.qualifiers.fresh("__grouped").table().to_string();
                let exprs = items.iter_mut().map(|item| item.expr.take()).collect();
                match self.group_rows_items(&frame, exprs, &alias, grouping) {
                    Some(exprs) => {
                        for (item, expr) in items.iter_mut().zip(exprs) {
                            item.expr = expr;
                        }
                    }
                    None => ok = false,
                }
                Some(alias)
            }
        };
        // Each mark call that computes statistics plans as a branch, whose mark column stands in
        // for the call in the items.
        let liftings = self.liftings.split_off(first_lifting);
        let mut branches: Vec<(Lifting, String)> = Vec::new();
        if !liftings.is_empty() {
            fn target(lifting: &Lifting) -> &Expr {
                lifting.placeholder.as_ref().unwrap_or(&lifting.mark)
            }
            for item in &mut items {
                let Some(expr) = item.expr.take() else {
                    continue;
                };
                let replaced = expr.transform_up(|expr| {
                    let Some(lifting) = liftings.iter().find(|lifting| target(lifting) == &expr)
                    else {
                        return Ok(Transformed::no(expr));
                    };
                    let alias = match branches.iter().find(|(known, _)| target(known) == &expr) {
                        Some((_, alias)) => alias.clone(),
                        None => {
                            let alias = format!("__lifting_{}", branches.len());
                            branches.push((lifting.clone(), alias.clone()));
                            alias
                        }
                    };
                    let column = Column::new(Some(alias), "__mark");
                    Ok(Transformed::yes(Expr::Column(column)))
                });
                item.expr = replaced.ok().map(|replaced| replaced.data);
            }
        }
        let lifted = |expr: &Expr| {
            (expr.column_refs().iter()).any(|column| {
                (column.relation.as_ref()).is_some_and(|relation| {
                    relation.table().starts_with("__lifting_")
                        || group_alias.as_deref() == Some(relation.table())
                })
            })
        };
        let names: Vec<Col> = (output_groups.iter().chain(&items))
            .map(|output| Col {
                origins: output
                    .expr
                    .as_ref()
                    .and_then(|e| {
                        let e = match e {
                            Expr::Cast(c) => &*c.expr,
                            other => other,
                        };
                        if let Expr::Column(c) = e {
                            rows.columns
                                .iter()
                                .chain(rows.vars.iter().flat_map(|v| &v.columns))
                                .find(|col| col.column == *c)
                        } else {
                            None
                        }
                    })
                    .map(|c| c.projected_origins(&output.name, output.local_alias))
                    .unwrap_or_default(),
                name: output.name.clone(),
                column: Column::from_name(output.name.clone()),
                definition: output.definition,
                description: None,
                record: None,
                open_bound: None,
            })
            .collect();
        let failed = || Rows::failed(names.clone(), Vec::new());
        // Once for each item: the fields of an item's `.*` share its text.
        let mut reported = HashSet::new();
        for item in &items {
            if let Some(expr) = &item.expr {
                if find_aggregate_exprs([expr]).is_empty()
                    && !super::lod::has_placeholder(expr)
                    && !lifted(expr)
                    && !frame
                        .field_only_calls
                        .iter()
                        .any(|call| item.range.contains_range(*call))
                    && reported.insert(item.range)
                {
                    self.error(
                        item.range,
                        "Pipe AGGREGATE cannot include non-aggregate expressions",
                    );
                    ok = false;
                }
            }
        }
        let all = output_groups
            .iter()
            .chain(&items)
            .all(|output| output.expr.is_some());
        let (Some(plan), true, true) = (rows.plan.clone(), ok, all) else {
            return failed();
        };
        let fit_input = plan.clone();
        let dom_plan = match &dom_alias {
            Some(alias) => {
                let fit_plan = LogicalPlanBuilder::from(fit_input)
                    .aggregate(
                        Vec::<Expr>::new(),
                        raster_domains
                            .iter()
                            .map(|d| d.summary.clone().alias(&d.summary_name)),
                    )
                    .and_then(|b| {
                        b.project(
                            raster_domains
                                .iter()
                                .map(|d| d.domain.clone().alias(&d.column_name)),
                        )
                    })
                    .and_then(|b| b.alias(alias.clone()))
                    .and_then(|b| b.build());
                match fit_plan {
                    Ok(fit_plan) => Some(shared(fit_plan)),
                    Err(error) => {
                        self.datafusion_error(range, error);
                        return failed();
                    }
                }
            }
            None => None,
        };
        // The branches, coarser LOD grains, and the node of `GROUP ROWS` read one run of the
        // input with the other items.
        let plan = match branches.is_empty() && group_alias.is_none() && coarser_lods.is_empty() {
            true => plan,
            false => shared(plan),
        };
        let lifting_input = plan.clone();
        if group_alias.is_some() && self.correlated_group_rows(&frame, &lifting_input) {
            return failed();
        }
        let inputs = inputs.into_inner();
        let plan = if inputs.is_empty() {
            plan
        } else {
            let columns = plan.schema().columns().into_iter().map(Expr::Column);
            match LogicalPlanBuilder::from(plan)
                .project(columns.chain(inputs))
                .and_then(|b| b.build())
            {
                Ok(plan) => plan,
                Err(error) => {
                    self.datafusion_error(range, error);
                    return failed();
                }
            }
        };
        // The windows of `HAVING MAX` and `HAVING MIN`, which a window node computes before the
        // aggregate.
        let windows = find_window_exprs(items.iter().filter_map(|item| item.expr.as_ref()));
        let plan = match windows.is_empty() {
            true => plan,
            false => match LogicalPlanBuilder::window_plan(plan, windows.clone()) {
                Ok(plan) => {
                    for item in &mut items {
                        let expr = item.expr.take().expect("an item");
                        match rows::rebase(expr, &windows) {
                            Ok(expr) => item.expr = Some(expr),
                            Err(error) => {
                                self.datafusion_error(item.range, error);
                                return failed();
                            }
                        }
                    }
                    plan
                }
                Err(error) => {
                    self.datafusion_error(range, error);
                    return failed();
                }
            },
        };
        if let Some(expanded) = &expanded {
            for item in &mut items {
                let expr = item.expr.take().expect("an item");
                match expanded_grouping(expr, &group_keys, expanded) {
                    Ok(expr) => item.expr = Some(expr),
                    Err(error) => {
                        self.datafusion_error(item.range, error);
                        return failed();
                    }
                }
            }
        }
        let item_exprs: Vec<Expr> = items
            .iter()
            .map(|item| item.expr.clone().expect("an item"))
            .collect();
        let aggregates = find_aggregate_exprs(&item_exprs);
        // The group expressions, each once, as `group_output` adds them.
        let keys: Vec<Expr> = (groups.iter())
            .map(|group| group.expr.clone().expect("a group"))
            .collect();
        // A grouping item other than an expression groups by the sets of the cross product of the
        // items' sets, and the aggregate adds a column of the grouping id after the group columns.
        let group_exprs = match (&expanded, grouping) {
            (Some(expanded), _) => expanded.keys.clone(),
            (None, false) => keys.clone(),
            (None, true) => {
                let sets = cross_sets(&item_sets);
                let sets = (sets.into_iter())
                    .map(|set| set.into_iter().map(|index| keys[index].clone()).collect())
                    .collect();
                vec![Expr::GroupingSet(GroupingSet::GroupingSets(sets))]
            }
        };
        // When every item is a branch, a GROUP ROWS subquery or a field-only
        // component, keep one output row even if the input is empty.
        let (planned_aggregates, agg_aliases) =
            if aggregates.is_empty() && group_exprs.is_empty() && !items.is_empty() {
                (vec![count_all().alias("__rows")], Vec::new())
            } else {
                rows::alias_exprs(&aggregates, "__agg_")
            };
        // A chart drawn entirely from state needs one row even on empty input.
        // Its body already reads the source. Avoid a second scan just to count it.
        let plan = if aggregates.is_empty()
            && group_exprs.is_empty()
            && !frame.field_only_calls.is_empty()
            && group_alias.is_none()
            && branches.is_empty()
        {
            LogicalPlanBuilder::empty(true).build().expect("one row")
        } else {
            plan
        };
        // Put the 1-row domain plan on the LEFT so CrossJoinExec buffers only that single row and
        // streams the input partitions in parallel.
        let plan = match &dom_plan {
            Some(dom_plan) => match LogicalPlanBuilder::from(dom_plan.clone())
                .cross_join(plan)
                .and_then(|b| b.build())
            {
                Ok(plan) => plan,
                Err(error) => {
                    self.datafusion_error(range, error);
                    return failed();
                }
            },
            None => plan,
        };
        let plan = LogicalPlanBuilder::from(plan)
            .aggregate(group_exprs.clone(), planned_aggregates)
            .and_then(|b| b.build());
        let mut plan: LogicalPlan = match plan {
            Ok(plan) => plan,
            Err(error) => {
                self.datafusion_error(range, error);
                return failed();
            }
        };
        // Join coarser-grain LOD aggregates before mark branches / GROUP ROWS / domains so
        // `plan.schema().columns()[..keys.len()]` matches `keys`.
        if !coarser_lods.is_empty() {
            let base_group_cols: Vec<Column> = plan.schema().columns()[..keys.len()].to_vec();
            let joined = super::lod::join_coarser(
                plan,
                lifting_input.clone(),
                &keys,
                &base_group_cols,
                &coarser_lods,
                &mut self.qualifiers,
            );
            let lod_map = match joined {
                Ok((joined, map)) => {
                    plan = joined;
                    map
                }
                Err(error) => {
                    self.datafusion_error(range, error);
                    return failed();
                }
            };
            for item in &mut items {
                let expr = item.expr.take().expect("an item");
                match super::lod::substitute_placeholders(expr, &lod_map) {
                    Ok(expr) => item.expr = Some(expr),
                    Err(error) => {
                        self.datafusion_error(item.range, error);
                        return failed();
                    }
                }
            }
        }
        // Each branch joins the aggregate on the groups (or its mark-level subset), `NULL` equal
        // to `NULL`.
        for (lifting, alias) in &mut branches {
            let branch_keys: Vec<Expr> = match &lifting.outer_grain {
                None => keys.clone(),
                Some(indices) => indices.iter().map(|&i| keys[i].clone()).collect(),
            };
            let joined = lifting::branch(
                lifting_input.clone(),
                &branch_keys,
                lifting,
                alias,
                &mut self.qualifiers,
            )
            .and_then(|(branch, filled)| {
                lifting.printed.filled = filled;
                let builder = LogicalPlanBuilder::from(plan.clone());
                let builder = match branch_keys.is_empty() {
                    true => builder.cross_join(branch)?,
                    false => {
                        let left: Vec<Column> = match &lifting.outer_grain {
                            None => plan.schema().columns()[..keys.len()].to_vec(),
                            Some(indices) => indices
                                .iter()
                                .map(|&i| plan.schema().columns()[i].clone())
                                .collect(),
                        };
                        let right: Vec<Column> = (0..branch_keys.len())
                            .map(|index| {
                                Column::new(Some(alias.clone()), format!("__group_{index}"))
                            })
                            .collect();
                        builder.join_detailed(
                            branch,
                            JoinType::Left,
                            (left, right),
                            None,
                            NullEquality::NullEqualsNull,
                        )?
                    }
                };
                builder.build()
            });
            plan = match joined {
                Ok(plan) => plan,
                Err(error) => {
                    self.datafusion_error(range, error);
                    return failed();
                }
            };
        }
        if let Some(alias) = &group_alias {
            let joined =
                group_rows::join_group_rows(plan, lifting_input.clone(), &keys, frame, alias);
            plan = match joined {
                Ok(plan) => plan,
                Err(error) => {
                    self.datafusion_error(range, error);
                    return failed();
                }
            };
        }
        // Keep the aggregate output on the LEFT so `output[..keys.len()]` indices stay aligned
        // with `group_exprs` below.
        if let Some(dom_plan) = dom_plan {
            let joined = LogicalPlanBuilder::from(plan)
                .cross_join(dom_plan)
                .and_then(|b| b.build());
            plan = match joined {
                Ok(plan) => plan,
                Err(error) => {
                    self.datafusion_error(range, error);
                    return failed();
                }
            };
        }
        if !branches.is_empty() {
            self.record_lifted(op, range, &output_groups, &items, &branches);
        }
        let output: Vec<Column> = (plan.schema().columns().into_iter())
            .filter(|column| column.name != Aggregate::INTERNAL_GROUPING_ID)
            .collect();
        // The distinct group expressions in the order of the aggregate's output.
        let group_exprs: Vec<Expr> = match grouping_set_to_exprlist(&group_exprs) {
            Ok(exprs) => exprs.into_iter().cloned().collect(),
            Err(error) => {
                self.datafusion_error(range, error);
                return failed();
            }
        };
        let mut projection: Vec<_> = output_groups
            .iter()
            .zip(panel_fields)
            .map(|(group, expr)| Item::Compute {
                name: group.name.clone(),
                definition: group.definition,
                expr,
            })
            .collect();
        let mut keys = Vec::new();
        for (number, group) in groups.iter().enumerate() {
            let expr = group.expr.as_ref().expect("a group");
            // An expanded aggregate groups by the number of the set, then each group expression.
            let index = match &expanded {
                Some(_) => number + 1,
                None => group_exprs
                    .iter()
                    .position(|e| e == expr)
                    .expect("a group expression"),
            };
            let column = output[index].clone();
            let key = Col {
                origins: Vec::new(),
                name: group.name.clone(),
                column: column.clone(),
                definition: group.definition,
                description: group_descriptions[number].clone(),
                record: group_records[number],
                open_bound: None,
            };
            keys.push(key.clone());
            projection.push(match expr {
                Expr::Column(c) if c.name == group.name => Item::Carry(key),
                _ => Item::Compute {
                    name: group.name.clone(),
                    expr: Expr::Column(column),
                    definition: group.definition,
                },
            });
        }
        let grouped: Vec<(Expr, Column)> = match &expanded {
            Some(expanded) => (expanded.keys[..1].iter().chain(&group_keys))
                .cloned()
                .zip(output.iter().cloned())
                .collect(),
            None => group_exprs
                .iter()
                .cloned()
                .zip(output.iter().cloned())
                .collect(),
        };
        for item in &items {
            let expr = item.expr.clone().expect("an item");
            let rebased =
                rows::rebase_aliased(expr, &agg_aliases).and_then(|expr| regroup(expr, &grouped));
            let rebased = match rebased {
                Ok(expr) => expr,
                Err(error) => {
                    self.datafusion_error(item.range, error);
                    return failed();
                }
            };
            if let Some(column) = rebased
                .column_refs()
                .into_iter()
                .find(|c| !output.contains(c))
            {
                self.error(
                    item.range,
                    format!(
                        "The item reads the column {}, which is neither grouped nor aggregated",
                        column.name
                    ),
                );
                return failed();
            }
            projection.push(Item::Compute {
                name: item.name.clone(),
                expr: rebased,
                definition: item.definition,
            });
        }
        // The keys, by which a projection of a key under another name keeps its description.
        let aggregated = Rows::new(plan, keys, Vec::new());
        let mut rows = self.projected(aggregated, projection, false, false, range);
        for (col, original) in rows.columns.iter_mut().zip(&names) {
            col.origins.clone_from(&original.origins);
        }
        let outputs = output_groups.iter().chain(&items);
        for (output, col) in outputs.clone().zip(&mut rows.columns) {
            col.record = col.record.or(output.record);
            if let Some(axes) = output.raster_axes {
                self.raster_axis_records.insert(col.column.clone(), axes);
            }
        }
        rows.order = outputs
            .zip(&rows.columns)
            .filter_map(|(output, col)| {
                let (asc, nulls_first) = output.order?;
                Some(SortExpr::new(
                    Expr::Column(col.column.clone()),
                    asc,
                    nulls_first,
                ))
            })
            .collect();
        rows
    }
}

/// A column of the output of a pipe `AGGREGATE`: a group expression or an item.
struct Output {
    local_alias: bool,
    expr: Option<Expr>,
    name: String,
    definition: Option<TextRange>,
    order: Option<(bool, bool)>,
    range: TextRange,
    /// The record that an item's value carries, as [`Pass::record_of`] finds it.
    record: Option<usize>,
    /// Carried `(x, y)` axis records for a `rasterize(...)` item.
    raster_axes: Option<(Option<usize>, Option<usize>)>,
}

/// The grouping sets of the cross product of the sets of each grouping item, as indices of the
/// group expressions.
fn cross_sets(item_sets: &[Vec<Vec<usize>>]) -> Vec<Vec<usize>> {
    let mut sets: Vec<Vec<usize>> = vec![Vec::new()];
    for item in item_sets {
        sets = (sets.iter())
            .flat_map(|set| {
                item.iter().map(move |more| {
                    let mut set = set.clone();
                    for index in more {
                        if !set.contains(index) {
                            set.push(*index);
                        }
                    }
                    set
                })
            })
            .collect();
    }
    sets
}

/// The rows of grouping sets, expanded for `HAVING MAX` and `HAVING MIN`, whose extremes each
/// grouping set takes over its own keys: a copy of each row for each grouping set, with the
/// number of the set and each group expression, `NULL` outside the set.
struct Expanded {
    /// The number of the set, then each group expression of the copy.
    keys: Vec<Expr>,
    sets: Vec<Vec<usize>>,
}

/// `GROUPING(x)` of `expr` as a test of the number of the grouping set, in an expanded aggregate:
/// 1 where the set leaves `x` out.
fn expanded_grouping(expr: Expr, groups: &[Expr], expanded: &Expanded) -> Result<Expr> {
    use datafusion::common::tree_node::{Transformed, TreeNode};
    expr.transform_down(|e| {
        let Expr::AggregateFunction(function) = &e else {
            return Ok(Transformed::no(e));
        };
        if function.func.name() != "grouping" {
            return Ok(Transformed::no(e));
        }
        let Some(index) = groups
            .iter()
            .position(|g| Some(g) == function.params.args.first())
        else {
            return Ok(Transformed::no(e));
        };
        let without: Vec<Expr> = (expanded.sets.iter().enumerate())
            .filter(|(_, set)| !set.contains(&index))
            .map(|(number, _)| Expr::Literal(ScalarValue::Int64(Some(number as i64)), None))
            .collect();
        let one = Expr::Literal(ScalarValue::Int32(Some(1)), None);
        let zero = Expr::Literal(ScalarValue::Int32(Some(0)), None);
        let test = match without.is_empty() {
            true => zero,
            false => datafusion::logical_expr::when(
                expanded.keys[0].clone().in_list(without, false),
                one,
            )
            .otherwise(zero)?,
        };
        Ok(Transformed::yes(test))
    })
    .map(|t| t.data)
}

/// The sets of `ROLLUP (a, b, ...)`: each prefix of its expressions, from all of them to none.
fn rollup_sets(indices: &[usize]) -> Vec<Vec<usize>> {
    (0..=indices.len())
        .rev()
        .map(|n| indices[..n].to_vec())
        .collect()
}

/// The sets of `CUBE (a, b, ...)`: each subset of its expressions, from all of them to none.
fn cube_sets(indices: &[usize]) -> Vec<Vec<usize>> {
    let n = indices.len();
    (0..1usize << n)
        .rev()
        .map(|mask| {
            (indices.iter().enumerate())
                .filter(|(bit, _)| mask & (1 << (n - 1 - bit)) != 0)
                .map(|(_, index)| *index)
                .collect()
        })
        .collect()
}

/// `expr` with each group expression of `grouped` written as its column of the aggregate's
/// output, so an item reads a group item, as `SUM(x) + y GROUP BY y` does.
pub(super) fn regroup(expr: Expr, grouped: &[(Expr, Column)]) -> Result<Expr> {
    use datafusion::common::tree_node::{Transformed, TreeNode};
    expr.transform_down(|e| match grouped.iter().find(|(group, _)| *group == e) {
        Some((_, column)) => Ok(Transformed::yes(Expr::Column(column.clone()))),
        None => Ok(Transformed::no(e)),
    })
    .map(|t| t.data)
}

impl Pass<'_> {
    /// Records the text of the `AGGREGATE` `op` at `range`, whose `branches` are lifted calls, for
    /// the printer of the stages: its input, its groups, and each item with its aggregates and its
    /// lifted calls.
    fn record_lifted(
        &mut self,
        op: &ast::PipeAggregate,
        range: TextRange,
        groups: &[Output],
        items: &[Output],
        branches: &[(Lifting, String)],
    ) {
        let Some(start) = print::query_start(op.syntax()) else {
            return;
        };
        let expressions: Vec<ast::Expr> = op
            .aggregate_items()
            .filter_map(|item| item.expr())
            .collect();
        let mut printed = Vec::new();
        for item in items {
            let Some(expr) = expressions
                .iter()
                .find(|expr| item.range.contains_range(expr.syntax().text_range()))
            else {
                continue;
            };
            let calls: Vec<print::PrintedCall> = (branches.iter())
                .map(|(lifting, _)| lifting.printed.clone())
                .filter(|call| expr.syntax().text_range().contains_range(call.range))
                .collect();
            let aggregates = print::aggregates(
                expr,
                &calls,
                self.library,
                &|names| self.imported_builtin_function(names),
                &|call| self.is_aggregate_component(call),
            );
            printed.push(print::PrintedItem {
                range: expr.syntax().text_range(),
                name: item.name.clone(),
                aggregates,
                calls,
            });
        }
        self.lifted.push(print::LiftedOperator {
            range,
            input: TextRange::new(start, range.start()),
            groups: groups
                .iter()
                .map(|group| (group.range, group.name.clone()))
                .collect(),
            items: printed,
        });
    }
}

/// The description of the column `name` among `descriptions`, the descriptions of the columns of
/// a table.
/// The description of the column of `options`.
fn described(options: Option<&ColumnOptions>) -> Option<Arc<str>> {
    (options?.description.as_deref()).map(Arc::from)
}

fn diff_columns(input: &Rows, output: &Rows, roots: &mut Vec<String>) {
    for in_col in &input.columns {
        if in_col.name.is_empty() {
            continue;
        }
        let unchanged = output.columns.iter().any(|out_col| {
            out_col.column == in_col.column && out_col.name.eq_ignore_ascii_case(&in_col.name)
        });
        if !unchanged {
            roots.push(in_col.name.clone());
        }
    }
    for out_col in &output.columns {
        if out_col.name.is_empty() {
            continue;
        }
        let unchanged = input.columns.iter().any(|in_col| {
            in_col.column == out_col.column && in_col.name.eq_ignore_ascii_case(&out_col.name)
        });
        if !unchanged {
            roots.push(out_col.name.clone());
        }
    }
    for in_var in &input.vars {
        if !in_var.name.is_empty() && !output.vars.contains(in_var) {
            roots.push(in_var.name.clone());
        }
    }
    for out_var in &output.vars {
        if !out_var.name.is_empty() && !input.vars.contains(out_var) {
            roots.push(out_var.name.clone());
        }
    }
}

/// Shadow pipe `CASE` narrowings for any column/range-variable root overwritten, dropped,
/// renamed, or replaced by `operator`.
fn shadow_pipe_operator_narrowings(
    narrow: &mut super::narrow::Narrowings,
    operator: &ast::PipeOperator,
    input: &Rows,
    output: &Rows,
) {
    let mut roots: Vec<String> = Vec::new();
    match operator {
        ast::PipeOperator::PipeWhere(_)
        | ast::PipeOperator::PipeOrderBy(_)
        | ast::PipeOperator::PipeLimit(_)
        | ast::PipeOperator::PipeDistinct(_)
        | ast::PipeOperator::PipeSample(_)
        | ast::PipeOperator::PipeWith(_) => return,
        ast::PipeOperator::PipeSet(_)
        | ast::PipeOperator::PipeDrop(_)
        | ast::PipeOperator::PipeExtend(_)
        | ast::PipeOperator::PipeCase(_)
        | ast::PipeOperator::PipeIf(_) => {
            diff_columns(input, output, &mut roots);
        }
        ast::PipeOperator::PipeRename(_) => {
            let mut counts: std::collections::HashMap<String, usize> =
                std::collections::HashMap::new();
            for col in &output.columns {
                if !col.name.is_empty() {
                    *counts.entry(col.name.to_ascii_lowercase()).or_default() += 1;
                }
            }
            let var_names: std::collections::BTreeSet<String> = input
                .vars
                .iter()
                .chain(&output.vars)
                .filter(|v| !v.name.is_empty())
                .map(|v| v.name.to_ascii_lowercase())
                .collect();
            let ambiguous_targets: std::collections::BTreeSet<String> = counts
                .into_iter()
                .filter_map(|(k, n)| (n > 1).then_some(k))
                .collect();
            let renames: Vec<(String, String)> = input
                .columns
                .iter()
                .zip(&output.columns)
                .filter(|(in_col, out_col)| {
                    !in_col.name.is_empty()
                        && !out_col.name.is_empty()
                        && !in_col.name.eq_ignore_ascii_case(&out_col.name)
                        && !var_names.contains(&in_col.name.to_ascii_lowercase())
                })
                .map(|(in_col, out_col)| (in_col.name.clone(), out_col.name.clone()))
                .collect();
            narrow.rename_columns(&renames, &ambiguous_targets);
            return;
        }
        ast::PipeOperator::PipeAs(_) => {
            let old_vars: Vec<&str> = input.vars.iter().map(|v| v.name.as_str()).collect();
            let new_vars: Vec<&str> = output.vars.iter().map(|v| v.name.as_str()).collect();
            narrow.shadow(old_vars.into_iter().chain(new_vars));
            if let [new_var] = output.vars.as_slice() {
                if new_var.value.is_none() && !new_var.name.is_empty() {
                    let col_names: Vec<String> = output
                        .columns
                        .iter()
                        .filter(|c| !c.name.is_empty())
                        .map(|c| c.name.clone())
                        .collect();
                    narrow.mirror_into_var(&new_var.name, &col_names);
                }
            }
            return;
        }
        ast::PipeOperator::PipeJoin(op) => {
            let right_or_full = op
                .join_op()
                .is_some_and(|j| j.right_kw().is_some() || j.full_kw().is_some());
            if right_or_full {
                for col in &input.columns {
                    if !col.name.is_empty() {
                        roots.push(col.name.clone());
                    }
                }
                for var in &input.vars {
                    roots.push(var.name.clone());
                }
            }
            diff_columns(input, output, &mut roots);
        }
        _ => {
            // Row-replacing operators (SELECT, AGGREGATE, PIVOT, UNPIVOT, CALL, SET OP, etc.):
            // shadow all input and output column/range-var names (leaving unshadowed script vars).
            for col in input.columns.iter().chain(&output.columns) {
                if !col.name.is_empty() {
                    roots.push(col.name.clone());
                }
            }
            for var in input.vars.iter().chain(&output.vars) {
                roots.push(var.name.clone());
            }
        }
    }
    narrow.shadow(roots.iter().map(String::as_str));
}
