//! Plan `INSERT [INTO] target_stream [(cols)] [OPTIONS (...)] (query | VALUES ...)`.
//!
//! Resolves target strictly in the stream namespace (writable `CREATE STREAM`,
//! `DECLARE ... WITH STREAM`, or component `OUT` stream parameter) and checks and
//! coerces columns losslessly. Propagates nullable `__avenger_origin` provenance
//! through `STREAM_NEW` queries so sibling writers interleave in causal event order,
//! with runtime filling any `NULL` (outer joins, empty aggregates, mixed unions)
//! using statement-level `(tick_id, max_input_pos)` provenance.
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
        logical_plan::{
            Aggregate, Distinct, Extension, Filter, Join, Limit, Projection, Sort, SubqueryAlias,
            Unnest, Window,
        },
        Expr, LogicalPlan, LogicalPlanBuilder,
    },
};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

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

        // Propagate nullable per-row `__avenger_origin` through `STREAM_NEW` plans;
        // runtime fills any `NULL` (outer joins, empty aggregates, mixed unions) or
        // unpropagated plans with statement-level `(tick_id, max_input_pos)`.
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
        let actual_fields = actual_stream_fields(target, declared);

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
                let col_field = field_for(&actual_fields, col_name, col_ty);
                let target_ty = crate::library::Ty::of_field(&col_field);
                let planned = self.typed_child(
                    expr_ast,
                    target_ty.as_ref().map(super::expr::Expected::ty),
                    scope,
                )?;
                let coerced = self.value_of_field(planned, &col_field, at, scope)?;
                by_name.insert(col_name.to_ascii_lowercase(), coerced);
            }
            // Project full actual target schema in order (contravariant widening P -> C; NULL for omitted).
            let mut proj = Vec::with_capacity(actual_fields.len());
            for actual_field in &actual_fields {
                let col_name = actual_field.name();
                let expr = match by_name.remove(&col_name.to_ascii_lowercase()) {
                    Some(e) => self.cast_matching_field(e, actual_field, scope),
                    None => crate::library::form::null_of_field(actual_field),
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

        // Build final projection matching `actual_stream.schema` (excluding `seq`).
        let actual_fields = actual_stream_fields(target, declared);
        // Validate lossless coercion for every matched column against its declared field.
        let scope = Scope::of(&rows, "INSERT INTO");
        let projected_exprs: Option<&[Expr]> = match rows.plan.as_ref() {
            Some(LogicalPlan::Projection(proj)) => Some(&proj.expr),
            _ => None,
        };
        let mut coerced_exprs: HashMap<String, Expr> = HashMap::new();
        for (lower, (idx, declared_ty)) in matched {
            let col = &rows.columns[idx];
            let at = col.definition.unwrap_or(range);
            let col_expr = Expr::Column(col.column.clone());
            let target_field = field_for(&actual_fields, &lower, &declared_ty);
            // When the query projects a constant string literal (e.g. `SELECT ..., 'bomb' AS kind`),
            // check literal compatibility against string-literal/enum target columns before falling
            // back to the general column coercion check.
            let literal_ok = projected_exprs
                .and_then(|exprs| exprs.get(idx))
                .map(|e| e.clone().unalias_nested().data)
                .is_some_and(|lit_expr| {
                    matches!(
                        &lit_expr,
                        Expr::Literal(
                            ScalarValue::Utf8(Some(_))
                                | ScalarValue::Utf8View(Some(_))
                                | ScalarValue::LargeUtf8(Some(_)),
                            _
                        )
                    ) && crate::library::Ty::of_field(&target_field).is_some_and(|want| {
                        crate::library::inference::Input::new(
                            crate::library::Ty::String,
                            Some(&lit_expr),
                        )
                        .cost(&want)
                        .is_some()
                    })
                });
            let coerced = if literal_ok {
                crate::library::form::cast_to_field(col_expr, &target_field)
            } else {
                self.value_of_field(col_expr, &target_field, at, scope)?
            };
            coerced_exprs.insert(lower, coerced);
        }

        let mut items = Vec::with_capacity(actual_fields.len());
        for actual_field in &actual_fields {
            let col_name = actual_field.name();
            let expr = match coerced_exprs.remove(&col_name.to_ascii_lowercase()) {
                Some(e) => self.cast_matching_field(e, actual_field, scope),
                None => crate::library::form::null_of_field(actual_field),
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

/// Propagate nullable `__avenger_origin` provenance from `STREAM_NEW` scans to the
/// root of an `INSERT INTO` query plan.
///
/// The trailing `__avenger_origin` column may be `NULL` for rows without a direct
/// input origin (for example unmatched rows from an outer join, 0-row ungrouped
/// aggregates, or non-stream branches of a `UNION ALL`); runtime fills those `NULL`s
/// with statement-level `(tick_id, max_input_pos)` provenance when staging writes.
fn propagate_origin_root(
    plan: LogicalPlan,
    target_schema: SchemaRef,
) -> Result<Option<LogicalPlan>> {
    let (rewritten, orig_col) = propagate_origin(plan)?;
    let Some(orig_col) = orig_col else {
        return Ok(None);
    };
    let schema = rewritten.schema();
    let orig_idx = schema.index_of_column(&orig_col)?;
    let payload_fields = target_schema.fields().iter().skip(1);
    let payload_indices: Vec<usize> = (0..schema.fields().len())
        .filter(|&i| i != orig_idx)
        .collect();
    if payload_indices.len() != payload_fields.len() {
        return Ok(None);
    }
    let mut exprs = Vec::with_capacity(payload_indices.len() + 1);
    for (idx, field) in payload_indices.into_iter().zip(payload_fields) {
        let col = Column::from(schema.qualified_field(idx));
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
    Ok(Some(
        LogicalPlanBuilder::from(rewritten)
            .project(exprs)?
            .build()?,
    ))
}

fn null_origin_expr() -> Expr {
    cast(
        Expr::Literal(ScalarValue::Null, None),
        DataType::FixedSizeBinary(avenger_streaming::provenance::ORIGIN_BYTES),
    )
}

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
            let origin_idx = new_ne.schema().fields().len() - 1;
            if let Some(proj) = &mut scan.projection {
                if !proj.contains(&origin_idx) {
                    proj.push(origin_idx);
                }
            }
            let qualifier = scan.table_name.clone();
            let mut fields: Vec<_> = scan
                .projected_schema
                .iter()
                .map(|(q, f)| (q.cloned(), f.clone()))
                .collect();
            fields.push((
                Some(qualifier.clone()),
                Arc::new(Field::new(ORIGIN, DataType::FixedSizeBinary(16), false)),
            ));
            scan.projected_schema = Arc::new(DFSchema::new_with_metadata(
                fields,
                scan.projected_schema.metadata().clone(),
            )?);
            scan.source = provider_as_source(new_ne);
            Ok((
                LogicalPlan::TableScan(scan),
                Some(Column::new(Some(qualifier), ORIGIN)),
            ))
        }
        LogicalPlan::Filter(filter) => {
            let (input, orig) = propagate_origin(Arc::unwrap_or_clone(filter.input))?;
            Ok((
                LogicalPlan::Filter(Filter::try_new(filter.predicate, Arc::new(input))?),
                orig,
            ))
        }
        LogicalPlan::Projection(proj) => {
            let (input, orig) = propagate_origin(Arc::unwrap_or_clone(proj.input))?;
            let Some(orig) = orig else {
                return Ok((
                    LogicalPlan::Projection(Projection::try_new(proj.expr, Arc::new(input))?),
                    None,
                ));
            };
            let mut exprs = proj.expr;
            let existing = exprs.iter().find_map(|e| match e {
                Expr::Column(c) if c.name == ORIGIN => Some(c.clone()),
                Expr::Alias(a) if a.name == ORIGIN => Some(Column::new(a.relation.clone(), ORIGIN)),
                _ => None,
            });
            let out_col = if let Some(col) = existing {
                col
            } else if orig.name == ORIGIN {
                exprs.push(Expr::Column(orig.clone()));
                orig
            } else {
                exprs.push(Expr::Column(orig).alias(ORIGIN));
                Column::from_name(ORIGIN)
            };
            Ok((
                LogicalPlan::Projection(Projection::try_new(exprs, Arc::new(input))?),
                Some(out_col),
            ))
        }
        LogicalPlan::SubqueryAlias(alias) => {
            let (input, orig) = propagate_origin(Arc::unwrap_or_clone(alias.input))?;
            let out = orig.map(|c| Column::new(Some(alias.alias.clone()), c.name));
            Ok((
                LogicalPlan::SubqueryAlias(SubqueryAlias::try_new(Arc::new(input), alias.alias)?),
                out,
            ))
        }
        LogicalPlan::Sort(sort) => {
            let (input, orig) = propagate_origin(Arc::unwrap_or_clone(sort.input))?;
            Ok((
                LogicalPlan::Sort(Sort {
                    expr: sort.expr,
                    input: Arc::new(input),
                    fetch: sort.fetch,
                }),
                orig,
            ))
        }
        LogicalPlan::Limit(limit) => {
            let (input, orig) = propagate_origin(Arc::unwrap_or_clone(limit.input))?;
            Ok((
                LogicalPlan::Limit(Limit {
                    skip: limit.skip,
                    fetch: limit.fetch,
                    input: Arc::new(input),
                }),
                orig,
            ))
        }
        LogicalPlan::Window(win) => {
            let (input, orig) = propagate_origin(Arc::unwrap_or_clone(win.input))?;
            Ok((
                LogicalPlan::Window(Window::try_new(win.window_expr, Arc::new(input))?),
                orig,
            ))
        }
        LogicalPlan::Unnest(unnest) => {
            let (input, orig) = propagate_origin(Arc::unwrap_or_clone(unnest.input))?;
            let Some(orig_col) = orig else {
                return Ok((
                    LogicalPlan::Unnest(Unnest {
                        input: Arc::new(input),
                        ..unnest
                    }),
                    None,
                ));
            };
            let orig_idx = input.schema().index_of_column(&orig_col)?;
            let (q, f) = input.schema().qualified_field(orig_idx);
            let mut fields: Vec<_> = unnest
                .schema
                .iter()
                .map(|(q, f)| (q.cloned(), f.clone()))
                .collect();
            fields.push((q.cloned(), f.clone()));
            let new_schema = DFSchema::new_with_metadata(fields, unnest.schema.metadata().clone())?;
            let mut dependency_indices = unnest.dependency_indices;
            dependency_indices.push(orig_idx);
            Ok((
                LogicalPlan::Unnest(Unnest {
                    input: Arc::new(input),
                    schema: Arc::new(new_schema),
                    dependency_indices,
                    ..unnest
                }),
                Some(orig_col),
            ))
        }
        LogicalPlan::Extension(ext) => {
            if let Some(shared) = ext.node.as_any().downcast_ref::<SharedNode>() {
                let (input, orig) = propagate_origin(shared.input.clone())?;
                let Some(orig_col) = orig else {
                    return Ok((LogicalPlan::Extension(ext), None));
                };
                let new_node = SharedNode::from_bytes(&shared.to_bytes(), input)?;
                return Ok((
                    LogicalPlan::Extension(Extension {
                        node: Arc::new(new_node),
                    }),
                    Some(orig_col),
                ));
            }
            Ok((LogicalPlan::Extension(ext), None))
        }
        LogicalPlan::Union(union) => {
            let mut branches = Vec::with_capacity(union.inputs.len());
            let mut any_origin = false;
            for branch in union.inputs {
                let (new_branch, orig) = propagate_origin(Arc::unwrap_or_clone(branch))?;
                any_origin |= orig.is_some();
                branches.push((new_branch, orig));
            }
            if !any_origin {
                let mut iter = branches.into_iter().map(|(p, _)| p);
                let first = iter.next().expect("union has inputs");
                let mut builder = LogicalPlanBuilder::from(first);
                for next in iter {
                    builder = builder.union(next)?;
                }
                return Ok((builder.build()?, None));
            }
            // Normalize every branch to `(payload..., __avenger_origin)` (NULL for non-stream branches).
            let mut normalized = Vec::with_capacity(branches.len());
            for (branch, orig) in branches {
                let schema = branch.schema();
                let orig_idx = match &orig {
                    Some(col) => Some(schema.index_of_column(col)?),
                    None => None,
                };
                let mut exprs = Vec::with_capacity(schema.fields().len() + 1);
                for i in 0..schema.fields().len() {
                    if Some(i) == orig_idx {
                        continue;
                    }
                    let col = Column::from(schema.qualified_field(i));
                    exprs.push(Expr::Column(col));
                }
                match orig {
                    Some(col) => exprs.push(Expr::Column(col).alias(ORIGIN)),
                    None => exprs.push(null_origin_expr().alias(ORIGIN)),
                }
                normalized.push(LogicalPlanBuilder::from(branch).project(exprs)?.build()?);
            }
            let mut iter = normalized.into_iter();
            let first = iter.next().expect("union has inputs");
            let mut builder = LogicalPlanBuilder::from(first);
            for next in iter {
                builder = builder.union(next)?;
            }
            Ok((builder.build()?, Some(Column::from_name(ORIGIN))))
        }
        LogicalPlan::Join(join) => {
            let join_type = join.join_type;
            let (new_left, l_orig) = propagate_origin(Arc::unwrap_or_clone(join.left))?;
            let (mut new_right, r_orig) = propagate_origin(Arc::unwrap_or_clone(join.right))?;
            // Semi / Anti / Mark joins only expose one side's columns in their output schema.
            let (l_exposed, mut r_exposed) = match join_type {
                JoinType::LeftSemi | JoinType::LeftAnti | JoinType::LeftMark => (l_orig, None),
                JoinType::RightSemi | JoinType::RightAnti | JoinType::RightMark => (None, r_orig),
                _ => (l_orig, r_orig),
            };
            // Avoid duplicate `__avenger_origin` column names in `build_join_schema` when both
            // sides carry an origin (for example a CTE self-join over `STREAM_NEW`).
            if let (Some(l_col), Some(r_col)) = (&l_exposed, &r_exposed) {
                if l_col.name == r_col.name {
                    let r_schema = new_right.schema();
                    let r_idx = r_schema.index_of_column(r_col)?;
                    let alias_name = "__avenger_origin_r";
                    let mut exprs = Vec::with_capacity(r_schema.fields().len());
                    for i in 0..r_schema.fields().len() {
                        let col = Column::from(r_schema.qualified_field(i));
                        if i == r_idx {
                            exprs.push(Expr::Column(col).alias(alias_name));
                        } else {
                            exprs.push(Expr::Column(col));
                        }
                    }
                    new_right =
                        LogicalPlan::Projection(Projection::try_new(exprs, Arc::new(new_right))?);
                    r_exposed = Some(Column::from_name(alias_name));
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
            match (l_exposed, r_exposed) {
                (None, None) => Ok((joined, None)),
                (Some(l), None) => Ok((joined, Some(l))),
                (None, Some(r)) => Ok((joined, Some(r))),
                (Some(l), Some(r)) => {
                    let j_schema = joined.schema();
                    let l_idx = j_schema.index_of_column(&l)?;
                    let r_idx = j_schema.index_of_column(&r)?;
                    let mut exprs = Vec::with_capacity(j_schema.fields().len());
                    for i in 0..j_schema.fields().len() {
                        if i == l_idx || i == r_idx {
                            continue;
                        }
                        exprs.push(Expr::Column(Column::from(j_schema.qualified_field(i))));
                    }
                    let combined = core::coalesce(vec![
                        core::greatest(vec![Expr::Column(l.clone()), Expr::Column(r.clone())]),
                        Expr::Column(l),
                        Expr::Column(r),
                    ])
                    .alias(ORIGIN);
                    exprs.push(combined);
                    let projected = LogicalPlanBuilder::from(joined).project(exprs)?.build()?;
                    Ok((projected, Some(Column::from_name(ORIGIN))))
                }
            }
        }
        LogicalPlan::Aggregate(agg) => {
            let (input, orig) = propagate_origin(Arc::unwrap_or_clone(agg.input))?;
            let Some(orig_col) = orig else {
                return Ok((
                    LogicalPlan::Aggregate(Aggregate::try_new(
                        Arc::new(input),
                        agg.group_expr,
                        agg.aggr_expr,
                    )?),
                    None,
                ));
            };
            let mut aggr_expr = agg.aggr_expr;
            aggr_expr.push(max(Expr::Column(orig_col)).alias(ORIGIN));
            let rebuilt = Aggregate::try_new(Arc::new(input), agg.group_expr, aggr_expr)?;
            Ok((
                LogicalPlan::Aggregate(rebuilt),
                Some(Column::from_name(ORIGIN)),
            ))
        }
        LogicalPlan::Distinct(Distinct::All(input)) => {
            let (new_input, orig) = propagate_origin(Arc::unwrap_or_clone(input))?;
            let Some(orig_col) = orig else {
                return Ok((
                    LogicalPlan::Distinct(Distinct::All(Arc::new(new_input))),
                    None,
                ));
            };
            let schema = new_input.schema();
            let orig_idx = schema.index_of_column(&orig_col)?;
            let group_expr: Vec<Expr> = (0..schema.fields().len())
                .filter(|&i| i != orig_idx)
                .map(|i| Expr::Column(Column::from(schema.qualified_field(i))))
                .collect();
            let agg = Aggregate::try_new(
                Arc::new(new_input),
                group_expr,
                vec![max(Expr::Column(orig_col)).alias(ORIGIN)],
            )?;
            Ok((LogicalPlan::Aggregate(agg), Some(Column::from_name(ORIGIN))))
        }
        other => Ok((other, None)),
    }
}

fn field_for(
    actual_fields: &[datafusion::arrow::datatypes::Field],
    name: &str,
    fallback_ty: &DataType,
) -> datafusion::arrow::datatypes::Field {
    actual_fields
        .iter()
        .find(|f| f.name().eq_ignore_ascii_case(name))
        .cloned()
        .unwrap_or_else(|| {
            datafusion::arrow::datatypes::Field::new(name, fallback_ty.clone(), true)
        })
}

fn actual_stream_fields(
    target: &InsertTarget,
    declared: &[(String, DataType)],
) -> Vec<datafusion::arrow::datatypes::Field> {
    match target.actual_stream() {
        Some(s) => s
            .schema
            .fields()
            .iter()
            .skip(1)
            .map(|f| f.as_ref().clone())
            .collect(),
        None => declared
            .iter()
            .map(|(n, t)| datafusion::arrow::datatypes::Field::new(n, t.clone(), true))
            .collect(),
    }
}
