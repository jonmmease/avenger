//! Parameterized plans of the fronts, cached by `(template, early_values, param_types)` so
//! scalar parameter updates skip both logical re-optimization and physical re-planning.

use std::{
    any::Any,
    collections::{BTreeSet, HashMap},
    sync::{Arc, Mutex},
};

use datafusion::{
    arrow::{
        array::RecordBatch,
        datatypes::{DataType, Field, SchemaRef},
    },
    common::{
        DFSchemaRef, ParamValues, Result, ScalarValue, internal_err,
        metadata::ScalarAndMetadata,
        tree_node::{Transformed, TreeNode, TreeNodeRecursion},
    },
    datasource::{MemTable, provider_as_source, source_as_provider},
    logical_expr::{
        Expr, Limit, LogicalPlan, LogicalPlanBuilder, TableScan, Values, expr::Placeholder,
        expr_rewriter::NamePreserver, simplify::SimplifyContext,
    },
    optimizer::simplify_expressions::ExprSimplifier,
    prelude::SessionContext,
};

use crate::{
    expr_param_names,
    fronts::Sessions,
    param_names,
    reuse::{
        BatchSlot, BatchSlotTable, Cell, CellFunction, LiveTable, Reusable, has_dynamic_filter,
        single_use,
    },
};

/// Maximum number of cached templates per [`Sessions`].
const TEMPLATE_ENTRIES: usize = 32;

/// Key of a cached streaming template: its unoptimized logical plan, optional replaced event
/// scan, literal values of early-bound parameters (limits/extensions), and data types of
/// cell-bound scalar parameters.
#[derive(Clone, PartialEq, Eq, Hash)]
struct TemplateKey {
    template: LogicalPlan,
    replace_scan: Option<TableScan>,
    early: Vec<(String, ScalarValue)>,
    param_types: Vec<(String, DataType)>,
}

enum TemplateEntry {
    Prepared(Arc<PreparedTemplate>),
    /// Logical optimization with typed placeholders failed where literal binding succeeded; skip
    /// re-attempting template preparation for this key and bind literals directly.
    LiteralOnly,
}

/// Bounded LRU cache of compiled streaming templates owned by [`Sessions`].
#[derive(Default)]
pub(crate) struct TemplateCache {
    entries: Vec<(TemplateKey, TemplateEntry)>,
}

impl TemplateCache {
    fn get(&mut self, key: &TemplateKey) -> Option<&TemplateEntry> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        let entry = self.entries.remove(pos);
        self.entries.push(entry);
        self.entries.last().map(|(_, v)| v)
    }

    fn insert(&mut self, key: TemplateKey, entry: TemplateEntry) {
        if let Some(pos) = self.entries.iter().position(|(k, _)| k == &key) {
            self.entries.remove(pos);
        } else if self.entries.len() == TEMPLATE_ENTRIES {
            self.entries.remove(0);
        }
        self.entries.push((key, entry));
    }
}

/// A compiled reusable physical plan together with the scalar cells that it reads on each run.
struct ReusableTemplate {
    plan: Arc<Reusable>,
    cells: Vec<(String, Cell)>,
}

/// Lifecycle of a reusable physical plan for one execution tier (`small` or `large`).
enum ReuseState {
    Unbuilt,
    Built(Arc<ReusableTemplate>),
    /// Reuse was disabled after a build skip, build failure, or runtime execution fallback.
    Disabled,
}

/// A cached, logically optimized streaming template with typed placeholders and optional
/// [`BatchSlot`] input scan.
struct PreparedTemplate {
    unoptimized_schema: DFSchemaRef,
    optimized: LogicalPlan,
    /// Maximal column-free expressions containing at least one placeholder (e.g. `CAST($p AS Int64)`
    /// inserted by type coercion) evaluated eagerly at `set_params` time so invalid parameter
    /// values fail immediately just as literal binding does.
    const_checks: Vec<Expr>,
    batch_slot: Option<(BatchSlot, SchemaRef)>,
    small: Mutex<ReuseState>,
    large: Mutex<ReuseState>,
}

