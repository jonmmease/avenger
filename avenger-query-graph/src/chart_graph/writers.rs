//! Selection SET producers. Their input graphs share the scalar plan machinery
//! with schedule options, but are entered only at the writer's position.
use super::*;
mod operand;
use avenger_selection::{ClauseRecipe, ClauseTerm, ClauseTest, Partition};
use operand::Operand;
use proto::{term_file::Test, TermFile, WriterFile};
use std::sync::OnceLock;

/// A selection writer between ordinary producers. Inputs are in recipe order,
/// preceded by the boolean guard if present. The two prefix lengths refer to
/// ordinary values and materialized tables in expanded statement order.
pub struct ChartWriter {
    pub recipe: ClauseRecipe,
    pub guarded: bool,
    pub inputs: Vec<LogicalPlan>,
    pub values_before: usize,
    pub tables_before: usize,
}

/// A coordinated SQL binding can hand off the first pass to a live graph.
/// A fresh bake and a new decoded session never inherit this snapshot.
#[derive(Default)]
pub struct FirstDraw {
    pub tables: Vec<Vec<RecordBatch>>,
    pub values: HashMap<String, ScalarValue>,
    pub outputs: Vec<Clause>,
}

type LastClause = (Vec<ScalarValue>, Clause);

#[derive(Clone)]
pub(super) struct Writer {
    // Each graph prepares its own operands, on first use. A false guard can
    // therefore skip even the preparation of an invalid cast.
    inputs: Arc<[OnceLock<Option<Operand>>]>,
    last: Arc<Mutex<Option<LastClause>>>,
    pub recipe: ClauseRecipe,
    pub guarded: bool,
    pub first_input: usize,
    pub values_before: usize,
    pub tables_before: usize,
}

fn decode_partition(bytes: &[u8]) -> Result<Partition> {
    if bytes.is_empty() {
        return Ok(Partition::default());
    }
    let mut reader = StreamReader::try_new(bytes, None)?;
    let row = reader
        .next()
        .transpose()?
        .ok_or_else(|| invalid("missing panel key"))?;
    if row.num_rows() != 1 || row.num_columns() == 0 || reader.next().is_some() {
        return Err(invalid("expected a single panel key"));
    }
    Partition::try_from_arrays(
        row.schema()
            .fields()
            .iter()
            .zip(row.columns())
            .map(|(field, value)| (field.name().clone(), value.clone())),
    )
    .map_err(invalid)
}

impl Writer {
    pub(super) fn reset_inputs(&mut self) {
        self.last = Arc::default();
        self.inputs = (self.first_input..self.end())
            .map(|_| OnceLock::new())
            .collect();
    }

    pub fn end(&self) -> usize {
        self.first_input
            + usize::from(self.guarded)
            + self.recipe.terms.last().map_or(0, |t| t.slots.end)
    }

    pub fn file(&self) -> Result<WriterFile> {
        let terms = self
            .recipe
            .terms
            .iter()
            .map(|term| {
                let (test, strict) = match term.test {
                    ClauseTest::Members => (Test::Members, false),
                    ClauseTest::Array => (Test::Array, false),
                    ClauseTest::Lower { strict } => (Test::Lower, strict),
                    ClauseTest::Upper { strict } => (Test::Upper, strict),
                };
                Ok(TermFile {
                    field: term.field.clone(),
                    schema: schema_bytes(&Schema::new(vec![Field::new(
                        &term.field,
                        term.data_type.clone(),
                        true,
                    )]))?,
                    test: test.into(),
                    strict,
                    start: term.slots.start as u32,
                    end: term.slots.end as u32,
                })
            })
            .collect::<Result<_>>()?;
        let mut partition = Vec::new();
        if !self.recipe.partition.is_empty() {
            let row = RecordBatch::try_from_iter(self.recipe.partition.arrays())?;
            partition = batch_bytes(&row.schema(), &[row])?;
        }
        Ok(WriterFile {
            partition,
            selection: self.recipe.selection.clone(),
            owner: self.recipe.owner.clone(),
            values_before: self.values_before as u32,
            tables_before: self.tables_before as u32,
            first_input: self.first_input as u32,
            guarded: self.guarded,
            terms,
        })
    }

