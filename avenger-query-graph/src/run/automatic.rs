//! Admission for summaries inferred from a render. Explicit native focus is
//! independent: a pointer can warm a grid before its first gesture.
use super::*;
use avenger_selection::Resolution;
use avenger_selection_datafusion::buckets::Cuts;
use datafusion::{
    arrow::{
        array::{new_null_array, ArrayRef, UInt64Array},
        datatypes::DataType,
        row::{RowConverter, SortField},
    },
    common::tree_node::{Transformed, TreeNode},
};

const SAMPLE: usize = 16_384;
const MIN_ROWS: usize = SAMPLE * 2;

// Remember rejected builds too. A move cannot pay for a second build if
// the first one failed to fit or the store evicted it between moves.
pub(crate) struct Trial {
    focus: Focus,
    cuts: Option<Cuts>,
    keys: Vec<NodeKey>,
    stage: Stage,
    epoch: u64,
}
#[derive(Clone, Copy)]
enum Stage {
    Seen,
    Declined,
    Built,
}

impl QueryGraph {
    pub(crate) async fn run_automatic(
        &self,
        inputs: &Inputs,
        focus: Focus,
        rail: Option<&Cuts>,
    ) -> Result<Run> {
        // Check TTLs once, before using versions to admit a cached summary.
        check_sources(&self.inner).await?;
        // Prefer observed values. Try a fixed rail when they do not compress.
        for cuts in std::iter::once(None).chain(rail.map(Some)) {
            let Some((keys, nodes)) = self.admit(inputs, &focus, cuts).await else {
                continue;
            };
            let result = run_variant(self, inputs, Some(nodes)).await;
            let success = result.as_ref().is_ok_and(|run| {
                run.nodes
                    .iter()
                    .zip(&run.outcomes)
                    .filter(|(node, _)| node.cells)
                    .all(|(_, outcome)| {
                        matches!(outcome, Outcome::Computed { .. } | Outcome::Hit(_))
                    })
            });
            if let Some(entry) = lock(&self.inner.trials)
                .iter_mut()
                .find(|t| t.focus == focus && t.cuts.as_ref() == cuts && t.keys == keys)
            {
                entry.stage = if success {
                    Stage::Built
                } else {
                    Stage::Declined
                };
            }
            if result.is_ok() {
                return result;
            }
            // A projection may fail on a value the moving filter would have
            // discarded. Retry only the readers, with the same producer inputs.
            break;
        }
        run_variant(self, inputs, None).await
    }

    async fn admit(
        &self,
        inputs: &Inputs,
        focus: &Focus,
        cuts: Option<&Cuts>,
    ) -> Option<(Vec<NodeKey>, Arc<Nodes>)> {
        let state = selection_state(inputs, &focus.parameter).ok()?;
        if state.resolution != Resolution::Intersect
            || !focus.serves(state)
            || cuts.is_some_and(|c| !c.serves(&focus.owner, state))
        {
            return None;
        }
        let inner = &self.inner;
        // Avoid compiling a declined variant again as the user alternates
        // between more controls than the variant cache holds.
        let epoch = inner.store.changes();
        if lock(&inner.trials).iter().any(|t| {
            t.focus == *focus
                && t.cuts.as_ref() == cuts
                && t.epoch == epoch
                && matches!(t.stage, Stage::Declined)
        }) {
            return None;
        }
        let nodes = self.variant(focus, cuts).ok()?;
        let cells: Vec<_> = nodes.nodes.iter().filter(|n| n.cells).collect();
        if cells.is_empty()
            || cells.iter().any(|n| {
                !n.kept
                    || n.reads
                        .selections
                        .get(&focus.parameter)
                        .is_some_and(|owners| owners.reads(&focus.owner))
            })
        {
            return None;
        }
        let versions = versions(inner);
        let keys = cells
            .iter()
            .map(|n| node_key(inner, n, inputs, &versions))
            .collect::<Result<Vec<_>>>()
            .ok()?;
        // Wait for a second move over the same stationary inputs. This also
        // declines a slider that changes the source table on every update.
        let stage = {
            let mut trials = lock(&inner.trials);
            let previous = trials
                .iter()
                .position(|t| t.focus == *focus && t.cuts.as_ref() == cuts)
                .map(|i| trials.remove(i));
            let previous = previous
                .filter(|t| t.keys == keys && t.epoch == epoch)
                .map(|t| t.stage);
            if trials.len() == 16 {
                trials.remove(0);
            }
            trials.push(Trial {
                epoch,
                focus: focus.clone(),
                cuts: cuts.cloned(),
                keys: keys.clone(),
                stage: if previous.is_none() {
                    Stage::Seen
                } else {
                    Stage::Declined
                },
            });
            previous?
        };
        match stage {
            Stage::Declined => None,
            Stage::Built => {
                let mut store = inner.store.state();
                keys.iter()
                    .all(|k| store.hit(k, &BTreeSet::new()).is_some())
                    .then_some((keys, nodes))
            }
            Stage::Seen => {
                let config = inner.store.config();
                let mut remaining = config.budget.min(256 << 20);
                for cell in cells {
                    let size = estimate(inner, &nodes, cell, inputs, &versions).await?;
                    remaining = remaining.checked_sub(size)?;
                }
                Some((keys, nodes))
            }
        }
    }
}

