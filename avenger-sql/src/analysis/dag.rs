//! Unified reactive DAG dependency analysis, syntactic declaration pre-ordering,
//! `DECLARE ... DEFAULT` purity checks, static cycle detection, and topological sorting.
use super::{
    component,
    held::{reads_new_events, scheduled_reads, stream_of, Tick},
    placeholders, selection, Pass, Statement, StatementPlan,
};
use avenger_sql_syntax::{
    ast::{self, AstNode, CreateStmt},
    SyntaxNode, TextRange,
};
use avenger_streaming::declaration::{Stream, StreamSource};
use std::{
    cmp::Reverse,
    collections::{BTreeSet, BinaryHeap, HashMap, HashSet},
    sync::Arc,
};

struct TopoOrder {
    order: Vec<usize>,
    cyclic: Vec<usize>,
}

/// Stable Kahn topological sort over `0..n` where every `dep` in `deps[node]` must
/// precede `node`, breaking ties by `priority(node)`.
fn kahn_topo_sort(
    n: usize,
    deps: &[BTreeSet<usize>],
    priority: impl Fn(usize) -> usize,
) -> TopoOrder {
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut indegree: Vec<usize> = Vec::with_capacity(n);
    for (node, node_deps) in deps.iter().enumerate() {
        indegree.push(node_deps.len());
        for &dep in node_deps {
            dependents[dep].push(node);
        }
    }
    let mut ready: BinaryHeap<Reverse<(usize, usize)>> = BinaryHeap::new();
    for (node, &deg) in indegree.iter().enumerate() {
        if deg == 0 {
            ready.push(Reverse((priority(node), node)));
        }
    }
    let mut order = Vec::with_capacity(n);
    while let Some(Reverse((_, node))) = ready.pop() {
        order.push(node);
        for &next in &dependents[node] {
            indegree[next] -= 1;
            if indegree[next] == 0 {
                ready.push(Reverse((priority(next), next)));
            }
        }
    }
    let cyclic = if order.len() < n {
        (0..n).filter(|&i| indegree[i] > 0).collect()
    } else {
        Vec::new()
    };
    TopoOrder { order, cyclic }
}

