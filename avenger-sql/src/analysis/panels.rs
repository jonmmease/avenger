//! A grouped call plans a scalar body and view once. The domain is separate
//! from the filtered input so a brush cannot remove the panel that owns it.
use super::{
    component, held, initial_rows, previous_id, rows, selection, with_tables, Analysis, Every,
    Pass, Rows, ScheduledRows, StatementPlan,
};
use avenger_datafusion_shared::transform_down_shared;
use avenger_selection::Partition;
use avenger_sql_syntax::TextRange;
use datafusion::{
    arrow::datatypes::{DataType, Field},
    catalog::TableProvider,
    common::{
        plan_err,
        tree_node::{Transformed, TreeNode, TreeNodeRecursion},
        Column, ExprSchema, Result, ScalarValue, TableReference,
    },
    datasource::{provider_as_source, source_as_provider},
    logical_expr::{
        expr::Placeholder,
        expr_rewriter::NamePreserver,
        logical_plan::{EmptyRelation, TableScanBuilder, Union},
        BinaryExpr, Expr, LogicalPlan, LogicalPlanBuilder, Operator,
    },
    prelude::SessionContext,
};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::Arc,
};

#[derive(Clone, Debug)]
pub(super) struct Template {
    pub roots: Vec<usize>,
    pub entries: BTreeSet<usize>,
    pub keys: Vec<(String, DataType)>,
    domain: LogicalPlan,
    prefix: String,
}

const EVENT_VARIABLE: &str = "$__avenger_event_variable:";
const TOOL_KEY: &str = "$__avenger_panel_tool:";
const EVENT_KEY: &str = "$__avenger_panel_event";
fn slot(name: String, ty: DataType) -> Expr {
    Expr::Placeholder(Placeholder::new_with_field(
        name,
        Some(Arc::new(Field::new("key", ty, true))),
    ))
}

impl Pass<'_> {
    fn repeated(&self) -> bool {
        self.instance.is_some_and(|i| {
            component::grouped_by(&self.instances[self.root_instance(i)].call).is_some()
        })
    }

    /// Visibility of a local target. Pointer rows remain visible across panels.
    pub(super) fn local_event(
        &self,
        qualifier: &TableReference,
        field: &str,
        target: Expr,
    ) -> Expr {
        if !self.repeated() {
            return target;
        }
        let column = Expr::Column(Column::new(Some(qualifier.clone()), field));
        target.and(column.eq(slot(EVENT_KEY.into(), DataType::Binary)))
    }

    /// A repeated tool reads raw input across panels. Its visibility depends on
    /// its own panel, independently of the panel under the cursor.
    pub(super) fn tool_key(&self, id: &str) -> Expr {
        if self.repeated() {
            slot(format!("{TOOL_KEY}{id}"), DataType::Utf8)
        } else {
            datafusion::prelude::lit(id.to_owned())
        }
    }

    /// Use the same bound name as the writer, including for an argument shared
    /// by several panels. Only references in this namespace are substituted.
    pub(super) fn event_variable(&self, name: String) -> Expr {
        if self.repeated() {
            slot(format!("{EVENT_VARIABLE}{name}"), DataType::Utf8)
        } else {
            datafusion::prelude::lit(name)
        }
    }

    pub(super) fn panel_rows(
        &mut self,
        roots: Vec<usize>,
        rows: &mut Rows,
        groups: &[(String, Option<Expr>)],
        at: TextRange,
    ) -> Option<Vec<Expr>> {
        let input = rows.plan.as_ref()?;
        let mut keys = Vec::new();
        let mut projected = Vec::new();
        let mut fields = Vec::new();
        let mut predicate = None::<Expr>;
        let prefix = format!("$__avenger_panel_{}_", self.panels.len());
        for (index, (name, expr)) in groups.iter().enumerate() {
            let Some(Expr::Column(c)) = expr else {
                self.error(at,"Group a repeated component by named columns. Project computed keys before filtering");
                return None;
            };
            if c.name != *name || keys.iter().any(|(n, _)| n == name) {
                self.error(
                    at,
                    "A panel key needs a distinct column name carried unchanged through GROUP BY",
                );
                return None;
            }
            let ty = input.schema().data_type(c).ok()?.clone();
            if let Some(t) = crate::library::Ty::of_arrow(&ty) {
                self.interval_key(&t, at, "Panel grouping")?;
            }
            let key = slot(format!("{prefix}{index}"), ty.clone());
            let eq = Expr::BinaryExpr(BinaryExpr::new(
                Box::new(Expr::Column(c.clone())),
                Operator::IsNotDistinctFrom,
                Box::new(key.clone()),
            ));
            predicate = Some(match predicate {
                Some(p) => p.and(eq),
                None => eq,
            });
            fields.push(key);
            projected.push(Expr::Column(c.clone()).alias(name));
            keys.push((name.clone(), ty));
        }
        let mut base = input.clone();
        // Only a direct selection filter may be omitted from the domain.
        while let LogicalPlan::Filter(filter) = &base {
            if !selection::is_read(&filter.predicate) {
                break;
            }
            base = filter.input.as_ref().clone();
        }
        if !selection::reads(&base).is_empty() {
            self.error(at,"Cannot infer a stable panel domain. Put the selection in its own WHERE immediately before grouping");
            return None;
        }
        let domain = LogicalPlanBuilder::from(base)
            .project(projected)
            .and_then(|b| b.distinct())
            .and_then(|b| b.build())
            .map_err(|e| self.datafusion_error(at, e))
            .ok()?;
        *rows = rows::filter(rows.clone(), predicate?)
            .map_err(|e| self.datafusion_error(at, e))
            .ok()?;
        self.panels.push(Template {
            roots,
            entries: Default::default(),
            keys,
            domain,
            prefix,
        });
        Some(fields)
    }
}

