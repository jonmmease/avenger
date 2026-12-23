//! Plan `INSERT [INTO] target_stream [(cols)] [OPTIONS (...)] (query | VALUES ...)`.
//!
//! Resolves target strictly in the stream namespace (writable `CREATE STREAM`,
//! `DECLARE ... WITH STREAM`, or component `OUT` stream parameter), checks and
//! coerces columns losslessly, and propagates hidden `__avenger_origin`
//! provenance bottom-up through row-preserving operators and aggregates.
use super::{
    build::cast,
    expr::Scope,
    held::{reads_new_events, NewEvents},
    model::Definition,
    rows::Item,
    Pass, StatementPlan,
};
use avenger_datafusion_shared::SharedNode;
use avenger_sql_syntax::{
    ast::{self, AstNode},
    TextRange,
};
use avenger_streaming::{
    declaration::{Stream, StreamSource},
    ORIGIN,
};
use datafusion::{
    arrow::datatypes::{DataType, Field, SchemaRef},
    common::{Column, DFSchema, JoinType, Result, ScalarValue},
    datasource::{provider_as_source, source_as_provider, TableProvider},
    functions::core::expr_fn as core,
    functions_aggregate::min_max::max,
    logical_expr::{
        build_join_schema,
        expr::Placeholder,
        logical_plan::{
            Aggregate, Extension, Filter, Join, Limit, Projection, SubqueryAlias, Unnest, Window,
        },
        Expr, LogicalPlan, LogicalPlanBuilder,
    },
};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

/// Parameter name (without leading `$`) bound by `ChartGraph` to the current tick's
/// fallback provenance when an origin-propagating `INSERT INTO` contains outer joins or aggregates.
pub const TICK_ORIGIN_PLACEHOLDER: &str = "__avenger_tick_origin";
const TICK_ORIGIN_ID: &str = "$__avenger_tick_origin";

fn tick_origin_expr() -> Expr {
    Expr::Placeholder(Placeholder::new_with_field(
        TICK_ORIGIN_ID.to_owned(),
        Some(Arc::new(Field::new(
            ORIGIN,
            DataType::FixedSizeBinary(16),
            false,
        ))),
    ))
}

fn origin_field() -> Field {
    Field::new(ORIGIN, DataType::FixedSizeBinary(16), true)
}

enum InsertTarget {
    /// Direct writable stream in scope (or `DECLARE ... WITH STREAM`).
    Writable(Arc<Stream>),
    /// Component `OUT` stream parameter: validates against `declared`, maps into `actual` (if bound).
    OutParam {
        param: String,
        declared: Vec<(String, DataType)>,
        actual: Option<Arc<Stream>>,
    },
}

impl InsertTarget {
    /// Columns exposed at the `INSERT INTO` site (excluding `seq`).
    fn declared_columns(&self) -> Vec<(String, DataType)> {
        match self {
            Self::Writable(s) => s
                .schema
                .fields()
                .iter()
                .skip(1)
                .map(|f| (f.name().clone(), f.data_type().clone()))
                .collect(),
            Self::OutParam { declared, .. } => declared.clone(),
        }
    }

    fn actual_stream(&self) -> Option<&Arc<Stream>> {
        match self {
            Self::Writable(s) => Some(s),
            Self::OutParam { actual, .. } => actual.as_ref(),
        }
    }

    fn display_name(&self) -> &str {
        match self {
            Self::Writable(s) => &s.name,
            Self::OutParam { param, .. } => param,
        }
    }
}