/// Pre-order statements within one scope so single-pass planning resolves forward references
/// to components, declarations, streams, views, and tables while keeping `IMPORT MODULE`,
/// `CREATE FUNCTION`, `CREATE TYPE`, `CREATE CONSTANT`, and external table setup top-down.
pub(super) fn order_scope_statements(stmts: &[ast::Stmt]) -> Vec<ast::Stmt> {
    let mut setup = Vec::new();
    let mut components = Vec::new();
    let mut selections = Vec::new();
    let mut defs = Vec::new();
    let mut updates = Vec::new();
    let mut queries = Vec::new();

    // Names introduced by declarations/relations in this scope; functions that
    // reference any of them must be ordered after them in `defs`.
    let mut deferred_names = std::collections::HashSet::new();
    for stmt in stmts {
        match stmt {
            ast::Stmt::DeclareStmt(d) => {
                for n in d.names().filter_map(|n| n.text()) {
                    deferred_names.insert(n.to_ascii_lowercase());
                }
            }
            ast::Stmt::CreateStreamStmt(s) => {
                if let Some(n) = s.path().and_then(|p| p.names()) {
                    deferred_names.insert(n.join(".").to_ascii_lowercase());
                }
            }
            ast::Stmt::CreateViewStmt(v) => {
                if let Some(n) = v.name_path().and_then(|p| p.names()) {
                    deferred_names.insert(n.join(".").to_ascii_lowercase());
                }
            }
            ast::Stmt::CreateTableStmt(t) => {
                if let Some(n) = t.name_path().and_then(|p| p.names()) {
                    deferred_names.insert(n.join(".").to_ascii_lowercase());
                }
            }
            _ => {}
        }
    }

    for stmt in stmts {
        match stmt {
            ast::Stmt::ImportStmt(_)
            | ast::Stmt::ImportStylesheetStmt(_)
            | ast::Stmt::CreateTypeStmt(_)
            | ast::Stmt::CreateSchemaStmt(_)
            | ast::Stmt::CreateExternalTableStmt(_)
            | ast::Stmt::LoadDataStmt(_)
            | ast::Stmt::AlterTableStmt(_)
            | ast::Stmt::AlterViewStmt(_)
            | ast::Stmt::CreateConstantStmt(_) => setup.push(stmt.clone()),
            ast::Stmt::CreateFunctionStmt(f) => {
                let mut refs = syntactic_path_refs(f.syntax());
                refs.extend(syntactic_relation_refs(f.syntax()));
                if refs.iter().any(|r| deferred_names.contains(r)) {
                    defs.push(stmt.clone());
                } else {
                    setup.push(stmt.clone());
                }
            }
            ast::Stmt::CreateComponentStmt(_) => components.push(stmt.clone()),
            ast::Stmt::DeclareStmt(d) if crate::data::declares_selection(d) => {
                selections.push(stmt.clone())
            }
            ast::Stmt::DeclareStmt(_)
            | ast::Stmt::CreateStreamStmt(_)
            | ast::Stmt::CreateViewStmt(_)
            | ast::Stmt::CreateTableStmt(_) => defs.push(stmt.clone()),
            ast::Stmt::SetStmt(_) | ast::Stmt::InsertStmt(_) => updates.push(stmt.clone()),
            ast::Stmt::Query(_) => queries.push(stmt.clone()),
        }
    }

    let components = topo_sort_stmts(
        components,
        |stmt| match stmt {
            ast::Stmt::CreateComponentStmt(c) => c
                .path()
                .and_then(|p| p.names())
                .map(|n| vec![n.join(".").to_ascii_lowercase()])
                .unwrap_or_default(),
            _ => Vec::new(),
        },
        |stmt| match stmt {
            ast::Stmt::CreateComponentStmt(c) => c
                .component_body()
                .map(|b| syntactic_path_refs(b.syntax()))
                .unwrap_or_default(),
            _ => Vec::new(),
        },
    );

    let defs = topo_sort_stmts(
        defs,
        |stmt| match stmt {
            ast::Stmt::DeclareStmt(d) => d
                .names()
                .filter_map(|n| n.text().map(|t| t.to_ascii_lowercase()))
                .collect(),
            ast::Stmt::CreateFunctionStmt(f) => f
                .path()
                .and_then(|p| p.names())
                .map(|n| vec![n.join(".").to_ascii_lowercase()])
                .unwrap_or_default(),
            ast::Stmt::CreateStreamStmt(s) => s
                .path()
                .and_then(|p| p.names())
                .map(|n| vec![n.join(".").to_ascii_lowercase()])
                .unwrap_or_default(),
            ast::Stmt::CreateViewStmt(v) => v
                .name_path()
                .and_then(|p| p.names())
                .map(|n| vec![n.join(".").to_ascii_lowercase()])
                .unwrap_or_default(),
            ast::Stmt::CreateTableStmt(t) => t
                .name_path()
                .and_then(|p| p.names())
                .map(|n| vec![n.join(".").to_ascii_lowercase()])
                .unwrap_or_default(),
            _ => Vec::new(),
        },
        |stmt| match stmt {
            ast::Stmt::DeclareStmt(d) => d
                .expr()
                .map(|e| syntactic_path_refs(e.syntax()))
                .unwrap_or_default(),
            ast::Stmt::CreateFunctionStmt(f) => {
                let mut refs = syntactic_path_refs(f.syntax());
                refs.extend(syntactic_relation_refs(f.syntax()));
                refs
            }
            ast::Stmt::CreateStreamStmt(s) => s
                .query()
                .map(|q| {
                    let mut refs = syntactic_path_refs(q.syntax());
                    refs.extend(syntactic_relation_refs(q.syntax()));
                    refs
                })
                .unwrap_or_default(),
            ast::Stmt::CreateViewStmt(v) => v
                .query()
                .map(|q| {
                    let mut refs = syntactic_path_refs(q.syntax());
                    refs.extend(syntactic_relation_refs(q.syntax()));
                    refs
                })
                .unwrap_or_default(),
            ast::Stmt::CreateTableStmt(t) => t
                .query()
                .map(|q| {
                    let mut refs = syntactic_path_refs(q.syntax());
                    refs.extend(syntactic_relation_refs(q.syntax()));
                    refs
                })
                .unwrap_or_default(),
            _ => Vec::new(),
        },
    );

    let mut out = Vec::with_capacity(stmts.len());
    out.extend(setup);
    out.extend(components);
    out.extend(selections);
    out.extend(defs);
    out.extend(updates);
    out.extend(queries);
    out
}

