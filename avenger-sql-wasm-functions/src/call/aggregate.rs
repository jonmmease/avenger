//! DataFusion owns the partials. A store may disappear between any two phases.
use super::*;
use crate::invalid;
use sha2::{Digest, Sha256};

use datafusion::{
    arrow::array::{Array, BinaryArray, BooleanArray},
    logical_expr::{EmitTo, GroupsAccumulator},
};

#[derive(Debug)]
pub(super) struct Groups {
    call: Call,
    header: Vec<u8>,
    constants: Vec<ArrayRef>,
    states: Vec<Arc<Saved>>,
}
impl Groups {
    pub(super) fn new(call: Call) -> Result<Self> {
        let mut hash = Sha256::new();
        hash.update(call.binding()?.plan.id().as_bytes());
        hash.update([call.respect_nulls as u8]);
        let mut constants = vec![];
        for (p, v) in call
            .definition
            .params
            .iter()
            .filter(|p| p.constant)
            .zip(&call.options)
        {
            hash.update((v.len() as u64).to_le_bytes());
            hash.update(v);
            let mut bytes = v.as_slice();
            constants.push(codec::decode(&mut bytes, &p.ty)?.to_array()?);
            if !bytes.is_empty() {
                return Err(invalid());
            }
        }
        Ok(Self {
            call,
            constants,
            header: [
                b"avenger-component-state\0".as_slice(),
                &hash.finalize()[..],
            ]
            .concat(),
            states: vec![],
        })
    }
    fn payload<'a>(&self, s: &'a [u8]) -> Result<&'a [u8]> {
        if s.len() > (64 << 20) {
            return Err(invalid());
        }
        s.strip_prefix(self.header.as_slice()).ok_or_else(invalid)
    }
    fn save(&self, prepared: &Prepared<'_>) -> Result<Vec<Arc<Saved>>> {
        let total = &self.call.binding()?.budget.state_bytes.clone();
        let Output::States(states) = ({
            let b = self.call.binding()?;
            b.lease.execute(&b.budget, prepared)?
        }) else {
            return Err(invalid());
        };
        if states.len() != prepared.request.groups {
            return Err(invalid());
        }
        states
            .into_iter()
            .map(|s| {
                if self.header.len() + s.len() > (64 << 20) {
                    return exec_err!("Wasm state exceeds 64 MiB");
                }
                let mut bytes = Vec::with_capacity(self.header.len() + s.len());
                bytes.extend_from_slice(&self.header);
                bytes.extend(s);
                Saved::new(bytes, total)
            })
            .collect()
    }
    fn initialize(&self, n: usize) -> Result<Vec<Arc<Saved>>> {
        self.save(&Prepared::new(
            self.call.binding()?.plan,
            Request {
                op: Op::Initialize,
                groups: n,
                rows: 0,
                columns: &self.constants,
                states: &[],
                ranges: &[],
            },
            Rows::Exact,
        )?)
    }
    fn apply(
        &mut self,
        v: &[ArrayRef],
        ids: &[usize],
        filter: Option<&BooleanArray>,
        total: usize,
        merge: bool,
    ) -> Result<()> {
        let d = &self.call.definition;
        if total < self.states.len()
            || v.len() != if merge { 1 } else { d.params.len() }
            || v.iter().any(|a| a.len() != ids.len())
            || filter.is_some_and(|a| a.len() != ids.len())
        {
            return Err(invalid());
        }
        let mut groups = std::collections::BTreeMap::<usize, Vec<usize>>::new();
        for (i, &id) in ids.iter().enumerate() {
            if id >= total {
                return Err(invalid());
            }
            if filter.is_some_and(|f| f.is_null(i) || !f.value(i)) {
                continue;
            }
            if !merge {
                let mut null = false;
                let mut options = self.call.options.iter();
                for (a, p) in v.iter().zip(&d.params) {
                    if p.constant {
                        if argument_bytes(&ScalarValue::try_from_array(a, i)?)?
                            != *options.next().ok_or_else(invalid)?
                        {
                            return Err(invalid());
                        }
                    } else {
                        if p.allowed.is_some() {
                            check_allowed(p, &ScalarValue::try_from_array(a, i)?)?
                        }
                        null |= a.is_null(i)
                            || (matches!(a.data_type(), DataType::Dictionary(..))
                                && ScalarValue::try_from_array(a, i)?.is_null());
                    }
                }
                if null && !self.call.respect_nulls {
                    continue;
                }
            }
            groups.entry(id).or_default().push(i);
        }
        let partial = if merge {
            Some(
                v[0].as_any()
                    .downcast_ref::<BinaryArray>()
                    .ok_or_else(invalid)?,
            )
        } else {
            None
        };
        if let Some(a) = partial {
            for i in 0..a.len() {
                if a.is_null(i) {
                    return Err(invalid());
                }
                self.payload(a.value(i))?;
            }
        }
        // Own only new groups and touched replacements until the last
        // successful reply. Any failure leaves the accumulator unchanged.
        let mut new = Vec::new();
        while self.states.len() + new.len() < total {
            let n = (total - self.states.len() - new.len()).min(8192);
            new.extend(self.initialize(n)?);
        }
        let mut staged = std::collections::HashMap::new();
        let columns = v
            .iter()
            .zip(&d.params)
            .filter(|(_, p)| !merge && !p.constant)
            .map(|(a, _)| a.clone())
            .chain(self.constants.iter().cloned())
            .collect::<Vec<_>>();
        let mut batch = Vec::new();
        let mut len = 0;
        for (&key, indices) in &groups {
            for part in indices.chunks(8192) {
                if len + part.len() > 8192 || batch.last().is_some_and(|&(last, _)| last == key) {
                    self.pack(&batch, &columns, partial, &new, &mut staged)?;
                    batch.clear();
                    len = 0;
                }
                len += part.len();
                batch.push((key, part));
            }
        }
        if !batch.is_empty() {
            self.pack(&batch, &columns, partial, &new, &mut staged)?;
        }
        self.states.extend(new);
        for (key, state) in staged {
            self.states[key] = state
        }
        Ok(())
    }

    fn pack(
        &self,
        batch: &[(usize, &[usize])],
        columns: &[ArrayRef],
        partial: Option<&BinaryArray>,
        new: &[Arc<Saved>],
        staged: &mut std::collections::HashMap<usize, Arc<Saved>>,
    ) -> Result<()> {
        let mut rows = Vec::new();
        let mut states = Vec::new();
        let mut ranges = vec![0];
        for &(key, indices) in batch {
            let old = staged
                .get(&key)
                .or_else(|| self.states.get(key))
                .or_else(|| new.get(key.checked_sub(self.states.len())?))
                .ok_or_else(invalid)?;
            states.push(self.payload(&old.bytes)?);
            if let Some(a) = partial {
                for &i in indices {
                    states.push(self.payload(a.value(i))?);
                }
                ranges.push(states.len() as u32);
            } else {
                rows.extend_from_slice(indices);
                ranges.push(rows.len() as u32);
            }
        }
        let request = Request {
            op: if partial.is_some() {
                Op::Merge
            } else {
                Op::Update
            },
            rows: rows.len(),
            groups: batch.len(),
            columns,
            states: &states,
            ranges: &ranges,
        };
        let selection = Rows::Selected(&rows);
        let plan = self.call.binding()?.plan;
        let prepared = Prepared::new(plan, request, selection);
        // Split only before invocation. Never retry a guest on output failure.
        if should_split(&prepared) {
            if batch.len() > 1 {
                let (a, b) = batch.split_at(batch.len() / 2);
                self.pack(a, columns, partial, new, staged)?;
                return self.pack(b, columns, partial, new, staged);
            }
            let (key, indices) = batch[0];
            if indices.len() > 1 {
                let (a, b) = indices.split_at(indices.len() / 2);
                self.pack(&[(key, a)], columns, partial, new, staged)?;
                return self.pack(&[(key, b)], columns, partial, new, staged);
            }
        }
        let saved = self.save(&prepared?)?;
        for (&(key, _), s) in batch.iter().zip(saved) {
            staged.insert(key, s);
        }
        Ok(())
    }
    fn finish(&self, states: &[Arc<Saved>]) -> Result<ArrayRef> {
        if states.is_empty() {
            return Ok(new_empty_array(&self.call.definition.output.arrow()));
        }
        let mut results = vec![];
        let mut remaining = states;
        while !remaining.is_empty() {
            let mut used = 0;
            let n = remaining
                .iter()
                .take(8192)
                .take_while(|s| {
                    used += s.bytes.len();
                    used <= 24 << 20
                })
                .count()
                .max(1);
            let (batch, rest) = remaining.split_at(n);
            remaining = rest;
            let bytes = batch
                .iter()
                .map(|s| self.payload(&s.bytes))
                .collect::<Result<Vec<_>>>()?;
            let request = Request {
                op: Op::Finalize,
                groups: batch.len(),
                columns: &self.constants,
                states: &bytes,
                ranges: &[],
                rows: 0,
            };
            let b = self.call.binding()?;
            let checked = Prepared::new(b.plan, request, Rows::Exact);
            if batch.len() > 1 && should_split(&checked) {
                let (a, b) = batch.split_at(batch.len() / 2);
                results.push(self.finish(a)?);
                results.push(self.finish(b)?);
                continue;
            }
            let Output::Column(array) = b.lease.execute(&b.budget, &checked?)? else {
                return Err(invalid());
            };
            if array.len() != batch.len()
                || array.data_type() != &self.call.definition.output.arrow()
            {
                return Err(invalid());
            }
            results.push(array);
        }
        if results.len() == 1 {
            return Ok(results.pop().unwrap());
        }
        Ok(datafusion::arrow::compute::concat(
            &results.iter().map(|a| a.as_ref()).collect::<Vec<_>>(),
        )?)
    }
    fn ensure_one(&mut self) -> Result<()> {
        if self.states.is_empty() {
            self.states = self.initialize(1)?
        }
        Ok(())
    }
}
impl Accumulator for Groups {
    fn update_batch(&mut self, v: &[ArrayRef]) -> Result<()> {
        self.apply(
            v,
            &vec![0; v.first().ok_or_else(invalid)?.len()],
            None,
            1,
            false,
        )
    }
    fn merge_batch(&mut self, v: &[ArrayRef]) -> Result<()> {
        self.apply(
            v,
            &vec![0; v.first().ok_or_else(invalid)?.len()],
            None,
            1,
            true,
        )
    }
    fn state(&mut self) -> Result<Vec<ScalarValue>> {
        self.ensure_one()?;
        Ok(vec![ScalarValue::Binary(Some(
            self.states[0].bytes.clone(),
        ))])
    }
    fn evaluate(&mut self) -> Result<ScalarValue> {
        self.ensure_one()?;
        ScalarValue::try_from_array(&self.finish(&self.states)?, 0)
    }
    fn size(&self) -> usize {
        GroupsAccumulator::size(self)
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
        let count = match emit {
            EmitTo::All => self.states.len(),
            EmitTo::First(n) => n,
        };
        let out = self.finish(self.states.get(..count).ok_or_else(invalid)?)?;
        emit.take_needed(&mut self.states);
        Ok(out)
    }
    fn state(&mut self, emit: EmitTo) -> Result<Vec<ArrayRef>> {
        if matches!(emit, EmitTo::First(n) if n>self.states.len()) {
            return Err(invalid());
        }
        let states = emit.take_needed(&mut self.states);
        Ok(vec![Arc::new(BinaryArray::from_iter_values(
            states.iter().map(|s| &s.bytes),
        ))])
    }
    fn convert_to_state(&self, v: &[ArrayRef], f: Option<&BooleanArray>) -> Result<Vec<ArrayRef>> {
        let n = v.first().ok_or_else(invalid)?.len();
        let mut groups = Self::new(self.call.clone())?;
        groups.apply(v, &(0..n).collect::<Vec<_>>(), f, n, false)?;
        GroupsAccumulator::state(&mut groups, EmitTo::All)
    }
    fn size(&self) -> usize {
        size_of::<Self>()
            + self.states.capacity() * size_of::<Arc<Saved>>()
            + self
                .states
                .iter()
                .map(|s| s.bytes.capacity())
                .sum::<usize>()
    }
}