    pub fn decode(file: &WriterFile) -> Result<Self> {
        let terms = file
            .terms
            .iter()
            .map(|term| {
                let strict = term.strict;
                let test = match term.test() {
                    Test::Members if !strict => ClauseTest::Members,
                    Test::Array if !strict => ClauseTest::Array,
                    Test::Lower => ClauseTest::Lower { strict },
                    Test::Upper => ClauseTest::Upper { strict },
                    _ => return Err(invalid("invalid selection test")),
                };
                let schema = schema_of(&term.schema)?;
                if schema.fields().len() != 1 || schema.field(0).name() != &term.field {
                    return Err(invalid("invalid selection field schema"));
                }
                Ok(ClauseTerm {
                    field: term.field.clone(),
                    data_type: schema.field(0).data_type().clone(),
                    test,
                    slots: term.start as usize..term.end as usize,
                })
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            recipe: ClauseRecipe {
                partition: decode_partition(&file.partition)?,
                selection: file.selection.clone(),
                owner: file.owner.clone(),
                terms,
            },
            inputs: Arc::default(),
            last: Arc::default(),
            guarded: file.guarded,
            first_input: file.first_input as usize,
            values_before: file.values_before as usize,
            tables_before: file.tables_before as usize,
        })
    }
}

pub(super) fn validate<'a>(
    writers: &[Writer],
    values: &mut [Value],
    plan_at: impl Fn(usize) -> Option<&'a LogicalPlan>,
    tables: &[Table],
    selections: &[ChartSelection],
) -> Result<()> {
    let start = writers.first().map_or(values.len(), |w| w.first_input);
    if values
        .iter()
        .take(start)
        .any(|v| v.placeholder.starts_with("__writer_"))
    {
        return Err(invalid("orphan selection operand"));
    }
    let Some(first) = writers.first() else {
        return Ok(());
    };
    let mut next = first.first_input;
    if next > values.len() {
        return Err(invalid("writer input outside graph"));
    }
    let ordinary = values[..next]
        .iter()
        .take_while(|v| v.auxiliary.is_none())
        .count();
    let written = selections
        .iter()
        .filter(|s| writers.iter().any(|w| w.recipe.selection == s.name))
        .map(|s| id(&s.placeholder))
        .collect::<BTreeSet<_>>();
    // A producer runs before publication. Its first result cannot depend
    // on these clauses, including in a graph supplied by a Rust caller.
    for graph in tables
        .iter()
        .filter_map(|t| t.graph.as_ref())
        .chain(values[..next].iter().filter_map(|v| v.graph.as_ref()))
    {
        if graph.inner.direct.nodes.iter().any(|node| {
            node.reads
                .selections
                .keys()
                .any(|key| written.contains(key))
        }) {
            return Err(invalid(
                "producer reads a selection before its writers publish",
            ));
        }
    }
    let mut ids = std::collections::HashSet::new();
    let mut prior = (0, 0);
    for w in writers {
        let (v, t) = (w.values_before, w.tables_before);
        if w.recipe.owner.is_empty()
            || !ids.insert((w.recipe.owner.to_ascii_lowercase(), &w.recipe.partition))
            || !selections.iter().any(|s| s.name == w.recipe.selection)
        {
            return Err(invalid("invalid selection writer identity"));
        }
        if v > ordinary
            || t > tables.len()
            || v < prior.0
            || t < prior.1
            || tables[..t].iter().any(|table| table.values > v)
            || tables[t..].iter().any(|table| table.values < v)
            || (v > 0
                && v < ordinary
                && values[v].schedule.is_some()
                && values[v].schedule == values[v - 1].schedule)
        {
            return Err(invalid("selection writer out of order"));
        }
        prior = (v, t);
        if w.first_input != next {
            return Err(invalid("invalid selection input order"));
        }
        let mut slots = 0;
        let mut fields = BTreeMap::new();
        for term in &w.recipe.terms {
            if term.field.is_empty()
                || term.data_type.is_nested()
                || term.slots.start != slots
                || term.slots.is_empty()
                || (term.test != ClauseTest::Members && term.slots.len() != 1)
                || fields
                    .insert(&term.field, &term.data_type)
                    .is_some_and(|ty| ty != &term.data_type)
            {
                return Err(invalid("invalid selection operand slots or field type"));
            }
            slots = term.slots.end;
        }
        let end = next
            .checked_add(slots)
            .and_then(|x| x.checked_add(usize::from(w.guarded)))
            .filter(|&i| i <= values.len())
            .ok_or_else(|| invalid("missing selection input"))?;
        for index in next..end {
            let plan = plan_at(index).ok_or_else(|| invalid("missing selection plan"))?;
            let reads = crate::reads::Reads::of_plan(plan)?;
            if reads.selections.keys().any(|key| written.contains(key))
                || values[v..]
                    .iter()
                    .any(|value| reads.params.contains(&id(&value.placeholder)))
            {
                return Err(invalid("selection operand reads an unpublished value"));
            }
            plan.apply_with_subqueries(|node| {
                if let LogicalPlan::TableScan(scan) = node {
                    let provider = datafusion::datasource::source_as_provider(&scan.source)?;
                    if tables[t..]
                        .iter()
                        .any(|table| Arc::ptr_eq(&table.rows.now(), &provider))
                    {
                        return Err(invalid("selection operand reads a later table"));
                    }
                }
                Ok(TreeNodeRecursion::Continue)
            })?;
            let value = &mut values[index];
            if value.schedule.is_some()
                || value.auxiliary.is_some()
                || plan.schema().fields().len() != 1
                || value.placeholder != format!("__writer_{index}")
                || value.name != w.recipe.owner
            {
                return Err(invalid("invalid selection input"));
            }
            let ty = plan.schema().field(0).data_type();
            if value.first.as_ref().is_some_and(|s| s.data_type() != *ty) {
                return Err(invalid("selection input schema mismatch"));
            }
            if index == next && w.guarded {
                if *ty != DataType::Boolean {
                    return Err(invalid("selection guard must be boolean"));
                }
            } else {
                let slot = index - next - usize::from(w.guarded);
                let term = w
                    .recipe
                    .terms
                    .iter()
                    .find(|t| t.slots.contains(&slot))
                    .ok_or_else(|| invalid("unknown selection slot"))?;
                let ty = match (term.test, ty) {
                    (
                        ClauseTest::Array,
                        DataType::List(f) | DataType::LargeList(f) | DataType::FixedSizeList(f, _),
                    ) => f.data_type(),
                    (ClauseTest::Array, _) => return Err(invalid("expected array input")),
                    _ => ty,
                };
                let ty = if let DataType::Dictionary(_, inner) = ty {
                    inner.as_ref()
                } else {
                    ty
                };
                let text = |ty: &DataType| {
                    matches!(
                        ty,
                        DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View
                    )
                };
                if ty.is_nested()
                    || !(ty == &DataType::Null
                        || ty == &term.data_type
                        || (ty.is_numeric() && term.data_type.is_numeric())
                        || (text(ty) && text(&term.data_type)))
                {
                    return Err(invalid("selection operand type mismatch"));
                }
            }
            value.auxiliary = Some(Auxiliary::Writer);
        }
        next = end;
    }
    if next != values.len() {
        return Err(invalid("orphan selection input"));
    }
    Ok(())
}