/// Pre-order contiguous `Entry::Body(instance, stmt)` runs using [`order_scope_statements`].
pub(super) fn order_body_entries(entries: &mut [component::Entry]) {
    let mut i = 0;
    while i < entries.len() {
        let component::Entry::Body(inst, _) = entries[i] else {
            i += 1;
            continue;
        };
        let start = i;
        while i < entries.len()
            && matches!(entries[i], component::Entry::Body(other, _) if other == inst)
        {
            i += 1;
        }
        let body_stmts: Vec<ast::Stmt> = entries[start..i]
            .iter()
            .filter_map(|e| e.statement().cloned())
            .collect();
        let ordered = order_scope_statements(&body_stmts);
        for (slot, stmt) in entries[start..i].iter_mut().zip(ordered) {
            *slot = component::Entry::Body(inst, stmt);
        }
    }
}

fn syntactic_path_refs(node: &SyntaxNode) -> Vec<String> {
    node.descendants()
        .filter_map(ast::Path::cast)
        .filter_map(|p| {
            let names = p.names()?;
            if names.len() >= 3
                && names[0].eq_ignore_ascii_case("avenger")
                && names[1].eq_ignore_ascii_case("previous")
            {
                return None;
            }
            Some(names[0].to_ascii_lowercase())
        })
        .collect()
}

fn syntactic_relation_refs(node: &SyntaxNode) -> Vec<String> {
    node.descendants()
        .filter_map(ast::Path::cast)
        .filter_map(|p| {
            let names = p.names()?;
            if names.len() >= 3
                && names[0].eq_ignore_ascii_case("avenger")
                && names[1].eq_ignore_ascii_case("previous")
            {
                return None;
            }
            Some(names.join(".").to_ascii_lowercase())
        })
        .collect()
}

fn topo_sort_stmts(
    stmts: Vec<ast::Stmt>,
    defines: impl Fn(&ast::Stmt) -> Vec<String>,
    reads: impl Fn(&ast::Stmt) -> Vec<String>,
) -> Vec<ast::Stmt> {
    let n = stmts.len();
    if n <= 1 {
        return stmts;
    }
    let mut def_map: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, stmt) in stmts.iter().enumerate() {
        for name in defines(stmt) {
            def_map.entry(name).or_default().push(i);
        }
    }
    let mut deps: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];
    for (i, stmt) in stmts.iter().enumerate() {
        for r in reads(stmt) {
            if let Some(producers) = def_map.get(&r) {
                for &producer in producers {
                    if producer != i {
                        deps[i].insert(producer);
                    }
                }
            }
        }
    }
    let TopoOrder { mut order, cyclic } = kahn_topo_sort(n, &deps, |i| i);
    order.extend(cyclic);
    let mut slots: Vec<Option<ast::Stmt>> = stmts.into_iter().map(Some).collect();
    order.into_iter().filter_map(|i| slots[i].take()).collect()
}

/// A single atomic DAG unit: all `Statement`s sharing one `stmt.index`
/// (for example, all targets of a tuple `SET (a, b) = ...`).
struct Group {
    orig_pos: usize,
    range: TextRange,
    instance: Option<usize>,
    stmts: Vec<Statement>,
}

/// Logical label for a DAG node in cycle diagnostics.
#[derive(Clone, Debug)]
struct NodeInfo {
    label: String,
    /// If this node defines a variable or table, the local name that can use `avenger.previous.<name>`.
    prev_hint: Option<String>,
    is_stream_only: bool,
}