impl PreparedTemplate {
    fn slot(&self, small: bool) -> &Mutex<ReuseState> {
        match small {
            true => &self.small,
            false => &self.large,
        }
    }
}

/// Clears a [`BatchSlot`] when dropped so input batches are never retained or leaked across runs.
struct BatchSlotGuard<'a> {
    slot: Option<&'a BatchSlot>,
}

impl Drop for BatchSlotGuard<'_> {
    fn drop(&mut self) {
        if let Some(slot) = self.slot {
            slot.lock().unwrap_or_else(|p| p.into_inner()).clear();
        }
    }
}

/// An optimized plan of the fronts, optionally backed by a shared [`PreparedTemplate`] whose
/// scalar parameters are fed through [`CellFunction`] cells and whose frame input (if any) is fed
/// through a [`BatchSlot`].
pub(crate) struct Planned {
    kind: PlannedKind,
}

enum PlannedKind {
    Prepared {
        entry: Arc<PreparedTemplate>,
        /// Cell-bound scalar parameter values keyed by placeholder id (including leading `$`).
        params: HashMap<String, ScalarAndMetadata>,
    },
    /// Literal-bound fallback when template optimization with typed placeholders failed.
    Literal {
        unoptimized_schema: DFSchemaRef,
        optimized: LogicalPlan,
        input_schema: Option<SchemaRef>,
    },
}

impl Planned {
    /// Wraps an already-optimized, parameter-free plan (used for placeholders and unit tests).
    pub(crate) fn new(plan: LogicalPlan) -> Self {
        let schema = plan.schema().clone();
        Self {
            kind: PlannedKind::Prepared {
                entry: Arc::new(PreparedTemplate {
                    unoptimized_schema: schema,
                    optimized: plan,
                    const_checks: Vec::new(),
                    batch_slot: None,
                    small: Mutex::new(ReuseState::Unbuilt),
                    large: Mutex::new(ReuseState::Unbuilt),
                }),
                params: HashMap::new(),
            },
        }
    }

    #[cfg(test)]
    pub(crate) fn with_reusable(plan: LogicalPlan, reusable: Arc<Reusable>) -> Self {
        let schema = plan.schema().clone();
        Self {
            kind: PlannedKind::Prepared {
                entry: Arc::new(PreparedTemplate {
                    unoptimized_schema: schema,
                    optimized: plan,
                    const_checks: Vec::new(),
                    batch_slot: None,
                    small: Mutex::new(ReuseState::Built(Arc::new(ReusableTemplate {
                        plan: reusable,
                        cells: Vec::new(),
                    }))),
                    large: Mutex::new(ReuseState::Unbuilt),
                }),
                params: HashMap::new(),
            },
        }
    }