impl Pass<'_> {
    /// Plan an `INSERT [INTO]` statement.
    pub(super) fn insert_into(&mut self, stmt: &ast::InsertStmt) -> Vec<StatementPlan> {
        let range = stmt.syntax().text_range();
        let Some(path) = stmt.path() else {
            return Vec::new();
        };
        let Some(names) = path.names() else {
            return Vec::new();
        };
        let target_at = path.syntax().text_range();
        let Some(target) = self.resolve_insert_target(&names, target_at) else {
            return Vec::new();
        };
        let declared = target.declared_columns();

        // Parse optional explicit column list `INSERT INTO target (c1, c2)`.
        let explicit_cols: Option<Vec<(String, DataType, TextRange)>> = match stmt.name_list() {
            Some(list) => {
                let mut cols = Vec::new();
                let mut seen = HashSet::new();
                let mut ok = true;
                for name_ref in list.name_refs() {
                    let at = name_ref.syntax().text_range();
                    let Some(col_name) = name_ref.text() else {
                        ok = false;
                        continue;
                    };
                    if col_name.eq_ignore_ascii_case("seq") {
                        self.error(
                            at,
                            "Cannot INSERT into reserved column `seq`; streams assign `seq` automatically",
                        );
                        ok = false;
                        continue;
                    }
                    if !seen.insert(col_name.to_ascii_lowercase()) {
                        self.error(
                            at,
                            format!("Duplicate target column `{col_name}` in INSERT INTO"),
                        );
                        ok = false;
                        continue;
                    }
                    let Some((canon, ty)) = declared
                        .iter()
                        .find(|(n, _)| n.eq_ignore_ascii_case(&col_name))
                    else {
                        self.error(
                            at,
                            format!(
                                "Stream `{}` has no column `{col_name}`",
                                target.display_name()
                            ),
                        );
                        ok = false;
                        continue;
                    };
                    cols.push((canon.clone(), ty.clone(), at));
                }
                if !ok {
                    return Vec::new();
                }
                Some(cols)
            }
            None => None,
        };

        // Parse optional `OPTIONS (every = ..., enabled = ..., immediate = ...)`.
        let (every, immediate, enabled) = match stmt.options() {
            Some(options) => match self.insert_schedule(options.syntax()) {
                Some((every, immediate, enabled)) => (Some(every), immediate, enabled),
                None => return Vec::new(),
            },
            None => (None, false, None),
        };

        // Plan either `VALUES (...)` or `query`.
        let (plan, is_values) = if let Some(values) = stmt.values_clause() {
            let Some(plan) =
                self.insert_values(&values, &target, &declared, explicit_cols.as_deref())
            else {
                return Vec::new();
            };
            (plan, true)
        } else if let Some(query) = stmt.query() {
            let Some(plan) =
                self.insert_query(&query, &target, &declared, explicit_cols.as_deref(), range)
            else {
                return Vec::new();
            };
            (plan, false)
        } else {
            return Vec::new();
        };

        // Optional omitted `OUT` stream: type-checked above, lowers to a no-op.
        let Some(actual_stream) = target.actual_stream() else {
            return vec![StatementPlan::Definition];
        };

        // Propagate hidden `__avenger_origin` bottom-up if the query reads `STREAM_NEW`.
        let (plan, has_origin_col) = if !is_values && reads_new_events(&plan) {
            match propagate_origin_root(plan.clone(), actual_stream.schema.clone()) {
                Ok(Some(with_orig)) => (with_orig, true),
                Ok(None) => (plan, false),
                Err(e) => {
                    self.datafusion_error(range, e);
                    return Vec::new();
                }
            }
        } else {
            (plan, false)
        };

        let writer_order = self.next_writer_order;
        self.next_writer_order += 1;

        vec![StatementPlan::Insert {
            target: actual_stream.name.clone(),
            plan,
            has_origin_col,
            writer_order,
            every,
            immediate,
            enabled,
        }]
    }

    fn resolve_insert_target(&mut self, names: &[String], at: TextRange) -> Option<InsertTarget> {
        let name = names.join(".");
        // Inside a component body, check `OUT` and `IN` stream parameters first.
        if names.len() == 1 {
            if let Some(binding) = self.out_stream_param(&names[0]) {
                self.use_name(
                    at,
                    Definition::Query {
                        name: binding.param.clone(),
                        definition: None,
                    },
                );
                return Some(InsertTarget::OutParam {
                    param: binding.param,
                    declared: binding.columns,
                    actual: binding.target,
                });
            }
            if self.in_stream_param(&names[0]).is_some() {
                self.error(
                    at,
                    format!("IN stream `{name}` is read-only; cannot INSERT INTO it"),
                );
                return None;
            }
        }
        let key = self.read_table(&name);
        if key.as_ref().is_some_and(|k| {
            self.waiting_tables
                .iter()
                .any(|w| w.eq_ignore_ascii_case(k))
        }) {
            self.waited = true;
            return None;
        }
        if let Some((definition, stream)) = key.and_then(|k| self.stream_named(&k)) {
            self.use_name(
                at,
                Definition::Query {
                    name: stream.name.clone(),
                    definition: Some(definition),
                },
            );
            if stream.source != StreamSource::Writable {
                self.error(
                    at,
                    format!(
                        "Stream `{name}` is read-only; only writable streams accept INSERT INTO"
                    ),
                );
                return None;
            }
            return Some(InsertTarget::Writable(stream));
        }
        if names.len() == 1 && self.declared_variable(&names[0]).is_some() {
            self.report(at, format!("Variable `{name}` is not a writable stream"))
                .help(format!(
                    "add `WITH STREAM` to `DECLARE {name}` or declare `CREATE STREAM {name} (...)`"
                ));
            return None;
        }
        self.error(
            at,
            format!("No writable stream named `{name}` exists in this scope"),
        );
        None
    }

    fn insert_values(
        &mut self,
        values: &ast::ValuesClause,
        target: &InsertTarget,
        declared: &[(String, DataType)],
        explicit: Option<&[(String, DataType, TextRange)]>,
    ) -> Option<LogicalPlan> {
        let target_cols: Vec<(String, DataType)> = match explicit {
            Some(cols) => cols
                .iter()
                .map(|(n, t, _)| (n.clone(), t.clone()))
                .collect(),
            None => declared.to_vec(),
        };
        let empty = DFSchema::empty();
        let scope = Scope::constant(&empty, "INSERT VALUES");
        let actual_fields: Vec<(String, DataType)> = match target.actual_stream() {
            Some(s) => s
                .schema
                .fields()
                .iter()
                .skip(1)
                .map(|f| (f.name().clone(), f.data_type().clone()))
                .collect(),
            None => declared.to_vec(),
        };

        let mut row_plans = Vec::new();
        for row in values.values_rows() {
            let row_at = row.syntax().text_range();
            let exprs: Vec<ast::Expr> = row.exprs().collect();
            if exprs.len() != target_cols.len() {
                self.error(
                    row_at,
                    format!(
                        "INSERT VALUES row has {} values, expected {}",
                        exprs.len(),
                        target_cols.len()
                    ),
                );
                return None;
            }
            let mut by_name: HashMap<String, Expr> = HashMap::new();
            for (expr_ast, (col_name, col_ty)) in exprs.iter().zip(&target_cols) {
                let at = expr_ast.syntax().text_range();
                let planned = self.expr(expr_ast, scope)?;
                let coerced = self.value_of_type(planned, col_ty, at, scope)?;
                by_name.insert(col_name.to_ascii_lowercase(), coerced);
            }
            // Project full actual target schema in order (contravariant widening P -> C; NULL for omitted).
            let mut proj = Vec::with_capacity(actual_fields.len());
            for (col_name, actual_ty) in &actual_fields {
                let expr = match by_name.remove(&col_name.to_ascii_lowercase()) {
                    Some(e) => {
                        let coerced = if self.type_of(&e, scope).as_ref() != Some(actual_ty) {
                            cast(e, actual_ty.clone())
                        } else {
                            e
                        };
                        coerced
                    }
                    None => cast(Expr::Literal(ScalarValue::Null, None), actual_ty.clone()),
                };
                proj.push(expr.alias(col_name));
            }
            let one = self.one_row();
            let plan = LogicalPlanBuilder::from(one.plan.expect("one row"))
                .project(proj)
                .and_then(|b| b.build())
                .map_err(|e| self.datafusion_error(row_at, e))
                .ok()?;
            row_plans.push(plan);
        }
        let mut iter = row_plans.into_iter();
        let first = iter.next()?;
        let mut builder = LogicalPlanBuilder::from(first);
        for next in iter {
            builder = builder
                .union(next)
                .map_err(|e| self.datafusion_error(values.range(), e))
                .ok()?;
        }
        builder
            .build()
            .map_err(|e| self.datafusion_error(values.range(), e))
            .ok()
    }

    fn insert_query(
        &mut self,
        query: &ast::Query,
        target: &InsertTarget,
        declared: &[(String, DataType)],
        explicit: Option<&[(String, DataType, TextRange)]>,
        range: TextRange,
    ) -> Option<LogicalPlan> {
        let rows = self.query(query);
        rows.plan.as_ref()?;
        // Build mapping from declared column name (lowercase) -> (source col index, target DataType).
        let mut matched: HashMap<String, (usize, DataType)> = HashMap::new();

        if let Some(cols) = explicit {
            if rows.columns.len() != cols.len() {
                let diag = self.report(
                    range,
                    format!(
                        "INSERT INTO lists {} columns, but the query produces {}",
                        cols.len(),
                        rows.columns.len()
                    ),
                );
                if rows
                    .columns
                    .iter()
                    .any(|c| c.name.eq_ignore_ascii_case("seq"))
                {
                    diag.help("use `|> DROP seq` to exclude the automatic `seq` column");
                }
                return None;
            }
            for (idx, (name, ty, _)) in cols.iter().enumerate() {
                matched.insert(name.to_ascii_lowercase(), (idx, ty.clone()));
            }
        } else if declared.len() == 1 {
            // Single-column target stream: positional match regardless of projected name.
            if rows.columns.len() != 1 {
                let diag = self.report(
                    range,
                    format!(
                        "Stream `{}` has 1 column, but the query produces {}",
                        target.display_name(),
                        rows.columns.len()
                    ),
                );
                if rows
                    .columns
                    .iter()
                    .any(|c| c.name.eq_ignore_ascii_case("seq"))
                {
                    diag.help("use `|> DROP seq` to exclude the automatic `seq` column");
                }
                return None;
            }
            let (col_name, col_ty) = &declared[0];
            matched.insert(col_name.to_ascii_lowercase(), (0, col_ty.clone()));
        } else {
            // Multi-column target stream without column list: match by name.
            let mut seen = HashSet::new();
            for (idx, col) in rows.columns.iter().enumerate() {
                let at = col.definition.unwrap_or(range);
                if col.name.is_empty() {
                    self.error(
                        at,
                        "Each column in INSERT INTO must have a name; use AS to name it",
                    );
                    return None;
                }
                if col.name.eq_ignore_ascii_case("seq") {
                    self.report(at, "Cannot INSERT into reserved column `seq`")
                        .help("add `|> DROP seq` before inserting");
                    return None;
                }
                if !seen.insert(col.name.to_ascii_lowercase()) {
                    self.error(
                        at,
                        format!("Duplicate output column `{}` in INSERT INTO", col.name),
                    );
                    return None;
                }
                let Some((canon, ty)) = declared
                    .iter()
                    .find(|(n, _)| n.eq_ignore_ascii_case(&col.name))
                else {
                    self.error(
                        at,
                        format!(
                            "Stream `{}` has no column `{}`",
                            target.display_name(),
                            col.name
                        ),
                    );
                    return None;
                };
                matched.insert(canon.to_ascii_lowercase(), (idx, ty.clone()));
            }
        }

        // Validate lossless coercion for every matched column against its declared type.
        let scope = Scope::of(&rows, "INSERT INTO");
        let mut coerced_exprs: HashMap<String, Expr> = HashMap::new();
        for (lower, (idx, declared_ty)) in matched {
            let col = &rows.columns[idx];
            let at = col.definition.unwrap_or(range);
            let col_expr = Expr::Column(col.column.clone());
            let coerced = self.value_of_type(col_expr, &declared_ty, at, scope)?;
            coerced_exprs.insert(lower, coerced);
        }

        // Build final projection matching `actual_stream.schema` (excluding `seq`).
        let actual_fields: Vec<(String, DataType)> = match target.actual_stream() {
            Some(s) => s
                .schema
                .fields()
                .iter()
                .skip(1)
                .map(|f| (f.name().clone(), f.data_type().clone()))
                .collect(),
            None => declared.to_vec(),
        };
        let mut items = Vec::with_capacity(actual_fields.len());
        for (col_name, actual_ty) in &actual_fields {
            let expr = match coerced_exprs.remove(&col_name.to_ascii_lowercase()) {
                Some(e) => {
                    if self.type_of(&e, scope).as_ref() != Some(actual_ty) {
                        cast(e, actual_ty.clone())
                    } else {
                        e
                    }
                }
                None => cast(Expr::Literal(ScalarValue::Null, None), actual_ty.clone()),
            };
            items.push(Item::Compute {
                name: col_name.clone(),
                expr,
                definition: None,
            });
        }
        // Preserve `rows.order` so explicit `ORDER BY` stays on top as `LogicalPlan::Sort`.
        let projected = self.projected(rows, items, false, true, range);
        match super::rows::finish(&mut self.qualifiers, projected) {
            Ok(Some(plan)) => Some(plan),
            Ok(None) => None,
            Err(e) => {
                self.datafusion_error(range, e);
                None
            }
        }
    }
}