impl Pass<'_> {
    /// Validate `DECLARE ... DEFAULT` purity & acyclicity, detect current-tick cycles
    /// across all reactive statements and streams, and reorder `statements` into
    /// topological order:
    /// 1. `Definition` statements and `DECLARE ... DEFAULT` statements (topologically sorted)
    /// 2. Reactive statements (`SET`, `CREATE TABLE`, `INSERT INTO`, `STREAM_CHANGES`, `Clause`)
    ///    in topological dependency order (breaking ties by original order)
    /// 3. `Query` statements in their original source order
    pub(super) fn check_and_sort_dag(
        &mut self,
        statements: &mut Vec<Statement>,
        instances: &[Option<usize>],
    ) {
        let streams = self.streams.all_streams();
        let stream_map: HashMap<String, Arc<Stream>> = streams
            .iter()
            .map(|s| (s.name.to_ascii_lowercase(), s.clone()))
            .collect();

        // Group statements by `stmt.index`, preserving original order of first appearance.
        let mut group_order: Vec<usize> = Vec::new();
        let mut group_map: HashMap<usize, Vec<Statement>> = HashMap::new();
        for stmt in std::mem::take(statements) {
            if !group_map.contains_key(&stmt.index) {
                group_order.push(stmt.index);
            }
            group_map.entry(stmt.index).or_default().push(stmt);
        }

        let mut definitions: Vec<Statement> = Vec::new();
        let mut defaults: Vec<Group> = Vec::new();
        let mut reactives: Vec<Group> = Vec::new();
        let mut queries: Vec<Statement> = Vec::new();

        for (orig_pos, stmt_idx) in group_order.into_iter().enumerate() {
            let stmts = group_map.remove(&stmt_idx).unwrap_or_default();
            if stmts.is_empty() {
                continue;
            }
            let range = stmts[0].range;
            let instance = instances.get(stmt_idx).copied().flatten();
            // A single statement index can contain a `DECLARE` + nothing else,
            // or reactive plans, or a query, or definitions. Split cleanly by kind.
            let mut def_stmts = Vec::new();
            let mut default_stmts = Vec::new();
            let mut reactive_stmts = Vec::new();
            let mut query_stmts = Vec::new();
            for s in stmts {
                match &s.plan {
                    StatementPlan::Definition => def_stmts.push(s),
                    StatementPlan::Query(_) => query_stmts.push(s),
                    StatementPlan::Variable { default: true, .. } => default_stmts.push(s),
                    StatementPlan::Changes { .. } | StatementPlan::Insert { .. } => {
                        // Each STREAM_CHANGES / INSERT INTO is its own atomic DAG node,
                        // never grouped with the table/variable statement that referenced it.
                        reactives.push(Group {
                            orig_pos,
                            range: s.range,
                            instance,
                            stmts: vec![s],
                        });
                    }
                    StatementPlan::Variable { default: false, .. }
                    | StatementPlan::Table { .. }
                    | StatementPlan::Clause(_) => reactive_stmts.push(s),
                }
            }
            definitions.extend(def_stmts);
            queries.extend(query_stmts);
            if !default_stmts.is_empty() {
                defaults.push(Group {
                    orig_pos,
                    range,
                    instance,
                    stmts: default_stmts,
                });
            }
            if !reactive_stmts.is_empty() {
                reactives.push(Group {
                    orig_pos,
                    range,
                    instance,
                    stmts: reactive_stmts,
                });
            }
        }

        // 1. Check and topologically sort `DECLARE ... DEFAULT` groups.
        let sorted_defaults = self.sort_defaults(defaults, &reactives);

        // 2. Build the reactive current-tick dependency graph, detect cycles, and topo-sort.
        let sorted_reactives = self.sort_reactives(reactives, &stream_map);

        // Reassemble `statements`: definitions -> sorted defaults -> sorted reactives -> queries.
        statements.extend(definitions);
        for g in sorted_defaults {
            statements.extend(g.stmts);
        }
        for g in sorted_reactives {
            statements.extend(g.stmts);
        }
        statements.extend(queries);
    }

    /// Check `DECLARE ... DEFAULT` expressions against reactive bindings and sort them
    /// in topological order, diagnosing any cycle among `DEFAULT`s.
    fn sort_defaults(&mut self, defaults: Vec<Group>, reactives: &[Group]) -> Vec<Group> {
        // Any variable with a reactive SET, or any table created in the scope, is forbidden in DEFAULT.
        let mut reactive_var_ids: HashMap<String, String> = HashMap::new();
        let mut reactive_tables: HashSet<String> = HashSet::new();
        for g in reactives {
            for s in &g.stmts {
                match &s.plan {
                    StatementPlan::Variable {
                        name,
                        id,
                        default: false,
                        ..
                    } => {
                        reactive_var_ids.insert(id.clone(), name.clone());
                    }
                    StatementPlan::Table { name, .. } => {
                        reactive_tables.insert(name.to_ascii_lowercase());
                    }
                    _ => {}
                }
            }
        }

        // Map each variable placeholder id -> default group index.
        let mut def_by_id: HashMap<String, usize> = HashMap::new();
        for (gi, g) in defaults.iter().enumerate() {
            for s in &g.stmts {
                if let StatementPlan::Variable { id, .. } = &s.plan {
                    def_by_id.insert(id.clone(), gi);
                }
            }
        }

        let n = defaults.len();
        let mut deps: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];

        for (gi, g) in defaults.iter().enumerate() {
            for s in &g.stmts {
                let StatementPlan::Variable { name, plan, .. } = &s.plan else {
                    continue;
                };
                // Check forbidden reactive reads in DEFAULT.
                for ph in placeholders(plan) {
                    if let Some(target_var) = reactive_var_ids.get(&ph) {
                        let local = self.display_name(g.instance, name);
                        let target_local = self.display_name(g.instance, target_var);
                        let (at, msg) = self.check_span(
                            g.instance,
                            g.range,
                            format!(
                                "The DEFAULT of `{local}` reads `{target_local}`, which is updated reactively, and a DEFAULT is computed once when the script opens"
                            ),
                        );
                        self.report(at, msg).help(format!(
                            "declare `{local}` with its type and no DEFAULT, and assign it with `SET {local} = ...`"
                        ));
                    } else if ph.starts_with("$__prev_") {
                        let local = self.display_name(g.instance, name);
                        let prev_var = ph.trim_start_matches("$__prev_");
                        let prev_local = self.display_name(g.instance, prev_var);
                        let (at, msg) = self.check_span(
                            g.instance,
                            g.range,
                            format!(
                                "The DEFAULT of `{local}` cannot read `avenger.previous.{prev_local}`"
                            ),
                        );
                        self.report(at, msg).help(format!(
                            "use a reactive `SET {local} = ...` to read `avenger.previous.{prev_local}`"
                        ));
                    } else if let Some(&producer) = def_by_id.get(&ph) {
                        deps[gi].insert(producer);
                    }
                }
                for (table_name, _) in scheduled_reads(plan) {
                    if reactive_tables.contains(&table_name.to_ascii_lowercase()) {
                        let local = self.display_name(g.instance, name);
                        let (at, msg) = self.check_span(
                            g.instance,
                            g.range,
                            format!(
                                "The DEFAULT of `{local}` reads table `{table_name}`, and a DEFAULT is computed once when the script opens"
                            ),
                        );
                        self.report(at, msg).help(format!(
                            "declare `{local}` with its type and no DEFAULT, and assign it with `SET {local} = ...`"
                        ));
                    }
                }
                if reads_new_events(plan) {
                    let local = self.display_name(g.instance, name);
                    let (at, msg) = self.check_span(
                        g.instance,
                        g.range,
                        format!("The DEFAULT of `{local}` cannot read STREAM_NEW or STREAM_REDUCE"),
                    );
                    self.error(at, msg);
                }
                if !selection::reads(plan).is_empty() {
                    let local = self.display_name(g.instance, name);
                    let (at, msg) = self.check_span(
                        g.instance,
                        g.range,
                        format!(
                            "The DEFAULT of `{local}` cannot read a selection; a DEFAULT is computed once when the script opens"
                        ),
                    );
                    self.error(at, msg);
                }
            }
        }

        let TopoOrder { mut order, cyclic } = kahn_topo_sort(n, &deps, |gi| defaults[gi].orig_pos);
        if !cyclic.is_empty() {
            if let Some(cycle) = find_cycle(&cyclic, &deps) {
                let names: Vec<String> = cycle
                    .iter()
                    .map(|&gi| match &defaults[gi].stmts[0].plan {
                        StatementPlan::Variable { name, .. } => {
                            self.display_name(defaults[gi].instance, name)
                        }
                        _ => "DECLARE".to_owned(),
                    })
                    .collect();
                let first = &defaults[cycle[0]];
                let mut chain = names.join(" -> ");
                if let Some(head) = names.first() {
                    chain.push_str(" -> ");
                    chain.push_str(head);
                }
                let (at, msg) = self.check_span(
                    first.instance,
                    first.range,
                    format!("Cycle in DECLARE DEFAULT expressions: {chain}"),
                );
                self.error(at, msg);
            }
            order.extend(cyclic);
        }

        let mut slots: Vec<Option<Group>> = defaults.into_iter().map(Some).collect();
        order.into_iter().filter_map(|i| slots[i].take()).collect()
    }

    /// Build the unified current-tick dependency graph across all reactive statements,
    /// report any cycles with `avenger.previous.<name>` hints where applicable,
    /// and return the groups in topological order.
    fn sort_reactives(
        &mut self,
        reactives: Vec<Group>,
        stream_map: &HashMap<String, Arc<Stream>>,
    ) -> Vec<Group> {
        let n = reactives.len();
        if n == 0 {
            return reactives;
        }

        // Index producers:
        // - variable placeholder `$__var_<name>` -> group index
        // - table name (lowercase) -> group index
        // - writable/changes stream name (lowercase) -> Vec<group index> (multiple writers!)
        // - selection name (lowercase) -> Vec<group index> (Clause writers)
        let mut var_producer: HashMap<String, usize> = HashMap::new();
        let mut table_producer: HashMap<String, usize> = HashMap::new();
        let mut stream_writers: HashMap<String, Vec<usize>> = HashMap::new();
        let mut selection_writers: HashMap<String, Vec<usize>> = HashMap::new();

        let mut infos: Vec<NodeInfo> = Vec::with_capacity(n);

        for (gi, g) in reactives.iter().enumerate() {
            let mut info = NodeInfo {
                label: String::new(),
                prev_hint: None,
                is_stream_only: true,
            };
            for s in &g.stmts {
                match &s.plan {
                    StatementPlan::Variable { name, id, .. } => {
                        var_producer.insert(id.clone(), gi);
                        let local = self.display_name(g.instance, name);
                        if info.label.is_empty() {
                            info.label = format!("`{local}`");
                            info.prev_hint = Some(local);
                        }
                        info.is_stream_only = false;
                    }
                    StatementPlan::Table { name, .. } => {
                        table_producer.insert(name.to_ascii_lowercase(), gi);
                        let local = self.display_name(g.instance, name);
                        info.label = format!("table `{local}`");
                        info.prev_hint = Some(local);
                        info.is_stream_only = false;
                    }
                    StatementPlan::Insert { target, .. } => {
                        stream_writers
                            .entry(target.to_ascii_lowercase())
                            .or_default()
                            .push(gi);
                        let local = self.display_name(g.instance, target);
                        info.label = format!("INSERT INTO `{local}`");
                    }
                    StatementPlan::Changes { target, .. } => {
                        stream_writers
                            .entry(target.to_ascii_lowercase())
                            .or_default()
                            .push(gi);
                        let nice = target
                            .strip_prefix("$__changes_var:")
                            .map(|v| {
                                format!("STREAM_CHANGES({})", self.display_name(g.instance, v))
                            })
                            .unwrap_or_else(|| "STREAM_CHANGES(...)".to_owned());
                        info.label = nice;
                    }
                    StatementPlan::Clause(clause) => {
                        selection_writers
                            .entry(clause.selection.to_ascii_lowercase())
                            .or_default()
                            .push(gi);
                        info.label = format!("SET `{}`", clause.selection);
                        info.is_stream_only = false;
                    }
                    _ => {}
                }
            }
            infos.push(info);
        }

        // Helper: find all leaf writable/changes stream names feeding a given stream `s`.
        fn upstream_written_streams(
            stream: &Stream,
            stream_map: &HashMap<String, Arc<Stream>>,
            out: &mut HashSet<String>,
            visited: &mut HashSet<String>,
        ) {
            let key = stream.name.to_ascii_lowercase();
            if !visited.insert(key.clone()) {
                return;
            }
            match stream.source {
                StreamSource::Writable | StreamSource::Changes => {
                    out.insert(key);
                }
                StreamSource::Derived => {
                    for input in &stream.inputs {
                        let in_key = input.name.to_ascii_lowercase();
                        if let Some(resolved) = stream_map.get(&in_key) {
                            upstream_written_streams(resolved, stream_map, out, visited);
                        } else {
                            upstream_written_streams(input, stream_map, out, visited);
                        }
                    }
                }
            }
        }

        // Build directed edges: `deps[consumer]` contains `producer` (producer must run before consumer).
        let mut deps: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); n];

        let mut add_edge = |consumer: usize, producer: usize| {
            deps[consumer].insert(producer);
        };

        for (gi, g) in reactives.iter().enumerate() {
            for s in &g.stmts {
                for plan in s.plan.plans() {
                    // 1. Current-tick variable placeholders (ignore `$__prev_*`!)
                    for ph in placeholders(plan) {
                        if ph.starts_with("$__prev_") {
                            continue;
                        }
                        if let Some(&producer) = var_producer.get(&ph) {
                            add_edge(gi, producer);
                        }
                    }
                    // 2. Current-tick table reads (`Tick::Now` only; ignore `Tick::Previous`!)
                    for (table_name, tick) in scheduled_reads(plan) {
                        if tick != Tick::Now {
                            continue;
                        }
                        if let Some(&producer) =
                            table_producer.get(&table_name.to_ascii_lowercase())
                        {
                            add_edge(gi, producer);
                        }
                    }
                    // 3. Stream reads (`STREAM_NEW` / `STREAM_REDUCE`) -> all upstream writers
                    if let Some(stream) = stream_of(plan) {
                        let mut written = HashSet::new();
                        let mut visited = HashSet::new();
                        upstream_written_streams(&stream, stream_map, &mut written, &mut visited);
                        for w_name in written {
                            if let Some(writers) = stream_writers.get(&w_name) {
                                for &writer_gi in writers {
                                    add_edge(gi, writer_gi);
                                }
                            }
                        }
                    }
                    // 4. Selection reads -> SQL selection SET writers
                    for sel in selection::reads(plan) {
                        if let Some(writers) = selection_writers.get(&sel.to_ascii_lowercase()) {
                            for &writer_gi in writers {
                                add_edge(gi, writer_gi);
                            }
                        }
                    }
                }
            }
        }

        let TopoOrder { mut order, cyclic } = kahn_topo_sort(n, &deps, |gi| reactives[gi].orig_pos);

        // Report cycles if any nodes could not be topologically scheduled.
        if !cyclic.is_empty() {
            let mut reported: HashSet<usize> = HashSet::new();
            for &start in &cyclic {
                if reported.contains(&start) {
                    continue;
                }
                let subset: Vec<usize> = cyclic
                    .iter()
                    .copied()
                    .filter(|i| !reported.contains(i))
                    .collect();
                let Some(cycle) = find_cycle_from(start, &subset, &deps) else {
                    continue;
                };
                for &node in &cycle {
                    reported.insert(node);
                }
                self.report_cycle(&cycle, &reactives, &infos);
            }
            // Append remaining nodes in original order so downstream error recovery continues safely.
            order.extend(cyclic);
        }

        let mut slots: Vec<Option<Group>> = reactives.into_iter().map(Some).collect();
        order.into_iter().filter_map(|i| slots[i].take()).collect()
    }

    fn report_cycle(&mut self, cycle: &[usize], reactives: &[Group], infos: &[NodeInfo]) {
        let first_gi = cycle[0];
        let first = &reactives[first_gi];
        let first_info = &infos[first_gi];

        if cycle.len() == 1 {
            // Direct self-cycle (e.g. `SET count = count + 1`, `CREATE TABLE buf AS (FROM buf)`,
            // `SET x = ... OPTIONS (enabled = x < 10)`, or `INSERT INTO a FROM STREAM_NEW(a)`).
            let (msg, help) = if let Some(hint) = &first_info.prev_hint {
                let is_table = matches!(first.stmts[0].plan, StatementPlan::Table { .. });
                let msg = format!(
                    "Cycle in reactive definition of {}: it reads its own current-tick {}",
                    first_info.label,
                    if is_table { "rows" } else { "value" }
                );
                let help = if is_table {
                    format!("use `FROM avenger.previous.{hint}` to read its start-of-tick rows")
                } else {
                    format!("use `avenger.previous.{hint}` to read its start-of-tick value")
                };
                (msg, help)
            } else {
                (
                    format!("Stream cycle: {} reads from its own stream", first_info.label),
                    "streams have no `avenger.previous`; break the cycle through a variable or table"
                        .to_owned(),
                )
            };
            let (at, msg) = self.check_span(first.instance, first.range, msg);
            self.report(at, msg).help(help);
            return;
        }

        // Multi-node cycle: format `A -> B -> ... -> A` in dependency direction.
        let mut chain_parts: Vec<String> =
            cycle.iter().map(|&gi| infos[gi].label.clone()).collect();
        chain_parts.push(infos[first_gi].label.clone());
        let chain = chain_parts.join(" -> ");

        let all_stream = cycle.iter().all(|&gi| infos[gi].is_stream_only);
        let prev_hint = cycle.iter().find_map(|&gi| infos[gi].prev_hint.as_deref());

        let (msg, help) = if all_stream {
            (
                format!("Stream cycle: {chain}"),
                "streams have no `avenger.previous`; break the cycle through a variable or table"
                    .to_owned(),
            )
        } else if let Some(hint) = prev_hint {
            (
                format!("Reactive cycle: {chain}"),
                format!("use `avenger.previous.{hint}` to read its start-of-tick value and break the cycle"),
            )
        } else {
            (
                format!("Reactive cycle: {chain}"),
                "break the cycle using `avenger.previous.<name>` on a variable or table".to_owned(),
            )
        };
        let (at, msg) = self.check_span(first.instance, first.range, msg);
        self.report(at, msg).help(help);
    }

    fn display_name(&self, instance: Option<usize>, name: &str) -> String {
        if let Some(i) = instance {
            let prefix = format!("{}.", self.instances[i].id);
            if name.len() > prefix.len()
                && name.is_char_boundary(prefix.len())
                && name[..prefix.len()].eq_ignore_ascii_case(&prefix)
            {
                return name[prefix.len()..].to_owned();
            }
        }
        name.to_owned()
    }
}