    /// Prepares or reuses a cached template for `template` (an unoptimized plan), optionally
    /// replacing `input_scan` with a [`BatchSlotTable`], and binding `params`.
    pub(crate) fn from_template(
        sessions: &Sessions,
        template: &LogicalPlan,
        input_scan: Option<&TableScan>,
        params: &Option<ParamValues>,
    ) -> Result<Self> {
        let all_names = param_names(template);
        let mut early_names = early_params(template);
        let inferred = inferred_placeholder_types(template);

        let mut early_vec = Vec::new();
        let mut early_map: HashMap<String, ScalarAndMetadata> = HashMap::new();
        let mut param_types = Vec::new();
        let mut late_map: HashMap<String, ScalarAndMetadata> = HashMap::new();

        for name in &all_names {
            let id = format!("${name}");
            let Some(pv) = params else {
                return internal_err!("template reads parameter `{name}`, which has no value");
            };
            let value = pv.get_placeholders_with_values(&id)?;
            // DataFusion's type coercion parses string literals differently from non-literal
            // string expressions when compared against non-string columns (e.g. `Int64 > '42'`
            // parses `'42'` as `Int64` and errors on `'not_an_int'`, whereas a non-literal `Utf8`
            // placeholder would coerce both sides to `Utf8`). Bind string values in non-string
            // positions early so literal coercion semantics are preserved.
            if is_string_type(&value.value.data_type())
                && inferred.get(name).is_some_and(|expected| {
                    !is_string_type(expected) && *expected != DataType::Null
                })
            {
                early_names.insert(name.clone());
            }
            if early_names.contains(name) {
                early_vec.push((name.clone(), value.value.clone()));
                early_map.insert(name.clone(), value);
            } else {
                param_types.push((name.clone(), value.value.data_type()));
                late_map.insert(name.clone(), value);
            }
        }

        let key = TemplateKey {
            template: template.clone(),
            replace_scan: input_scan.cloned(),
            early: early_vec,
            param_types,
        };

        let cached = {
            let mut cache = sessions.templates.lock().unwrap_or_else(|p| p.into_inner());
            cache.get(&key).map(|entry| match entry {
                TemplateEntry::Prepared(p) => Some(p.clone()),
                TemplateEntry::LiteralOnly => None,
            })
        };

        if let Some(hit) = cached {
            return match hit {
                Some(entry) => {
                    validate_const_checks(&entry.const_checks, &late_map, sessions)?;
                    Ok(Self {
                        kind: PlannedKind::Prepared {
                            entry,
                            params: late_map,
                        },
                    })
                }
                None => Self::build_literal(sessions, template, input_scan, params),
            };
        }

        match build_prepared_template(sessions, template, input_scan, &early_map, &late_map) {
            Ok(entry) => {
                let mut cache = sessions.templates.lock().unwrap_or_else(|p| p.into_inner());
                cache.insert(key, TemplateEntry::Prepared(entry.clone()));
                drop(cache);
                validate_const_checks(&entry.const_checks, &late_map, sessions)?;
                Ok(Self {
                    kind: PlannedKind::Prepared {
                        entry,
                        params: late_map,
                    },
                })
            }
            Err(error) => {
                // Only fall back and record if literal binding succeeds; otherwise the query
                // itself is invalid for these parameters.
                let literal = Self::build_literal(sessions, template, input_scan, params)?;
                let mut cache = sessions.templates.lock().unwrap_or_else(|p| p.into_inner());
                cache.insert(key, TemplateEntry::LiteralOnly);
                drop(cache);
                sessions.fall_back(&error);
                Ok(literal)
            }
        }
    }

    fn build_literal(
        sessions: &Sessions,
        template: &LogicalPlan,
        input_scan: Option<&TableScan>,
        params: &Option<ParamValues>,
    ) -> Result<Self> {
        let (plan, input_schema) = match input_scan {
            Some(scan) => {
                let schema = Arc::new(scan.projected_schema.as_arrow().clone());
                let slot = Arc::new(Mutex::new(Vec::new()));
                let table = Arc::new(BatchSlotTable::new(schema.clone(), slot));
                (replace_scan(template, scan, table)?, Some(schema))
            }
            None => (template.clone(), None),
        };
        let bound = match params {
            Some(params) => plan.with_param_values(params.clone())?,
            None => plan,
        };
        let unoptimized_schema = bound.schema().clone();
        let optimized = sessions.ctx.state().optimize(&bound)?;
        Ok(Self {
            kind: PlannedKind::Literal {
                unoptimized_schema,
                optimized,
                input_schema,
            },
        })
    }

    /// The unoptimized schema of the plan (preserving original column qualifiers and coerced types).
    pub(crate) fn unoptimized_schema(&self) -> &DFSchemaRef {
        match &self.kind {
            PlannedKind::Prepared { entry, .. } => &entry.unoptimized_schema,
            PlannedKind::Literal {
                unoptimized_schema, ..
            } => unoptimized_schema,
        }
    }

    /// The optimized logical plan.
    pub(crate) fn plan(&self) -> &LogicalPlan {
        match &self.kind {
            PlannedKind::Prepared { entry, .. } => &entry.optimized,
            PlannedKind::Literal { optimized, .. } => optimized,
        }
    }

    /// Executes the plan over `rows` rows (reading from its live `Slot` tables).
    pub(crate) async fn execute(
        &self,
        sessions: &Sessions,
        rows: usize,
    ) -> Result<Vec<RecordBatch>> {
        self.execute_inner(sessions, rows, None).await
    }

