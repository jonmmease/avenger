//! Portable aggregate state. No engine object survives an update or a merge.
use super::*;
use crate::columnar::Selection;
use datafusion::{
    arrow::array::{new_empty_array, Array, ArrayRef, AsArray, BinaryArray, BooleanArray},
    common::{DataFusionError, ScalarValue},
    logical_expr::{EmitTo, GroupsAccumulator},
};
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};

/// All accumulators of an operation share this budget. Keep the charge
/// with the bytes through staging, rollback, partial emission and drop.
#[derive(Debug)]
struct Saved {
    bytes: Vec<u8>,
    total: Arc<AtomicUsize>,
}
impl Saved {
    fn new(bytes: Vec<u8>, total: &Arc<AtomicUsize>) -> Result<Arc<Self>> {
        if total
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                n.checked_add(bytes.capacity())
                    .filter(|&sum| sum <= MAX_BYTES)
            })
            .is_err()
        {
            return exec_err!("JavaScript aggregate states exceed 64 MiB per operation");
        }
        Ok(Arc::new(Self {
            bytes,
            total: total.clone(),
        }))
    }
}
impl Drop for Saved {
    fn drop(&mut self) {
        self.total
            .fetch_sub(self.bytes.capacity(), Ordering::Relaxed);
    }
}
type Slot = Option<Arc<Saved>>;
fn capacity(slot: &Slot) -> usize {
    slot.as_ref().map_or(0, |s| s.bytes.capacity())
}

const STATE_LIMIT: usize = 1024 * 1024;
const HEADER: usize = 40;
fn invalid() -> DataFusionError {
    DataFusionError::Execution("Invalid JavaScript aggregate state".into())
}