/// Propagate hidden `__avenger_origin` bottom-up through `plan` and project
/// `[payload_cols..., origin AS __avenger_origin]` if provenance is preserved.
fn propagate_origin_root(
    plan: LogicalPlan,
    target_schema: SchemaRef,
) -> Result<Option<LogicalPlan>> {
    let payload_count = target_schema.fields().len() - 1;
    let (rewritten, orig) = propagate_origin(plan)?;
    let Some(orig_col) = orig else {
        return Ok(None);
    };
    let schema = rewritten.schema();
    // Ensure the final schema is strictly `[payload_0, ..., payload_{n-1}, __avenger_origin]`.
    let mut exprs = Vec::with_capacity(payload_count + 1);
    for (i, field) in target_schema.fields().iter().skip(1).enumerate() {
        let col = Column::from(schema.qualified_field(i));
        if col.name == *field.name() {
            exprs.push(Expr::Column(col));
        } else {
            exprs.push(Expr::Column(col).alias(field.name()));
        }
    }
    if orig_col.name == ORIGIN {
        exprs.push(Expr::Column(orig_col));
    } else {
        exprs.push(Expr::Column(orig_col).alias(ORIGIN));
    }
    let out = LogicalPlanBuilder::from(rewritten)
        .project(exprs)?
        .build()?;
    Ok(Some(out))
}