    /// Executes the plan over `rows` rows, feeding `input` into the plan's [`BatchSlot`].
    pub(crate) async fn execute_with_input(
        &self,
        sessions: &Sessions,
        rows: usize,
        input: RecordBatch,
    ) -> Result<Vec<RecordBatch>> {
        self.execute_inner(sessions, rows, Some(input)).await
    }

    async fn execute_inner(
        &self,
        sessions: &Sessions,
        rows: usize,
        input: Option<RecordBatch>,
    ) -> Result<Vec<RecordBatch>> {
        let small = sessions.small(rows);
        let ctx = sessions.of(rows);
        match &self.kind {
            PlannedKind::Literal {
                optimized,
                input_schema,
                ..
            } => {
                let plan = substitute_batch_slot(optimized, input, input_schema.as_ref())?;
                execute_plan(sessions.fallback_of(rows), &plan).await
            }
            PlannedKind::Prepared { entry, params } => {
                let slot = entry.slot(small);
                let current = {
                    let state = slot.lock().unwrap_or_else(|p| p.into_inner());
                    match &*state {
                        ReuseState::Unbuilt => None,
                        ReuseState::Built(plan) => Some(Some(plan.clone())),
                        ReuseState::Disabled => Some(None),
                    }
                };
                let built = match current {
                    Some(existing) => existing,
                    None => match build_reusable(ctx, &entry.optimized, params).await {
                        Ok(Ok(template)) => {
                            let mut state = slot.lock().unwrap_or_else(|p| p.into_inner());
                            match &*state {
                                ReuseState::Unbuilt => {
                                    *state = ReuseState::Built(template.clone());
                                    Some(template)
                                }
                                ReuseState::Built(existing) => Some(existing.clone()),
                                ReuseState::Disabled => None,
                            }
                        }
                        Ok(Err(reason)) => {
                            let batches =
                                execute_fresh(sessions.fallback_of(rows), entry, params, input)
                                    .await?;
                            let mut state = slot.lock().unwrap_or_else(|p| p.into_inner());
                            if !matches!(*state, ReuseState::Disabled) {
                                *state = ReuseState::Disabled;
                                sessions.fall_back_message(reason);
                            }
                            return Ok(batches);
                        }
                        Err(error) => {
                            let batches =
                                execute_fresh(sessions.fallback_of(rows), entry, params, input)
                                    .await?;
                            let mut state = slot.lock().unwrap_or_else(|p| p.into_inner());
                            if !matches!(*state, ReuseState::Disabled) {
                                *state = ReuseState::Disabled;
                                sessions.fall_back(&error);
                            }
                            return Ok(batches);
                        }
                    },
                };

                if let Some((template, using)) =
                    built.as_ref().and_then(|t| t.plan.take().map(|u| (t, u)))
                {
                    write_cells(&template.cells, params)?;
                    let _slot_guard = write_batch_slot(&entry.batch_slot, input.as_ref());
                    return match using.collect(ctx.task_ctx()).await {
                        Ok(batches) => Ok(batches),
                        Err(error) => {
                            drop(_slot_guard);
                            drop(using);
                            let batches =
                                execute_fresh(sessions.fallback_of(rows), entry, params, input)
                                    .await?;
                            let mut state = slot.lock().unwrap_or_else(|p| p.into_inner());
                            if !matches!(*state, ReuseState::Disabled) {
                                *state = ReuseState::Disabled;
                                sessions.fall_back(&error);
                            }
                            Ok(batches)
                        }
                    };
                }

                execute_fresh(sessions.fallback_of(rows), entry, params, input).await
            }
        }
    }
}

/// Parameters inside `template` that must be bound as literals before logical optimization
/// (`Limit` skip/fetch and custom `Extension` nodes).
fn early_params(template: &LogicalPlan) -> BTreeSet<String> {
    let mut early = BTreeSet::new();
    let _ = template.apply_with_subqueries(|node| {
        match node {
            LogicalPlan::Limit(limit) => {
                for expr in limit.skip.iter().chain(&limit.fetch) {
                    expr_param_names(expr, &mut early);
                }
            }
            LogicalPlan::Extension(_) => {
                let _ = node.apply_expressions(|expr| {
                    expr_param_names(expr, &mut early);
                    Ok(TreeNodeRecursion::Continue)
                });
            }
            _ => {}
        }
        Ok(TreeNodeRecursion::Continue)
    });
    early
}

