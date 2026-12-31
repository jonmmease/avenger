//! Bounded, deterministic partition table and key encoding for stream `MATCH_RECOGNIZE`.
use datafusion::{
    arrow::{
        datatypes::{DataType, IntervalUnit, Schema},
        row::{RowConverter, SortField},
    },
    common::{Result, exec_err, plan_err},
};
use std::{collections::HashMap, sync::Arc};

/// Default maximum number of distinct partitions tracked by a partitioned stream matcher.
pub const DEFAULT_MAX_PARTITIONS: usize = 1024;

fn contains_general_interval(dt: &DataType) -> bool {
    match dt {
        DataType::Interval(IntervalUnit::MonthDayNano) => true,
        DataType::List(f)
        | DataType::LargeList(f)
        | DataType::FixedSizeList(f, _)
        | DataType::ListView(f)
        | DataType::LargeListView(f)
        | DataType::Map(f, _) => contains_general_interval(f.data_type()),
        DataType::Struct(fields) => fields
            .iter()
            .any(|f| contains_general_interval(f.data_type())),
        DataType::Dictionary(_, value) => contains_general_interval(value),
        DataType::RunEndEncoded(_, value) => contains_general_interval(value.data_type()),
        DataType::Union(fields, _) => fields
            .iter()
            .any(|(_, f)| contains_general_interval(f.data_type())),
        _ => false,
    }
}

/// Validates partition key schema types and builds an Arrow [`RowConverter`] for owned byte keys.
pub fn partition_key_converter(schema: &Schema) -> Result<RowConverter> {
    if schema.fields().is_empty() {
        return plan_err!("Stream PARTITION BY requires at least one key");
    }
    let mut sort_fields = Vec::with_capacity(schema.fields().len());
    for field in schema.fields() {
        if contains_general_interval(field.data_type()) {
            return plan_err!(
                "Stream PARTITION BY does not support mixed or general INTERVAL keys"
            );
        }
        sort_fields.push(SortField::new(field.data_type().clone()));
    }
    Ok(RowConverter::new(sort_fields)?)
}

struct Slot<S> {
    key: Arc<[u8]>,
    /// Toward MRU (`head`).
    prev: Option<usize>,
    /// Toward LRU (`tail`).
    next: Option<usize>,
    state: S,
}

/// Deterministic LRU-bounded map from encoded partition keys to per-partition state.
pub(super) struct PartitionTable<S> {
    max_partitions: usize,
    map: HashMap<Arc<[u8]>, usize>,
    slots: Vec<Slot<S>>,
    /// Most recently used slot.
    head: Option<usize>,
    /// Least recently used slot.
    tail: Option<usize>,
}

impl<S> PartitionTable<S> {
    pub(super) fn new(max_partitions: usize) -> Result<Self> {
        if max_partitions == 0 {
            return plan_err!("Stream PARTITION BY max_partitions must be at least 1");
        }
        Ok(Self {
            max_partitions,
            map: HashMap::new(),
            slots: Vec::new(),
            head: None,
            tail: None,
        })
    }

    pub(super) fn len(&self) -> usize {
        self.slots.len()
    }

    pub(super) fn max_partitions(&self) -> usize {
        self.max_partitions
    }

    pub(super) fn contains_key(&self, key: &[u8]) -> bool {
        self.map.contains_key(key)
    }

    pub(super) fn slot_index(&self, key: &[u8]) -> Option<usize> {
        self.map.get(key).copied()
    }

    pub(super) fn slot(&self, id: usize) -> &S {
        &self.slots[id].state
    }

    pub(super) fn slot_mut(&mut self, id: usize) -> &mut S {
        &mut self.slots[id].state
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &S> {
        self.slots.iter().map(|slot| &slot.state)
    }

    /// Touches `key` if present, or inserts/evicts a slot for it in deterministic LRU order.
    pub(super) fn get_or_insert<FInit, FIdle, FEvict>(
        &mut self,
        key: &[u8],
        allow_active_evict: bool,
        init: FInit,
        is_idle: FIdle,
        on_evict: FEvict,
    ) -> Result<usize>
    where
        FInit: FnOnce() -> S,
        FIdle: Fn(&S) -> bool,
        FEvict: FnOnce(usize, &mut S),
    {
        if let Some(&idx) = self.map.get(key) {
            self.move_to_head(idx);
            return Ok(idx);
        }
        if self.slots.len() < self.max_partitions {
            let idx = self.slots.len();
            let owned: Arc<[u8]> = Arc::from(key);
            let old_head = self.head;
            self.slots.push(Slot {
                key: owned.clone(),
                prev: None,
                next: old_head,
                state: init(),
            });
            if let Some(h) = old_head {
                self.slots[h].prev = Some(idx);
            } else {
                self.tail = Some(idx);
            }
            self.head = Some(idx);
            self.map.insert(owned, idx);
            return Ok(idx);
        }
        // Walk from LRU tail toward MRU head to find the least-recently-used idle slot.
        let mut cur = self.tail;
        let mut victim = None;
        while let Some(idx) = cur {
            if is_idle(&self.slots[idx].state) {
                victim = Some(idx);
                break;
            }
            cur = self.slots[idx].prev;
        }
        let victim = match victim {
            Some(idx) => idx,
            None if allow_active_evict => self.tail.expect("non-empty partition table"),
            None => {
                return exec_err!(
                    "Stream MATCH_RECOGNIZE exceeded the limit of {} active partitions",
                    self.max_partitions
                );
            }
        };
        on_evict(victim, &mut self.slots[victim].state);
        self.map.remove(&self.slots[victim].key);
        let owned: Arc<[u8]> = Arc::from(key);
        self.slots[victim].key = owned.clone();
        self.map.insert(owned, victim);
        self.move_to_head(victim);
        Ok(victim)
    }

    fn move_to_head(&mut self, idx: usize) {
        if self.head == Some(idx) {
            return;
        }
        let prev = self.slots[idx].prev.expect("non-head slot has prev");
        let next = self.slots[idx].next;
        self.slots[prev].next = next;
        if let Some(n) = next {
            self.slots[n].prev = Some(prev);
        } else {
            self.tail = Some(prev);
        }
        let old_head = self.head;
        self.slots[idx].prev = None;
        self.slots[idx].next = old_head;
        if let Some(h) = old_head {
            self.slots[h].prev = Some(idx);
        }
        self.head = Some(idx);
    }
}
