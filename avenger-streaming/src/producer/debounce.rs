//! Lodash-style debounce state machine for derived event streams, with optional
//! per-partition isolation (`NULL` key bypass) and per-partition `flush` predicate.
use std::{collections::HashSet, time::Duration};

use datafusion::{
    arrow::{
        array::{Array, AsArray},
        compute::{concat, concat_batches},
        datatypes::DataType,
        row::RowConverter,
    },
    common::{Result, plan_err},
    logical_expr::LogicalPlan,
};

use super::{
    Program, StreamBatch,
    partitions::{PartitionTable, partition_key_converter},
};
use crate::declaration::Debounce;

#[derive(Default)]
struct DebounceSlot {
    pending: Option<StreamBatch>,
    last_call: Option<Duration>,
    last_invoke: Option<Duration>,
    deadline: Option<Duration>,
    seq_order: u64,
    emitted_this_tick: bool,
    pending_zero: Option<StreamBatch>,
}

impl DebounceSlot {
    fn is_idle(&self) -> bool {
        self.deadline.is_none() && self.pending.is_none() && self.pending_zero.is_none()
    }

    fn reset(&mut self) {
        self.pending = None;
        self.last_call = None;
        self.last_invoke = None;
        self.deadline = None;
        self.seq_order = 0;
        self.emitted_this_tick = false;
        self.pending_zero = None;
    }

    fn clear_timer(&mut self) {
        self.pending = None;
        self.deadline = None;
    }
}

enum State {
    Single(DebounceSlot),
    Partitioned {
        program: Program,
        converter: RowConverter,
        table: PartitionTable<DebounceSlot>,
    },
}

pub(super) struct Debouncer {
    wait: Duration,
    max_wait: Option<Duration>,
    leading: bool,
    trailing: bool,
    flush_program: Option<Program>,
    state: State,
    next_order: u64,
    last_now: Duration,
}

fn validate_single_column(
    plan: &LogicalPlan,
    label: &str,
) -> Result<datafusion::arrow::datatypes::FieldRef> {
    let fields = plan.schema().fields();
    if fields.len() != 1 {
        return plan_err!("STREAM_DEBOUNCE {label} must produce exactly one column");
    }
    Ok(fields[0].clone())
}

fn concat_stream_batches(rows: Vec<StreamBatch>) -> Result<Option<StreamBatch>> {
    if rows.is_empty() {
        return Ok(None);
    }
    if rows.len() == 1 {
        return Ok(Some(rows.into_iter().next().expect("len == 1")));
    }
    let schema = rows[0].batch.schema();
    let batch = concat_batches(&schema, rows.iter().map(|r| &r.batch))?;
    let origin_refs: Vec<&dyn Array> = rows.iter().map(|r| &r.origins as &dyn Array).collect();
    let origins = concat(&origin_refs)?.as_fixed_size_binary().clone();
    Ok(Some(StreamBatch { batch, origins }))
}

impl Debouncer {
    pub(super) fn new(spec: &Debounce) -> Result<Self> {
        if !spec.leading && !spec.trailing {
            return plan_err!(
                "STREAM_DEBOUNCE requires at least one of leading or trailing to be TRUE"
            );
        }
        if let Some(mw) = spec.max_wait_ms
            && mw < spec.wait_ms
        {
            return plan_err!("STREAM_DEBOUNCE max_wait must be greater than or equal to wait");
        }
        let state = match &spec.partition {
            None => State::Single(DebounceSlot::default()),
            Some(plan) => {
                let field = validate_single_column(plan, "partition")?;
                let key_schema =
                    datafusion::arrow::datatypes::Schema::new(vec![field.as_ref().clone()]);
                let converter = partition_key_converter(&key_schema)?;
                let program = Program::compile_projections(plan, "STREAM_DEBOUNCE partition")?;
                let table = PartitionTable::new(spec.max_partitions)?;
                State::Partitioned {
                    program,
                    converter,
                    table,
                }
            }
        };
        let flush_program = match &spec.flush {
            None => None,
            Some(plan) => {
                let field = validate_single_column(plan, "flush")?;
                if !matches!(field.data_type(), DataType::Boolean | DataType::Null) {
                    return plan_err!(
                        "STREAM_DEBOUNCE flush must return BOOL, found {}",
                        field.data_type()
                    );
                }
                Some(Program::compile_projections(plan, "STREAM_DEBOUNCE flush")?)
            }
        };
        Ok(Self {
            wait: Duration::from_millis(spec.wait_ms),
            max_wait: spec.max_wait_ms.map(Duration::from_millis),
            leading: spec.leading,
            trailing: spec.trailing,
            flush_program,
            state,
            next_order: 0,
            last_now: Duration::ZERO,
        })
    }