fn take<'a>(bytes: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    let (head, rest) = bytes.split_at_checked(n).ok_or_else(invalid)?;
    *bytes = rest;
    Ok(head)
}
fn length(bytes: &mut &[u8]) -> Result<usize> {
    Ok(u32::from_le_bytes(take(bytes, 4)?.try_into().unwrap()) as usize)
}
fn string<'a>(bytes: &mut &'a [u8]) -> Result<&'a str> {
    let n = length(bytes)?;
    std::str::from_utf8(take(bytes, n)?).map_err(|_| invalid())
}
fn validate(bytes: &mut &[u8], depth: usize) -> Result<()> {
    if depth > 64 {
        return Err(invalid());
    }
    match take(bytes, 1)?[0] {
        0..=2 => {}
        3 | 4 => {
            take(bytes, 8)?;
        }
        5 => {
            string(bytes)?;
        }
        8 => {
            let n = length(bytes)?;
            take(bytes, n)?;
        }
        11 => {
            let ms = i64::from_le_bytes(take(bytes, 8)?.try_into().unwrap());
            if ms.unsigned_abs() > 8_640_000_000_000_000 {
                return Err(invalid());
            }
        }
        6 => {
            for _ in 0..length(bytes)? {
                validate(bytes, depth + 1)?
            }
        }
        7 => {
            let mut keys = HashSet::new();
            let mut last = None;
            let mut named = false;
            for _ in 0..length(bytes)? {
                if take(bytes, 1)?[0] != 5 {
                    return Err(invalid());
                }
                let k = string(bytes)?;
                if !keys.insert(k) {
                    return Err(invalid());
                }
                if let Some(index) = k
                    .parse::<u32>()
                    .ok()
                    .filter(|v| *v != u32::MAX && v.to_string() == k)
                {
                    if named || last.is_some_and(|n| n >= index) {
                        return Err(invalid());
                    }
                    last = Some(index);
                } else {
                    named = true
                }
                validate(bytes, depth + 1)?
            }
        }
        _ => return Err(invalid()),
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub(crate) struct Acc {
    call: Call,
    fingerprint: [u8; 32],
    saved: Slot,
}
impl Acc {
    pub(crate) fn new(call: Call) -> Result<Self> {
        if call.lease.0.is_none() {
            return call.denied();
        }
        let mut hash = Sha256::new();
        hash.update(call.definition.id());
        hash.update([call.respect_nulls as u8]);
        for option in &call.options {
            hash.update(option)
        }
        Ok(Self {
            call,
            fingerprint: hash.finalize().into(),
            saved: None,
        })
    }
    fn payload<'a>(&self, bytes: &'a [u8]) -> Result<&'a [u8]> {
        let mut input = bytes;
        if bytes.len() > STATE_LIMIT
            || take(&mut input, 4)? != b"AVJ1"
            || take(&mut input, 32)? != self.fingerprint
            || length(&mut input)? != input.len()
            || input.first() != Some(&7)
        {
            return Err(invalid());
        }
        let payload = input;
        validate(&mut input, 0)?;
        if !input.is_empty() {
            return Err(invalid());
        }
        Ok(payload)
    }
    fn save(&self, input: Vec<u8>, rows: &[usize], phase: usize) -> Result<Arc<Saved>> {
        let output = self.call.execute(input, 0, rows.len(), Some(rows))?;
        let state = packet::state(&output, phase)?;
        if state.len() + HEADER > STATE_LIMIT {
            return exec_err!("JavaScript state exceeds 1 MiB");
        }
        let mut out = Vec::with_capacity(HEADER + state.len());
        out.extend(b"AVJ1");
        out.extend(self.fingerprint);
        out.extend((state.len() as u32).to_le_bytes());
        out.extend(state);
        self.payload(&out)?;
        let Some(operation) = &self.call.lease.0 else {
            return self.call.denied();
        };
        Saved::new(out, &operation.state_bytes)
    }
    fn inputs<'a>(&'a self, columns: &[ArrayRef]) -> Result<Vec<packet::Input<'a>>> {
        let mut opts = self.call.options.iter();
        let mut inputs = Vec::new();
        for (i, p) in self.call.definition.params.iter().enumerate() {
            let array = if p.constant {
                let expected = opts.next().ok_or_else(invalid)?;
                if !columns.is_empty() {
                    let actual = columns.get(i).ok_or_else(invalid)?;
                    codec::check(&p.ty, actual.data_type())?;
                    if !actual.is_empty()
                        && crate::option_bytes(&ScalarValue::try_from_array(actual, 0)?)?
                            != *expected
                    {
                        return Err(invalid());
                    }
                }
                let mut rest = expected.as_slice();
                let value = codec::decode(&mut rest, &p.ty)?;
                if !rest.is_empty() {
                    return Err(invalid());
                }
                value.to_array()?
            } else if columns.is_empty() {
                continue;
            } else {
                let a = columns.get(i).ok_or_else(invalid)?;
                codec::check(&p.ty, a.data_type())?;
                a.clone()
            };
            inputs.push(packet::Input {
                ty: &p.ty,
                array,
                broadcast: p.constant,
            });
        }
        if opts.next().is_some() {
            return Err(invalid());
        }
        Ok(inputs)
    }

    fn snapshot(&self) -> Result<Arc<Saved>> {
        if let Some(state) = &self.saved {
            return Ok(state.clone());
        }
        let data = packet::encode(
            &self.inputs(&[])?,
            &Selection {
                start: 0,
                len: 0,
                rows: None,
            },
            MAX_BYTES,
            1,
            &[],
        )?;
        self.save(data, &[], 1)
    }

    fn apply(&mut self, columns: &[ArrayRef], rows: &[usize], merge: bool) -> Result<()> {
        if rows.is_empty() {
            return Ok(());
        }
        if columns.len()
            != if merge {
                1
            } else {
                self.call.definition.params.len()
            }
            || columns.iter().any(|c| c.len() != columns[0].len())
            || rows.iter().any(|&i| i >= columns[0].len())
        {
            return Err(invalid());
        }
        let inputs = self.inputs(if merge { &[] } else { columns })?;
        let mut saved = self.saved.clone();
        let mut selected = Vec::with_capacity(rows.len().min(8192));
        for chunk in rows.chunks(8192) {
            selected.clear();
            for &i in chunk {
                if !merge
                    && !self.call.respect_nulls
                    && inputs.iter().any(|p| !p.broadcast && p.array.is_null(i))
                {
                    continue;
                }
                if !merge {
                    for (col, p) in columns.iter().zip(&self.call.definition.params) {
                        if let Some(allowed) = &p.allowed {
                            let v = ScalarValue::try_from_array(col, i)?;
                            if v.is_null() || !allowed.contains(&crate::option_bytes(&v)?) {
                                return exec_err!("Invalid JavaScript option {}", p.name);
                            }
                        }
                    }
                }
                selected.push(i);
            }
            let mut rest = &selected[..];
            while !rest.is_empty() {
                let mut states = Vec::new();
                if let Some(old) = &saved {
                    states.push(&old.bytes[HEADER..])
                }
                let mut count = rest.len();
                if merge {
                    let partials = columns[0].as_binary_opt::<i32>().ok_or_else(invalid)?;
                    let mut used = states.first().map_or(0, |p| p.len() + 4);
                    for (j, &row) in rest.iter().enumerate() {
                        if partials.is_null(row) {
                            return Err(invalid());
                        }
                        let bytes = self.payload(partials.value(row))?;
                        used += 4 + bytes.len();
                        if used > packet::TARGET && j > 0 {
                            count = j;
                            break;
                        }
                        states.push(bytes);
                    }
                }
                let phase = if merge { 3 } else { 2 };
                let data = loop {
                    let sel = Selection {
                        start: 0,
                        len: count,
                        rows: Some(&rest[..count]),
                    };
                    let limit = if count == 1 {
                        MAX_BYTES
                    } else {
                        packet::TARGET
                    };
                    match packet::encode(&inputs, &sel, limit, phase, &states) {
                        Ok(data) => break data,
                        Err(_) if count > 1 => {
                            count /= 2;
                            if merge {
                                states.truncate(count + usize::from(saved.is_some()))
                            }
                        }
                        Err(e) => return Err(e),
                    }
                };
                saved = Some(self.save(data, &rest[..count], phase)?);
                rest = &rest[count..];
            }
        }
        self.saved = saved;
        Ok(())
    }
}