impl ChartGraph {
    // Compare published contributions with the last accepted render. A failed or
    // superseded render must never become the baseline for a subsequent move.
    fn changed_writer(
        &self,
        next: &History,
        widget: Option<&avenger_chart::proto::WidgetHint>,
    ) -> Option<(preaggregate::Focus, Option<Cuts>)> {
        let held = self.held();
        let prior = &held.accepted;
        if prior.outputs.len() != self.writers.len() {
            return None;
        }
        let mut changed = self.writers.iter().filter(|writer| {
            let recipe = &writer.recipe;
            let contribution = |history: &History| {
                history
                    .effective
                    .get(&recipe.selection)
                    .into_iter()
                    .flatten()
                    .find(|c| recipe.owns(&recipe.selection, c))
                    .map(Clause::fingerprint)
            };
            contribution(next) != contribution(prior)
        });
        let writer = changed.next()?;
        let recipe = &writer.recipe;
        let column = &recipe.terms.first()?.field;
        if changed.next().is_some()
            || !recipe.partition.is_empty()
            || recipe.terms.iter().any(|t| t.field != *column)
        {
            return None;
        }
        let focus = self.plan_focus(&Focus {
            selection: recipe.selection.clone(),
            owner: recipe.owner.clone(),
            dimensions: vec![avenger_selection::FocusDimension {
                column: column.clone(),
                grid: None,
            }],
        })?;
        let cuts = widget.and_then(|hint| self.variable_cuts(writer, hint));
        Some((focus, cuts))
    }