    pub(super) fn next_deadline(&self) -> Option<Duration> {
        match &self.state {
            State::Single(slot) => slot.deadline,
            State::Partitioned { table, .. } => table.iter().filter_map(|slot| slot.deadline).min(),
        }
    }

    fn flush_due(
        &mut self,
        now: Duration,
        emitted: &mut Vec<StreamBatch>,
        skip_single: bool,
        skip_partition: impl Fn(usize) -> bool,
    ) {
        let trailing = self.trailing;
        match &mut self.state {
            State::Single(slot) => {
                if !skip_single && slot.deadline.is_some_and(|d| d <= now) {
                    if trailing && let Some(row) = slot.pending.take() {
                        emitted.push(row);
                        slot.last_invoke = Some(now);
                    }
                    slot.clear_timer();
                }
            }
            State::Partitioned { table, .. } => {
                let mut due: Vec<(Duration, u64, usize)> = Vec::new();
                for (idx, slot) in table.iter().enumerate() {
                    if !skip_partition(idx)
                        && let Some(d) = slot.deadline
                        && d <= now
                    {
                        due.push((d, slot.seq_order, idx));
                    }
                }
                due.sort_unstable();
                for (_, _, idx) in due {
                    let slot = table.slot_mut(idx);
                    if trailing && let Some(row) = slot.pending.take() {
                        emitted.push(row);
                        slot.last_invoke = Some(now);
                    }
                    slot.clear_timer();
                }
            }
        }
    }

