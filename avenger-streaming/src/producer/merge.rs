//! Every input is already in provenance order `(tick_id, pos)`. Break ties by the argument
//! index, including when one input settles several matches on a single row.
use super::{Program, Rows};
use crate::provenance::origin_array_from_bytes;
use datafusion::{
    arrow::{
        array::{Array, FixedSizeBinaryArray, Int64Array, RecordBatch},
        compute::interleave,
        datatypes::SchemaRef,
    },
    common::{Result, exec_datafusion_err, plan_err},
    logical_expr::LogicalPlan,
};
use std::{
    cmp::Reverse,
    collections::BinaryHeap,
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
};

pub(super) struct Merge {
    align: Vec<Program>,
    schema: SchemaRef,
    next: AtomicI64,
}
impl Merge {
    pub(super) fn next_seq(&self) -> i64 {
        self.next.load(Ordering::Relaxed)
    }
    pub(super) fn set_next_seq(&self, n: i64) {
        self.next.store(n, Ordering::Relaxed)
    }
    pub fn new(plan: &LogicalPlan, align: &[LogicalPlan]) -> Result<Self> {
        let mut scan = plan;
        while let [input] = scan.inputs().as_slice() {
            scan = input;
        }
        if !matches!(scan, LogicalPlan::TableScan(_)) {
            return plan_err!("STREAM_MERGE expects one input schema");
        }
        let Some((seq, payload)) = scan.schema().fields().split_first() else {
            return plan_err!("STREAM_MERGE needs a seq column");
        };
        if seq.data_type() != &datafusion::arrow::datatypes::DataType::Int64
            || align.iter().any(|p| {
                !p.schema()
                    .fields()
                    .iter()
                    .map(|field| field.data_type())
                    .eq(payload.iter().map(|field| field.data_type()))
            })
        {
            return plan_err!("STREAM_MERGE projections must agree with the merged schema");
        }
        Ok(Self {
            align: align.iter().map(Program::compile).collect::<Result<_>>()?,
            schema: Arc::new(scan.schema().as_arrow().clone()),
            next: AtomicI64::new(1),
        })
    }

    pub fn apply(&self, inputs: impl Iterator<Item = Option<Rows>>) -> Result<Option<Rows>> {
        let mut rows = vec![];
        for (program, input) in self.align.iter().zip(inputs) {
            if let Some(batch) = input
                && let Some(projected) = program.apply(batch)?
            {
                rows.push(projected);
            }
        }
        if rows.is_empty() {
            return Ok(None);
        }
        let count = rows.iter().map(|r| r.origins.len()).sum::<usize>();
        let first = self.next.load(Ordering::Relaxed);
        let end = first
            .checked_add(count as i64)
            .ok_or_else(|| exec_datafusion_err!("STREAM_MERGE sequence exhausted"))?;
        let seq = Int64Array::from_iter_values(first..end);
        // With one active input only the public sequence changes.
        if let [row] = rows.as_slice() {
            let mut columns = vec![Arc::new(seq) as datafusion::arrow::array::ArrayRef];
            columns.extend_from_slice(row.batch.columns());
            let batch = RecordBatch::try_new(self.schema.clone(), columns)?;
            self.next.store(end, Ordering::Relaxed);
            return Ok(Some(Rows {
                batch,
                origins: row.origins.clone(),
            }));
        }
        let order = positions(&rows.iter().map(|r| &r.origins).collect::<Vec<_>>());
        let origins = origin_array_from_bytes(order.iter().map(|&(source, row)| {
            let bytes: [u8; 16] = rows[source]
                .origins
                .value(row)
                .try_into()
                .expect("16-byte provenance");
            bytes
        }));
        let mut columns = vec![Arc::new(seq) as datafusion::arrow::array::ArrayRef];
        for i in 0..self.schema.fields().len() - 1 {
            let arrays = rows
                .iter()
                .map(|r| r.batch.column(i).as_ref())
                .collect::<Vec<_>>();
            columns.push(interleave(&arrays, &order)?);
        }
        let batch = RecordBatch::try_new(self.schema.clone(), columns)?;
        self.next.store(end, Ordering::Relaxed);
        Ok(Some(Rows { batch, origins }))
    }
}

fn positions<'a>(inputs: &[&'a FixedSizeBinaryArray]) -> Vec<(usize, usize)> {
    let mut pending: BinaryHeap<Reverse<(&'a [u8], usize, usize)>> = BinaryHeap::new();
    let mut order = vec![];
    for (i, rows) in inputs.iter().enumerate() {
        if !rows.is_empty() {
            pending.push(Reverse((rows.value(0), i, 0)))
        }
    }
    while let Some(Reverse((_, i, j))) = pending.pop() {
        order.push((i, j));
        if j + 1 < inputs[i].len() {
            pending.push(Reverse((inputs[i].value(j + 1), i, j + 1)))
        }
    }
    order
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provenance::{Provenance, origin_array};

    #[test]
    fn ties_and_silent_sources() {
        for mask in 0u32..4096 {
            let inputs = (0..3)
                .map(|source| {
                    origin_array(
                        (0..4)
                            .filter(|i| mask & (1 << (i + 4 * source)) != 0)
                            .map(|i| Provenance::new(1, i64::from(i / 2))),
                    )
                })
                .collect::<Vec<_>>();
            let mut expected = vec![];
            for (i, rows) in inputs.iter().enumerate() {
                for j in 0..rows.len() {
                    expected.push((i, j))
                }
            }
            expected.sort_by_key(|(i, j)| inputs[*i].value(*j));
            assert_eq!(positions(&inputs.iter().collect::<Vec<_>>()), expected);
        }
    }

    #[test]
    fn orders_by_composite_tick_id_and_pos() {
        let a = origin_array([
            Provenance::new(1, 10),
            Provenance::new(2, 0),
            Provenance::new(2, i64::MAX),
        ]);
        let b = origin_array([
            Provenance::new(1, 5),
            Provenance::new(1, 10),
            Provenance::new(2, 1),
        ]);
        assert_eq!(
            positions(&[&a, &b]),
            vec![(1, 0), (0, 0), (1, 1), (0, 1), (1, 2), (0, 2)]
        );
    }
}