impl Accumulator for Acc {
    fn update_batch(&mut self, values: &[ArrayRef]) -> Result<()> {
        self.apply(
            values,
            &(0..values.first().ok_or_else(invalid)?.len()).collect::<Vec<_>>(),
            false,
        )
    }
    fn merge_batch(&mut self, states: &[ArrayRef]) -> Result<()> {
        self.apply(
            states,
            &(0..states.first().ok_or_else(invalid)?.len()).collect::<Vec<_>>(),
            true,
        )
    }
    fn state(&mut self) -> Result<Vec<ScalarValue>> {
        Ok(vec![ScalarValue::Binary(Some(
            self.snapshot()?.bytes.clone(),
        ))])
    }
    fn size(&self) -> usize {
        std::mem::size_of::<Self>() + capacity(&self.saved)
    }
    fn evaluate(&mut self) -> Result<ScalarValue> {
        let states = self
            .saved
            .iter()
            .map(|s| &s.bytes[HEADER..])
            .collect::<Vec<_>>();
        let data = packet::encode(
            &self.inputs(&[])?,
            &Selection {
                start: 0,
                len: 0,
                rows: None,
            },
            MAX_BYTES,
            4,
            &states,
        )?;
        let out = self.call.execute(data, 0, 0, None)?;
        let array = packet::decode(&out, &self.call.definition.output, 1, 4)?;
        ScalarValue::try_from_array(&array, 0)
    }
}

