//! Component state executes before the caller. Defer planning until its aggregate
//! supplies typed rows or argument titles, then restore statement order before dependency analysis.
use super::{
    component::Entry,
    rows::{Col, Rows},
    DataScript, Pass, Statement, StatementPlan, Tick,
};
use avenger_sql_syntax::{
    ast::{self, AstNode, CreateStmt},
    SyntaxKind, SyntaxNode, TextRange,
};
use datafusion::{
    common::tree_node::TreeNodeRecursion,
    logical_expr::{Expr, LogicalPlan, LogicalPlanBuilder},
    optimizer::{optimize_projections::OptimizeProjections, OptimizerContext, OptimizerRule},
};

/// Removes expressions that no ancestor of the component projection reads, so a
/// dead sibling column of the caller adds no reactive dependency to the component.
///
/// Leaves any subtree containing an unbound `selected(...)` call untouched, because
/// `selected` does not name its columns until `avenger-selection-datafusion` binds it.
fn prune_projected_input(plan: LogicalPlan) -> LogicalPlan {
    if !super::selection::reads(&plan).is_empty() {
        return prune_projections_above_selection(plan);
    }
    let rule = OptimizeProjections::new();
    match rule.rewrite(plan.clone(), &OptimizerContext::new()) {
        Ok(rewritten) => rewritten.data,
        // Keep the unpruned plan: the result is never worse than before.
        Err(_) => plan,
    }
}

/// Drops unreferenced expressions from `Projection` nodes strictly above any node
/// that reads an unbound selection, without pushing projections into or past it.
fn prune_projections_above_selection(plan: LogicalPlan) -> LogicalPlan {
    let LogicalPlan::Projection(mut outer) = plan else {
        return plan;
    };
    if outer.expr.iter().any(super::selection::reads_selection) {
        return LogicalPlan::Projection(outer);
    }
    let rebuilt = if let LogicalPlan::Projection(inner) = outer.input.as_ref() {
        let mut needed = std::collections::HashSet::new();
        for expr in &outer.expr {
            needed.extend(expr.column_refs().into_iter().cloned());
        }
        let inner_schema = &inner.schema;
        let kept: Vec<Expr> = inner
            .expr
            .iter()
            .enumerate()
            .filter(|(i, _)| needed.contains(&inner_schema.columns()[*i]))
            .map(|(_, e)| e.clone())
            .collect();
        if !kept.is_empty() && kept.len() < inner.expr.len() {
            datafusion::logical_expr::Projection::try_new(kept, inner.input.clone())
                .ok()
                .map(LogicalPlan::Projection)
        } else {
            None
        }
    } else {
        return LogicalPlan::Projection(outer);
    };
    if let Some(rebuilt) = rebuilt {
        outer.input = std::sync::Arc::new(rebuilt);
    }
    let pruned_inner = prune_projections_above_selection(outer.input.as_ref().clone());
    outer.input = std::sync::Arc::new(pruned_inner);
    LogicalPlan::Projection(outer)
}
use std::collections::{HashMap, HashSet};

pub(super) const INVALID: &str =
    "Read GROUP ROWS in a reactive variable SET, a private table or view, or the final view";
pub(super) const HELP: &str = "Compute the domain separately. A timer can read a materialized result. Combine events with the domain in the consuming SET.";

pub(super) fn eligible(stmt: &ast::Stmt) -> bool {
    matches!(
        stmt,
        ast::Stmt::SetStmt(_)
            | ast::Stmt::InsertStmt(_)
            | ast::Stmt::CreateTableStmt(_)
            | ast::Stmt::CreateViewStmt(_)
    ) && !super::script::has_schedule(stmt)
}

// A nested aggregate owns the GROUP ROWS of its items.
fn local(node: &SyntaxNode) -> bool {
    for parent in node.ancestors() {
        match parent.kind() {
            SyntaxKind::AGGREGATE_ITEM | SyntaxKind::CREATE_FUNCTION_STMT => return false,
            SyntaxKind::COMPONENT_BODY => return true,
            _ => {}
        }
    }
    false
}