// Restrict the automatic path to a single in-memory scan below a non-expanding
// pipeline. Trace group expressions through the projections to sample the
// occupied (group, key) pairs, including fixed bins. Ignore filters, since a
// moving filter's current result is not a bound on the next result.
async fn estimate(
    inner: &GraphInner,
    nodes: &Nodes,
    cell: &QueryNode,
    inputs: &Inputs,
    versions: &HashMap<usize, u64>,
) -> Option<usize> {
    let LogicalPlan::Aggregate(agg) = &cell.plan else {
        return None;
    };
    let mut groups = agg.group_expr.clone();
    let mut plan = agg.input.as_ref();
    let scan = loop {
        match plan {
            LogicalPlan::Projection(p) => {
                for expr in &mut groups {
                    *expr = expr
                        .clone()
                        .transform_up(|e| {
                            if let Expr::Column(c) = &e {
                                let i = p.schema.index_of_column(c)?;
                                return Ok(Transformed::yes(p.expr[i].clone().unalias()));
                            }
                            Ok(Transformed::no(e))
                        })
                        .ok()?
                        .data;
                }
                plan = &p.input;
            }
            LogicalPlan::SubqueryAlias(a) => {
                for expr in &mut groups {
                    *expr = expr
                        .clone()
                        .transform_up(|e| {
                            if let Expr::Column(c) = &e {
                                let i = a.schema.index_of_column(c)?;
                                return Ok(Transformed::yes(Expr::Column(
                                    a.input.schema().field(i).name().clone().into(),
                                )));
                            }
                            Ok(Transformed::no(e))
                        })
                        .ok()?
                        .data;
                }
                plan = &a.input;
            }
            LogicalPlan::Filter(f) => plan = &f.input,
            LogicalPlan::TableScan(scan) if scan.projection.is_none() => break scan,
            _ => return None,
        }
    };
    let schema = plan.schema();
    let mut columns: BTreeSet<usize> = BTreeSet::new();
    for expr in &groups {
        for col in expr.column_refs() {
            columns.insert(schema.index_of_column(col).ok()?);
        }
    }
    let mut batches;
    let indices;
    if let Some(cut) = scan.source.as_ref().downcast_ref::<CutSource>() {
        let parent = &nodes.nodes[*cell.inputs.get(cut.input)?];
        let key = node_key(inner, parent, inputs, versions).ok()?;
        let kept = inner.store.state().hit(&key, &columns)?;
        indices = kept.columns.clone();
        batches = kept.batches.clone();
    } else {
        let provider = source_as_provider(&scan.source).ok()?;
        let any: &dyn Any = provider.as_ref();
        if let Some(table) = any.downcast_ref::<crate::cut::KeptTable>() {
            indices = table.kept.columns.clone();
            batches = table.kept.batches.clone();
        } else {
            let table = memory(&provider)?;
            indices = (0..schema.fields().len()).collect();
            batches = Vec::new();
            for part in &table.batches {
                batches.extend(part.read().await.iter().cloned());
            }
        }
    }
    let rows: usize = batches.iter().map(RecordBatch::num_rows).sum();
    if rows < MIN_ROWS {
        return None;
    }
    // Budget for hash entries, parallel local and final groups and the
    // state payload. Never use a sample as the upper bound on group count.
    let mut width = 0usize;
    for (i, field) in cell.plan.schema().fields().iter().enumerate() {
        let bytes = match field.data_type() {
            // A plain string key cannot retain more payload than the input.
            // Decline computed strings, dictionaries and variable-width states.
            DataType::Utf8 | DataType::LargeUtf8 => {
                let Expr::Column(column) = groups.get(i)?.clone().unalias() else {
                    return None;
                };
                let index = schema.index_of_column(&column).ok()?;
                let pos = indices.iter().position(|&j| j == index)?;
                let bytes = batches.iter().try_fold(0usize, |n, b| {
                    let a = b.column(pos);
                    if a.data_type() != field.data_type() {
                        return None;
                    }
                    n.checked_add(a.get_buffer_memory_size())
                })?;
                bytes.div_ceil(rows) + 16
            }
            ty => fixed_width(ty)?,
        };
        width = width.checked_add(bytes)?;
    }
    let bound = rows.checked_mul(96usize.checked_add(2usize.checked_mul(width)?)?)?;
    if bound > inner.store.config().budget.min(256 << 20) {
        return None;
    }
    let exprs = groups
        .into_iter()
        .map(|e| inner.state.create_physical_expr(e, schema))
        .collect::<Result<Vec<_>>>()
        .ok()?;
    let fields = exprs
        .iter()
        .map(|e| e.data_type(schema.as_arrow()).map(SortField::new))
        .collect::<Result<Vec<_>>>()
        .ok()?;
    let converter = RowConverter::new(fields).ok()?;
    let mut seen = std::collections::HashSet::new();
    let sample_schema = Arc::new(datafusion::arrow::datatypes::Schema::new(
        schema
            .fields()
            .iter()
            .map(|f| f.as_ref().clone().with_nullable(true))
            .collect::<Vec<_>>(),
    ));
    // Spread the sample over the source. A sorted prefix may contain
    // only repeated values even when the rest are distinct.
    let mut offset = 0;
    let mut next = 0;
    for batch in batches {
        let end = offset + batch.num_rows();
        let mut positions = Vec::new();
        while next < SAMPLE {
            let pos = ((next as u64 * rows as u64) / SAMPLE as u64) as usize;
            if pos >= end {
                break;
            }
            positions.push((pos - offset) as u64);
            next += 1;
        }
        offset = end;
        let n = positions.len();
        if n == 0 {
            continue;
        }
        let take = UInt64Array::from(positions);
        let arrays = schema
            .fields()
            .iter()
            .enumerate()
            .map(|(i, f)| {
                if !columns.contains(&i) {
                    return Some(new_null_array(f.data_type(), n));
                }
                let source = batch.column(indices.iter().position(|&j| j == i)?);
                let a = datafusion::arrow::compute::take(source, &take, None).ok()?;
                datafusion::arrow::compute::cast(&a, f.data_type()).ok()
            })
            .collect::<Option<Vec<ArrayRef>>>()?;
        let sample = RecordBatch::try_new(sample_schema.clone(), arrays).ok()?;
        let keys = exprs
            .iter()
            .map(|e| e.evaluate(&sample)?.into_array(n))
            .collect::<Result<Vec<_>>>()
            .ok()?;
        let encoded = converter.convert_columns(&keys).ok()?;
        seen.extend(encoded.iter().map(|row| row.owned()));
    }
    let estimated = seen.len().checked_mul(rows)? / SAMPLE;
    (estimated < rows * 2 / 3 && estimated * (width + 16) < inner.store.config().max_result)
        .then_some(bound)
}

fn fixed_width(t: &DataType) -> Option<usize> {
    match t {
        DataType::Struct(fields) => fields
            .iter()
            .try_fold(1usize, |n, f| Some(n + fixed_width(f.data_type())?)),
        DataType::Boolean => Some(2),
        _ => t.primitive_width().map(|w| w + 1),
    }
}

#[cfg(test)]
mod tests;