#[derive(Default)]
struct Panel {
    partition: Partition,
    literals: HashMap<String, ScalarValue>,
    names: HashMap<String, String>,
}

impl Panel {
    fn bind_stream(
        &self,
        stream: &avenger_streaming::declaration::Stream,
    ) -> Result<Arc<avenger_streaming::declaration::Stream>> {
        let renamed = self.names.get(&stream.name);
        let inputs_changed = stream
            .inputs
            .iter()
            .any(|s| self.names.contains_key(&s.name));
        let mut bound = stream.clone();
        if let Some(name) = renamed {
            bound.name = name.clone();
        } else if inputs_changed {
            bound.name = format!("{}@{:?}", stream.name, self.partition);
        } else {
            // Caller-owned stream (not panel-private): keep shared without renaming.
            return Ok(Arc::new(bound));
        }
        bound.inputs = stream
            .inputs
            .iter()
            .map(|s| self.bind_stream(s))
            .collect::<Result<_>>()?;
        bound.plan = self.plan(&stream.plan)?;
        if let Some(m) = &mut bound.recognition {
            m.input = self.plan(&m.input)?;
            if let Some(partition) = &mut m.partition {
                *partition = self.plan(partition)?;
            }
            m.defined = self.plan(&m.defined)?;
            match &mut m.output {
                avenger_streaming::declaration::MatchOutput::Completed(plan)
                | avenger_streaming::declaration::MatchOutput::Live(Some(plan)) => {
                    *plan = self.plan(plan)?;
                }
                avenger_streaming::declaration::MatchOutput::Live(None) => {}
            }
        }
        Ok(Arc::new(bound))
    }

