//! A contiguous suffix of numbered input, shared by the readers of one source.
//! Positions are absolute. Only offsets within an Arrow batch are machine sized.
use datafusion::{
    arrow::array::{Array, FixedSizeBinaryArray, RecordBatch},
    common::{Result, exec_err},
};
use std::collections::VecDeque;

struct Chunk {
    first: i64,
    end: i64,
    bytes: usize,
    rows: RecordBatch,
    origins: FixedSizeBinaryArray,
}

/// Capacity charged to an unread source, independent of any historical table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Retention {
    pub bytes: usize,
    pub limit: usize,
    pub batches: usize,
    pub through: i64,
    pub end: i64,
}

pub(crate) struct Unread {
    chunks: VecDeque<Chunk>,
    usage: Retention,
    reader: String,
}

impl Unread {
    pub fn new(position: i64, limit: usize) -> Self {
        Self {
            chunks: VecDeque::new(),
            usage: Retention {
                bytes: 0,
                limit,
                batches: 0,
                through: position,
                end: position,
            },
            reader: "initial delivery".into(),
        }
    }

    pub fn usage(&self) -> Retention {
        self.usage
    }

    pub fn append(&mut self, rows: &RecordBatch, origins: &FixedSizeBinaryArray) -> Result<()> {
        if rows.num_rows() == 0 {
            return Ok(());
        }
        if origins.len() != rows.num_rows() || origins.null_count() != 0 {
            return exec_err!(
                "stream provenance length ({}) must match row count ({}) with no nulls",
                origins.len(),
                rows.num_rows()
            );
        }
        // Charge the whole backing allocation even for a slice. Shared buffers
        // can be charged more than once, never less than their retained size.
        let bytes = rows.get_array_memory_size() + origins.get_array_memory_size();
        let Some(total) = self
            .usage
            .bytes
            .checked_add(bytes)
            .filter(|&n| n <= self.usage.limit)
        else {
            return exec_err!(
                "avenger.events unread limit of {} bytes exceeded ({} retained, {} incoming, held by {} after seq {})",
                self.usage.limit,
                self.usage.bytes,
                bytes,
                self.reader,
                self.usage.through
            );
        };
        let first = self.usage.end;
        let Some(end) = i64::try_from(rows.num_rows())
            .ok()
            .and_then(|n| first.checked_add(n))
        else {
            return exec_err!("event sequence exhausted");
        };
        self.chunks.push_back(Chunk {
            first,
            end,
            rows: rows.clone(),
            origins: origins.clone(),
            bytes,
        });
        self.usage.end = end;
        self.usage.bytes = total;
        self.usage.batches += 1;
        Ok(())
    }

    pub fn interval(&self, after: i64, end: i64) -> Result<Vec<RecordBatch>> {
        if after < self.usage.through || end > self.usage.end || after > end {
            return exec_err!(
                "unavailable avenger.events interval ({after}, {end}], retained ({}, {}]",
                self.usage.through,
                self.usage.end
            );
        }
        if after == end {
            return Ok(vec![]);
        }
        let start = self.chunks.partition_point(|c| c.end <= after);
        Ok(self
            .chunks
            .range(start..)
            .take_while(|c| c.first < end)
            .map(|c| {
                let from = after.max(c.first) - c.first;
                let to = end.min(c.end) - c.first;
                // Both offsets are bounded by the original batch's num_rows().
                c.rows.slice(from as usize, (to - from) as usize)
            })
            .collect())
    }

    pub fn interval_with_origins(
        &self,
        after: i64,
        end: i64,
    ) -> Result<Vec<(RecordBatch, FixedSizeBinaryArray)>> {
        if after < self.usage.through || end > self.usage.end || after > end {
            return exec_err!(
                "unavailable avenger.events interval ({after}, {end}], retained ({}, {}]",
                self.usage.through,
                self.usage.end
            );
        }
        if after == end {
            return Ok(vec![]);
        }
        let start = self.chunks.partition_point(|c| c.end <= after);
        Ok(self
            .chunks
            .range(start..)
            .take_while(|c| c.first < end)
            .map(|c| {
                let from = (after.max(c.first) - c.first) as usize;
                let len = (end.min(c.end) - after.max(c.first)) as usize;
                (c.rows.slice(from, len), c.origins.slice(from, len))
            })
            .collect())
    }

    pub fn release(&mut self, through: i64, reader: &str) {
        debug_assert!((self.usage.through..=self.usage.end).contains(&through));
        self.usage.through = through;
        self.reader.clear();
        self.reader.push_str(reader);
        while self.chunks.front().is_some_and(|c| c.end <= through) {
            self.usage.bytes -= self.chunks.pop_front().unwrap().bytes;
            self.usage.batches -= 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provenance::{Provenance, origin_array};
    use datafusion::arrow::array::{ArrayRef, Int64Array};
    use std::sync::Arc;

    fn batch() -> RecordBatch {
        let column: ArrayRef = Arc::new(Int64Array::from_iter_values(0..8));
        RecordBatch::try_from_iter([("v", column)]).unwrap()
    }

    fn origins(tick: i64, len: usize) -> FixedSizeBinaryArray {
        origin_array((0..len as i64).map(|p| Provenance::new(tick, p + 1)))
    }

    #[test]
    fn positions_survive_compaction_and_partial_slices() {
        let base = i64::from(u32::MAX) + 100;
        let mut q = Unread::new(base, 1 << 20);
        let rows = batch();
        for t in 1..=3 {
            q.append(&rows, &origins(t, 8)).unwrap();
        }
        let expected = q.interval(base + 6, base + 18).unwrap();
        assert_eq!(
            expected
                .iter()
                .map(RecordBatch::num_rows)
                .collect::<Vec<_>>(),
            [2, 8, 2]
        );
        let with_origins = q.interval_with_origins(base + 6, base + 18).unwrap();
        assert_eq!(with_origins.len(), 3);
        assert_eq!(
            Provenance::decode(with_origins[0].1.value(0)),
            Provenance::new(1, 7)
        );
        assert_eq!(
            Provenance::decode(with_origins[2].1.value(1)),
            Provenance::new(3, 2)
        );
        q.release(base + 6, "slow");
        assert_eq!(expected, q.interval(base + 6, base + 18).unwrap());
        assert!(q.interval(base + 5, base + 8).is_err());
        q.release(base + 24, "fast");
        assert_eq!(q.usage().bytes, 0);
        q.append(&rows, &origins(4, 8)).unwrap();
        assert_eq!(q.interval(base + 24, base + 32).unwrap(), [rows]);
    }

    #[test]
    fn a_full_queue_does_not_lose_a_promised_row() {
        let rows = batch().slice(0, 1);
        let org = origins(1, 1);
        let mut q = Unread::new(
            0,
            rows.get_array_memory_size() + org.get_array_memory_size(),
        );
        q.append(&rows, &org).unwrap();
        q.release(0, "slow timer");
        let error = q.append(&rows, &org).unwrap_err();
        assert!(error.to_string().contains("slow timer"));
        assert_eq!(q.interval(0, 1).unwrap(), [rows]);
        assert_eq!(q.usage().end, 1);
        let mut q = Unread::new(i64::MAX, 1 << 20);
        assert!(q.append(&batch(), &origins(1, 8)).is_err());
    }
}