    // A slider targeting a variable says nothing about which comparison
    // the writer makes. Use the recipe and decline ambiguous mappings.
    fn variable_cuts(&self, writer: &Writer, w: &avenger_chart::proto::WidgetHint) -> Option<Cuts> {
        if w.range_slider || w.variable.is_empty() || !w.selection.is_empty() || w.step <= 0. {
            return None;
        }
        let mut vars = self.variables.iter().filter(|v| v.name == w.variable);
        let variable = vars.next()?;
        if vars.next().is_some() {
            return None;
        }
        let [term] = writer.recipe.terms.as_slice() else {
            return None;
        };
        if term.slots.len() != 1 {
            return None;
        }
        let comparison = match term.test {
            ClauseTest::Lower { strict: false } => Comparison::AtLeast,
            ClauseTest::Lower { strict: true } => Comparison::Above,
            ClauseTest::Upper { strict: false } => Comparison::AtMost,
            ClauseTest::Upper { strict: true } => Comparison::Below,
            _ => return None,
        };
        let slot = writer.first_input + usize::from(writer.guarded);
        let param = id(&variable.placeholder);
        if !operand::direct_variable(self.values[slot].graph.as_ref()?, variable) {
            return None;
        }
        for other in &self.writers {
            if std::ptr::eq(other, writer) {
                continue;
            }
            for value in &self.values[other.first_input..other.end()] {
                let graph = value.graph.as_ref()?;
                if graph
                    .inner
                    .direct
                    .nodes
                    .iter()
                    .any(|n| n.reads.params.contains(&param))
                {
                    return None;
                }
            }
        }
        Cuts::new([w.low, w.high], w.step, comparison)
    }
}

impl ChartGraph {
    /// Attach ordered writers after assembling the graph's ordinary values and tables.
    pub fn with_writers(mut self, writers: Vec<ChartWriter>, first: FirstDraw) -> Result<Self> {
        if writers.is_empty() {
            return Ok(self);
        }
        self.name_params()?;
        let Source::Live {
            store,
            state,
            values: plans,
            ..
        } = &mut self.source
        else {
            return plan_err!("a baked graph already holds its writers");
        };
        let states = states(&self.selections);
        for w in writers {
            let writer = Writer {
                inputs: Arc::default(),
                last: Arc::default(),
                recipe: w.recipe,
                guarded: w.guarded,
                values_before: w.values_before,
                tables_before: w.tables_before,
                first_input: self.values.len(),
            };
            for plan in w.inputs {
                let index = self.values.len();
                let (graph, plan) = compiled(
                    &mut self.events,
                    store,
                    state,
                    &states,
                    Owner::Value(index),
                    plan,
                )?;
                self.values.push(Value {
                    name: writer.recipe.owner.clone(),
                    placeholder: format!("__writer_{index}"),
                    first: None,
                    graph: Some(graph),
                    schedule: None,
                    previous: None,
                    new_events: None,
                    auxiliary: None,
                });
                plans.push(plan);
            }
            self.writers.push(writer);
        }
        validate(
            &self.writers,
            &mut self.values,
            |i| plans.get(i),
            &self.tables,
            &self.selections,
        )?;
        for writer in &mut self.writers {
            writer.reset_inputs();
        }
        if !first.outputs.is_empty() {
            if first.outputs.len() != self.writers.len() || first.tables.len() != self.tables.len()
            {
                return plan_err!("incomplete first draw");
            }
            self.held().first = Some(first);
        }
        Ok(self)
    }