    pub(super) fn step(
        &mut self,
        input: Option<StreamBatch>,
        now: Option<Duration>,
    ) -> Result<Option<StreamBatch>> {
        let t = now.unwrap_or(self.last_now).max(self.last_now);
        self.last_now = t;
        let mut emitted = Vec::new();

        let Some(rows) = input.filter(|r| r.batch.num_rows() > 0) else {
            self.flush_due(t, &mut emitted, false, |_| false);
            return concat_stream_batches(emitted);
        };

        let n = rows.batch.num_rows();
        // Evaluate optional `flush` and `partition` row-local projections on the batch.
        let flush_flags = match &self.flush_program {
            None => None,
            Some(prog) => {
                let out = prog
                    .apply(rows.clone())?
                    .expect("projection preserves rows");
                Some(out.batch.column(0).clone())
            }
        };
        let keys = match &self.state {
            State::Single(_) => None,
            State::Partitioned {
                program, converter, ..
            } => {
                let out = program
                    .apply(rows.clone())?
                    .expect("projection preserves rows");
                let key_col = out.batch.column(0).clone();
                let encoded = converter.convert_columns(std::slice::from_ref(&key_col))?;
                Some((key_col, encoded))
            }
        };

        // Flush overdue slots that this batch does not touch before mutating any slot
        // or running LRU eviction; touched overdue slots stay pending so newer rows in
        // this batch can supersede or flush them instead of double-emitting.
        let skip_single = matches!(&self.state, State::Single(_));
        let mut touched_existing = HashSet::new();
        if let (Some((key_col, encoded)), State::Partitioned { table, .. }) = (&keys, &self.state) {
            for i in 0..n {
                if !key_col.is_null(i)
                    && let Some(idx) = table.slot_index(encoded.row(i).as_ref())
                {
                    touched_existing.insert(idx);
                }
            }
        }
        self.flush_due(t, &mut emitted, skip_single, |idx| {
            touched_existing.contains(&idx)
        });

        let mut touched_zero: Vec<Option<usize>> = Vec::new();
        for i in 0..n {
            let row = StreamBatch {
                batch: rows.batch.slice(i, 1),
                origins: rows.origins.slice(i, 1),
            };

            // NULL partition keys bypass debouncing and leave active timers untouched.
            let slot_id = match (&keys, &mut self.state) {
                (Some((key_col, encoded)), State::Partitioned { table, .. }) => {
                    if key_col.is_null(i) {
                        emitted.push(row);
                        continue;
                    }
                    let key_bytes = encoded.row(i);
                    Some(table.get_or_insert(
                        key_bytes.as_ref(),
                        true,
                        DebounceSlot::default,
                        DebounceSlot::is_idle,
                        |_, evicted| evicted.reset(),
                    )?)
                }
                (None, State::Single(_)) => None,
                _ => unreachable!(),
            };

            let is_flush = flush_flags.as_ref().is_some_and(|col| {
                col.data_type() == &DataType::Boolean
                    && col.is_valid(i)
                    && col.as_boolean().value(i)
            });

            let order = self.next_order;
            self.next_order += 1;

            let slot = match (&mut self.state, slot_id) {
                (State::Single(s), None) => s,
                (State::Partitioned { table, .. }, Some(id)) => table.slot_mut(id),
                _ => unreachable!(),
            };

            if is_flush {
                emitted.push(row);
                slot.reset();
                continue;
            }

            if self.wait.is_zero() {
                if !slot.emitted_this_tick {
                    touched_zero.push(slot_id);
                }
                if self.leading && !slot.emitted_this_tick {
                    emitted.push(row);
                    slot.emitted_this_tick = true;
                    slot.last_invoke = Some(t);
                    slot.last_call = Some(t);
                    slot.pending_zero = None;
                } else if self.trailing {
                    slot.emitted_this_tick = true;
                    slot.pending_zero = Some(row);
                    slot.last_call = Some(t);
                }
                continue;
            }

            if slot.deadline.is_some_and(|d| d <= t) {
                if self.trailing && slot.pending.is_some() {
                    // Keep `deadline <= t` so a later flush row cancels it or the
                    // post-loop `flush_due` emits the latest superseded row once.
                    slot.pending = Some(row);
                    slot.last_call = Some(t);
                    slot.seq_order = order;
                    continue;
                }
                slot.clear_timer();
            }

            let wait = self.wait;
            let max_wait = self.max_wait;
            let is_new_burst = slot.last_call.is_none_or(|lc| t >= lc.saturating_add(wait));
            if is_new_burst {
                if self.leading {
                    emitted.push(row);
                    slot.last_invoke = Some(t);
                    slot.last_call = Some(t);
                    slot.pending = None;
                    slot.deadline = Some(t.saturating_add(wait));
                    slot.seq_order = order;
                } else {
                    // `trailing` is guaranteed true when `!leading`.
                    slot.pending = Some(row);
                    slot.last_call = Some(t);
                    slot.last_invoke = Some(t);
                    slot.deadline = Some(t.saturating_add(wait));
                    slot.seq_order = order;
                }
            } else {
                let hit_max = max_wait.is_some_and(|mw| {
                    slot.last_invoke
                        .is_some_and(|li| t >= li.saturating_add(mw))
                });
                if hit_max {
                    emitted.push(row);
                    slot.pending = None;
                    slot.last_invoke = Some(t);
                    slot.last_call = Some(t);
                    slot.deadline = Some(t.saturating_add(wait));
                    slot.seq_order = order;
                } else {
                    slot.last_call = Some(t);
                    if self.trailing {
                        slot.pending = Some(row);
                    }
                    slot.deadline = Some(match (max_wait, slot.last_invoke) {
                        (Some(mw), Some(li)) if self.trailing => {
                            t.saturating_add(wait).min(li.saturating_add(mw))
                        }
                        _ => t.saturating_add(wait),
                    });
                    slot.seq_order = order;
                }
            }
        }

        if self.wait.is_zero() {
            // Flush same-tick coalesced `wait == 0` rows in deterministic arrival order.
            for slot_id in touched_zero {
                let slot = match (&mut self.state, slot_id) {
                    (State::Single(s), None) => s,
                    (State::Partitioned { table, .. }, Some(id)) => table.slot_mut(id),
                    _ => unreachable!(),
                };
                if let Some(row) = slot.pending_zero.take() {
                    emitted.push(row);
                    slot.last_invoke = Some(t);
                }
                slot.emitted_this_tick = false;
            }
        } else {
            self.flush_due(t, &mut emitted, false, |_| false);
        }

        concat_stream_batches(emitted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provenance::origin_array;
    use datafusion::{
        arrow::{
            array::{BooleanArray, Int64Array, RecordBatch, StringArray},
            datatypes::{Field, Schema},
        },
        datasource::empty::EmptyTable,
        logical_expr::{LogicalPlanBuilder, col},
    };
    use std::sync::Arc;

    fn batch(vals: &[i64]) -> StreamBatch {
        let schema = Arc::new(Schema::new(vec![
            Field::new(crate::SEQ, DataType::Int64, false),
            Field::new("v", DataType::Int64, true),
        ]));
        let rb = RecordBatch::try_new(
            schema,
            vec![
                Arc::new(Int64Array::from_iter_values(1..=vals.len() as i64)),
                Arc::new(Int64Array::from(vals.to_vec())),
            ],
        )
        .unwrap();
        let origins = origin_array((1..=vals.len() as i64).map(|p| crate::Provenance::new(0, p)));
        StreamBatch { batch: rb, origins }
    }

    fn key_batch(keys: &[Option<&str>], vals: &[i64], flushes: &[bool]) -> StreamBatch {
        let schema = Arc::new(Schema::new(vec![
            Field::new(crate::SEQ, DataType::Int64, false),
            Field::new("k", DataType::Utf8, true),
            Field::new("v", DataType::Int64, true),
            Field::new("f", DataType::Boolean, true),
        ]));
        let rb = RecordBatch::try_new(
            schema,
            vec![
                Arc::new(Int64Array::from_iter_values(1..=vals.len() as i64)),
                Arc::new(StringArray::from(keys.to_vec())),
                Arc::new(Int64Array::from(vals.to_vec())),
                Arc::new(BooleanArray::from(flushes.to_vec())),
            ],
        )
        .unwrap();
        let origins = origin_array((1..=vals.len() as i64).map(|p| crate::Provenance::new(0, p)));
        StreamBatch { batch: rb, origins }
    }

    fn vals(out: Option<StreamBatch>) -> Vec<i64> {
        out.map_or_else(Vec::new, |sb| {
            sb.batch
                .column_by_name("v")
                .unwrap()
                .as_primitive::<datafusion::arrow::datatypes::Int64Type>()
                .values()
                .to_vec()
        })
    }

    fn ms(n: u64) -> Option<Duration> {
        Some(Duration::from_millis(n))
    }

    fn proj(schema: Arc<Schema>, name: &str) -> LogicalPlan {
        LogicalPlanBuilder::scan(
            "s",
            datafusion::datasource::provider_as_source(Arc::new(EmptyTable::new(schema))),
            None,
        )
        .unwrap()
        .project(vec![col(name)])
        .unwrap()
        .build()
        .unwrap()
    }

    #[test]
    fn trailing_debounce_with_max_wait() {
        let mut d = Debouncer::new(&Debounce {
            wait_ms: 100,
            max_wait_ms: Some(200),
            leading: false,
            trailing: true,
            partition: None,
            flush: None,
            max_partitions: 16,
        })
        .unwrap();

        assert_eq!(
            vals(d.step(Some(batch(&[1])), ms(0)).unwrap()),
            Vec::<i64>::new()
        );
        assert_eq!(d.next_deadline(), ms(100));
        assert_eq!(
            vals(d.step(Some(batch(&[2])), ms(60)).unwrap()),
            Vec::<i64>::new()
        );
        assert_eq!(d.next_deadline(), ms(160));
        assert_eq!(
            vals(d.step(Some(batch(&[3])), ms(120)).unwrap()),
            Vec::<i64>::new()
        );
        assert_eq!(d.next_deadline(), ms(200));
        assert_eq!(vals(d.step(None, ms(199)).unwrap()), Vec::<i64>::new());
        assert_eq!(vals(d.step(None, ms(200)).unwrap()), vec![3]);
        assert_eq!(d.next_deadline(), None);
    }

    #[test]
    fn leading_and_trailing_no_double_emit_on_single_event() {
        let mut d = Debouncer::new(&Debounce {
            wait_ms: 100,
            max_wait_ms: None,
            leading: true,
            trailing: true,
            partition: None,
            flush: None,
            max_partitions: 16,
        })
        .unwrap();

        assert_eq!(vals(d.step(Some(batch(&[10])), ms(0)).unwrap()), vec![10]);
        assert_eq!(d.next_deadline(), ms(100));
        assert_eq!(vals(d.step(None, ms(100)).unwrap()), Vec::<i64>::new());
        assert_eq!(d.next_deadline(), None);

        // With a second event inside the cooldown, trailing emits the latest.
        assert_eq!(vals(d.step(Some(batch(&[20])), ms(200)).unwrap()), vec![20]);
        assert_eq!(
            vals(d.step(Some(batch(&[21, 22])), ms(250)).unwrap()),
            Vec::<i64>::new()
        );
        assert_eq!(d.next_deadline(), ms(350));
        assert_eq!(vals(d.step(None, ms(350)).unwrap()), vec![22]);
        assert_eq!(d.next_deadline(), None);
    }

    #[test]
    fn leading_only_ignores_burst_until_cooldown_or_max_wait() {
        let mut d = Debouncer::new(&Debounce {
            wait_ms: 100,
            max_wait_ms: Some(200),
            leading: true,
            trailing: false,
            partition: None,
            flush: None,
            max_partitions: 16,
        })
        .unwrap();

        assert_eq!(vals(d.step(Some(batch(&[1])), ms(0)).unwrap()), vec![1]);
        assert_eq!(
            vals(d.step(Some(batch(&[2])), ms(60)).unwrap()),
            Vec::<i64>::new()
        );
        assert_eq!(
            vals(d.step(Some(batch(&[3])), ms(120)).unwrap()),
            Vec::<i64>::new()
        );
        assert_eq!(vals(d.step(Some(batch(&[4])), ms(200)).unwrap()), vec![4]);
        assert_eq!(vals(d.step(None, ms(300)).unwrap()), Vec::<i64>::new());
        assert_eq!(d.next_deadline(), None);
    }

    #[test]
    fn wait_zero_coalesces_same_tick() {
        let mut trailing_only = Debouncer::new(&Debounce {
            wait_ms: 0,
            max_wait_ms: None,
            leading: false,
            trailing: true,
            partition: None,
            flush: None,
            max_partitions: 16,
        })
        .unwrap();
        assert_eq!(
            vals(trailing_only.step(Some(batch(&[1, 2, 3])), ms(0)).unwrap()),
            vec![3]
        );
        assert_eq!(trailing_only.next_deadline(), None);

        let mut both = Debouncer::new(&Debounce {
            wait_ms: 0,
            max_wait_ms: None,
            leading: true,
            trailing: true,
            partition: None,
            flush: None,
            max_partitions: 16,
        })
        .unwrap();
        assert_eq!(
            vals(both.step(Some(batch(&[1, 2, 3])), ms(0)).unwrap()),
            vec![1, 3]
        );
    }

    #[test]
    fn partitions_null_passthrough_and_flush() {
        let schema = Arc::new(Schema::new(vec![
            Field::new(crate::SEQ, DataType::Int64, false),
            Field::new("k", DataType::Utf8, true),
            Field::new("v", DataType::Int64, true),
            Field::new("f", DataType::Boolean, true),
        ]));
        let mut d = Debouncer::new(&Debounce {
            wait_ms: 100,
            max_wait_ms: None,
            leading: false,
            trailing: true,
            partition: Some(proj(schema.clone(), "k")),
            flush: Some(proj(schema, "f")),
            max_partitions: 2,
        })
        .unwrap();

        // Partition 'a' starts at 0, NULL passes straight through, partition 'b' starts at 40.
        let out = d
            .step(
                Some(key_batch(
                    &[Some("a"), None, Some("b")],
                    &[1, 99, 10],
                    &[false, false, false],
                )),
                ms(0),
            )
            .unwrap();
        assert_eq!(vals(out), vec![99]);
        assert_eq!(d.next_deadline(), ms(100));

        // Update 'b' at 40 (moves deadline to 140); 'a' still pending at 100.
        assert_eq!(
            vals(
                d.step(Some(key_batch(&[Some("b")], &[11], &[false])), ms(40))
                    .unwrap()
            ),
            Vec::<i64>::new()
        );
        assert_eq!(d.next_deadline(), ms(100));

        // Flushing 'a' at 50 emits 2 immediately and clears 'a' without touching 'b'.
        assert_eq!(
            vals(
                d.step(Some(key_batch(&[Some("a")], &[2], &[true])), ms(50))
                    .unwrap()
            ),
            vec![2]
        );
        assert_eq!(d.next_deadline(), ms(140));

        // 'b' fires at 140.
        assert_eq!(vals(d.step(None, ms(140)).unwrap()), vec![11]);
        assert_eq!(d.next_deadline(), None);
    }

    #[test]
    fn partition_table_evicts_lru_slot_when_full() {
        let schema = Arc::new(Schema::new(vec![
            Field::new(crate::SEQ, DataType::Int64, false),
            Field::new("k", DataType::Utf8, true),
            Field::new("v", DataType::Int64, true),
            Field::new("f", DataType::Boolean, true),
        ]));
        let mut d = Debouncer::new(&Debounce {
            wait_ms: 100,
            max_wait_ms: None,
            leading: false,
            trailing: true,
            partition: Some(proj(schema.clone(), "k")),
            flush: None,
            max_partitions: 2,
        })
        .unwrap();

        assert!(
            d.step(Some(key_batch(&[Some("a")], &[1], &[false])), ms(0))
                .unwrap()
                .is_none()
        );
        assert!(
            d.step(Some(key_batch(&[Some("b")], &[2], &[false])), ms(10))
                .unwrap()
                .is_none()
        );
        // 'c' evicts LRU 'a'.
        assert!(
            d.step(Some(key_batch(&[Some("c")], &[3], &[false])), ms(20))
                .unwrap()
                .is_none()
        );
        assert_eq!(vals(d.step(None, ms(200)).unwrap()), vec![2, 3]);
    }

    #[test]
    fn leading_and_trailing_max_wait_does_not_double_emit() {
        let make = || {
            Debouncer::new(&Debounce {
                wait_ms: 100,
                max_wait_ms: Some(200),
                leading: true,
                trailing: true,
                partition: None,
                flush: None,
                max_partitions: 16,
            })
            .unwrap()
        };

        // Case A: timer tick fires at max_wait (200), then another arrival comes inside cooldown (240).
        let mut a = make();
        assert_eq!(vals(a.step(Some(batch(&[1])), ms(0)).unwrap()), vec![1]);
        assert_eq!(
            vals(a.step(Some(batch(&[2])), ms(60)).unwrap()),
            Vec::<i64>::new()
        );
        assert_eq!(
            vals(a.step(Some(batch(&[3])), ms(120)).unwrap()),
            Vec::<i64>::new()
        );
        assert_eq!(
            vals(a.step(Some(batch(&[4])), ms(180)).unwrap()),
            Vec::<i64>::new()
        );
        assert_eq!(a.next_deadline(), ms(200));
        assert_eq!(vals(a.step(None, ms(200)).unwrap()), vec![4]);
        assert_eq!(a.next_deadline(), None);
        assert_eq!(
            vals(a.step(Some(batch(&[5])), ms(240)).unwrap()),
            Vec::<i64>::new()
        );
        assert_eq!(a.next_deadline(), ms(340));
        assert_eq!(vals(a.step(None, ms(340)).unwrap()), vec![5]);
        assert_eq!(a.next_deadline(), None);

        // Case B: arrival lands directly on max_wait (200) without a separate timer tick.
        let mut b = make();
        assert_eq!(vals(b.step(Some(batch(&[1])), ms(0)).unwrap()), vec![1]);
        assert_eq!(
            vals(b.step(Some(batch(&[2])), ms(60)).unwrap()),
            Vec::<i64>::new()
        );
        assert_eq!(
            vals(b.step(Some(batch(&[3])), ms(120)).unwrap()),
            Vec::<i64>::new()
        );
        assert_eq!(
            vals(b.step(Some(batch(&[4])), ms(180)).unwrap()),
            Vec::<i64>::new()
        );
        assert_eq!(vals(b.step(Some(batch(&[5])), ms(200)).unwrap()), vec![5]);
        assert_eq!(b.next_deadline(), None);
        assert_eq!(
            vals(b.step(Some(batch(&[6])), ms(240)).unwrap()),
            Vec::<i64>::new()
        );
        assert_eq!(b.next_deadline(), ms(340));
        assert_eq!(vals(b.step(None, ms(340)).unwrap()), vec![6]);
        assert_eq!(b.next_deadline(), None);
    }

    #[test]
    fn late_batch_supersedes_overdue_pending_without_double_emit() {
        let schema = Arc::new(Schema::new(vec![
            Field::new(crate::SEQ, DataType::Int64, false),
            Field::new("k", DataType::Utf8, true),
            Field::new("v", DataType::Int64, true),
            Field::new("f", DataType::Boolean, true),
        ]));

        // 1. Non-flush late batch supersedes overdue pending and emits only the latest row.
        let mut d = Debouncer::new(&Debounce {
            wait_ms: 200,
            max_wait_ms: Some(200),
            leading: false,
            trailing: true,
            partition: None,
            flush: Some(proj(schema.clone(), "f")),
            max_partitions: 16,
        })
        .unwrap();
        assert_eq!(
            vals(
                d.step(Some(key_batch(&[None], &[1], &[false])), ms(0))
                    .unwrap()
            ),
            Vec::<i64>::new()
        );
        assert_eq!(
            vals(
                d.step(Some(key_batch(&[None], &[2], &[false])), ms(20))
                    .unwrap()
            ),
            Vec::<i64>::new()
        );
        assert_eq!(d.next_deadline(), ms(200));
        assert_eq!(
            vals(
                d.step(
                    Some(key_batch(
                        &[None, None, None],
                        &[3, 4, 5],
                        &[false, false, false],
                    )),
                    ms(220),
                )
                .unwrap()
            ),
            vec![5]
        );
        assert_eq!(d.next_deadline(), None);

        // 2. Late batch containing a flush row cancels the overdue pending and emits only the flush.
        assert_eq!(
            vals(
                d.step(Some(key_batch(&[None], &[10], &[false])), ms(500))
                    .unwrap()
            ),
            Vec::<i64>::new()
        );
        assert_eq!(d.next_deadline(), ms(700));
        assert_eq!(
            vals(
                d.step(
                    Some(key_batch(&[None, None], &[11, 12], &[false, true])),
                    ms(750),
                )
                .unwrap()
            ),
            vec![12]
        );
        assert_eq!(d.next_deadline(), None);

        // 3. Partitioned: untouched overdue slot 'a' still flushes while touched overdue 'b'
        // is superseded by its flush row.
        let mut p = Debouncer::new(&Debounce {
            wait_ms: 100,
            max_wait_ms: None,
            leading: false,
            trailing: true,
            partition: Some(proj(schema.clone(), "k")),
            flush: Some(proj(schema, "f")),
            max_partitions: 4,
        })
        .unwrap();
        assert_eq!(
            vals(
                p.step(
                    Some(key_batch(&[Some("a"), Some("b")], &[1, 2], &[false, false])),
                    ms(0),
                )
                .unwrap()
            ),
            Vec::<i64>::new()
        );
        assert_eq!(p.next_deadline(), ms(100));
        assert_eq!(
            vals(
                p.step(Some(key_batch(&[Some("b")], &[20], &[true])), ms(150))
                    .unwrap()
            ),
            vec![1, 20]
        );
        assert_eq!(p.next_deadline(), None);
    }
}