pub(super) fn source(pass: &Pass<'_>, node: &SyntaxNode) -> Option<SyntaxNode> {
    node.descendants()
        .find(|n| n.kind() == SyntaxKind::GROUP_ROWS_SOURCE && local(n) && pass.selected(node, n))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum WaitFor {
    ProjectedRows,
    StateTitles,
    ChildArguments,
}

#[derive(Clone)]
struct Deferred {
    reason: WaitFor,
    entries: Vec<(usize, Entry)>,
}

#[derive(Clone, Default)]
pub(super) struct Inputs {
    scopes: Vec<super::OperatorScope>,
    heads: HashMap<usize, usize>,
    deferred: HashMap<usize, Deferred>,
    // Ancestors forwarding their input also need a standalone projection.
    project: HashSet<usize>,
    rows: HashMap<usize, Rows>,
    views: HashSet<String>,
    reads: HashSet<usize>,
    consumers: Vec<usize>,
}

impl Pass<'_> {
    pub(super) fn await_input(&mut self, instance: usize) {
        self.inputs.heads.insert(instance, self.statement);
        let Some(definition) = &self.instances[instance].definition else {
            return;
        };
        if self.bindings[instance]
            .as_ref()
            .is_some_and(|b| !b.uses_rows)
            && definition.params.iter().any(|p| p.is_row_like())
        {
            let at = self.instances[instance].range();
            self.project_empty_input(instance, at);
            return;
        }
        let reason = if definition.state_rows {
            let mut next = Some(instance);
            while let Some(i) = next {
                self.inputs.project.insert(i);
                next = self.instances[i].parent;
            }
            WaitFor::ProjectedRows
        } else if definition.waits_for_arguments() {
            // Titles need the caller's bindings, but never a projection of its rows.
            let view = definition.view().map(|v| v.range());
            if definition
                .row_titles()
                .any(|at| view.is_none_or(|v| !v.contains_range(at)))
            {
                WaitFor::StateTitles
            } else {
                WaitFor::ChildArguments
            }
        } else {
            return;
        };
        self.inputs.deferred.insert(
            instance,
            Deferred {
                reason,
                entries: Vec::new(),
            },
        );
    }

    pub(super) fn defer_entry(&mut self, index: usize, entry: &Entry) -> bool {
        let mut child: Option<usize> = None;
        let mut next = entry.instance();
        while let Some(i) = next {
            if let Some(queue) = self.inputs.deferred.get_mut(&i) {
                // Independent children must register their projections and event
                // targets before planning the caller.
                let wait = match queue.reason {
                    WaitFor::ProjectedRows | WaitFor::StateTitles => true,
                    WaitFor::ChildArguments => match (&self.instances[i].definition, child) {
                        (Some(definition), Some(c)) => {
                            definition.child_waits_for_arguments(&self.instances[c].call)
                        }
                        _ => false,
                    },
                };
                if wait {
                    queue.entries.push((index, entry.clone()));
                    return true;
                }
            }
            child = Some(i);
            next = self.instances[i].parent;
        }
        false
    }

    pub(super) fn resume_deferred(&mut self, instance: usize) {
        if let Some(queue) = self.inputs.deferred.remove(&instance) {
            self.resume_body(queue.entries);
        }
    }

    pub(super) fn projects_input(&self, instance: usize) -> bool {
        self.inputs.project.contains(&instance)
    }

    pub(super) fn project_input(
        &mut self,
        instance: usize,
        columns: Vec<(String, Expr)>,
        records: &[(String, usize)],
        at: TextRange,
    ) -> Option<()> {
        let input = self.group_rows.last()?.input.plan.clone()?;
        let projection = columns.into_iter().map(|(name, arg)| arg.alias(name));
        let plan = LogicalPlanBuilder::from(input)
            .project(projection)
            .and_then(|b| b.build())
            .map_err(|e| self.datafusion_error(at, e))
            .ok()?;
        let plan = prune_projected_input(plan);
        if !self_contained(self, &plan) {
            self.report(at, "The input to component state depends on rows local to the calling query")
                .help("Prepare the rows upstream or move the call outside the correlated query or branch.");
            return None;
        }
        let definition = self.instances[instance].definition.as_ref()?;
        let param_bounds = self.bindings[instance]
            .as_ref()
            .map(|b| b.param_bounds.as_slice())
            .unwrap_or(&[]);
        let cols = records
            .iter()
            .zip(plan.schema().columns())
            .map(|((name, record), column)| Col {
                name: name.clone(),
                column,
                definition: definition
                    .params
                    .iter()
                    .find(|p| p.name == *name && definition.module.is_none())
                    .map(|p| p.definition),
                description: None,
                record: Some(*record),
                origins: Default::default(),
                open_bound: param_bounds
                    .iter()
                    .find(|(n, _)| n.eq_ignore_ascii_case(name))
                    .map(|(_, b)| b.clone()),
            })
            .collect();
        let hidden = plan
            .schema()
            .columns()
            .into_iter()
            .skip(records.len())
            .collect();
        self.inputs.rows.insert(
            instance,
            Rows {
                hidden,
                ..Rows::new(plan, cols, Vec::new())
            },
        );
        self.resume_deferred(instance);
        Some(())
    }

    /// Synthesize a zero-row `GROUP ROWS` relation for a component instance that declares
    /// optional row parameters but whose call omitted all of them.
    fn project_empty_input(&mut self, instance: usize, at: TextRange) -> Option<()> {
        let definition = self.instances[instance].definition.clone()?;
        let empty = datafusion::common::DFSchema::empty();
        let scope = super::expr::Scope::constant(&empty, "a component argument");
        let mut columns = Vec::new();
        let mut records = Vec::new();
        let mut fields = Vec::new();
        let mut row_bounds = Vec::new();
        for param in definition.params.iter().filter(|p| p.row) {
            let default = param.default.clone()?;
            let expr = if let Some(pattern) = &param.pattern {
                let target = super::generic::concrete(self, pattern, &definition.types, at)?;
                if target.contains_open_struct() {
                    row_bounds.push((param.name.clone(), target.clone()));
                    datafusion::logical_expr::cast(default, target.open_null_arrow())
                } else {
                    self.generic_value(default, &target, at, scope, None)?
                }
            } else if let Some(bound) = &param.open_bound {
                row_bounds.push((param.name.clone(), bound.clone()));
                datafusion::logical_expr::cast(default, bound.open_null_arrow())
            } else {
                default
            };
            let record = self.null_record(&definition.name, at);
            fields.push(super::component::RowField {
                param: param.name.clone(),
                record,
                source: None,
            });
            records.push((param.name.clone(), record));
            columns.push((param.name.clone(), expr));
        }
        let plan = if columns.is_empty() {
            LogicalPlanBuilder::empty(false)
                .build()
                .map_err(|e| self.datafusion_error(at, e))
                .ok()?
        } else {
            let projection = columns.into_iter().map(|(name, expr)| expr.alias(name));
            LogicalPlanBuilder::empty(false)
                .project(projection)
                .and_then(|b| b.build())
                .map_err(|e| self.datafusion_error(at, e))
                .ok()?
        };
        let cols = records
            .iter()
            .zip(plan.schema().columns())
            .map(|((name, record), column)| Col {
                name: name.clone(),
                column,
                definition: definition
                    .params
                    .iter()
                    .find(|p| p.name == *name && definition.module.is_none())
                    .map(|p| p.definition),
                description: None,
                record: Some(*record),
                origins: Default::default(),
                open_bound: row_bounds
                    .iter()
                    .find(|(n, _)| n.eq_ignore_ascii_case(name))
                    .map(|(_, b)| b.clone()),
            })
            .collect();
        if let Some(binding) = self.bindings[instance].as_mut() {
            binding.fields = fields;
            for (name, bound) in row_bounds {
                if let Some(existing) = binding
                    .param_bounds
                    .iter_mut()
                    .find(|(n, _)| n.eq_ignore_ascii_case(&name))
                {
                    existing.1 = bound;
                } else {
                    binding.param_bounds.push((name, bound));
                }
            }
        }
        self.inputs.project.insert(instance);
        self.inputs
            .rows
            .insert(instance, Rows::new(plan, cols, Vec::new()));
        Some(())
    }

    // Keep the caller's SQL scope, event reader and pending forward references
    // separate from the body. Only the projected rows cross the boundary.
    fn resume_body(&mut self, entries: Vec<(usize, Entry)>) {
        let saved = (
            self.statement,
            self.instance,
            std::mem::take(&mut self.outers),
            std::mem::take(&mut self.with_names),
            std::mem::take(&mut self.group_rows),
            std::mem::take(&mut self.subqueries),
            std::mem::take(&mut self.param_records),
            std::mem::take(&mut self.param_bounds),
            std::mem::take(&mut self.measure_params),
            std::mem::take(&mut self.table_columns),
            std::mem::take(&mut self.static_args),
            std::mem::take(&mut self.named),
            std::mem::take(&mut self.missing),
            std::mem::take(&mut self.waited),
            std::mem::take(&mut self.statement_new_events),
            self.streams.reader.take(),
            std::mem::take(&mut self.streams.used_reduce),
        );
        // Component bodies cannot load external files.
        let mut data = DataScript::default();
        let (waits, errors) = (self.waits, self.diagnostics.len());
        for (index, entry) in entries {
            if let Some(instance) = entry.instance() {
                let binding = self.bindings.get(instance).and_then(|b| b.as_ref());
                self.measure_params = binding
                    .map(|b| b.measure_params.clone())
                    .unwrap_or_default();
                self.table_columns = binding.map(|b| b.group_columns.clone()).unwrap_or_default();
            } else {
                self.measure_params.clear();
                self.table_columns = Default::default();
            }
            self.plan_entry(index, &entry, &mut data, &mut None);
        }
        // A missing forward key can invalidate both the stream and its
        // readers in this round. Let the outer query publish the mark's
        // record. The next round rechecks the body, strictly if no key grew.
        if self.waits != waits && !self.strict {
            self.diagnostics.truncate(errors);
        }
        (
            self.statement,
            self.instance,
            self.outers,
            self.with_names,
            self.group_rows,
            self.subqueries,
            self.param_records,
            self.param_bounds,
            self.measure_params,
            self.table_columns,
            self.static_args,
            self.named,
            self.missing,
            self.waited,
            self.statement_new_events,
            self.streams.reader,
            self.streams.used_reduce,
        ) = saved;
    }

    pub(super) fn component_input(&mut self, node: &SyntaxNode) -> Option<Rows> {
        let instance = self.instance?;
        // Syntax validation already enforces leftmost placement, including
        // joins and other operators wrapping the first source.
        if !local(node) {
            return None;
        }
        let rows = self.inputs.rows.get(&instance)?;
        self.inputs.reads.insert(self.statement);
        Some(rows.clone())
    }

    pub(super) fn read_input_view(&mut self, name: &str) {
        if self.inputs.views.contains(name) {
            self.inputs.reads.insert(self.statement);
        }
    }

    pub(super) fn check_input_read(
        &mut self,
        instance: usize,
        stmt: &ast::Stmt,
        plans: &[StatementPlan],
    ) {
        if !self.inputs.reads.remove(&self.statement) {
            return;
        }
        if !eligible(stmt) || plans.iter().any(|p| matches!(p, StatementPlan::Clause(_))) {
            let (prefix, at) = self.instance_errors(instance);
            self.report(at, format!("{prefix}{INVALID}")).help(HELP);
        } else if let ast::Stmt::CreateViewStmt(create) = stmt {
            if let Some(name) = create
                .name_path()
                .and_then(|p| p.names())
                .and_then(|n| self.read_table(&n.join(".")))
            {
                self.inputs.views.insert(name);
            }
        } else if !self.inputs.consumers.contains(&instance) {
            self.inputs.consumers.push(instance);
        }
    }

    // Inlining removes the caller-specific operator scopes. Keep a single
    // scope for completion at each operator that sees local row parameters.
    pub(super) fn keep_input_scopes(&mut self, instance: usize, start: usize) {
        let Some(d) = &self.instances[instance].definition else {
            return;
        };
        if d.module.is_some() || !self.projects_input(instance) {
            return;
        }
        for mut scope in self.model.operators.drain(start..) {
            if !d.body.syntax().text_range().contains_range(scope.range)
                || self.inputs.scopes.iter().any(|s| s.range == scope.range)
            {
                continue;
            }
            let mut reads_rows = false;
            for col in scope.input.iter_mut().chain(&mut scope.output) {
                if let Some(p) = d
                    .params
                    .iter()
                    .find(|p| p.row && col.definition == Some(p.definition))
                {
                    col.ty = p.ty.clone();
                    reads_rows = true;
                }
            }
            if reads_rows {
                self.inputs.scopes.push(scope);
            }
        }
    }

    /// Keep script-local row references for editor navigation. A generic
    /// parameter may have different concrete types in different instances.
    pub(super) fn expose_input_names(&mut self) {
        self.model.operators.append(&mut self.inputs.scopes);
        for (instance, name) in &self.instance_names {
            let Some(d) = self.instances[*instance].definition.as_ref() else {
                continue;
            };
            if d.module.is_some() || !self.projects_input(*instance) {
                continue;
            }
            let super::Definition::Column(col) = &name.definition else {
                continue;
            };
            let Some(param) = d
                .params
                .iter()
                .find(|p| p.row && Some(p.definition) == col.definition)
            else {
                continue;
            };
            if self.model.names.iter().any(|n| n.range == name.range) {
                continue;
            }
            let mut usage = name.clone();
            if let super::Definition::Column(col) = &mut usage.definition {
                col.ty = param.ty.clone();
            }
            self.model.names.push(usage);
        }
    }

    pub(super) fn check_input_feedback(&mut self, statements: &[Statement]) {
        let mut checked = HashSet::new();
        for consumer in self.inputs.consumers.clone() {
            // Check each forwarding call at its own boundary. An already
            // computed value from the parent can feed the child's aggregate.
            let mut next = Some(consumer);
            while let Some(instance) = next {
                next = self.instances[instance].parent;
                if !checked.insert(instance) {
                    break;
                }
                self.check_input_boundary(instance, statements);
            }
        }
    }

    fn check_input_boundary(&mut self, instance: usize, statements: &[Statement]) {
        let Some(plan) = self
            .inputs
            .rows
            .get(&instance)
            .and_then(|r| r.plan.as_ref())
        else {
            return;
        };
        let caller = &self.instances[instance];
        let aggregate = |i: usize| {
            self.instances[i]
                .call
                .syntax()
                .ancestors()
                .find(|n| n.kind() == SyntaxKind::PIPE_AGGREGATE)
        };
        let group = aggregate(instance);
        let sibling = |i: usize| {
            instance == i
                || (self.instances[i].parent == caller.parent
                    && group.is_some()
                    && group == aggregate(i))
        };
        let at = self
            .inputs
            .heads
            .iter()
            .filter_map(|(&i, &index)| sibling(i).then_some(index))
            .min()
            .expect("the component's own head");
        let ids = current_dependencies(
            plan,
            &statements[..statements.partition_point(|s| s.index < at)],
        );
        let writer = self.component_targets.iter().find(|t| {
            sibling(t.instance)
                && ids.contains(&("$".to_owned() + &super::variable_placeholder(&t.variable)))
        });
        if let Some(t) = writer {
            let name = &t.variable;
            let writer = &self.instances[t.instance].id;
            let reader = &self.instances[instance].id;
            let message = format!(
                "The GROUP ROWS input to `{reader}` depends on `{name}`, written by `{writer}` in the same aggregate"
            );
            self.report(self.instances[self.root_instance(instance)].range(), message)
                .help("Filter with an independent upstream variable or compute the filter in a separate query.");
        }
    }
}