    pub fn has_writers(&self) -> bool {
        !self.writers.is_empty()
    }

    async fn operand(
        &self,
        writer: &Writer,
        slot: usize,
        params: &HashMap<String, ScalarAndMetadata>,
        selections: &BTreeMap<String, SelectionState>,
    ) -> Result<ScalarValue> {
        let prepared = writer.inputs[slot - writer.first_input]
            .get_or_init(|| Operand::prepare(self.values[slot].graph.as_ref()?, params));
        if let Some(operand) = prepared {
            if let Some(value) = operand.evaluate(params)? {
                return Ok(value);
            }
        }
        count_work!(graph_inputs);
        self.computed(slot, params, selections).await
    }

    pub(super) async fn evaluate_writer(
        &self,
        writer: &Writer,
        params: &HashMap<String, ScalarAndMetadata>,
        selections: &BTreeMap<String, SelectionState>,
    ) -> Result<Clause> {
        let mut index = writer.first_input;
        if writer.guarded {
            if self.operand(writer, index, params, selections).await?
                != ScalarValue::Boolean(Some(true))
            {
                return Ok(writer.recipe.clear());
            }
            index += 1;
        }
        let mut inputs = Vec::new();
        for slot in index..writer.end() {
            inputs.push(self.operand(writer, slot, params, selections).await?);
        }
        // The guard and any volatile operands still run. An unchanged sibling
        // can keep its typed bounds without rebuilding Arrow arrays.
        let mut last = (!writer.recipe.partition.is_empty()).then(|| writer.last.lock().unwrap());
        if let Some((old, clause)) = last.as_deref().and_then(Option::as_ref) {
            if *old == inputs {
                return Ok(clause.clone());
            }
        }
        let arrays = inputs
            .iter()
            .map(ScalarValue::to_array)
            .collect::<Result<Vec<_>>>()?;
        let clause = writer
            .recipe
            .evaluate(&arrays)
            .map_err(|e| exec_datafusion_err!("selection SET '{}': {e}", writer.recipe.owner))?;
        if let Some(ref mut cache) = last {
            **cache = Some((inputs, clause.clone()));
        }
        Ok(clause)
    }
}

type Clauses = BTreeMap<String, Vec<Clause>>;

#[derive(Clone, Default)]
pub(super) struct History {
    outputs: Vec<Option<u64>>,
    native: Clauses,
    effective: Clauses,
}

impl History {
    pub(super) fn differs(&self, other: &Self) -> bool {
        self.outputs != other.outputs
            || fingerprints(&self.effective) != fingerprints(&other.effective)
    }
}

/// The chart rows and the effective selection updates belong to the same pass.
/// A host that runs asynchronously can discard this result without publishing it.
pub struct ChartRun {
    pub batches: Vec<Vec<RecordBatch>>,
    generation: u64,
    graph: std::sync::Weak<Mutex<Held>>,
    history: History,
}

impl ChartRun {
    /// The same effective clauses that acceptance commits, including clears.
    pub fn selections(&self) -> &Clauses {
        &self.history.effective
    }