fn is_string_type(ty: &DataType) -> bool {
    matches!(
        ty,
        DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View
    )
}

/// Infers the expected data type of placeholders in `template` from surrounding column expressions
/// or explicit casts (e.g. `last - first > $b` or `CAST($b AS Int64)` infers `Int64` for `b`).
fn inferred_placeholder_types(template: &LogicalPlan) -> HashMap<String, DataType> {
    let mut types = HashMap::new();
    let _ = template.apply_with_subqueries(|node| {
        let schema = node
            .inputs()
            .first()
            .map(|input| input.schema())
            .unwrap_or_else(|| node.schema());
        let _ = node.apply_expressions(|expr| {
            // Clear `Null`-typed placeholder fields so `infer_placeholder_types` can infer the
            // real type from surrounding column expressions.
            let stripped = expr
                .clone()
                .transform_up(|e| match e {
                    Expr::Placeholder(Placeholder { id, field })
                        if field
                            .as_ref()
                            .is_some_and(|f| *f.data_type() == DataType::Null) =>
                    {
                        Ok(Transformed::yes(Expr::Placeholder(Placeholder {
                            id,
                            field: None,
                        })))
                    }
                    other => Ok(Transformed::no(other)),
                })
                .map(|t| t.data)
                .unwrap_or_else(|_| expr.clone());
            let candidate = stripped
                .clone()
                .infer_placeholder_types(schema)
                .map(|(e, _)| e)
                .unwrap_or(stripped);
            let _ = candidate.apply(|e| {
                match e {
                    Expr::Placeholder(Placeholder {
                        id,
                        field: Some(field),
                    }) if *field.data_type() != DataType::Null => {
                        types
                            .entry(id.trim_start_matches('$').to_string())
                            .or_insert_with(|| field.data_type().clone());
                    }
                    Expr::Cast(cast) => {
                        if let Expr::Placeholder(Placeholder { id, .. }) = cast.expr.as_ref() {
                            types
                                .entry(id.trim_start_matches('$').to_string())
                                .or_insert_with(|| cast.field.data_type().clone());
                        }
                    }
                    _ => {}
                }
                Ok(TreeNodeRecursion::Continue)
            });
            Ok(TreeNodeRecursion::Continue)
        });
        Ok(TreeNodeRecursion::Continue)
    });
    types
}

/// Replaces `original_scan` in `template` with a scan over `replacement`.
fn replace_scan(
    template: &LogicalPlan,
    original_scan: &TableScan,
    replacement: Arc<BatchSlotTable>,
) -> Result<LogicalPlan> {
    let scan = LogicalPlanBuilder::scan(
        original_scan.table_name.clone(),
        provider_as_source(replacement),
        None,
    )?
    .build()?;
    let original = LogicalPlan::TableScan(original_scan.clone());
    let replaced = (template.clone())
        .transform_down(|p| match p == original {
            true => Ok(Transformed::new(
                scan.clone(),
                true,
                TreeNodeRecursion::Jump,
            )),
            false => Ok(Transformed::no(p)),
        })?
        .data;
    Ok(replaced)
}

