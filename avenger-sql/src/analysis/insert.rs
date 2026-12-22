//! Plan `INSERT [INTO] target_stream [(cols)] [OPTIONS (...)] (query | VALUES ...)`.
//!
//! Resolves target strictly in the stream namespace (writable `CREATE STREAM`,
//! `DECLARE ... WITH STREAM`, or component `OUT` stream parameter) and checks and
//! coerces columns losslessly. Runtime stamps statement-level `(tick_id, max_input_pos)`
//! provenance at the `INSERT INTO` boundary.
use super::{
    build::cast,
    expr::Scope,
    held::{reads_new_events, NewEvents},
    model::Definition,
    rows::Item,
    Pass, StatementPlan,
};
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
    common::{Column, DFSchema, Result, ScalarValue},
    datasource::{provider_as_source, source_as_provider, TableProvider},
    logical_expr::{
        logical_plan::{Filter, Projection, SubqueryAlias},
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

        // Preserve per-row provenance for simple Filter/Projection/SubqueryAlias chains
        // over STREAM_NEW; complex plans fall back to statement-level (tick_id, max_input_pos).
        let (plan, has_origin_col) = if !is_values && reads_new_events(&plan) {
            match propagate_simple_origin_root(plan.clone(), actual_stream.schema.clone()) {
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

/// Fast-path provenance pass-through for simple `Projection` / `Filter` / `SubqueryAlias`
/// chains directly over `STREAM_NEW`. Any other operator returns `Ok(None)` so runtime
/// stamps statement-level `(tick_id, max_input_pos)` provenance.
fn propagate_simple_origin_root(
    plan: LogicalPlan,
    target_schema: SchemaRef,
) -> Result<Option<LogicalPlan>> {
    let Some((rewritten, orig_col)) = propagate_simple_origin(plan)? else {
        return Ok(None);
    };
    let schema = rewritten.schema();
    let payload_count = target_schema.fields().len() - 1;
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
    Ok(Some(
        LogicalPlanBuilder::from(rewritten)
            .project(exprs)?
            .build()?,
    ))
}

fn propagate_simple_origin(plan: LogicalPlan) -> Result<Option<(LogicalPlan, Column)>> {
    match plan {
        LogicalPlan::TableScan(mut scan) => {
            let Ok(provider) = source_as_provider(&scan.source) else {
                return Ok(None);
            };
            let Some(ne) = provider.downcast_ref::<NewEvents>() else {
                return Ok(None);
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
            Ok(Some((
                LogicalPlan::TableScan(scan),
                Column::new(Some(qualifier), ORIGIN),
            )))
        }
        LogicalPlan::Filter(filter) => {
            let Some((input, orig)) = propagate_simple_origin(Arc::unwrap_or_clone(filter.input))?
            else {
                return Ok(None);
            };
            Ok(Some((
                LogicalPlan::Filter(Filter::try_new(filter.predicate, Arc::new(input))?),
                orig,
            )))
        }
        LogicalPlan::Projection(proj) => {
            let Some((input, orig)) = propagate_simple_origin(Arc::unwrap_or_clone(proj.input))?
            else {
                return Ok(None);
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
            Ok(Some((
                LogicalPlan::Projection(Projection::try_new(exprs, Arc::new(input))?),
                out_col,
            )))
        }
        LogicalPlan::SubqueryAlias(alias) => {
            let Some((input, orig)) = propagate_simple_origin(Arc::unwrap_or_clone(alias.input))?
            else {
                return Ok(None);
            };
            let col = Column::new(Some(alias.alias.clone()), orig.name);
            Ok(Some((
                LogicalPlan::SubqueryAlias(SubqueryAlias::try_new(Arc::new(input), alias.alias)?),
                col,
            )))
        }
        _ => Ok(None),
    }
}
