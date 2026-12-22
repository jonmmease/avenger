//! Resolve declarations once. A reader carries its source definition in the
//! same typed placeholder as a raw unread scan. A declaration is never a table.
use super::{model::Definition, query::alias_name, rows::Rows, NewEvents, Pass, StatementPlan};
use avenger_sql_syntax::{
    ast::{self, AstNode},
    SyntaxKind as K, TextRange,
};
use avenger_streaming::declaration::{MatchOutput, Recognition, Stream};
use datafusion::{
    arrow::datatypes::{DataType, Field, Schema},
    common::tree_node::{TreeNode, TreeNodeRecursion},
    common::ExprSchema,
    datasource::empty::EmptyTable,
    logical_expr::{Expr, LogicalPlan, LogicalPlanBuilder, Volatility},
};
use std::{collections::HashSet, sync::Arc};

#[derive(Clone, Default)]
pub(super) struct Streams {
    definitions: Vec<(TextRange, Arc<Stream>)>,
    pub(super) reader: Option<String>,
    pub(super) descriptions: Vec<(TextRange, String)>,
}

struct Input {
    rows: Rows,
    inputs: Vec<Arc<Stream>>,
    align: Vec<LogicalPlan>,
}

impl Pass<'_> {
    pub(super) fn stream_named(&self, name: &str) -> Option<(TextRange, Arc<Stream>)> {
        self.streams
            .definitions
            .iter()
            .find(|(_, s)| s.name.eq_ignore_ascii_case(name))
            .cloned()
    }

    pub(super) fn stream_reference(&mut self, path: &ast::Path) -> Option<Arc<Stream>> {
        let names = path.names()?;
        let at = path.syntax().text_range();
        let name = names.join(".");
        let key = self.read_table(&name);
        if key.as_ref().is_some_and(|key| {
            self.waiting_tables
                .iter()
                .any(|n| n.eq_ignore_ascii_case(key))
        }) {
            self.waited = true;
            return None;
        }
        if let Some((definition, stream)) = key.and_then(|key| self.stream_named(&key)) {
            self.use_name(
                at,
                Definition::Query {
                    name: stream.name.clone(),
                    definition: Some(definition),
                },
            );
            return Some(stream);
        }
        self.error(at, format!("Expected an earlier event stream named `{name}`. Declare it before this reference."));
        None
    }

    pub(super) fn stream_arguments(&mut self, source: &ast::TvfSource) -> Option<Vec<ast::Path>> {
        source
            .arg_list()?
            .arguments()
            .map(|arg| {
                if let ast::Argument::Arg(a) = &arg {
                    if a.amp().is_none() && a.replacement_path().is_none() {
                        if let Some(ast::Expr::PathExpr(p)) = a.expr() {
                            return p.path();
                        }
                    }
                }
                self.error(arg.syntax().text_range(), "Expected an event stream name");
                None
            })
            .collect()
    }

    pub(super) fn stream_reader(&mut self, source: &ast::TvfSource) -> Rows {
        let fail = || Rows::failed(vec![], vec![]);
        let at = source.syntax().text_range();
        let Some(paths) = self.stream_arguments(source) else {
            return fail();
        };
        let [path] = paths.as_slice() else {
            self.error(at, "NEW_EVENTS takes exactly one event stream name");
            return fail();
        };
        if !self.module_context.is_empty() && self.relations.iter().any(|r| r.visiting) {
            self.error(at, "A module table or view cannot depend on runtime events");
            return fail();
        }
        let names = path.names().unwrap_or_default();
        let stream = if crate::catalog::same_path(&names, &super::EVENTS.map(String::from)) {
            None
        } else if let Some(stream) = self.stream_reference(path) {
            Some(stream)
        } else {
            return fail();
        };
        let input = stream
            .as_ref()
            .map_or("avenger.events", |s| s.name.as_str());
        if let Some(first) = &self.streams.reader {
            if first != input {
                self.error(at, format!(
                    "This statement already reads NEW_EVENTS({first}). Merge its inputs in one stream."
                ));
                return fail();
            }
        }
        self.streams
            .descriptions
            .push((at, format!("reads new events from {input}")));
        self.streams.reader = Some(input.to_owned());
        self.statement_new_events.push(at);
        let (name, definition) =
            alias_name(source.alias()).unwrap_or_else(|| ("NEW_EVENTS".into(), at));
        let Some(stream) = stream else {
            return self.events_table(path.syntax().text_range(), name, definition, true);
        };
        self.scan_rows(
            Arc::new(NewEvents::derived(stream)),
            &[],
            name,
            definition,
            at,
        )
    }

    fn stream_input(&mut self, query: &ast::Query) -> Option<Input> {
        let at = query.syntax().text_range();
        let source = query.from_clause().and_then(|f| f.source());
        if let Some(ast::Source::TvfSource(tvf)) = &source {
            if tvf.lateral_kw().is_none()
                && tvf
                    .path()?
                    .names()?
                    .join(".")
                    .eq_ignore_ascii_case("merge_events")
            {
                let paths = self.stream_arguments(tvf)?;
                if paths.len() < 2 {
                    self.error(
                        at,
                        "MERGE_EVENTS needs at least two different earlier streams",
                    );
                    return None;
                }
                let mut seen = HashSet::new();
                let mut inputs = vec![];
                let mut sources = vec![];
                for path in paths {
                    let stream = self.stream_reference(&path)?;
                    let range = path.syntax().text_range();
                    if !seen.insert(stream.name.clone()) {
                        self.error(range, "Use each input of MERGE_EVENTS only once");
                        return None;
                    }
                    let mut rows = self.scan_rows(
                        Arc::new(EmptyTable::new(stream.schema.clone())),
                        &[],
                        stream.name.clone(),
                        range,
                        range,
                    );
                    rows.columns.remove(0);
                    sources.push((rows, stream.name.clone(), range));
                    inputs.push(stream);
                }
                let align = self.merge_columns(&sources, at)?;
                let mut fields = vec![Field::new("seq", DataType::Int64, false)];
                for (i, f) in align[0].schema().fields().iter().enumerate() {
                    fields.push(
                        f.as_ref()
                            .clone()
                            .with_nullable(align.iter().any(|p| p.schema().field(i).is_nullable())),
                    );
                }
                let (name, definition) =
                    alias_name(tvf.alias()).unwrap_or_else(|| ("MERGE_EVENTS".into(), at));
                let rows = self.scan_rows(
                    Arc::new(EmptyTable::new(Arc::new(Schema::new(fields)))),
                    &[],
                    name,
                    definition,
                    at,
                );
                self.record_operator(tvf.syntax().text_range(), None, &rows);
                return Some(Input {
                    rows,
                    inputs,
                    align,
                });
            }
        }
        let Some(ast::Source::TableSource(source)) = source else {
            self.error(at,"Start a stream with FROM avenger.events, an earlier stream or MERGE_EVENTS. Use pipe MATCH_RECOGNIZE for gestures.");
            return None;
        };
        let path = source.path()?;
        if source.with_offset().is_some() || source.lateral_kw().is_some() {
            self.error(at, "Use a stream name without LATERAL or WITH OFFSET");
            return None;
        }
        let names = path.names()?;
        if crate::catalog::same_path(&names, &super::EVENTS.map(String::from)) {
            let at = path.syntax().text_range();
            let (name, definition) =
                alias_name(source.alias()).unwrap_or_else(|| (names.last().unwrap().clone(), at));
            self.event_reads.push(at);
            let rows = self.events_table(at, name, definition, false);
            self.record_operator(source.syntax().text_range(), None, &rows);
            return Some(Input {
                rows,
                inputs: vec![],
                align: vec![],
            });
        }
        let stream = self.stream_reference(&path)?;
        let at = path.syntax().text_range();
        let (name, definition) =
            alias_name(source.alias()).unwrap_or_else(|| (names.join("."), at));
        let rows = self.scan_rows(
            Arc::new(EmptyTable::new(stream.schema.clone())),
            &[],
            name,
            definition,
            at,
        );
        self.record_operator(source.syntax().text_range(), None, &rows);
        Some(Input {
            rows,
            inputs: vec![stream],
            align: vec![],
        })
    }

    pub(super) fn create_stream(&mut self, stmt: &ast::CreateEventStreamStmt) -> StatementPlan {
        if let (Some(path), Some(query)) = (stmt.path(), stmt.paren_query().and_then(|q| q.query()))
        {
            let at = path.syntax().text_range();
            let names = path.names().unwrap_or_default();
            let name = self.created_table(names.join("."));
            if !self.duplicate_relation(&name, at, &names) {
                if let Some(stream) = self.resolve_stream(name, &query) {
                    let source = match stream.inputs.as_slice() {
                        [] => "avenger.events".to_string(),
                        [one] => one.name.clone(),
                        inputs => format!(
                            "MERGE_EVENTS({})",
                            inputs
                                .iter()
                                .map(|input| input.name.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        ),
                    };
                    let mut stages = vec![];
                    for stage in query.pipe_operators() {
                        use ast::PipeOperator::*;
                        stages.push(match stage {
                            PipeWhere(_) => "WHERE",
                            PipeSelect(_) => "SELECT",
                            PipeExtend(_) => "EXTEND",
                            PipeMatchRecognize(_) => match stream.recognition.as_ref() {
                                Some(m) => match (&m.output, m.partition.is_some()) {
                                    (MatchOutput::Live(_), true) => {
                                        "MATCH_RECOGNIZE (live, partitioned)"
                                    }
                                    (MatchOutput::Live(_), false) => "MATCH_RECOGNIZE (live)",
                                    (MatchOutput::Completed(_), true) => {
                                        "MATCH_RECOGNIZE (partitioned, keeps pending rows until a match closes)"
                                    }
                                    (MatchOutput::Completed(_), false) => {
                                        "MATCH_RECOGNIZE (keeps pending rows until a match closes)"
                                    }
                                },
                                None => "MATCH_RECOGNIZE (keeps pending rows until a match closes)",
                            },
                            _ => continue,
                        });
                    }
                    let mut description = format!("{} from {source}", stream.name);
                    for stage in stages {
                        description.push_str(" |> ");
                        description.push_str(stage);
                    }
                    self.streams.descriptions.push((at, description));
                    self.streams.definitions.push((at, Arc::new(stream)));
                }
            }
        }
        StatementPlan::Definition
    }

    fn resolve_stream(&mut self, name: String, query: &ast::Query) -> Option<Stream> {
        let Input {
            mut rows,
            inputs,
            align,
        } = self.stream_input(query)?;
        let at = query.syntax().text_range();
        let mut recognition = None;
        let mut partition_range = None;
        for op in query.pipe_operators() {
            use ast::PipeOperator::*;
            let range = op.syntax().text_range();
            match &op {
                PipeWhere(_) | PipeExtend(_) => (),
                PipeSelect(select) if select.distinct_kw().is_none() => (),
                PipeMatchRecognize(m) => {
                    let c = m.match_recognize_clause()?;
                    if let Some(order) = c.order_by() {
                        self.error(
                            order.syntax().text_range(),
                            "Stream matches follow seq. Remove ORDER BY.",
                        );
                    } else if let Some(node) = c
                        .syntax()
                        .children()
                        .find(|n| matches!(n.kind(), K::AFTER_MATCH_SKIP | K::OPTIONS))
                    {
                        self.error(
                            node.text_range(),
                            "Remove this clause. Stream matches use fixed match priority and skip past last row.",
                        );
                    } else {
                        if recognition.is_some() {
                            self.error(
                                range,
                                "Put a second MATCH_RECOGNIZE in another event stream.",
                            );
                            return None;
                        }
                        if let Some(bad) = op
                            .syntax()
                            .descendants()
                            .find(|n| matches!(n.kind(), K::QUERY | K::OVER_CLAUSE))
                        {
                            self.error(
                                bad.text_range(),
                                "Stream matches cannot contain subqueries or windows",
                            );
                            return None;
                        }
                        partition_range = c.partition_by().map(|p| p.syntax().text_range());
                        let (after, spec) = self.stream_match(rows, &c, range)?;
                        rows = after;
                        recognition = Some(spec);
                        continue;
                    }
                    return None;
                }
                _ => {
                    self.error(range,"An event stream supports WHERE, EXTEND, SELECT and one pipe MATCH_RECOGNIZE. Use NEW_EVENTS in a batch statement for other operators.");
                    return None;
                }
            }
            if let Some(bad) = op
                .syntax()
                .descendants()
                .find(|n| matches!(n.kind(), K::QUERY | K::WINDOW_CLAUSE | K::OVER_CLAUSE))
            {
                self.error(
                    bad.text_range(),
                    "Subqueries and windows require a batch statement",
                );
                return None;
            }
            rows = self.operators(rows, std::iter::once(op));
            if let Some(plan) = &rows.plan {
                if let Err(reason) = check_ops(plan) {
                    self.error(range, reason);
                    return None;
                }
            }
        }
        let plan = rows.plan?;
        let mut names = HashSet::new();
        let mut exprs = vec![];
        let mut fields = vec![Field::new("seq", DataType::Int64, false)];
        for col in rows.columns {
            if col.name.is_empty() {
                let from_partition = partition_range
                    .is_some_and(|r| col.definition.is_some_and(|d| r.contains_range(d)));
                let message = if from_partition {
                    "Unnamed PARTITION BY expression cannot be an event field. Name it with EXTEND before MATCH_RECOGNIZE or drop it with SELECT afterward."
                } else {
                    "Each event field needs a distinct name. Use AS to name the field."
                };
                self.error(col.definition.unwrap_or(at), message);
                return None;
            }
            if !names.insert(col.name.to_ascii_lowercase()) {
                self.error(
                    col.definition.unwrap_or(at),
                    "Each event field needs a distinct name. Use AS to name the field.",
                );
                return None;
            }
            if col.name.eq_ignore_ascii_case("seq") {
                if col.column.name != "seq"
                    || !is_input_seq(&plan, &col.column, recognition.as_ref())
                {
                    self.error(
                        col.definition.unwrap_or(at),
                        "A stream assigns its own seq. Rename the computed field.",
                    );
                    return None;
                }
                continue;
            }
            let field = plan.schema().field_from_column(&col.column).ok()?;
            fields.push(field.as_ref().clone().with_name(&col.name));
            exprs.push(Expr::Column(col.column).alias(col.name));
        }
        let plan = LogicalPlanBuilder::from(plan)
            .project(exprs)
            .and_then(|b| b.build())
            .map_err(|e| self.datafusion_error(at, e))
            .ok()?;
        Some(Stream {
            name,
            inputs,
            align,
            recognition,
            plan,
            schema: Arc::new(Schema::new(fields)),
        })
    }
}