use std::sync::atomic::{AtomicUsize, Ordering};
/// All accumulators of an operation share this budget. Keep the charge
/// with the bytes through staging and rollback. DataFusion owns emitted Arrow buffers.
#[derive(Debug)]
struct Saved {
    pub bytes: Vec<u8>,
    charged: usize,
    total: Arc<AtomicUsize>,
}
impl Saved {
    pub fn new(bytes: Vec<u8>, total: &Arc<AtomicUsize>) -> Result<Arc<Self>> {
        if total
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                n.checked_add(bytes.capacity())
                    .filter(|&sum| sum <= i32::MAX as usize)
            })
            .is_err()
        {
            return exec_err!("Wasm aggregate states exceed Arrow Binary offset range");
        }
        Ok(Arc::new(Self {
            charged: bytes.capacity(),
            bytes,
            total: total.clone(),
        }))
    }
}
impl Drop for Saved {
    fn drop(&mut self) {
        self.total.fetch_sub(self.charged, Ordering::Relaxed);
    }
}

fn should_split(prepared: &Result<Prepared<'_>>) -> bool {
    match prepared {
        Ok(p) => p.cost() > 16 << 20,
        Err(datafusion::common::DataFusionError::ResourcesExhausted(_)) => true,
        Err(_) => false,
    }
}