    fn plan(&self, plan: &LogicalPlan) -> Result<LogicalPlan> {
        let with_origin = held::reads_origin(plan);
        let source = match held::stream_of(plan) {
            Some(stream) => Some(Arc::new(held::NewEvents::derived_with_origin(
                self.bind_stream(&stream)?,
                with_origin,
            ))),
            None => None,
        };
        // Rebind private scans and expressions together so shared subplans
        // retain one identity per panel, including a CTE over a private table.
        Ok(transform_down_shared(plan.clone(), &mut |node| {
            if let LogicalPlan::TableScan(mut scan) = node {
                let Ok(table) = source_as_provider(&scan.source) else {
                    return Ok(Transformed::no(LogicalPlan::TableScan(scan)));
                };
                if let Some(rows) = table.downcast_ref::<ScheduledRows>() {
                    if let Some(name) = self.names.get(rows.name()) {
                        // A scan hashes its name, not its provider. Keep the
                        // original qualifier for columns above the scan.
                        let provider = ScheduledRows::new(name.clone(), rows.tick(), rows.schema());
                        let bound = TableScanBuilder::new(
                            format!("{}_{}", scan.table_name, name.replace('.', "_")),
                            provider_as_source(Arc::new(provider)),
                        )
                        .with_projection(scan.projection)
                        .with_filters(scan.filters)
                        .with_fetch(scan.fetch)
                        .with_statistics_requests(scan.statistics_requests)
                        .build()?;
                        let bound = LogicalPlanBuilder::from(LogicalPlan::TableScan(bound))
                            .alias(scan.table_name)?
                            .build()?;
                        return Ok(Transformed::new(bound, true, TreeNodeRecursion::Jump));
                    }
                } else if let Some(source) = &source {
                    if table
                        .downcast_ref::<held::NewEvents>()
                        .is_some_and(|r| r.stream.is_some())
                    {
                        scan.source = provider_as_source(source.clone());
                        return Ok(Transformed::yes(LogicalPlan::TableScan(scan)));
                    }
                }
                return Ok(Transformed::no(LogicalPlan::TableScan(scan)));
            }
            let names = NamePreserver::new(&node);
            node.map_expressions(|expr| {
                let name = names.save(&expr);
                let bound = expr.transform_up(|expr| {
                    let Expr::Placeholder(mut p) = expr else {
                        return Ok(Transformed::no(expr));
                    };
                    if let Some(id) = p.id.strip_prefix(TOOL_KEY) {
                        let ScalarValue::Binary(key) = &self.literals[EVENT_KEY] else {
                            unreachable!()
                        };
                        let key = avenger_chart::events::tool_key(id, key.as_deref());
                        return Ok(Transformed::yes(datafusion::prelude::lit(key)));
                    }
                    if let Some(name) = p.id.strip_prefix(EVENT_VARIABLE) {
                        let bound = self.names.get(name).map_or(name, String::as_str);
                        return Ok(Transformed::yes(datafusion::prelude::lit(bound.to_owned())));
                    }
                    if let Some(v) = self.literals.get(&p.id) {
                        return Ok(Transformed::yes(Expr::Literal(v.clone(), None)));
                    }
                    if let Some(name) = self.names.get(&p.id) {
                        p.id = name.clone();
                        return Ok(Transformed::yes(Expr::Placeholder(p)));
                    }
                    Ok(Transformed::no(Expr::Placeholder(p)))
                })?;
                Ok(bound.update_data(|expr| name.restore(expr)))
            })
        })?
        .data)
    }