    /// Take the chart rows and their corresponding selection updates together.
    pub fn into_parts(self) -> (Vec<Vec<RecordBatch>>, Clauses) {
        (self.batches, self.history.effective)
    }
}

impl ChartGraph {
    /// Bind a paged query to the accepted pass without collecting its rows
    /// or running its producers again.
    pub fn bind_delivered(&self, plan: LogicalPlan) -> Result<LogicalPlan> {
        let held = self.held();
        let Some(inputs) = &held.delivered else {
            return plan_err!("no accepted writer inputs");
        };
        let states: Vec<_> = inputs
            .selections
            .iter()
            .map(|(name, state)| (name.as_str(), state))
            .collect();
        avenger_selection_datafusion::bind_selections(plan, &states)?
            .with_param_values(inputs.params.clone())
    }

    /// Include a restyle-only target even if no SQL query filters on it.
    pub fn written_selections(&self) -> impl Iterator<Item = &str> {
        self.writers.iter().map(|w| w.recipe.selection.as_str())
    }

    fn sql_owner(&self, name: &str, clause: &Clause) -> bool {
        self.writers
            .iter()
            .any(|w| w.recipe.reserves(name, &clause.owner))
    }

    /// A view reports a complete list. Compare it with what that view saw
    /// (including its own gestures since the last delivery). A missing SQL
    /// owner is never a clear, nor can one view erase another's pending write.
    pub fn gesture(
        &self,
        origin: u64,
        name: &str,
        written: Vec<Clause>,
        native: &mut Vec<Clause>,
    ) -> bool {
        if !self.written_selections().any(|n| n == name) {
            *native = written;
            return true;
        }
        let resolution = self
            .selections
            .iter()
            .find(|s| s.name == name)
            .expect("declared")
            .resolution;
        let mut held = self.held();
        let written: Vec<_> = written
            .into_iter()
            .filter(|c| !self.sql_owner(name, c))
            .collect();
        let previous = held
            .reported
            .insert((origin, name.to_owned()), written.clone());
        let before = previous
            .as_ref()
            .or_else(|| held.accepted.effective.get(name));
        let before = before.map(Vec::as_slice).unwrap_or_default();
        let mut next = SelectionState::new(resolution, native.clone());
        for old in before {
            if !self.sql_owner(name, old) && !written.iter().any(|c| c.same_writer(old)) {
                next.clauses.retain(|c| !c.same_writer(old));
            }
        }
        for clause in written {
            if !before
                .iter()
                .any(|old| old.fingerprint() == clause.fingerprint())
            {
                next.write(clause);
            }
        }
        let changed = !avenger_selection::same_clauses(native, &next.clauses);
        *native = next.clauses;
        changed
    }

    /// Commit a delivery and forget any native global winner displaced by
    /// SQL. A later gesture at exactly its old value is a new write.
    pub fn accept_into(&self, run: &ChartRun, native: &mut Clauses) -> bool {
        let mut held = self.held();
        if !self.commit(&mut held, run) {
            return false;
        }
        for (name, effective) in run.selections() {
            let active: Vec<_> = effective
                .iter()
                .filter(|c| !self.sql_owner(name, c))
                .cloned()
                .collect();
            native.insert(name.clone(), active.clone());
            held.accepted.native.insert(name.clone(), active);
        }
        true
    }

    /// Invalidate an in-flight result when a new host input arrives.
    pub fn invalidate(&self) -> u64 {
        let mut held = self.held();
        held.generation = held.generation.wrapping_add(1);
        held.generation
    }

    /// Commit only a current result of this session, including its writer history.
    pub fn accept(&self, run: &ChartRun) -> bool {
        self.commit(&mut self.held(), run)
    }