/// Builds a [`PreparedTemplate`]: replaces optional `input_scan` with a [`BatchSlotTable`],
/// binds `early` placeholders as literals, stamps types onto `late` placeholders, and runs
/// DataFusion's logical optimizer once.
fn build_prepared_template(
    sessions: &Sessions,
    template: &LogicalPlan,
    input_scan: Option<&TableScan>,
    early: &HashMap<String, ScalarAndMetadata>,
    late: &HashMap<String, ScalarAndMetadata>,
) -> Result<Arc<PreparedTemplate>> {
    let (base, batch_slot) = match input_scan {
        Some(scan) => {
            let schema = Arc::new(scan.projected_schema.as_arrow().clone());
            let slot: BatchSlot = Arc::new(Mutex::new(Vec::new()));
            let table = Arc::new(BatchSlotTable::new(schema.clone(), slot.clone()));
            (replace_scan(template, scan, table)?, Some((slot, schema)))
        }
        None => (template.clone(), None),
    };

    let typed = base
        .transform_up_with_subqueries(|plan| {
            let names = NamePreserver::new(&plan);
            let plan = plan.map_expressions(|expr| {
                let name = names.save(&expr);
                let bound = expr.transform_up(|expr| match expr {
                    Expr::Placeholder(Placeholder { id, field }) => {
                        let key = id.trim_start_matches('$');
                        if let Some(value) = early.get(key) {
                            let (value, metadata) = value.clone().into_inner();
                            return Ok(Transformed::yes(Expr::Literal(value, metadata)));
                        }
                        let Some(value) = late.get(key) else {
                            return Ok(Transformed::no(Expr::Placeholder(Placeholder {
                                id,
                                field,
                            })));
                        };
                        let typed = Field::new(&id, value.value.data_type(), true);
                        let typed = match &value.metadata {
                            Some(metadata) => metadata.add_to_field(typed),
                            None => typed,
                        };
                        Ok(Transformed::yes(Expr::Placeholder(Placeholder {
                            id,
                            field: Some(Arc::new(typed)),
                        })))
                    }
                    expr => Ok(Transformed::no(expr)),
                })?;
                Ok(bound.update_data(|expr| name.restore(expr)))
            })?;
            plan.map_data(|plan| match plan {
                LogicalPlan::Values(Values { values, .. }) => {
                    LogicalPlanBuilder::values(values)?.build()
                }
                plan => plan.recompute_schema(),
            })
        })?
        .data;
    let typed = literal_limits(typed)?;
    let unoptimized_schema = typed.schema().clone();
    let optimized = sessions.ctx.state().optimize(&typed)?;
    let const_checks = extract_const_checks(&optimized);
    Ok(Arc::new(PreparedTemplate {
        unoptimized_schema,
        optimized,
        const_checks,
        batch_slot,
        small: Mutex::new(ReuseState::Unbuilt),
        large: Mutex::new(ReuseState::Unbuilt),
    }))
}

/// Collects maximal sub-expressions in `plan` that reference at least one placeholder, reference
/// no columns or subqueries, and are not bare placeholders (for example `CAST($p AS Int64)`).
fn extract_const_checks(plan: &LogicalPlan) -> Vec<Expr> {
    let mut checks = Vec::new();
    let _ = plan.apply_with_subqueries(|node| {
        let _ = node.apply_expressions(|expr| {
            collect_const_checks(expr, &mut checks);
            Ok(TreeNodeRecursion::Continue)
        });
        Ok(TreeNodeRecursion::Continue)
    });
    checks
}

fn collect_const_checks(expr: &Expr, out: &mut Vec<Expr>) {
    let mut has_placeholder = false;
    let mut has_column_or_subquery = false;
    let _ = expr.apply(|e| match e {
        Expr::Placeholder(_) => {
            has_placeholder = true;
            Ok(TreeNodeRecursion::Continue)
        }
        Expr::Column(_)
        | Expr::OuterReferenceColumn(_, _)
        | Expr::ScalarSubquery(_)
        | Expr::Exists(_)
        | Expr::InSubquery(_) => {
            has_column_or_subquery = true;
            Ok(TreeNodeRecursion::Stop)
        }
        _ => Ok(TreeNodeRecursion::Continue),
    });
    if !has_placeholder {
        return;
    }
    if !has_column_or_subquery {
        if !matches!(expr, Expr::Placeholder(_)) {
            out.push(expr.clone());
        }
        return;
    }
    let _ = expr.apply_children(|child| {
        collect_const_checks(child, out);
        Ok(TreeNodeRecursion::Continue)
    });
}