fn is_input_seq(
    plan: &LogicalPlan,
    col: &datafusion::common::Column,
    recognition: Option<&Recognition>,
) -> bool {
    let Ok(index) = plan.schema().index_of_column(col) else {
        return false;
    };
    match plan {
        LogicalPlan::TableScan(_) => index == 0,
        // Live matches preserve input columns. Completed matches produce
        // measures, so even a measure called seq is a computed field.
        LogicalPlan::EmptyRelation(_) => recognition.is_some_and(|m| {
            matches!(m.output, MatchOutput::Live(_)) && is_input_seq(&m.input, col, None)
        }),
        LogicalPlan::Projection(p) => {
            let mut expr = &p.expr[index];
            while let Expr::Alias(a) = expr {
                expr = &a.expr;
            }
            matches!(expr,Expr::Column(c) if is_input_seq(&p.input,c,recognition))
        }
        LogicalPlan::Filter(f) => is_input_seq(&f.input, col, recognition),
        _ => false,
    }
}

pub(super) fn check_ops(plan: &LogicalPlan) -> Result<(), String> {
    let mut current = plan;
    loop {
        let input=match current {
            LogicalPlan::TableScan(_) | LogicalPlan::EmptyRelation(_) => return Ok(()),
            LogicalPlan::Projection(p)=>&p.input,
            LogicalPlan::Filter(f)=>&f.input,
            _=>return Err("Only row-local expressions can define a stream. Move aggregation, windows and sorting into a batch statement.".into())
        };
        for e in current.expressions() {
            e.apply(|expr| {
                let allowed=match expr {
                    Expr::Placeholder(p)=>p.id.starts_with("$__avenger_panel") || p.id.starts_with("$__avenger_event_variable:"),
                    Expr::ScalarFunction(f)=>f.func.signature().volatility==Volatility::Immutable,
                    Expr::OuterReferenceColumn(..)|Expr::ScalarSubquery(_)|Expr::Exists(_)|Expr::InSubquery(_)|Expr::AggregateFunction(_)|Expr::WindowFunction(_)|Expr::Unnest(_)|Expr::ScalarVariable(..)=>false,
                    _=>true
                };
                if !allowed { return datafusion::common::plan_err!("A stream expression can read only input fields and immutable values. Move `{expr}` into a batch statement."); }
                Ok(TreeNodeRecursion::Continue)
            }).map_err(|e|e.to_string())?;
        }
        current = input;
    }
}