    fn commit(&self, held: &mut Held, run: &ChartRun) -> bool {
        if held.generation != run.generation || !run.graph.ptr_eq(&Arc::downgrade(&self.held)) {
            return false;
        }
        held.generation = held.generation.wrapping_add(1);
        held.reported.clear();
        held.accepted = run.history.clone();
        held.delivered = held.ticked.take().map(|t| t.inputs);
        if let (Some(inspection), Some(inputs)) = (&self.inspection, &held.delivered) {
            *inspection.last.lock().unwrap() = Some(inputs.params.clone());
        }
        true
    }

    pub(super) fn publish(
        &self,
        clauses: &Clauses,
        states: &mut BTreeMap<String, SelectionState>,
        outputs: Vec<Clause>,
        done: &mut Walked,
        first: bool,
    ) {
        let prior = if first {
            History::default()
        } else {
            self.held().accepted.clone()
        };
        let history = &mut done.history;
        for selection in &self.selections {
            let name = &selection.name;
            let owns = |c: &Clause| self.sql_owner(name, c);
            if !self.writers.iter().any(|w| w.recipe.selection == *name) {
                continue;
            }
            let native: Vec<_> = clauses
                .get(name)
                .into_iter()
                .flatten()
                .filter(|c| !owns(c))
                .cloned()
                .collect();
            let old = prior
                .effective
                .get(name)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let mut state = SelectionState::new(selection.resolution, old.to_vec());
            if prior
                .native
                .get(name)
                .is_none_or(|before| !avenger_selection::same_clauses(before, &native))
            {
                state.replace_native(&native, owns);
            }
            history.native.insert(name.clone(), native);
            states.insert(selection.placeholder.clone(), state);
        }
        for (i, (writer, output)) in self.writers.iter().zip(outputs).enumerate() {
            let hash = output.fingerprint();
            if prior.outputs.get(i) != Some(&Some(hash)) {
                let id = &self
                    .selections
                    .iter()
                    .find(|s| s.name == writer.recipe.selection)
                    .expect("validated selection")
                    .placeholder;
                states.get_mut(id).expect("declared").write(output);
            }
            history.outputs.push(Some(hash));
        }
        for selection in &self.selections {
            if history.native.contains_key(&selection.name) {
                history.effective.insert(
                    selection.name.clone(),
                    states[&selection.placeholder].clauses.clone(),
                );
            }
        }
        done.changed |= history.differs(&prior);
    }

    /// Warm only the chart plans. A cold graph has no snapshot to warm.
    /// This never advances a schedule, runs a producer or consumes a pending delivery.
    pub async fn warm_focus(&self, focus: &Focus) -> Result<()> {
        let _pass = self.serial.lock().await;
        let snapshot = {
            let held = self.held();
            held.ticked
                .as_ref()
                .map(|tick| &tick.inputs)
                .or(held.delivered.as_ref())
                .cloned()
        };
        if let Some(inputs) = snapshot {
            self.render(inputs, Some(focus), None).await?;
        }
        Ok(())
    }

    // A live chart declares external ids once, without embedding the changing
    // clauses. The caller can update styles without replacing the chart bytes.
    pub(super) fn declare_writers(&self, batches: &mut [Vec<RecordBatch>]) -> Result<()> {
        use avenger_chart::{
            proto as chart,
            results::{is_chart_field, with_external_writers},
        };
        let mut declarations = Vec::new();
        for selection in &self.selections {
            let owners = self
                .writers
                .iter()
                .filter(|w| w.recipe.selection == selection.name)
                .map(|w| &w.recipe.owner)
                .collect::<BTreeSet<_>>();
            if owners.is_empty() {
                continue;
            }
            let resolution = match selection.resolution {
                Resolution::Intersect => chart::SelectionResolution::Intersect,
                Resolution::Global => chart::SelectionResolution::Global,
                Resolution::Union => chart::SelectionResolution::Union,
            };
            declarations
                .push(chart::Selection::new(&selection.name, resolution).external_owners(owners));
        }
        for batch in batches.iter_mut().flatten() {
            let schema = batch.schema();
            if !schema.fields().iter().any(|f| is_chart_field(f)) {
                continue;
            }
            let mut columns = batch.columns().to_vec();
            for (field, col) in schema.fields().iter().zip(&mut columns) {
                if !is_chart_field(field) {
                    continue;
                }
                let result = with_external_writers(col.as_ref(), &declarations)
                    .map_err(|e| exec_datafusion_err!("{e}"))?;
                *col = Arc::new(result);
            }
            *batch = RecordBatch::try_new(schema, columns)?;
        }
        Ok(())
    }