fn validate_const_checks(
    checks: &[Expr],
    params: &HashMap<String, ScalarAndMetadata>,
    sessions: &Sessions,
) -> Result<()> {
    if checks.is_empty() {
        return Ok(());
    }
    let state = sessions.ctx.state();
    let simplify = SimplifyContext::builder()
        .with_config_options(state.config_options().clone())
        .with_query_execution_start_time(state.execution_props().query_execution_start_time)
        .build();
    let simplifier = ExprSimplifier::new(simplify);
    for expr in checks {
        let bound = expr
            .clone()
            .transform_up(|e| match e {
                Expr::Placeholder(Placeholder { id, .. }) => {
                    let key = id.trim_start_matches('$');
                    let Some(value) = params.get(key) else {
                        return internal_err!("template check has no value for {id}");
                    };
                    let (value, metadata) = value.clone().into_inner();
                    Ok(Transformed::yes(Expr::Literal(value, metadata)))
                }
                other => Ok(Transformed::no(other)),
            })?
            .data;
        let _ = simplifier.simplify(bound)?;
    }
    Ok(())
}

fn literal_limits(plan: LogicalPlan) -> Result<LogicalPlan> {
    let simplifier = ExprSimplifier::new(SimplifyContext::default());
    let simplify = |expr: Option<Box<Expr>>| {
        expr.map(|expr| simplifier.simplify(*expr).map(Box::new))
            .transpose()
    };
    let plan = plan.transform_up_with_subqueries(|plan| match plan {
        LogicalPlan::Limit(limit) => Ok(Transformed::yes(LogicalPlan::Limit(Limit {
            skip: simplify(limit.skip)?,
            fetch: simplify(limit.fetch)?,
            input: limit.input,
        }))),
        plan => Ok(Transformed::no(plan)),
    })?;
    Ok(plan.data)
}

/// Builds a [`ReusableTemplate`] from `optimized` by replacing placeholders with
/// [`CellFunction`]s and `MemTable` scans with [`LiveTable`]s.
async fn build_reusable(
    ctx: &SessionContext,
    optimized: &LogicalPlan,
    params: &HashMap<String, ScalarAndMetadata>,
) -> Result<std::result::Result<Arc<ReusableTemplate>, String>> {
    let mut single = None;
    optimized.apply_with_subqueries(|node| {
        if let Some(operator) = single_use(node) {
            single = Some(operator);
            return Ok(TreeNodeRecursion::Stop);
        }
        Ok(TreeNodeRecursion::Continue)
    })?;
    if let Some(operator) = single {
        return Ok(Err(format!(
            "reusable front plan holds single-use operator: {operator}"
        )));
    }

    let mut cells: Vec<(String, Cell)> = Vec::new();
    let mut other: Option<String> = None;
    let live = (optimized.clone())
        .transform_up_with_subqueries(|plan| {
            let names = NamePreserver::new(&plan);
            let plan = plan.map_expressions(|expr| {
                let name = names.save(&expr);
                let called = expr.transform_up(|expr| {
                    let Expr::Placeholder(Placeholder { id, .. }) = expr else {
                        return Ok(Transformed::no(expr));
                    };
                    let key = id.trim_start_matches('$');
                    let Some(value) = params.get(key) else {
                        return internal_err!("reusable front plan has no value for {id}");
                    };
                    let cell = match cells.iter().find(|(known, _)| known == key) {
                        Some((_, cell)) => cell.clone(),
                        None => {
                            let cell = Arc::new(Mutex::new(value.value.clone()));
                            cells.push((key.to_string(), cell.clone()));
                            cell
                        }
                    };
                    Ok(Transformed::yes(CellFunction::expr(
                        id,
                        &value.value,
                        value.metadata.as_ref(),
                        cell,
                    )))
                })?;
                Ok(called.update_data(|expr| name.restore(expr)))
            })?;
            plan.transform_data(|plan| {
                let LogicalPlan::TableScan(scan) = plan else {
                    return Ok(Transformed::no(plan));
                };
                if let Ok(table) = source_as_provider(&scan.source) {
                    if (table.as_ref() as &dyn Any).is::<BatchSlotTable>() {
                        return Ok(Transformed::no(LogicalPlan::TableScan(scan)));
                    }
                    if let Some(live) = LiveTable::of(&table) {
                        return Ok(Transformed::yes(LogicalPlan::TableScan(TableScan {
                            source: provider_as_source(Arc::new(live)),
                            ..scan
                        })));
                    }
                }
                if other.is_none() {
                    other = Some(scan.table_name.to_string());
                }
                Ok(Transformed::no(LogicalPlan::TableScan(scan)))
            })
        })?
        .data;

    if let Some(table) = other {
        return Ok(Err(format!(
            "reusable front plan scans non-memory table `{table}`"
        )));
    }

    let state = ctx.state();
    let physical = (state.query_planner())
        .create_physical_plan(&live, &state)
        .await?;
    if has_dynamic_filter(&physical) {
        return Ok(Err("reusable front plan holds a dynamic filter".to_string()));
    }
    Ok(Ok(Arc::new(ReusableTemplate {
        plan: Reusable::new(physical),
        cells,
    })))
}