/// Bottom-up rewriter that enables `with_origin = true` on `Held::NewEvents` scans
/// and propagates `__avenger_origin` through row-preserving operators and aggregates.
/// Returns `(rewritten_plan, Some(origin_col))` when provenance survives, or `(original, None)`
/// when a correspondence-breaking operator is encountered.
fn propagate_origin(plan: LogicalPlan) -> Result<(LogicalPlan, Option<Column>)> {
    match plan {
        LogicalPlan::TableScan(mut scan) => {
            let Ok(provider) = source_as_provider(&scan.source) else {
                return Ok((LogicalPlan::TableScan(scan), None));
            };
            let Some(ne) = provider.downcast_ref::<NewEvents>() else {
                return Ok((LogicalPlan::TableScan(scan), None));
            };
            let new_ne = match &ne.stream {
                Some(stream) => Arc::new(NewEvents::derived_with_origin(stream.clone(), true)),
                None => Arc::new(NewEvents::new_with_origin(provider.clone(), true)),
            };
            let full_schema = new_ne.schema();
            let origin_idx = full_schema.fields().len() - 1;
            if let Some(proj) = &mut scan.projection {
                if !proj.contains(&origin_idx) {
                    proj.push(origin_idx);
                }
            }
            let qualifier = scan.table_name.clone();
            let mut qualified_fields: Vec<_> = scan
                .projected_schema
                .iter()
                .map(|(q, f)| (q.cloned(), f.clone()))
                .collect();
            qualified_fields.push((Some(qualifier.clone()), Arc::new(origin_field())));
            let new_projected = DFSchema::new_with_metadata(
                qualified_fields,
                scan.projected_schema.metadata().clone(),
            )?;
            scan.source = provider_as_source(new_ne);
            scan.projected_schema = Arc::new(new_projected);
            let col = Column::new(Some(qualifier), ORIGIN);
            Ok((LogicalPlan::TableScan(scan), Some(col)))
        }
        LogicalPlan::Filter(filter) => {
            let (new_input, orig) = propagate_origin(Arc::unwrap_or_clone(filter.input))?;
            if orig.is_none() {
                let restored = Filter::try_new(filter.predicate, Arc::new(new_input))?;
                return Ok((LogicalPlan::Filter(restored), None));
            }
            let rebuilt = Filter::try_new(filter.predicate, Arc::new(new_input))?;
            Ok((LogicalPlan::Filter(rebuilt), orig))
        }
        LogicalPlan::Projection(proj) => {
            let (new_input, orig) = propagate_origin(Arc::unwrap_or_clone(proj.input))?;
            let Some(orig_col) = orig else {
                let restored = Projection::try_new(proj.expr, Arc::new(new_input))?;
                return Ok((LogicalPlan::Projection(restored), None));
            };
            let mut exprs = proj.expr;
            let existing = exprs.iter().find_map(|e| match e {
                Expr::Column(c) if c.name == ORIGIN => Some(c.clone()),
                Expr::Alias(a) if a.name == ORIGIN => Some(Column::new(a.relation.clone(), ORIGIN)),
                _ => None,
            });
            let out_col = if let Some(col) = existing {
                col
            } else if orig_col.name == ORIGIN {
                // Avoid aliasing a column to its own name, which confuses DataFusion's
                // `push_down_leaf_projections` rule into duplicating the column.
                exprs.push(Expr::Column(orig_col.clone()));
                orig_col
            } else {
                exprs.push(Expr::Column(orig_col).alias(ORIGIN));
                Column::from_name(ORIGIN)
            };
            let rebuilt = Projection::try_new(exprs, Arc::new(new_input))?;
            Ok((LogicalPlan::Projection(rebuilt), Some(out_col)))
        }
        LogicalPlan::SubqueryAlias(alias) => {
            let (new_input, orig) = propagate_origin(Arc::unwrap_or_clone(alias.input))?;
            let Some(orig_col) = orig else {
                let restored = SubqueryAlias::try_new(Arc::new(new_input), alias.alias)?;
                return Ok((LogicalPlan::SubqueryAlias(restored), None));
            };
            let new_col = Column::new(Some(alias.alias.clone()), orig_col.name);
            let rebuilt = SubqueryAlias::try_new(Arc::new(new_input), alias.alias)?;
            Ok((LogicalPlan::SubqueryAlias(rebuilt), Some(new_col)))
        }
        LogicalPlan::Window(win) => {
            let (new_input, orig) = propagate_origin(Arc::unwrap_or_clone(win.input))?;
            let rebuilt = Window::try_new(win.window_expr, Arc::new(new_input))?;
            Ok((LogicalPlan::Window(rebuilt), orig))
        }
        LogicalPlan::Unnest(unnest) => {
            let (new_input, orig) = propagate_origin(Arc::unwrap_or_clone(unnest.input))?;
            let Some(orig_col) = orig else {
                let restored = LogicalPlan::Unnest(Unnest {
                    input: Arc::new(new_input),
                    ..unnest
                });
                return Ok((restored, None));
            };
            let mut qualified_fields: Vec<_> = unnest
                .schema
                .iter()
                .map(|(q, f)| (q.cloned(), f.clone()))
                .collect();
            let orig_idx = new_input.schema().index_of_column(&orig_col)?;
            let (q, f) = new_input.schema().qualified_field(orig_idx);
            qualified_fields.push((q.cloned(), f.clone()));
            let new_schema =
                DFSchema::new_with_metadata(qualified_fields, unnest.schema.metadata().clone())?;
            let mut dependency_indices = unnest.dependency_indices;
            dependency_indices.push(orig_idx);
            let rebuilt = LogicalPlan::Unnest(Unnest {
                input: Arc::new(new_input),
                schema: Arc::new(new_schema),
                dependency_indices,
                ..unnest
            });
            Ok((rebuilt, Some(orig_col)))
        }
        LogicalPlan::Limit(limit) => {
            let (new_input, orig) = propagate_origin(Arc::unwrap_or_clone(limit.input))?;
            let rebuilt = LogicalPlan::Limit(Limit {
                skip: limit.skip,
                fetch: limit.fetch,
                input: Arc::new(new_input),
            });
            Ok((rebuilt, orig))
        }
        LogicalPlan::Extension(ext) => {
            if let Some(shared) = ext.node.as_any().downcast_ref::<SharedNode>() {
                let (new_input, orig) = propagate_origin(shared.input.clone())?;
                let Some(orig_col) = orig else {
                    return Ok((LogicalPlan::Extension(ext), None));
                };
                let new_node = SharedNode::from_bytes(&shared.to_bytes(), new_input)?;
                return Ok((
                    LogicalPlan::Extension(Extension {
                        node: Arc::new(new_node),
                    }),
                    Some(orig_col),
                ));
            }
            Ok((LogicalPlan::Extension(ext), None))
        }
        LogicalPlan::Join(join) => {
            let join_type = join.join_type;
            let (new_left, l_orig) = propagate_origin(Arc::unwrap_or_clone(join.left))?;
            let (mut new_right, mut r_orig) = propagate_origin(Arc::unwrap_or_clone(join.right))?;
            if let (Some(l_col), Some(r_col)) = (&l_orig, &r_orig) {
                if l_col.name == r_col.name {
                    let r_schema = new_right.schema();
                    let r_idx = r_schema.index_of_column(r_col)?;
                    let alias_name = "__avenger_origin_r";
                    let mut exprs = Vec::with_capacity(r_schema.fields().len());
                    for i in 0..r_schema.fields().len() {
                        let (q, f) = r_schema.qualified_field(i);
                        let col = Column::from((q, f));
                        if i == r_idx {
                            exprs.push(Expr::Column(col).alias(alias_name));
                        } else {
                            exprs.push(Expr::Column(col));
                        }
                    }
                    new_right =
                        LogicalPlan::Projection(Projection::try_new(exprs, Arc::new(new_right))?);
                    r_orig = Some(Column::from_name(alias_name));
                }
            }
            let schema = build_join_schema(new_left.schema(), new_right.schema(), &join_type)?;
            let joined = LogicalPlan::Join(Join {
                left: Arc::new(new_left),
                right: Arc::new(new_right),
                on: join.on,
                filter: join.filter,
                join_type,
                join_constraint: join.join_constraint,
                schema: Arc::new(schema),
                null_equality: join.null_equality,
                null_aware: join.null_aware,
            });
            combine_join_origins(joined, join_type, l_orig, r_orig)
        }
        LogicalPlan::Aggregate(agg) => {
            let (new_input, orig) = propagate_origin(Arc::unwrap_or_clone(agg.input))?;
            let Some(orig_col) = orig else {
                let restored =
                    Aggregate::try_new(Arc::new(new_input), agg.group_expr, agg.aggr_expr)?;
                return Ok((LogicalPlan::Aggregate(restored), None));
            };
            let max_alias = "__avenger_origin_max";
            let mut aggr_expr = agg.aggr_expr;
            aggr_expr.push(max(Expr::Column(orig_col)).alias(max_alias));
            let rebuilt = Aggregate::try_new(Arc::new(new_input), agg.group_expr, aggr_expr)?;
            let rebuilt_plan = LogicalPlan::Aggregate(rebuilt);
            let n_orig = rebuilt_plan.schema().fields().len() - 1;
            let mut exprs = Vec::with_capacity(n_orig + 1);
            for i in 0..n_orig {
                let col = Column::from(rebuilt_plan.schema().qualified_field(i));
                exprs.push(Expr::Column(col));
            }
            let max_col = Column::from(rebuilt_plan.schema().qualified_field(n_orig));
            exprs.push(
                core::coalesce(vec![Expr::Column(max_col), tick_origin_expr()]).alias(ORIGIN),
            );
            let projected = LogicalPlanBuilder::from(rebuilt_plan)
                .project(exprs)?
                .build()?;
            Ok((projected, Some(Column::from_name(ORIGIN))))
        }
        // Correspondence-breaking operators (Sort, Distinct, Union, Values, etc.):
        // drop origin propagation so runtime stamps tick provenance.
        other => Ok((other, None)),
    }
}