    /// Evaluate a pass without accepting it. A new generation supersedes
    /// earlier candidates, even when no chart rows change.
    pub async fn run_candidate(
        &self,
        clauses: &Clauses,
        variables: &BTreeMap<String, ScalarValue>,
        focus: Option<&Focus>,
    ) -> Result<ChartRun> {
        self.candidate_with_widget(clauses, variables, focus, None)
            .await
    }

    /// Like run_candidate, with the widget responsible for this change if known.
    pub async fn candidate_with_widget(
        &self,
        clauses: &Clauses,
        variables: &BTreeMap<String, ScalarValue>,
        focus: Option<&Focus>,
        widget: Option<&avenger_chart::proto::WidgetHint>,
    ) -> Result<ChartRun> {
        let generation = self.invalidate();
        let _pass = self.serial.lock().await;
        self.start(clauses, variables, None).await?;
        let (inputs, history) = self.inputs(clauses, variables).await?;
        let automatic = self.widget_focus(widget).or_else(|| {
            // A keyboard widget can move under a resting pointer. With
            // no widget, preserve a native brush and its dependent SETs.
            if focus.is_some() && widget.is_none() {
                return None;
            }
            self.changed_writer(&history, widget)
        });
        let mut batches = self.render(inputs, focus, automatic).await?;
        if self.has_writers() {
            self.declare_writers(&mut batches)?;
        }
        Ok(ChartRun {
            batches,
            history,
            generation,
            graph: Arc::downgrade(&self.held),
        })
    }
}

/// Accepted contributions across a native file reload. No graph or table
/// providers are retained. Changed recipes run as new writers.
#[derive(Clone, Default)]
pub struct WriterSnapshot {
    definitions: Vec<u64>,
    history: History,
}

impl ChartGraph {
    fn definition(&self, w: &Writer) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hash = DefaultHasher::new();
        w.recipe.hash(&mut hash);
        w.guarded.hash(&mut hash);
        if let Some(s) = self
            .selections
            .iter()
            .find(|s| s.name == w.recipe.selection)
        {
            (s.resolution as u8).hash(&mut hash);
        }
        for input in &self.values[w.first_input..w.end()] {
            if let Some(graph) = &input.graph {
                graph.inner.plans.hash(&mut hash);
            }
        }
        hash.finish()
    }

    pub fn writer_snapshot(&self) -> WriterSnapshot {
        WriterSnapshot {
            definitions: self.writers.iter().map(|w| self.definition(w)).collect(),
            history: self.held().accepted.clone(),
        }
    }

    pub fn restore_writers(&self, previous: &WriterSnapshot) {
        if previous.definitions.is_empty() || !self.has_writers() {
            return;
        }
        let mut history = previous.history.clone();
        history.outputs = self
            .writers
            .iter()
            .map(|w| {
                let definition = self.definition(w);
                let i = previous
                    .definitions
                    .iter()
                    .position(|old| *old == definition)?;
                previous.history.outputs.get(i).copied().flatten()
            })
            .collect();
        for (name, clauses) in &mut history.effective {
            clauses.retain(|c| {
                history
                    .native
                    .get(name)
                    .is_some_and(|old| old.iter().any(|n| n.fingerprint() == c.fingerprint()))
                    || self
                        .writers
                        .iter()
                        .zip(&history.outputs)
                        .any(|(w, kept)| kept.is_some() && w.recipe.owns(name, c))
            });
        }
        self.held().accepted = history;
    }
}