#[derive(Debug)]
pub(crate) struct Groups {
    empty: Acc,
    states: Vec<Slot>,
    bytes: usize,
}
impl Groups {
    pub(crate) fn new(call: Call) -> Result<Self> {
        Ok(Self {
            empty: Acc::new(call)?,
            states: vec![],
            bytes: 0,
        })
    }
    fn apply(
        &mut self,
        values: &[ArrayRef],
        ids: &[usize],
        filter: Option<&BooleanArray>,
        total: usize,
        merge: bool,
    ) -> Result<()> {
        if total < self.states.len()
            || ids.iter().any(|&id| id >= total)
            || values.iter().any(|v| v.len() != ids.len())
            || filter.is_some_and(|f| f.len() != ids.len())
        {
            return Err(invalid());
        }
        let mut by_group = BTreeMap::<usize, Vec<usize>>::new();
        for (i, &id) in ids.iter().enumerate() {
            if filter.is_none_or(|mask| !mask.is_null(i) && mask.value(i)) {
                by_group.entry(id).or_default().push(i)
            }
        }
        let mut staged = Vec::new();
        let mut bytes = self
            .bytes
            .saturating_add(total.saturating_mul(std::mem::size_of::<Slot>()));
        for (id, rows) in by_group {
            let mut acc = self.empty.clone();
            if let Some(old) = self.states.get(id) {
                bytes -= capacity(old);
                acc.saved = old.clone()
            }
            acc.apply(values, &rows, merge)?;
            bytes = bytes.saturating_add(capacity(&acc.saved));
            if bytes > MAX_BYTES {
                return exec_err!("JavaScript group state exceeds 64 MiB");
            }
            staged.push((id, acc.saved));
        }
        if bytes > MAX_BYTES {
            return exec_err!("JavaScript group state exceeds 64 MiB");
        }
        self.states.resize_with(total, || None);
        for (id, new) in staged {
            self.bytes += capacity(&new);
            self.bytes -= capacity(&self.states[id]);
            self.states[id] = new;
        }
        Ok(())
    }
    fn take(&mut self, emit: EmitTo) -> Vec<Slot> {
        let states = emit.take_needed(&mut self.states);
        self.bytes -= states.iter().map(capacity).sum::<usize>();
        states
    }
}
impl GroupsAccumulator for Groups {
    fn update_batch(
        &mut self,
        v: &[ArrayRef],
        ids: &[usize],
        filter: Option<&BooleanArray>,
        total: usize,
    ) -> Result<()> {
        self.apply(v, ids, filter, total, false)
    }
    fn merge_batch(&mut self, v: &[ArrayRef], ids: &[usize], total: usize) -> Result<()> {
        self.apply(v, ids, None, total, true)
    }
    fn evaluate(&mut self, emit: EmitTo) -> Result<ArrayRef> {
        let states = self.take(emit);
        if states.is_empty() {
            return Ok(new_empty_array(&self.empty.call.definition.output.arrow()));
        }
        let mut acc = self.empty.clone();
        let results = states
            .into_iter()
            .map(|saved| {
                acc.saved = saved;
                acc.evaluate()
            })
            .collect::<Result<Vec<_>>>()?;
        ScalarValue::iter_to_array(results)
    }
    fn state(&mut self, emit: EmitTo) -> Result<Vec<ArrayRef>> {
        let states = self
            .take(emit)
            .into_iter()
            .map(|slot| slot.map_or_else(|| self.empty.snapshot(), Ok))
            .collect::<Result<Vec<_>>>()?;
        Ok(vec![Arc::new(BinaryArray::from_iter_values(
            states.iter().map(|s| &s.bytes),
        ))])
    }
    fn convert_to_state(
        &self,
        values: &[ArrayRef],
        filter: Option<&BooleanArray>,
    ) -> Result<Vec<ArrayRef>> {
        let n = values.first().ok_or_else(invalid)?.len();
        let mut groups = Self::new(self.empty.call.clone())?;
        groups.update_batch(values, &(0..n).collect::<Vec<_>>(), filter, n)?;
        groups.state(EmitTo::All)
    }
    fn size(&self) -> usize {
        std::mem::size_of::<Self>()
            + self.bytes
            + self.states.capacity() * std::mem::size_of::<Slot>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_staging_releases_only_the_new_states() {
        // Simulate another partition retaining most of the operation budget.
        let used = Arc::new(AtomicUsize::new(MAX_BYTES - 3));
        let old = Saved::new(vec![0], &used).unwrap();
        let shared = old.clone();
        let stage = || -> Result<()> {
            let _at_limit = Saved::new(vec![0; 2], &used)?;
            Saved::new(vec![0], &used)?;
            Ok(())
        };
        assert!(stage().is_err());
        drop(old);
        assert_eq!(used.load(Ordering::Relaxed), MAX_BYTES - 2);
        drop(shared);
        assert_eq!(used.load(Ordering::Relaxed), MAX_BYTES - 3);
    }
}