fn combine_join_origins(
    joined: LogicalPlan,
    join_type: JoinType,
    l_orig: Option<Column>,
    r_orig: Option<Column>,
) -> Result<(LogicalPlan, Option<Column>)> {
    // Semi / Anti / Mark joins only expose one side's columns.
    let (l_orig, r_orig) = match join_type {
        JoinType::LeftSemi | JoinType::LeftAnti | JoinType::LeftMark => (l_orig, None),
        JoinType::RightSemi | JoinType::RightAnti | JoinType::RightMark => (None, r_orig),
        _ => (l_orig, r_orig),
    };
    match (l_orig, r_orig) {
        (None, None) => Ok((joined, None)),
        (Some(l), None) => {
            if matches!(join_type, JoinType::Right | JoinType::Full) {
                let expr = core::coalesce(vec![Expr::Column(l.clone()), tick_origin_expr()]);
                wrap_origin_expr(joined, std::slice::from_ref(&l), expr)
            } else {
                Ok((joined, Some(l)))
            }
        }
        (None, Some(r)) => {
            if matches!(join_type, JoinType::Left | JoinType::Full) {
                let expr = core::coalesce(vec![Expr::Column(r.clone()), tick_origin_expr()]);
                wrap_origin_expr(joined, std::slice::from_ref(&r), expr)
            } else {
                Ok((joined, Some(r)))
            }
        }
        (Some(l), Some(r)) => {
            // CTE self-join over a single STREAM_NEW: pick GREATEST of both sides,
            // falling back to the non-null side or tick provenance on outer joins.
            let combined = core::coalesce(vec![
                core::greatest(vec![
                    core::coalesce(vec![Expr::Column(l.clone()), Expr::Column(r.clone())]),
                    core::coalesce(vec![Expr::Column(r.clone()), Expr::Column(l.clone())]),
                ]),
                tick_origin_expr(),
            ]);
            wrap_origin_expr(joined, &[l, r], combined)
        }
    }
}

fn wrap_origin_expr(
    plan: LogicalPlan,
    drop_cols: &[Column],
    origin_expr: Expr,
) -> Result<(LogicalPlan, Option<Column>)> {
    let mut exprs = Vec::new();
    for (q, f) in plan.schema().iter() {
        let col = Column::new(q.cloned(), f.name());
        if drop_cols.iter().any(|d| d == &col) {
            continue;
        }
        exprs.push(Expr::Column(col));
    }
    exprs.push(origin_expr.alias(ORIGIN));
    let projected = LogicalPlanBuilder::from(plan).project(exprs)?.build()?;
    Ok((projected, Some(Column::from_name(ORIGIN))))
}
