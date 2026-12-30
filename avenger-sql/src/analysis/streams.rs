//! Resolve stream declarations, STREAM_NEW, STREAM_MERGE, and STREAM_CHANGES.
//!
//! A stream lives in the relation namespace (disjoint from tables and views,
//! independent of variables). Derived streams use the incremental streaming SQL
//! subset; writable streams accept bounded per-tick `INSERT INTO` writes;
//! `STREAM_CHANGES(expr)` observes post-evaluation scalar value changes.
use super::{
    build::cast,
    component::InStreamBinding,
    expr::Scope,
    model::Definition,
    query::alias_name,
    rows::{Item, Rows},
    NewEvents, Pass, StatementPlan,
};
use avenger_sql_syntax::{
    ast::{self, AstNode, CreateStmt},
    SyntaxKind as K, TextRange,
};
use avenger_streaming::declaration::{Debounce, MatchOutput, Recognition, Stream, StreamSource};
use datafusion::{
    arrow::datatypes::{DataType, Field, Schema},
    common::{
        tree_node::{TreeNode, TreeNodeRecursion},
        DFSchema, ExprSchema,
    },
    datasource::empty::EmptyTable,
    logical_expr::{Expr, LogicalPlan, LogicalPlanBuilder, Volatility},
};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

#[derive(Clone, Default)]
pub(super) struct Streams {
    /// Named streams visible in the relation namespace (script-level or instance-private).
    named: Vec<(TextRange, Arc<Stream>)>,
    /// Every stream needed by the runtime (named, anonymous inline, STREAM_CHANGES, empty IN).
    all: Vec<Arc<Stream>>,
    /// Synthetic `StatementPlan::Changes` emitted while lowering `STREAM_CHANGES(expr)`.
    pub(super) changes_plans: Vec<(TextRange, StatementPlan)>,
    /// Single-variable `STREAM_CHANGES(v)` deduplicated by lowercase bound variable name.
    changes_by_var: HashMap<String, Arc<Stream>>,
    /// Bound variable names declared with `DECLARE ... WITH STREAM`.
    with_stream_vars: HashSet<String>,
    /// Counter for unique anonymous stream names.
    next_anon: usize,
    /// Single-source guard: records the first STREAM_NEW / STREAM_REDUCE in the current statement.
    pub(super) reader: Option<String>,
    /// Whether the current statement called STREAM_REDUCE.
    pub(super) used_reduce: bool,
    /// True while resolving a continuous streaming query (CREATE STREAM AS / STREAM_MERGE branch / inline stream).
    pub(super) in_stream_query: bool,
    /// Human-readable descriptions for `check --events`.
    pub(super) descriptions: Vec<(TextRange, String)>,
}

impl Streams {
    pub(super) fn register(&mut self, stream: Arc<Stream>) {
        if !self.all.iter().any(|s| s.name == stream.name) {
            self.all.push(stream);
        }
    }

    pub(super) fn register_named(&mut self, at: TextRange, stream: Arc<Stream>) {
        self.register(stream.clone());
        self.named.push((at, stream));
    }

    pub(super) fn all_streams(&self) -> Vec<Arc<Stream>> {
        self.all.clone()
    }

    pub(super) fn record_with_stream_var(&mut self, bound_name: &str) {
        self.with_stream_vars
            .insert(bound_name.to_ascii_lowercase());
    }

    pub(super) fn is_with_stream_var(&self, bound_name: &str) -> bool {
        self.with_stream_vars
            .contains(&bound_name.to_ascii_lowercase())
    }
}

/// A resolved stream argument passed to `STREAM_NEW`, `STREAM_REDUCE`, `STREAM_MERGE`, or an `IN` parameter.
#[derive(Clone, Debug)]
pub(super) enum ResolvedStream {
    /// Built-in `avenger.events`.
    RawEvents(TextRange),
    /// A concrete stream (named, derived, writable, `STREAM_CHANGES`, or anonymous inline/merged).
    Stream(Arc<Stream>),
    /// A component `IN` stream parameter (preserves caller's `seq` and projects declared columns).
    InParam(InStreamBinding),
}

struct Input {
    rows: Rows,
    inputs: Vec<Arc<Stream>>,
    align: Vec<LogicalPlan>,
}