/// Walk backwards through the values visible to this call. Each assignment
/// replaces the previous version. All expressions in a tuple see the same
/// earlier state. Defaults and explicit previous reads stop the walk.
fn current_dependencies(input: &LogicalPlan, before: &[Statement]) -> HashSet<String> {
    let mut ids = HashSet::new();
    let mut pending = HashSet::new();
    let mut tables = HashSet::new();
    let mut include =
        |plan: &LogicalPlan, pending: &mut HashSet<String>, tables: &mut HashSet<String>| {
            let reads = super::placeholders(plan);
            ids.extend(reads.iter().cloned());
            pending.extend(reads);
            tables.extend(
                super::held::scheduled_reads(plan)
                    .into_iter()
                    .filter_map(|(name, tick)| (tick == Tick::Now).then_some(name)),
            );
        };
    include(input, &mut pending, &mut tables);
    for group in before.chunk_by(|a, b| a.index == b.index).rev() {
        if pending.is_empty() && tables.is_empty() {
            break;
        }
        let plans: Vec<_> = group
            .iter()
            .filter(|stmt| match &stmt.plan {
                StatementPlan::Variable { id, default, .. } => pending.remove(id) && !default,
                StatementPlan::Table { name, .. } => tables.remove(name),
                _ => false,
            })
            .flat_map(|stmt| stmt.plan.plans())
            .collect();
        for plan in plans {
            include(plan, &mut pending, &mut tables);
        }
    }
    ids
}