fn write_cells(
    cells: &[(String, Cell)],
    params: &HashMap<String, ScalarAndMetadata>,
) -> Result<()> {
    for (id, cell) in cells {
        let Some(value) = params.get(id) else {
            return internal_err!("reusable front plan has no value for {id}");
        };
        *cell.lock().unwrap_or_else(|p| p.into_inner()) = value.value.clone();
    }
    Ok(())
}

fn write_batch_slot<'a>(
    batch_slot: &'a Option<(BatchSlot, SchemaRef)>,
    input: Option<&RecordBatch>,
) -> BatchSlotGuard<'a> {
    let slot = batch_slot.as_ref().map(|(slot, _)| slot);
    if let Some(slot) = slot {
        let mut guard = slot.lock().unwrap_or_else(|p| p.into_inner());
        guard.clear();
        if let Some(batch) = input {
            guard.push(batch.clone());
        }
    }
    BatchSlotGuard { slot }
}

/// Runs `entry.optimized` fresh by binding literal `params` and replacing any [`BatchSlotTable`]
/// scan with a one-shot `MemTable` holding `input`.
async fn execute_fresh(
    ctx: &SessionContext,
    entry: &PreparedTemplate,
    params: &HashMap<String, ScalarAndMetadata>,
    input: Option<RecordBatch>,
) -> Result<Vec<RecordBatch>> {
    let bound = if params.is_empty() {
        entry.optimized.clone()
    } else {
        entry
            .optimized
            .clone()
            .with_param_values(ParamValues::Map(params.clone()))?
    };
    let schema = entry.batch_slot.as_ref().map(|(_, s)| s);
    let plan = substitute_batch_slot(&bound, input, schema)?;
    execute_plan(ctx, &plan).await
}

fn substitute_batch_slot(
    plan: &LogicalPlan,
    input: Option<RecordBatch>,
    schema: Option<&SchemaRef>,
) -> Result<LogicalPlan> {
    let Some(schema) = schema else {
        return Ok(plan.clone());
    };
    let batches = match input {
        Some(batch) => vec![vec![batch]],
        None => vec![vec![]],
    };
    let mem = Arc::new(MemTable::try_new(schema.clone(), batches)?);
    let replaced = (plan.clone())
        .transform_up_with_subqueries(|node| {
            let LogicalPlan::TableScan(scan) = node else {
                return Ok(Transformed::no(node));
            };
            let is_slot = source_as_provider(&scan.source)
                .ok()
                .is_some_and(|t| (t.as_ref() as &dyn Any).is::<BatchSlotTable>());
            if !is_slot {
                return Ok(Transformed::no(LogicalPlan::TableScan(scan)));
            }
            Ok(Transformed::yes(LogicalPlan::TableScan(TableScan {
                source: provider_as_source(mem.clone()),
                ..scan
            })))
        })?
        .data;
    Ok(replaced)
}

/// Runs the physical plan of the optimized `plan`.
async fn execute_plan(ctx: &SessionContext, plan: &LogicalPlan) -> Result<Vec<RecordBatch>> {
    let state = ctx.state();
    let physical = state
        .query_planner()
        .create_physical_plan(plan, &state)
        .await?;
    datafusion::physical_plan::collect(physical, state.task_ctx()).await
}