    fn statement(&self, stmt: &mut StatementPlan) -> Result<()> {
        match stmt {
            StatementPlan::Variable {
                name,
                id,
                plan,
                every,
                enabled,
                ..
            } => {
                *name = self.names[name].clone();
                *id = self.names[id].clone();
                *plan = self.plan(plan)?;
                if let Some(Every::Plan(p)) = every {
                    *p = self.plan(p)?
                }
                if let Some(p) = enabled {
                    *p = self.plan(p)?
                }
            }
            StatementPlan::Table {
                name,
                plan,
                every,
                enabled,
                ..
            } => {
                *name = self.names[name].clone();
                *plan = self.plan(plan)?;
                if let Every::Plan(p) = every {
                    *p = self.plan(p)?
                }
                if let Some(p) = enabled {
                    *p = self.plan(p)?
                }
            }
            StatementPlan::Insert {
                target,
                plan,
                every,
                enabled,
                ..
            } => {
                if let Some(renamed) = self.names.get(target) {
                    *target = renamed.clone();
                }
                *plan = self.plan(plan)?;
                if let Some(Every::Plan(p)) = every {
                    *p = self.plan(p)?;
                }
                if let Some(p) = enabled {
                    *p = self.plan(p)?;
                }
            }
            StatementPlan::Changes { target, plan } => {
                if let Some(renamed) = self.names.get(target) {
                    *target = renamed.clone();
                }
                *plan = self.plan(plan)?;
            }
            StatementPlan::Clause(w) => {
                w.partition = self.partition.clone();
                for p in w
                    .guard
                    .iter_mut()
                    .chain(w.conditions.iter_mut().flat_map(|c| &mut c.operands))
                {
                    *p = self.plan(p)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

impl Template {
    async fn bind(
        &self,
        analysis: &Analysis,
        tables: &crate::data::ScriptTables,
        ctx: &SessionContext,
    ) -> Result<Vec<Panel>> {
        let plan = with_tables(&self.domain, tables)?;
        if !super::placeholders(&plan).is_empty() || !super::scheduled_reads(&plan).is_empty() {
            return plan_err!("Panel keys must come from a stable relation independent of private variables and scheduled tables");
        }
        // The domain and the per-panel filters read the source separately.
        // A volatile key could give each read a different set of panels.
        plan.apply_with_subqueries(|node| {
            node.apply_expressions(|expr| {
                if expr.is_volatile() {
                    return plan_err!("Panel keys must come from a stable relation. Materialize volatile expressions in a table before grouping");
                }
                Ok(TreeNodeRecursion::Continue)
            })
        })?;
        let mut panels = BTreeMap::new();
        for batch in initial_rows(ctx, plan).await? {
            for row in 0..batch.num_rows() {
                let mut panel = Panel::default();
                let mut columns = BTreeMap::new();
                for (i, (name, _)) in self.keys.iter().enumerate() {
                    let value = ScalarValue::try_from_array(batch.column(i), row)?;
                    columns.insert(name.clone(), value.to_array()?);
                    panel.literals.insert(format!("{}{i}", self.prefix), value);
                }
                let identity = avenger_chart::resolve::Identity::given("", columns);
                let key = identity.panel_key();
                panel.partition = Partition::try_from_arrays(identity.partition)
                    .map_err(|e| datafusion::common::plan_datafusion_err!("{e}"))?;
                panel
                    .literals
                    .insert(EVENT_KEY.into(), ScalarValue::Binary(Some(key.clone())));
                // The suffix identifies private slots only. Clauses keep the
                // original owner id and the full Arrow values of the key.
                let suffix = key.iter().map(|b| format!("{b:02x}")).collect::<String>();
                let mut bind = |name: &str| {
                    panel
                        .names
                        .insert(name.to_owned(), format!("{name}__panel_{suffix}"));
                };
                for stmt in &analysis.statements {
                    if !self.entries.contains(&stmt.index) {
                        continue;
                    }
                    match &stmt.plan {
                        StatementPlan::Variable { name, id, .. } => {
                            bind(name);
                            bind(id);
                            bind(&previous_id(name));
                        }
                        StatementPlan::Table { name, .. } => bind(name),
                        StatementPlan::Changes { target, .. } => bind(target),
                        _ => {}
                    }
                }
                // Bind any panel-private streams (owned by one of `self.roots`, or derived
                // anonymously such as `STREAM_MERGE` from a panel-private stream).
                for stream in &analysis.streams {
                    let owned = self.roots.iter().any(|&root| {
                        let prefix = format!("{}.", analysis.root_instance_ids[root]);
                        stream.name.starts_with(&prefix)
                    });
                    let derived_from_panel = stream
                        .inputs
                        .iter()
                        .any(|src| panel.names.contains_key(&src.name));
                    if owned || derived_from_panel {
                        panel.names.insert(
                            stream.name.clone(),
                            format!("{}__panel_{suffix}", stream.name),
                        );
                    }
                }
                panels.insert(key, panel);
            }
        }
        Ok(panels.into_values().collect())
    }

    fn views(&self, plan: LogicalPlan, panels: &[Panel]) -> Result<LogicalPlan> {
        let first = format!("{}0", self.prefix);
        let expanded = plan.transform_up_with_subqueries(|node| {
            let LogicalPlan::Projection(p) = &node else {
                return Ok(Transformed::no(node));
            };
            let Some(Expr::Alias(alias)) = p.expr.first() else {
                return Ok(Transformed::no(node));
            };
            if !matches!(alias.expr.as_ref(), Expr::Placeholder(key) if key.id == first) {
                return Ok(Transformed::no(node));
            }
            let schema = node.schema().clone();
            let mut inputs = panels
                .iter()
                .map(|panel| panel.plan(&node).map(Arc::new))
                .collect::<Result<Vec<_>>>()?;
            let view = match inputs.len() {
                0 => LogicalPlan::EmptyRelation(EmptyRelation {
                    produce_one_row: false,
                    schema,
                }),
                1 => Arc::unwrap_or_clone(inputs.pop().unwrap()),
                _ => {
                    // UNION strips the internal qualifier used by the next pipe.
                    let qualifier = alias.relation.clone().expect("computed panel key");
                    LogicalPlanBuilder::from(LogicalPlan::Union(Union { inputs, schema }))
                        .alias(qualifier)?
                        .build()?
                }
            };
            Ok(Transformed::yes(view))
        })?;
        Ok(expanded.data)
    }
}

impl Analysis {
    pub(super) async fn expand_panels(
        &self,
        tables: &crate::data::ScriptTables,
        ctx: &SessionContext,
    ) -> Result<Self> {
        let mut result = self.clone();
        let mut next = self.statements.iter().map(|s| s.index).max().unwrap_or(0) + 1;
        for template in &self.panels {
            let panels = template.bind(self, tables, ctx).await?;
            let original = std::mem::take(&mut result.statements);
            let mut remap = vec![Vec::new(); original.len()];
            let mut statements = Vec::new();
            // All outputs of a tuple SET share one schedule and previous snapshot.
            // Keep them consecutive and give the next panel a separate statement.
            let mut start = 0;
            for group in original.chunk_by(|a, b| a.index == b.index) {
                if template.entries.contains(&group[0].index) {
                    for panel in &panels {
                        for (offset, stmt) in group.iter().enumerate() {
                            let mut copy = stmt.clone();
                            copy.index = next;
                            panel.statement(&mut copy.plan)?;
                            remap[start + offset].push(statements.len());
                            statements.push(copy);
                        }
                        next += 1;
                    }
                } else {
                    for (offset, mut stmt) in group.iter().cloned().enumerate() {
                        if let StatementPlan::Query(plan) = stmt.plan {
                            stmt.plan = StatementPlan::Query(template.views(plan, &panels)?);
                        }
                        remap[start + offset].push(statements.len());
                        statements.push(stmt);
                    }
                }
                start += group.len();
            }
            result.statements = statements;
            // Expand panel-private streams in sorted panel order, keeping caller streams shared.
            let original_streams = std::mem::take(&mut result.streams);
            let mut expanded_streams = Vec::new();
            for stream in original_streams {
                let is_private = template.roots.iter().any(|&root| {
                    let prefix = format!("{}.", result.root_instance_ids[root]);
                    stream.name.starts_with(&prefix)
                }) || panels
                    .first()
                    .is_some_and(|p| p.names.contains_key(&stream.name));
                if is_private {
                    for panel in &panels {
                        expanded_streams.push(panel.bind_stream(&stream)?);
                    }
                } else {
                    expanded_streams.push(stream);
                }
            }
            result.streams = expanded_streams;
            // Renumber `writer_order` densely across all inserts in expanded panel order so
            // ties across dynamically expanded panels break by sorted facet domain key order.
            let mut order = 0u64;
            for stmt in &mut result.statements {
                if let StatementPlan::Insert { writer_order, .. } = &mut stmt.plan {
                    *writer_order = order;
                    order += 1;
                }
            }
            result.shared = std::mem::take(&mut result.shared)
                .into_iter()
                .flat_map(|usage| {
                    let Some(pos) = usage.producer else {
                        return vec![usage];
                    };
                    remap[pos]
                        .iter()
                        .copied()
                        .map(|i| super::SharedUse {
                            producer: Some(i),
                            ..usage.clone()
                        })
                        .collect()
                })
                .collect();
            for positions in result.writer_positions.values_mut() {
                *positions = positions
                    .iter()
                    .flat_map(|&i| remap[i].iter().copied())
                    .collect();
            }
        }
        result.panels.clear();
        Ok(result)
    }
}