impl Pass<'_> {
    pub(super) fn stream_named(&self, name: &str) -> Option<(TextRange, Arc<Stream>)> {
        self.streams
            .named
            .iter()
            .find(|(_, s)| s.name.eq_ignore_ascii_case(name))
            .cloned()
    }

    pub(super) fn fresh_stream_name(&mut self, prefix: &str) -> String {
        self.streams.next_anon += 1;
        let id = self.streams.next_anon;
        match self.instance {
            Some(i) => format!("{}.{prefix}_{id}", self.instances[i].id),
            None => format!("{prefix}_{id}"),
        }
    }

    /// Resolve a path strictly in the stream namespace (including `IN` stream parameters).
    /// Rejects `OUT` stream parameters (write-only) and bare variables with actionable errors.
    pub(super) fn stream_path_reference(&mut self, path: &ast::Path) -> Option<ResolvedStream> {
        let names = path.names()?;
        let at = path.syntax().text_range();
        if crate::catalog::same_path(&names, &super::EVENTS.map(String::from)) {
            return Some(ResolvedStream::RawEvents(at));
        }
        let name = names.join(".");
        // Check component IN / OUT stream parameters first when inside a component scope.
        if names.len() == 1 {
            if let Some(binding) = self.in_stream_param(&names[0]) {
                self.use_name(
                    at,
                    Definition::Query {
                        name: binding.param.clone(),
                        definition: None,
                    },
                );
                return Some(ResolvedStream::InParam(binding));
            }
            if self.out_stream_param(&names[0]).is_some() {
                self.error(
                    at,
                    format!("OUT stream `{name}` is write-only inside this component"),
                );
                return None;
            }
        }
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
            return Some(ResolvedStream::Stream(stream));
        }
        // Check if this is a bare variable with no same-named stream.
        if names.len() == 1 && self.declared_variable(&names[0]).is_some() {
            self.report(at, format!("Variable `{name}` is not a stream"))
                .help(format!(
                    "use `STREAM_CHANGES({name})` to observe its changes, or declare it with `WITH STREAM`"
                ));
            return None;
        }
        // Also check NOT AGGREGATE component parameter in scope.
        if names.len() == 1 && self.param_arg(&names[0]).is_some() {
            self.report(at, format!("Parameter `{name}` is not a stream"))
                .help(format!(
                    "use `STREAM_CHANGES({name})` to observe its value changes"
                ));
            return None;
        }
        self.error(at, format!("No stream named `{name}` exists in this scope"));
        None
    }

    /// Resolve a stream source expression: stream name, `avenger.events`, `IN` stream parameter,
    /// `STREAM_CHANGES(expr)`, `STREAM_MERGE(...)`, or a parenthesized inline streaming query.
    pub(super) fn resolve_stream_source_expr(
        &mut self,
        expr: &ast::Expr,
    ) -> Option<ResolvedStream> {
        let expr = super::selection_set::unparen(expr.clone())?;
        let at = expr.syntax().text_range();
        match &expr {
            ast::Expr::PathExpr(p) => {
                let path = p.path()?;
                self.stream_path_reference(&path)
            }
            ast::Expr::SubqueryExpr(sq) => {
                let query = sq.paren_query()?.query()?;
                let name = self.fresh_stream_name("$__stream");
                let stream = self.resolve_inline_stream(name, &query)?;
                Some(ResolvedStream::Stream(stream))
            }
            ast::Expr::CallExpr(call) => {
                let names = call.path().and_then(|p| p.names())?;
                if let [func] = names.as_slice() {
                    if func.eq_ignore_ascii_case("stream_changes") {
                        let stream = self.lower_stream_changes_call(call)?;
                        return Some(ResolvedStream::Stream(stream));
                    }
                    if func.eq_ignore_ascii_case("stream_merge") {
                        let stream = self.lower_stream_merge_call(call)?;
                        return Some(ResolvedStream::Stream(stream));
                    }
                    if func.eq_ignore_ascii_case("stream_debounce") {
                        let stream = self.lower_stream_debounce_call(call)?;
                        return Some(ResolvedStream::Stream(stream));
                    }
                    if func.eq_ignore_ascii_case("stream_new") {
                        self.error(
                            at,
                            "Do not wrap a stream source in STREAM_NEW here; pass the stream directly",
                        );
                        return None;
                    }
                }
                self.error(
                    at,
                    "Expected a stream name, STREAM_CHANGES(...), STREAM_MERGE(...), STREAM_DEBOUNCE(...), or a parenthesized stream query",
                );
                None
            }
            _ => {
                self.error(
                    at,
                    "Expected a stream name, STREAM_CHANGES(...), STREAM_MERGE(...), STREAM_DEBOUNCE(...), or a parenthesized stream query",
                );
                None
            }
        }
    }

    /// Resolve a `STREAM_CHANGES(expr)` call into a `StreamSource::Changes` stream
    /// and queue its synthetic `StatementPlan::Changes`.
    pub(super) fn lower_stream_changes_call(
        &mut self,
        call: &ast::CallExpr,
    ) -> Option<Arc<Stream>> {
        let at = call.syntax().text_range();
        let list = call.arg_list()?;
        let args: Vec<_> = list.arguments().collect();
        let [ast::Argument::Arg(arg)] = args.as_slice() else {
            self.error(at, "STREAM_CHANGES takes exactly one scalar expression");
            return None;
        };
        if arg.amp().is_some() || arg.replacement_path().is_some() {
            self.error(arg.range(), "STREAM_CHANGES expects a scalar expression");
            return None;
        }
        let inner = arg.expr()?;
        self.lower_stream_changes_expr(&inner, at)
    }

    /// Resolve `FROM STREAM_CHANGES(expr)` in a table-valued function position.
    pub(super) fn lower_stream_changes_tvf(
        &mut self,
        source: &ast::TvfSource,
    ) -> Option<Arc<Stream>> {
        let at = source.syntax().text_range();
        let list = source.arg_list()?;
        let args: Vec<_> = list.arguments().collect();
        let [ast::Argument::Arg(arg)] = args.as_slice() else {
            self.error(at, "STREAM_CHANGES takes exactly one scalar expression");
            return None;
        };
        if arg.amp().is_some() || arg.replacement_path().is_some() {
            self.error(arg.range(), "STREAM_CHANGES expects a scalar expression");
            return None;
        }
        let inner = arg.expr()?;
        self.lower_stream_changes_expr(&inner, at)
    }

    /// Lower a `STREAM_CHANGES(expr)` expression to a `StreamSource::Changes` stream.
    pub(super) fn lower_stream_changes_expr(
        &mut self,
        expr: &ast::Expr,
        at: TextRange,
    ) -> Option<Arc<Stream>> {
        let empty = DFSchema::empty();
        let scope = Scope::constant(&empty, "STREAM_CHANGES");
        let reads_before = self.statement_new_events.len();
        let saved_reader = self.streams.reader.take();
        let saved_in_stream = std::mem::replace(&mut self.streams.in_stream_query, false);
        let planned = self.expr(expr, scope);
        self.streams.in_stream_query = saved_in_stream;
        self.streams.reader = saved_reader;
        if self.statement_new_events.len() > reads_before {
            let extra: Vec<_> = self.statement_new_events.drain(reads_before..).collect();
            for r in extra {
                self.error(
                    r,
                    "STREAM_CHANGES cannot contain STREAM_NEW or STREAM_REDUCE",
                );
            }
            return None;
        }
        let planned = planned?;
        let ty_field = self.field_of(&planned, scope)?;
        if crate::library::Ty::of_field(&ty_field).is_some_and(|t| super::generic::has_chart(&t)) {
            self.error(at, "STREAM_CHANGES cannot observe a chart expression");
            return None;
        }
        // Single-variable STREAM_CHANGES(v) gets a deterministic name keyed by the bound variable
        // so compatible live reloads preserve seq and multiple readers share one Changes node.
        let single_var_key = super::selection_set::unparen(expr.clone())
            .and_then(|e| super::selection::single_name(&e))
            .and_then(|(local, _)| {
                // Only treat as a single variable when it actually resolved to a declared variable
                // (not a computed NOT AGGREGATE component parameter).
                if self.param_arg(&local).is_some() {
                    if let Expr::Placeholder(p) = &planned {
                        if let Some(bound) = p.id.strip_prefix("$__var_") {
                            return Some(bound.to_owned());
                        }
                    }
                    return None;
                }
                self.declared_variable(&local)
            });

        if let Some(bound_var) = &single_var_key {
            let key = bound_var.to_ascii_lowercase();
            if let Some(existing) = self.streams.changes_by_var.get(&key) {
                return Some(existing.clone());
            }
        }

        let plan = self.value_plan(planned, at)?;
        let value_field = ty_field.with_name("value").with_nullable(true);
        let schema = Arc::new(Schema::new(vec![
            Field::new("seq", DataType::Int64, false),
            value_field,
        ]));
        let stream_name = match &single_var_key {
            Some(bound_var) => format!("$__changes_var:{bound_var}"),
            None => self.fresh_stream_name("$__changes"),
        };
        let stream = Arc::new(Stream::changes(stream_name.clone(), schema));
        self.streams.register(stream.clone());
        if let Some(bound_var) = single_var_key {
            self.streams
                .changes_by_var
                .insert(bound_var.to_ascii_lowercase(), stream.clone());
        }
        self.streams.changes_plans.push((
            at,
            StatementPlan::Changes {
                target: stream_name,
                plan,
            },
        ));
        Some(stream)
    }

    /// Lower an inline `STREAM_MERGE(a, b, ...)` call into an anonymous derived `Stream`.
    fn lower_stream_merge_call(&mut self, call: &ast::CallExpr) -> Option<Arc<Stream>> {
        let at = call.syntax().text_range();
        let list = call.arg_list()?;
        let args: Vec<_> = list.arguments().collect();
        let name = self.fresh_stream_name("$__merge");
        let Input {
            rows,
            inputs,
            align,
        } = self.merge_inputs(&args, None, at)?;
        let plan = rows.plan?;
        let schema = Arc::new(plan.schema().as_arrow().clone());
        // Build the output projection excluding `seq` (same convention as `resolve_stream`).
        let exprs: Vec<Expr> = rows
            .columns
            .iter()
            .skip(1)
            .map(|c| Expr::Column(c.column.clone()).alias(&c.name))
            .collect();
        let plan = LogicalPlanBuilder::from(plan)
            .project(exprs)
            .and_then(|b| b.build())
            .map_err(|e| self.datafusion_error(at, e))
            .ok()?;
        let stream = Arc::new(Stream {
            name,
            source: StreamSource::Derived,
            inputs,
            align,
            recognition: None,
            debounce: None,
            plan,
            schema,
        });
        self.streams.register(stream.clone());
        Some(stream)
    }

    /// Lower an inline `STREAM_DEBOUNCE(source, wait, ...)` call into an anonymous derived `Stream`.
    fn lower_stream_debounce_call(&mut self, call: &ast::CallExpr) -> Option<Arc<Stream>> {
        let at = call.syntax().text_range();
        let list = call.arg_list()?;
        let args: Vec<_> = list.arguments().collect();
        self.lower_stream_debounce_args(&args, at)
    }

    fn lower_stream_debounce_args(
        &mut self,
        args: &[ast::Argument],
        at: TextRange,
    ) -> Option<Arc<Stream>> {
        let mut positional = Vec::new();
        let mut partition_arg: Option<&ast::LambdaArg> = None;
        let mut flush_arg: Option<&ast::LambdaArg> = None;

        // Retain owned exprs extracted from AST arguments.
        let mut wait_expr_owned: Option<(ast::Expr, TextRange)> = None;
        let mut leading_expr_owned: Option<(ast::Expr, TextRange)> = None;
        let mut trailing_expr_owned: Option<(ast::Expr, TextRange)> = None;
        let mut max_wait_expr_owned: Option<(ast::Expr, TextRange)> = None;
        let source_expr_owned: Option<(ast::Expr, TextRange)>;

        for arg in args {
            if let Some(label) = arg.label() {
                let name = label.text()?;
                let label_at = arg.syntax().text_range();
                if name.eq_ignore_ascii_case("partition") {
                    if partition_arg.is_some() {
                        self.error(
                            label_at,
                            "The argument partition of STREAM_DEBOUNCE is given twice",
                        );
                        return None;
                    }
                    let ast::Argument::LambdaArg(l) = arg else {
                        self.error(
                            label_at,
                            "STREAM_DEBOUNCE partition expects a lambda: partition => row -> key",
                        );
                        return None;
                    };
                    partition_arg = Some(l);
                } else if name.eq_ignore_ascii_case("flush") {
                    if flush_arg.is_some() {
                        self.error(
                            label_at,
                            "The argument flush of STREAM_DEBOUNCE is given twice",
                        );
                        return None;
                    }
                    let ast::Argument::LambdaArg(l) = arg else {
                        self.error(
                            label_at,
                            "STREAM_DEBOUNCE flush expects a lambda: flush => row -> BOOL",
                        );
                        return None;
                    };
                    flush_arg = Some(l);
                } else if let ast::Argument::NamedArg(na) = arg {
                    let expr = na.expr()?;
                    let erange = expr.syntax().text_range();
                    if name.eq_ignore_ascii_case("wait") {
                        if wait_expr_owned.is_some() {
                            self.error(
                                label_at,
                                "The argument wait of STREAM_DEBOUNCE is given twice",
                            );
                            return None;
                        }
                        wait_expr_owned = Some((expr, erange));
                    } else if name.eq_ignore_ascii_case("leading") {
                        if leading_expr_owned.is_some() {
                            self.error(
                                label_at,
                                "The argument leading of STREAM_DEBOUNCE is given twice",
                            );
                            return None;
                        }
                        leading_expr_owned = Some((expr, erange));
                    } else if name.eq_ignore_ascii_case("trailing") {
                        if trailing_expr_owned.is_some() {
                            self.error(
                                label_at,
                                "The argument trailing of STREAM_DEBOUNCE is given twice",
                            );
                            return None;
                        }
                        trailing_expr_owned = Some((expr, erange));
                    } else if name.eq_ignore_ascii_case("max_wait") {
                        if max_wait_expr_owned.is_some() {
                            self.error(
                                label_at,
                                "The argument max_wait of STREAM_DEBOUNCE is given twice",
                            );
                            return None;
                        }
                        max_wait_expr_owned = Some((expr, erange));
                    } else {
                        self.error(
                            label.range(),
                            format!("STREAM_DEBOUNCE has no parameter named `{name}`"),
                        );
                        return None;
                    }
                } else {
                    self.error(
                        label.range(),
                        format!("STREAM_DEBOUNCE has no parameter named `{name}`"),
                    );
                    return None;
                }
            } else {
                let ast::Argument::Arg(a) = arg else {
                    self.error(
                        arg.syntax().text_range(),
                        "STREAM_DEBOUNCE positional arguments are (source, wait)",
                    );
                    return None;
                };
                if a.amp().is_some() || a.replacement_path().is_some() {
                    self.error(
                        a.range(),
                        "STREAM_DEBOUNCE takes stream and constant arguments without & or AS",
                    );
                    return None;
                }
                positional.push((a.expr()?, a.range()));
            }
        }

        match positional.as_slice() {
            [(src, src_at)] => {
                source_expr_owned = Some((src.clone(), *src_at));
            }
            [(src, src_at), (w, w_at)] => {
                source_expr_owned = Some((src.clone(), *src_at));
                if wait_expr_owned.is_some() {
                    self.error(*w_at, "The argument wait of STREAM_DEBOUNCE is given twice");
                    return None;
                }
                wait_expr_owned = Some((w.clone(), *w_at));
            }
            _ => {
                self.error(
                    at,
                    "STREAM_DEBOUNCE expects (source, wait [, leading => BOOL, trailing => BOOL, max_wait => INT64, partition => row -> key, flush => row -> BOOL])",
                );
                return None;
            }
        }
        let (src_expr, src_at) = source_expr_owned?;
        let Some((wait_expr, wait_at)) = wait_expr_owned else {
            self.error(
                at,
                "STREAM_DEBOUNCE requires a wait duration in milliseconds",
            );
            return None;
        };

        let eval_const = |pass: &mut Self,
                          expr: &ast::Expr,
                          erange: TextRange,
                          clause: &'static str|
         -> Option<datafusion::common::ScalarValue> {
            use datafusion::optimizer::simplify_expressions::{ExprSimplifier, SimplifyContext};
            let empty = DFSchema::empty();
            let scope = Scope::constant(&empty, clause);
            let planned = pass.expr(expr, scope)?;
            let simplify = ExprSimplifier::new(
                SimplifyContext::builder()
                    .with_schema(Arc::new(empty))
                    .build(),
            );
            let simplified = simplify
                .simplify(planned)
                .map_err(|e| pass.datafusion_error(erange, e))
                .ok()?;
            match simplified {
                Expr::Literal(val, _) => Some(val),
                _ => {
                    pass.error(erange, format!("{clause} must be a constant literal"));
                    None
                }
            }
        };

        let wait_ms: u64 = match eval_const(self, &wait_expr, wait_at, "STREAM_DEBOUNCE wait")? {
            datafusion::common::ScalarValue::Int64(Some(v)) if v >= 0 => v as u64,
            datafusion::common::ScalarValue::Int64(Some(_)) => {
                self.error(wait_at, "STREAM_DEBOUNCE wait must be a non-negative INT64");
                return None;
            }
            _ => {
                self.error(wait_at, "STREAM_DEBOUNCE wait must be a non-negative INT64");
                return None;
            }
        };

        let leading = match leading_expr_owned {
            None => false,
            Some((expr, erange)) => {
                match eval_const(self, &expr, erange, "STREAM_DEBOUNCE leading")? {
                    datafusion::common::ScalarValue::Boolean(Some(b)) => b,
                    _ => {
                        self.error(erange, "STREAM_DEBOUNCE leading must be a BOOL constant");
                        return None;
                    }
                }
            }
        };

        let trailing = match trailing_expr_owned {
            None => true,
            Some((expr, erange)) => {
                match eval_const(self, &expr, erange, "STREAM_DEBOUNCE trailing")? {
                    datafusion::common::ScalarValue::Boolean(Some(b)) => b,
                    _ => {
                        self.error(erange, "STREAM_DEBOUNCE trailing must be a BOOL constant");
                        return None;
                    }
                }
            }
        };

        let max_wait_ms: Option<u64> = match max_wait_expr_owned {
            None => None,
            Some((expr, erange)) => {
                match eval_const(self, &expr, erange, "STREAM_DEBOUNCE max_wait")? {
                    datafusion::common::ScalarValue::Null
                    | datafusion::common::ScalarValue::Int64(None) => None,
                    datafusion::common::ScalarValue::Int64(Some(v)) if v >= 0 => Some(v as u64),
                    _ => {
                        self.error(
                            erange,
                            "STREAM_DEBOUNCE max_wait must be a non-negative INT64 or NULL",
                        );
                        return None;
                    }
                }
            }
        };

        if !leading && !trailing {
            self.error(
                at,
                "STREAM_DEBOUNCE requires at least one of leading or trailing to be TRUE",
            );
            return None;
        }
        if let Some(mw) = max_wait_ms {
            if mw < wait_ms {
                self.error(
                    at,
                    "STREAM_DEBOUNCE max_wait must be greater than or equal to wait",
                );
                return None;
            }
        }

        let resolved = self.resolve_stream_source_expr(&src_expr)?;
        let input_stream = match resolved {
            ResolvedStream::RawEvents(ev_at) => self.wrap_raw_events_stream(ev_at)?,
            ResolvedStream::Stream(s) => s,
            ResolvedStream::InParam(binding) => {
                let base = if binding.raw_events {
                    self.wrap_raw_events_stream(src_at)?
                } else {
                    binding.source.clone()
                };
                let rows = self.scan_rows(
                    Arc::new(EmptyTable::new(base.schema.clone())),
                    &[],
                    binding.param.clone(),
                    src_at,
                    src_at,
                );
                let projected = self.project_in_stream_rows(rows, &binding, src_at);
                let plan = projected.plan?;
                let mut fields = vec![Field::new("seq", DataType::Int64, false)];
                let mut exprs = Vec::new();
                for col in projected.columns.iter().skip(1) {
                    let field = plan.schema().field_from_column(&col.column).ok()?;
                    fields.push(field.as_ref().clone().with_name(&col.name));
                    exprs.push(Expr::Column(col.column.clone()).alias(&col.name));
                }
                let plan = LogicalPlanBuilder::from(plan)
                    .project(exprs)
                    .and_then(|b| b.build())
                    .map_err(|e| self.datafusion_error(src_at, e))
                    .ok()?;
                let name = self.fresh_stream_name("$__in_stream");
                let stream = Arc::new(Stream {
                    name,
                    source: StreamSource::Derived,
                    inputs: vec![base],
                    align: vec![],
                    recognition: None,
                    debounce: None,
                    plan,
                    schema: Arc::new(Schema::new(fields)),
                });
                self.streams.register(stream.clone());
                stream
            }
        };

        let input_schema = input_stream.schema.clone();
        let lower_lambda = |pass: &mut Self,
                            lambda: &ast::LambdaArg,
                            alias_name_out: &str,
                            clause: &'static str|
         -> Option<(LogicalPlan, DataType)> {
            let names: Vec<_> = lambda.names().collect();
            if names.len() != 1 {
                pass.error(
                    lambda.range(),
                    format!("{clause} expects a single-parameter lambda: row -> ..."),
                );
                return None;
            }
            let param = names[0].text()?;
            let param_at = names[0].range();
            let Some(body) = lambda.expr() else {
                pass.error(
                    lambda.range(),
                    format!("{clause} lambda is missing its body"),
                );
                return None;
            };
            let rows = pass.scan_rows(
                Arc::new(EmptyTable::new(input_schema.clone())),
                &[],
                param,
                param_at,
                param_at,
            );
            let input_plan = rows.plan.clone()?;
            let scope = Scope::of(&rows, clause);
            let reads_before = pass.statement_new_events.len();
            let saved_in_stream = std::mem::replace(&mut pass.streams.in_stream_query, true);
            let planned = pass.expr(&body, scope);
            pass.streams.in_stream_query = saved_in_stream;
            if pass.statement_new_events.len() > reads_before {
                let extra: Vec<_> = pass.statement_new_events.drain(reads_before..).collect();
                for r in extra {
                    pass.error(
                        r,
                        format!("{clause} cannot contain STREAM_NEW or STREAM_REDUCE"),
                    );
                }
                return None;
            }
            let planned = planned?;
            let field = pass.field_of(&planned, scope)?;
            let dt = field.data_type().clone();
            let proj = LogicalPlanBuilder::from(input_plan)
                .project(vec![planned.alias(alias_name_out)])
                .and_then(|b| b.build())
                .map_err(|e| pass.datafusion_error(body.syntax().text_range(), e))
                .ok()?;
            if let Err(reason) = check_ops(&proj) {
                pass.error(body.syntax().text_range(), reason);
                return None;
            }
            Some((proj, dt))
        };

        let partition = match partition_arg {
            None => None,
            Some(lambda) => {
                let (plan, dt) =
                    lower_lambda(self, lambda, "__partition", "STREAM_DEBOUNCE partition")?;
                let key_schema = Schema::new(vec![Field::new("__partition", dt.clone(), true)]);
                if avenger_streaming::producer::partition_key_converter(&key_schema).is_err() {
                    self.error(
                        lambda.range(),
                        format!("STREAM_DEBOUNCE partition does not support key type {dt}"),
                    );
                    return None;
                }
                Some(plan)
            }
        };

        let flush = match flush_arg {
            None => None,
            Some(lambda) => {
                let (plan, dt) = lower_lambda(self, lambda, "__flush", "STREAM_DEBOUNCE flush")?;
                if !matches!(dt, DataType::Boolean | DataType::Null) {
                    self.error(
                        lambda.range(),
                        format!("STREAM_DEBOUNCE flush must return BOOL; found {dt}"),
                    );
                    return None;
                }
                Some(plan)
            }
        };

        let scan = LogicalPlanBuilder::scan(
            input_stream.name.as_str(),
            datafusion::datasource::provider_as_source(Arc::new(EmptyTable::new(
                input_schema.clone(),
            ))),
            None,
        )
        .and_then(|b| {
            let exprs: Vec<Expr> = input_schema
                .fields()
                .iter()
                .skip(1)
                .map(|f| {
                    Expr::Column(datafusion::common::Column::from_name(f.name())).alias(f.name())
                })
                .collect();
            b.project(exprs)?.build()
        })
        .map_err(|e| self.datafusion_error(at, e))
        .ok()?;

        let name = self.fresh_stream_name("$__debounce");
        let stream = Arc::new(Stream {
            name,
            source: StreamSource::Derived,
            inputs: vec![input_stream],
            align: vec![],
            recognition: None,
            debounce: Some(Debounce {
                wait_ms,
                max_wait_ms,
                leading,
                trailing,
                partition,
                flush,
                max_partitions: avenger_streaming::producer::DEFAULT_MAX_PARTITIONS,
            }),
            plan: scan,
            schema: input_schema,
        });
        self.streams.register(stream.clone());
        Some(stream)
    }

    /// Build a trivial derived wrapper stream over `avenger.events` when `avenger.events`
    /// appears as a direct input to `STREAM_MERGE`.
    fn wrap_raw_events_stream(&mut self, at: TextRange) -> Option<Arc<Stream>> {
        let name = self.fresh_stream_name("$__events");
        self.event_reads.push(at);
        let rows = self.events_table(at, "events".into(), at, false);
        let plan = rows.plan?;
        let mut fields = vec![Field::new("seq", DataType::Int64, false)];
        let mut exprs = Vec::new();
        for col in rows.columns.iter().skip(1) {
            let field = plan.schema().field_from_column(&col.column).ok()?;
            fields.push(field.as_ref().clone().with_name(&col.name));
            exprs.push(Expr::Column(col.column.clone()).alias(&col.name));
        }
        let plan = LogicalPlanBuilder::from(plan)
            .project(exprs)
            .and_then(|b| b.build())
            .map_err(|e| self.datafusion_error(at, e))
            .ok()?;
        let stream = Arc::new(Stream {
            name,
            source: StreamSource::Derived,
            inputs: vec![],
            align: vec![],
            recognition: None,
            debounce: None,
            plan,
            schema: Arc::new(Schema::new(fields)),
        });
        self.streams.register(stream.clone());
        Some(stream)
    }

    /// Project a component `IN` stream parameter to `[seq, declared_cols...]` with covariant casts.
    fn project_in_stream_rows(
        &mut self,
        rows: Rows,
        binding: &InStreamBinding,
        range: TextRange,
    ) -> Rows {
        if rows.plan.is_none() {
            return rows;
        }
        let Some(seq_col) = rows.columns.first().cloned() else {
            return rows.fail();
        };
        let mut items = vec![Item::Carry(seq_col)];
        for (col_name, target_ty) in &binding.columns {
            let Some(src) = rows
                .columns
                .iter()
                .find(|c| c.name.eq_ignore_ascii_case(col_name))
            else {
                self.error(
                    range,
                    format!(
                        "IN stream `{}` is missing column `{col_name}`",
                        binding.param
                    ),
                );
                return rows.fail();
            };
            let expr = Expr::Column(src.column.clone());
            let expr = match rows.ty(src) {
                Some(ref actual) if actual == target_ty => expr,
                _ => cast(expr, target_ty.clone()),
            };
            items.push(Item::Compute {
                name: col_name.clone(),
                expr,
                definition: src.definition,
            });
        }
        self.projected(rows, items, false, false, range)
    }

    /// Resolve the arguments of `STREAM_MERGE(...)` into an `Input` (supporting duplicate inputs,
    /// `avenger.events`, `IN` stream params, `STREAM_CHANGES`, and parenthesized inline queries).
    fn merge_inputs(
        &mut self,
        args: &[ast::Argument],
        alias: Option<ast::Alias>,
        at: TextRange,
    ) -> Option<Input> {
        if args.len() < 2 {
            self.error(at, "STREAM_MERGE needs at least two stream inputs");
            return None;
        }
        let mut inputs = Vec::new();
        let mut sources = Vec::new();
        for arg in args {
            let ast::Argument::Arg(a) = arg else {
                self.error(
                    arg.syntax().text_range(),
                    "STREAM_MERGE takes positional stream arguments",
                );
                return None;
            };
            if a.amp().is_some() || a.replacement_path().is_some() {
                self.error(
                    a.syntax().text_range(),
                    "STREAM_MERGE takes stream inputs without & or AS",
                );
                return None;
            }
            let expr = a.expr()?;
            let range = expr.syntax().text_range();
            let resolved = self.resolve_stream_source_expr(&expr)?;
            match resolved {
                ResolvedStream::RawEvents(ev_range) => {
                    let stream = self.wrap_raw_events_stream(ev_range)?;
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
                ResolvedStream::Stream(stream) => {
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
                ResolvedStream::InParam(binding) => {
                    let stream = if binding.raw_events {
                        self.wrap_raw_events_stream(range)?
                    } else {
                        binding.source.clone()
                    };
                    let rows = self.scan_rows(
                        Arc::new(EmptyTable::new(stream.schema.clone())),
                        &[],
                        binding.param.clone(),
                        range,
                        range,
                    );
                    let mut rows = self.project_in_stream_rows(rows, &binding, range);
                    rows.plan.as_ref()?;
                    rows.columns.remove(0);
                    sources.push((rows, binding.param.clone(), range));
                    inputs.push(stream);
                }
            }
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
        let (name, definition) = alias_name(alias).unwrap_or_else(|| ("STREAM_MERGE".into(), at));
        let rows = self.scan_rows(
            Arc::new(EmptyTable::new(Arc::new(Schema::new(fields)))),
            &[],
            name,
            definition,
            at,
        );
        Some(Input {
            rows,
            inputs,
            align,
        })
    }

    /// Scan unread rows from `resolved` for `STREAM_NEW` or `STREAM_REDUCE`.
    pub(super) fn scan_unread_stream(
        &mut self,
        resolved: ResolvedStream,
        at: TextRange,
        alias: Option<ast::Alias>,
        default_alias: &str,
    ) -> Rows {
        let fail = || Rows::failed(vec![], vec![]);
        if !self.module_context.is_empty() && self.relations.iter().any(|r| r.visiting) {
            self.error(
                at,
                "A module table or view cannot depend on runtime streams",
            );
            return fail();
        }
        let input_label = match &resolved {
            ResolvedStream::RawEvents(_) => "avenger.events".to_owned(),
            ResolvedStream::Stream(s) => s.name.clone(),
            ResolvedStream::InParam(b) => {
                if b.raw_events {
                    "avenger.events".to_owned()
                } else {
                    b.source.name.clone()
                }
            }
        };
        if let Some(first) = &self.streams.reader {
            self.report(
                at,
                format!(
                    "This statement already reads stream `{first}`. Each statement can contain at most one STREAM_NEW or STREAM_REDUCE call."
                ),
            )
            .help("combine multiple streams with STREAM_MERGE(...), or bind one STREAM_NEW(...) in a WITH CTE to scan it twice");
            return fail();
        }
        self.streams
            .descriptions
            .push((at, format!("reads new rows from {input_label}")));
        self.streams.reader = Some(input_label);
        self.statement_new_events.push(at);
        let (name, definition) = alias_name(alias).unwrap_or_else(|| (default_alias.into(), at));
        match resolved {
            ResolvedStream::RawEvents(ev_range) => {
                self.events_table(ev_range, name, definition, true)
            }
            ResolvedStream::Stream(stream) => self.scan_rows(
                Arc::new(NewEvents::derived(stream)),
                &[],
                name,
                definition,
                at,
            ),
            ResolvedStream::InParam(binding) => {
                let raw = if binding.raw_events {
                    self.events_table(at, name, definition, true)
                } else {
                    self.scan_rows(
                        Arc::new(NewEvents::derived(binding.source.clone())),
                        &[],
                        name,
                        definition,
                        at,
                    )
                };
                self.project_in_stream_rows(raw, &binding, at)
            }
        }
    }

    /// Plan `FROM STREAM_NEW(source)` in a table-valued function position.
    pub(super) fn stream_reader(&mut self, source: &ast::TvfSource) -> Rows {
        let fail = || Rows::failed(vec![], vec![]);
        let at = source.syntax().text_range();
        if self.streams.in_stream_query {
            self.error(
                at,
                "Do not use STREAM_NEW inside a stream query. Read the stream directly with FROM <stream>.",
            );
            return fail();
        }
        let Some(list) = source.arg_list() else {
            return fail();
        };
        let args: Vec<_> = list.arguments().collect();
        let [ast::Argument::Arg(arg)] = args.as_slice() else {
            self.error(at, "STREAM_NEW takes exactly one stream source");
            return fail();
        };
        if arg.amp().is_some() || arg.replacement_path().is_some() {
            self.error(arg.range(), "STREAM_NEW expects a stream source");
            return fail();
        }
        let Some(expr) = arg.expr() else {
            return fail();
        };
        let Some(resolved) = self.resolve_stream_source_expr(&expr) else {
            return fail();
        };
        self.scan_unread_stream(resolved, at, source.alias(), "STREAM_NEW")
    }

    fn stream_input(&mut self, query: &ast::Query) -> Option<Input> {
        let at = query.syntax().text_range();
        let source = query.from_clause().and_then(|f| f.source());
        if let Some(ast::Source::TvfSource(tvf)) = &source {
            if tvf.lateral_kw().is_none() {
                let name = tvf.path()?.names()?.join(".");
                if name.eq_ignore_ascii_case("stream_merge") {
                    let args: Vec<_> = tvf.arg_list()?.arguments().collect();
                    let input = self.merge_inputs(&args, tvf.alias(), at)?;
                    self.record_operator(tvf.syntax().text_range(), None, &input.rows);
                    return Some(input);
                }
                if name.eq_ignore_ascii_case("stream_changes") {
                    let stream = self.lower_stream_changes_tvf(tvf)?;
                    let (alias, definition) =
                        alias_name(tvf.alias()).unwrap_or_else(|| ("STREAM_CHANGES".into(), at));
                    let rows = self.scan_rows(
                        Arc::new(EmptyTable::new(stream.schema.clone())),
                        &[],
                        alias,
                        definition,
                        at,
                    );
                    self.record_operator(tvf.syntax().text_range(), None, &rows);
                    return Some(Input {
                        rows,
                        inputs: vec![stream],
                        align: vec![],
                    });
                }
                if name.eq_ignore_ascii_case("stream_debounce") {
                    let args: Vec<_> = tvf.arg_list()?.arguments().collect();
                    let stream =
                        self.lower_stream_debounce_args(&args, tvf.syntax().text_range())?;
                    let (alias, definition) =
                        alias_name(tvf.alias()).unwrap_or_else(|| ("STREAM_DEBOUNCE".into(), at));
                    let rows = self.scan_rows(
                        Arc::new(EmptyTable::new(stream.schema.clone())),
                        &[],
                        alias,
                        definition,
                        at,
                    );
                    self.record_operator(tvf.syntax().text_range(), None, &rows);
                    return Some(Input {
                        rows,
                        inputs: vec![stream],
                        align: vec![],
                    });
                }
                if name.eq_ignore_ascii_case("stream_new") {
                    self.error(
                        tvf.syntax().text_range(),
                        "Do not use STREAM_NEW inside a stream query. Read the stream directly with FROM <stream>.",
                    );
                    return None;
                }
            }
        }
        let Some(ast::Source::TableSource(source)) = source else {
            self.error(
                at,
                "Start a stream with FROM avenger.events, a stream name, STREAM_CHANGES(...), STREAM_MERGE(...), or STREAM_DEBOUNCE(...). Use pipe MATCH_RECOGNIZE for gestures.",
            );
            return None;
        };
        let path = source.path()?;
        if source.with_offset().is_some() || source.lateral_kw().is_some() {
            self.error(at, "Use a stream name without LATERAL or WITH OFFSET");
            return None;
        }
        let names = path.names()?;
        let path_at = path.syntax().text_range();
        let (alias, definition) =
            alias_name(source.alias()).unwrap_or_else(|| (names.last().unwrap().clone(), path_at));
        match self.stream_path_reference(&path)? {
            ResolvedStream::RawEvents(ev_at) => {
                self.event_reads.push(ev_at);
                let rows = self.events_table(ev_at, alias, definition, false);
                self.record_operator(source.syntax().text_range(), None, &rows);
                Some(Input {
                    rows,
                    inputs: vec![],
                    align: vec![],
                })
            }
            ResolvedStream::Stream(stream) => {
                let rows = self.scan_rows(
                    Arc::new(EmptyTable::new(stream.schema.clone())),
                    &[],
                    alias,
                    definition,
                    path_at,
                );
                self.record_operator(source.syntax().text_range(), None, &rows);
                Some(Input {
                    rows,
                    inputs: vec![stream],
                    align: vec![],
                })
            }
            ResolvedStream::InParam(binding) => {
                let (raw, inputs) = if binding.raw_events {
                    self.event_reads.push(path_at);
                    (self.events_table(path_at, alias, definition, false), vec![])
                } else {
                    (
                        self.scan_rows(
                            Arc::new(EmptyTable::new(binding.source.schema.clone())),
                            &[],
                            alias,
                            definition,
                            path_at,
                        ),
                        vec![binding.source.clone()],
                    )
                };
                let rows = self.project_in_stream_rows(raw, &binding, path_at);
                rows.plan.as_ref()?;
                self.record_operator(source.syntax().text_range(), None, &rows);
                Some(Input {
                    rows,
                    inputs,
                    align: vec![],
                })
            }
        }
    }

    pub(super) fn create_stream(&mut self, stmt: &ast::CreateStreamStmt) -> StatementPlan {
        let Some(path) = stmt.path() else {
            return StatementPlan::Definition;
        };
        let at = path.syntax().text_range();
        if stmt.or_replace() || stmt.if_not_exists() {
            self.error(
                stmt.syntax().text_range(),
                "CREATE STREAM does not support OR REPLACE or IF NOT EXISTS",
            );
            return StatementPlan::Definition;
        }
        let Some(names) = path.names() else {
            return StatementPlan::Definition;
        };
        let name = self.created_table(names.join("."));
        if self.duplicate_relation(&name, at, &names) {
            return StatementPlan::Definition;
        }
        // Writable stream: `CREATE STREAM name (col1 TYPE, ...)`
        if let Some(list) = stmt.column_list() {
            if stmt.query().is_some() {
                self.error(
                    stmt.syntax().text_range(),
                    "CREATE STREAM takes either a column list or AS query, not both",
                );
                return StatementPlan::Definition;
            }
            if let Some(schema) = self.stream_column_schema(&list, at) {
                let stream = Arc::new(Stream::writable(name.clone(), schema));
                let cols = stream
                    .schema
                    .fields()
                    .iter()
                    .skip(1)
                    .map(|f| f.name().as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                self.streams
                    .descriptions
                    .push((at, format!("writable stream {name} ({cols})")));
                self.streams.register_named(at, stream);
            }
            return StatementPlan::Definition;
        }
        // Derived stream: `CREATE STREAM name AS query`
        if let Some(mut query) = stmt.query() {
            while query.from_clause().is_none() && query.pipe_operators().next().is_none() {
                let Some(inner) = query.paren_query().and_then(|p| p.query()) else {
                    break;
                };
                query = inner;
            }
            if let Some(stream) = self.resolve_inline_stream(name, &query) {
                let source = match stream.inputs.as_slice() {
                    [] => "avenger.events".to_string(),
                    [one] => one.name.clone(),
                    inputs => format!(
                        "STREAM_MERGE({})",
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
                        PipeDrop(_) => "DROP",
                        PipeRename(_) => "RENAME",
                        PipeCase(_) => "CASE",
                        PipeMatch(_) => "MATCH",
                        PipeIf(_) => "IF",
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
                self.streams.register_named(at, stream);
            }
        }
        StatementPlan::Definition
    }

    /// Validate a stream column list (`CREATE STREAM name (...)`) and build its Arrow `Schema`
    /// with leading non-null `seq INT64` and nullable declared columns.
    pub(super) fn stream_column_schema(
        &mut self,
        list: &ast::ColumnList,
        at: TextRange,
    ) -> Option<Arc<Schema>> {
        let mut ok = true;
        for def in list.column_defs() {
            if let Some(name) = def.name() {
                if name.text().is_some_and(|t| t.eq_ignore_ascii_case("seq")) {
                    self.error(
                        name.range(),
                        "Stream column cannot be named `seq`; streams assign `seq` automatically",
                    );
                    ok = false;
                }
            }
            if let Some(not_kw) = def.not_kw() {
                self.error(
                    not_kw.text_range(),
                    "Stream columns are always nullable; remove NOT NULL",
                );
                ok = false;
            }
        }
        let errors_before = self.diagnostics.len();
        let columns = crate::data::column_list_with(list, &mut self.diagnostics, |ty| {
            self.type_args.state_type(&self.aliases, ty)
        });
        if !ok || self.diagnostics.len() != errors_before {
            return None;
        }
        if columns.is_empty() {
            self.error(at, "CREATE STREAM requires at least one column");
            return None;
        }
        let mut fields = Vec::with_capacity(columns.len() + 1);
        fields.push(Field::new("seq", DataType::Int64, false));
        for col in columns {
            if crate::library::Ty::of_field(&col.field)
                .is_some_and(|t| super::generic::has_chart(&t))
            {
                self.error(col.range, "A chart cannot be a stream column type");
                return None;
            }
            fields.push(col.field.with_nullable(true));
        }
        Some(Arc::new(Schema::new(fields)))
    }

    fn resolve_inline_stream(&mut self, name: String, query: &ast::Query) -> Option<Arc<Stream>> {
        let saved = std::mem::replace(&mut self.streams.in_stream_query, true);
        let result = self.resolve_stream(name, query);
        self.streams.in_stream_query = saved;
        let stream = Arc::new(result?);
        self.streams.register(stream.clone());
        Some(stream)
    }

    fn resolve_stream(&mut self, name: String, query: &ast::Query) -> Option<Stream> {
        let mut owned = query.clone();
        while owned.from_clause().is_none() && owned.pipe_operators().next().is_none() {
            let Some(inner) = owned.paren_query().and_then(|p| p.query()) else {
                break;
            };
            owned = inner;
        }
        let query = &owned;
        self.narrowing_stack
            .push(super::narrow::Narrowings::default());
        let result = self.resolve_stream_body(name, query);
        self.narrowing_stack.pop();
        result
    }

    pub(super) fn stream_pipe_operators(
        &mut self,
        mut rows: Rows,
        ops: impl IntoIterator<Item = ast::PipeOperator>,
        allow_match_recognize: bool,
        recognition: &mut Option<Recognition>,
        partition_range: &mut Option<TextRange>,
    ) -> Option<Rows> {
        for op in ops {
            use ast::PipeOperator::*;
            let range = op.syntax().text_range();
            match &op {
                PipeWhere(_) | PipeExtend(_) | PipeCase(_) | PipeMatch(_) => (),
                PipeSelect(select) if select.distinct_kw().is_none() => (),
                PipeIf(if_op) => {
                    let input = rows.clone();
                    let selected = self.choice(if_op)?;
                    if let Some(branch) = selected {
                        self.record_active_arm(&branch);
                        let with_names = self.with_names.len();
                        let result = self.stream_pipe_operators(
                            rows,
                            branch.pipe_operators(),
                            false,
                            recognition,
                            partition_range,
                        );
                        self.with_names.truncate(with_names);
                        rows = result?;
                    }
                    self.record_operator(range, Some(&input), &rows);
                    continue;
                }
                PipeDrop(drop) => {
                    for node in drop.syntax().children() {
                        if let Some(nr) = ast::NameRef::cast(node) {
                            if nr.text().is_some_and(|n| n.eq_ignore_ascii_case("seq")) {
                                self.error(
                                    nr.range(),
                                    "Cannot DROP `seq` in a stream; streams assign `seq` automatically",
                                );
                                return None;
                            }
                        }
                    }
                }
                PipeRename(rename) => {
                    for item in rename.rename_items() {
                        if let Some(ast::RenameSource::Name(from)) = item.source() {
                            if from.text().is_some_and(|n| n.eq_ignore_ascii_case("seq")) {
                                self.error(
                                    from.range(),
                                    "Cannot RENAME `seq` in a stream; streams assign `seq` automatically",
                                );
                                return None;
                            }
                        }
                        if let Some(ast::RenameTarget::Name(to)) = item.target() {
                            if to.text().is_some_and(|n| n.eq_ignore_ascii_case("seq")) {
                                self.error(
                                    to.range(),
                                    "Cannot RENAME a column to `seq`; streams assign `seq` automatically",
                                );
                                return None;
                            }
                        }
                    }
                }
                PipeMatchRecognize(m) => {
                    if !allow_match_recognize {
                        self.error(
                            range,
                            "MATCH_RECOGNIZE cannot appear inside a streaming CASE or IF branch",
                        );
                        return None;
                    }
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
                            self.error(range, "Put a second MATCH_RECOGNIZE in another stream.");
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
                        *partition_range = c.partition_by().map(|p| p.syntax().text_range());
                        let (after, spec) = self.stream_match(rows, &c, range)?;
                        if let Some(frame) = self.narrowing_stack.last_mut() {
                            if !frame.is_empty() {
                                let roots: Vec<&str> = after
                                    .columns
                                    .iter()
                                    .map(|col| col.name.as_str())
                                    .chain(after.vars.iter().map(|v| v.name.as_str()))
                                    .filter(|s| !s.is_empty())
                                    .collect();
                                frame.shadow(roots);
                            }
                        }
                        rows = after;
                        *recognition = Some(spec);
                        continue;
                    }
                    return None;
                }
                _ => {
                    self.error(
                        range,
                        "A stream supports WHERE, EXTEND, SELECT, DROP, RENAME, CASE, MATCH, IF, and one pipe MATCH_RECOGNIZE. Use STREAM_NEW in SET, CREATE TABLE, or INSERT INTO for other operators.",
                    );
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
                    "Subqueries and windows require a per-tick statement using STREAM_NEW",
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
        Some(rows)
    }

    fn resolve_stream_body(&mut self, name: String, query: &ast::Query) -> Option<Stream> {
        let Input {
            rows,
            inputs,
            align,
        } = self.stream_input(query)?;
        let at = query.syntax().text_range();
        let mut recognition = None;
        let mut partition_range = None;
        let mut rows = self.stream_pipe_operators(
            rows,
            query.pipe_operators(),
            true,
            &mut recognition,
            &mut partition_range,
        )?;
        if let Some(narrowings) = self.narrowing_stack.last().cloned() {
            rows = self.materialize_narrowed_columns(rows, &narrowings, at);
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
                    "Unnamed PARTITION BY expression cannot be a stream field. Name it with EXTEND before MATCH_RECOGNIZE or drop it with SELECT afterward."
                } else {
                    "Each stream field needs a distinct name. Use AS to name the field."
                };
                self.error(col.definition.unwrap_or(at), message);
                return None;
            }
            if !names.insert(col.name.to_ascii_lowercase()) {
                self.error(
                    col.definition.unwrap_or(at),
                    "Each stream field needs a distinct name. Use AS to name the field.",
                );
                return None;
            }
            if col.name.eq_ignore_ascii_case("seq") {
                if !is_input_seq(&plan, &col.column, recognition.as_ref()) {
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
            source: StreamSource::Derived,
            inputs,
            align,
            recognition,
            debounce: None,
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
            matches!(expr, Expr::Column(c) if is_input_seq(&p.input, c, recognition))
        }
        LogicalPlan::Filter(f) => is_input_seq(&f.input, col, recognition),
        _ => false,
    }
}

pub(super) fn check_ops(plan: &LogicalPlan) -> Result<(), String> {
    let mut current = plan;
    loop {
        let input = match current {
            LogicalPlan::TableScan(_) | LogicalPlan::EmptyRelation(_) => return Ok(()),
            LogicalPlan::Projection(p) => &p.input,
            LogicalPlan::Filter(f) => &f.input,
            _ => {
                return Err("Only row-local expressions can define a stream. Move aggregation, windows and sorting into a per-tick statement using STREAM_NEW.".into());
            }
        };
        for e in current.expressions() {
            e.apply(|expr| {
                let allowed = match expr {
                    Expr::Placeholder(p) => p.id.starts_with("$__avenger_panel"),
                    Expr::ScalarFunction(f) => {
                        f.func.signature().volatility == Volatility::Immutable
                    }
                    Expr::OuterReferenceColumn(..)
                    | Expr::ScalarSubquery(_)
                    | Expr::Exists(_)
                    | Expr::InSubquery(_)
                    | Expr::AggregateFunction(_)
                    | Expr::WindowFunction(_)
                    | Expr::Unnest(_)
                    | Expr::ScalarVariable(..) => false,
                    _ => true,
                };
                if !allowed {
                    return datafusion::common::plan_err!(
                        "A stream expression can read only input fields and immutable values. Move `{expr}` into a per-tick statement using STREAM_NEW."
                    );
                }
                Ok(TreeNodeRecursion::Continue)
            })
            .map_err(|e| e.to_string())?;
        }
        current = input;
    }
}
