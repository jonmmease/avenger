//! Component state executes before the caller. Defer planning until its aggregate
//! supplies typed rows, then restore statement order before dependency analysis.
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
};
use std::collections::{HashMap, HashSet};

pub(super) const INVALID: &str =
    "Read GROUP ROWS in a reactive variable SET, a private table or view, or the final view";
pub(super) const HELP: &str = "Compute the domain separately. A timer can read a materialized result. Combine events with the domain in the consuming SET.";

pub(super) fn eligible(stmt: &ast::Stmt) -> bool {
    matches!(
        stmt,
        ast::Stmt::SetStmt(_) | ast::Stmt::CreateTableStmt(_) | ast::Stmt::CreateViewStmt(_)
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
    node.descendants().find(|n| {
        n.kind() == SyntaxKind::GROUP_ROWS_SOURCE && local(n) && pass.selected(node, n)
    })
}

#[derive(Clone, Default)]
pub(super) struct Inputs {
    pending: HashMap<usize, Vec<(usize, Entry)>>,
    // Ancestors forwarding their input also need a standalone projection.
    project: HashSet<usize>,
    rows: HashMap<usize, Rows>,
    views: HashSet<String>,
    reads: HashSet<usize>,
    consumers: Vec<usize>,
}

impl Pass<'_> {
    pub(super) fn await_input(&mut self, instance: usize) {
        if self.instances[instance]
            .definition
            .as_ref()
            .is_some_and(|d| d.state_rows)
        {
            self.inputs.pending.entry(instance).or_default();
            let mut next = Some(instance);
            while let Some(i) = next {
                self.inputs.project.insert(i);
                next = self.instances[i].parent;
            }
        }
    }

    pub(super) fn defer_entry(&mut self, index: usize, entry: &Entry) -> bool {
        let mut next = entry.instance();
        while let Some(i) = next {
            if let Some(queue) = self.inputs.pending.get_mut(&i) {
                queue.push((index, entry.clone()));
                return true;
            }
            next = self.instances[i].parent;
        }
        false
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
        let alias = self.qualifiers.fresh("__component_input");
        let plan = LogicalPlanBuilder::from(input)
            .project(projection)
            .and_then(|b| b.alias(alias))
            .and_then(|b| b.build())
            .map_err(|e| self.datafusion_error(at, e))
            .ok()?;
        if !self_contained(&plan) {
            self.report(at,"The input to component state depends on rows local to the calling query")
                .help("Prepare the rows upstream or move the call outside the correlated query or branch.");
            return None;
        }
        let definition = self.instances[instance].definition.as_ref()?;
        let cols = records
            .iter()
            .zip(plan.schema().columns())
            .map(|((name, record), column)| Col {
                name: name.clone(),
                column,
                definition: definition
                    .params
                    .iter()
                    .find(|p| p.name == *name)
                    .map(|p| p.definition),
                description: None,
                record: Some(*record),
            })
            .collect();
        self.inputs
            .rows
            .insert(instance, Rows::new(plan, cols, Vec::new()));
        if let Some(entries) = self.inputs.pending.remove(&instance) {
            self.resume_body(entries);
        }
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
            std::mem::take(&mut self.named),
            std::mem::take(&mut self.missing),
            std::mem::take(&mut self.waited),
            std::mem::take(&mut self.statement_new_events),
            self.streams.reader.take(),
        );
        // Component bodies cannot load external files.
        let mut data = DataScript::default();
        let (waits, errors) = (self.waits, self.diagnostics.len());
        for (index, entry) in entries {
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
            self.named,
            self.missing,
            self.waited,
            self.statement_new_events,
            self.streams.reader,
        ) = saved;
    }

    pub(super) fn component_input(&mut self, node: &SyntaxNode) -> Option<Rows> {
        let instance = self.instance?;
        if !node
            .parent()
            .is_some_and(|n| n.kind() == SyntaxKind::FROM_CLAUSE)
            || !local(node)
        {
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

    /// Keep script-local row references for editor navigation. A generic
    /// parameter may have different concrete types in different instances.
    pub(super) fn expose_input_names(&mut self) {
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
        for instance in self.inputs.consumers.clone() {
            let Some(plan) = self
                .inputs
                .rows
                .get(&instance)
                .and_then(|r| r.plan.as_ref())
            else {
                continue;
            };
            let root = self.root_instance(instance);
            let caller = &self.instances[root];
            let Some(at) = caller.statement else {
                continue;
            };
            let ids = current_dependencies(
                plan,
                &statements[..statements.partition_point(|s| s.index < at)],
            );
            let aggregate = |i: usize| {
                self.instances[i]
                    .call
                    .syntax()
                    .ancestors()
                    .find(|n| n.kind() == SyntaxKind::PIPE_AGGREGATE)
            };
            let writer = self.component_targets.iter().find(|t| {
                let owner = self.root_instance(t.instance);
                (root == owner || aggregate(root).is_some_and(|a| Some(a) == aggregate(owner)))
                    && ids.contains(&("$".to_owned() + &super::variable_placeholder(&t.variable)))
            });
            if let Some(t) = writer {
                let name = &t.variable;
                let writer = &self.instances[t.instance].id;
                let reader = &self.instances[instance].id;
                self.report(caller.range(),format!("The GROUP ROWS input to `{reader}` depends on `{name}`, written by `{writer}` in the same aggregate"))
                    .help("Filter with an independent upstream variable or read the previous value explicitly.");
            }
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
            .filter_map(|stmt| match &stmt.plan {
                StatementPlan::Variable {
                    id, plan, default, ..
                } if pending.remove(id) => (!default).then_some(plan),
                StatementPlan::Table { name, plan, .. } if tables.remove(name) => Some(plan),
                _ => None,
            })
            .collect();
        for plan in plans {
            include(plan, &mut pending, &mut tables);
        }
    }
    ids
}

fn self_contained(plan: &LogicalPlan) -> bool {
    if !plan.all_out_ref_exprs().is_empty() {
        return false;
    }
    let mut bound = HashSet::new();
    let mut leaves = HashSet::new();
    let result = plan.apply_with_subqueries(|part| {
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
    result.is_ok() && leaves.is_subset(&bound)
}