/// Find one directed cycle among `nodes` following `deps[u]` (edges `u -> dep`).
fn find_cycle(nodes: &[usize], deps: &[BTreeSet<usize>]) -> Option<Vec<usize>> {
    for &start in nodes {
        if let Some(cycle) = find_cycle_from(start, nodes, deps) {
            return Some(cycle);
        }
    }
    None
}

fn find_cycle_from(
    start: usize,
    allowed: &[usize],
    deps: &[BTreeSet<usize>],
) -> Option<Vec<usize>> {
    let allowed_set: HashSet<usize> = allowed.iter().copied().collect();
    let mut stack: Vec<usize> = Vec::new();
    let mut on_stack: HashMap<usize, usize> = HashMap::new();
    let mut visited: HashSet<usize> = HashSet::new();

    fn dfs(
        u: usize,
        allowed: &HashSet<usize>,
        deps: &[BTreeSet<usize>],
        stack: &mut Vec<usize>,
        on_stack: &mut HashMap<usize, usize>,
        visited: &mut HashSet<usize>,
    ) -> Option<Vec<usize>> {
        on_stack.insert(u, stack.len());
        stack.push(u);
        for &v in &deps[u] {
            if !allowed.contains(&v) {
                continue;
            }
            if let Some(&pos) = on_stack.get(&v) {
                return Some(stack[pos..].to_vec());
            }
            if !visited.contains(&v) {
                if let Some(cycle) = dfs(v, allowed, deps, stack, on_stack, visited) {
                    return Some(cycle);
                }
            }
        }
        stack.pop();
        on_stack.remove(&u);
        visited.insert(u);
        None
    }

    dfs(
        start,
        &allowed_set,
        deps,
        &mut stack,
        &mut on_stack,
        &mut visited,
    )
}