fn self_contained(pass: &Pass<'_>, plan: &LogicalPlan) -> bool {
    if !plan.all_out_ref_exprs().is_empty() {
        return false;
    }
    let mut bound = HashSet::new();
    let mut leaves = HashSet::new();
    let mut captures_local = false;
    let result = plan.apply_with_subqueries(|part| {
        if !pass.locals.is_empty() && part.expressions().iter().any(|e| pass.reads_local(e)) {
            captures_local = true;
            return Ok(TreeNodeRecursion::Stop);
        }
        match part {
            LogicalPlan::Extension(e) => {
                let node = e.node.as_any();
                if let Some(n) = node.downcast_ref::<avenger_datafusion_group_rows::GroupRowsNode>()
                {
                    bound.insert(n.keys_leaf.clone());
                    bound.extend(n.subqueries.iter().map(|q| q.leaf.clone()));
                }
                if let Some(n) = node.downcast_ref::<avenger_datafusion_if::IfNode>() {
                    bound.insert(n.name.clone());
                }
                if let Some(n) = node.downcast_ref::<avenger_datafusion_recursive::RecursiveNode>()
                {
                    bound.insert(n.name.clone());
                }
            }
            LogicalPlan::TableScan(s) => {
                if let Ok(provider) = datafusion::datasource::source_as_provider(&s.source) {
                    if let Some(name) = avenger_datafusion_group_rows::leaf_name(provider.as_ref())
                        .or_else(|| avenger_datafusion_if::leaf_name(provider.as_ref()))
                        .or_else(|| {
                            avenger_datafusion_recursive::work_table_name(provider.as_ref())
                        })
                    {
                        leaves.insert(name.to_owned());
                    }
                }
            }
            _ => {}
        }
        Ok(TreeNodeRecursion::Continue)
    });
    result.is_ok() && !captures_local && leaves.is_subset(&bound)
}
