//! Only producer faults stop dependent writes. Keep the last committed
//! values available to presentation. This closure is computed on faults,
//! never on ordinary pointer movement.
use super::*;

#[derive(Default, Clone)]
pub(super) struct Blocked {
    pub statements: BTreeSet<usize>,
    pub writers: BTreeSet<usize>,
    pub streams: BTreeSet<usize>,
}

impl ChartGraph {
    pub(super) fn block_dependents(&self) {
        let mut blocked = Blocked::default();
        let mut params = BTreeSet::new();
        let mut tables = BTreeSet::new();
        let mut selections = BTreeSet::new();
        let mut values = BTreeSet::new();
        let failed = |r: &Option<NewEvents>, blocked_streams: &BTreeSet<usize>| {
            r.as_ref().is_some_and(|reader| {
                reader.blocked()
                    || reader.source.as_ref().is_some_and(|src| {
                        self.streams
                            .iter()
                            .position(|s| Arc::ptr_eq(s, src))
                            .is_some_and(|idx| blocked_streams.contains(&idx))
                    })
            })
        };
        let mut last = None;
        loop {
            let count = (
                blocked.statements.len(),
                blocked.writers.len(),
                blocked.streams.len(),
                values.len(),
                tables.len(),
            );
            if last == Some(count) {
                break;
            }
            last = Some(count);
            let depends = |graph: &Option<QueryGraph>| {
                graph.as_ref().is_some_and(|g| {
                    g.inner.direct.nodes.iter().any(|n| {
                        n.reads
                            .params
                            .iter()
                            .any(|id| params.contains(id.trim_start_matches('$')))
                            || n.reads
                                .selections
                                .keys()
                                .any(|id| selections.contains(id.trim_start_matches('$')))
                            || n.sources
                                .iter()
                                .any(|(_, p)| tables.contains(&crate::key::address(p)))
                    })
                })
            };
            let option = |s: Schedule| {
                s.enabled.is_some_and(|i| values.contains(&i))
                    || matches!(s.every, Every::Value(i) if values.contains(&i))
            };
            for (idx, stream) in self.streams.iter().enumerate() {
                if stream.blocked()
                    || stream.inputs().iter().any(|p| {
                        self.streams
                            .iter()
                            .position(|s| Arc::ptr_eq(s, p))
                            .is_some_and(|pi| blocked.streams.contains(&pi))
                    })
                {
                    blocked.streams.insert(idx);
                }
            }
            for ins in &self.inserts {
                if failed(&ins.new_events, &blocked.streams)
                    || option(ins.schedule)
                    || depends(&ins.graph)
                {
                    blocked.statements.insert(ins.schedule.statement);
                    blocked.streams.insert(ins.target_stream);
                }
            }
            for ch in &self.changes {
                if depends(&ch.graph) {
                    blocked.statements.insert(ch.statement);
                    blocked.streams.insert(ch.target_stream);
                }
            }
            let mut more = vec![];
            for (i, v) in self.values.iter().enumerate() {
                if failed(&v.new_events, &blocked.streams)
                    || v.schedule
                        .is_some_and(|s| blocked.statements.contains(&s.statement) || option(s))
                    || depends(&v.graph)
                {
                    more.push(i);
                    if let Some(s) = v.schedule {
                        blocked.statements.insert(s.statement);
                    }
                }
            }
            let mut affected = vec![];
            for t in &self.tables {
                if failed(&t.new_events, &blocked.streams)
                    || option(t.schedule)
                    || depends(&t.graph)
                {
                    blocked.statements.insert(t.schedule.statement);
                    affected.push(t);
                }
            }
            for t in affected {
                tables.insert(crate::key::address(&t.rows.now()));
                tables.insert(crate::key::address(&t.rows.previous()));
            }
            for i in more {
                values.insert(i);
                let v = &self.values[i];
                params.insert(v.placeholder.clone());
                if let Some(id) = &v.previous {
                    params.insert(id.clone());
                }
            }
            for (i, w) in self.writers.iter().enumerate() {
                if (w.first_input..w.end()).any(|v| values.contains(&v)) {
                    blocked.writers.insert(i);
                    for s in self
                        .selections
                        .iter()
                        .filter(|s| s.name == w.recipe.selection)
                    {
                        selections.insert(s.placeholder.clone());
                    }
                }
            }
        }
        let mut held = self.held();
        held.starts.retain(|id, _| !blocked.statements.contains(id));
        held.lengths
            .retain(|id, _| !blocked.statements.contains(id));
        held.armed.retain(|id| !blocked.statements.contains(id));
        held.enabled.retain(|id| !blocked.statements.contains(id));
        held.blocked = Arc::new(blocked);
    }
}
