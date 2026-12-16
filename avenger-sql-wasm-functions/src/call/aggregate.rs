//! DataFusion owns the partials. A store may disappear between any two phases.
use super::*;
use crate::invalid;
use abi::Op;
use avenger_sql_external_functions::Saved;
use datafusion::{
    arrow::array::{Array, BinaryArray, BooleanArray},
    logical_expr::{EmitTo, GroupsAccumulator},
};

#[derive(Debug)]
pub(super) struct Groups {
    call: Call,
    header: [u8; 32],
    constants: Vec<ArrayRef>,
    states: Vec<Arc<Saved>>,
}
impl Groups {
    pub(super) fn new(call: Call) -> Result<Self> {
        let mut hash = Sha256::new();
        hash.update(call.binding()?.id.as_bytes());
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
            header: hash.finalize().into(),
            states: vec![],
        })
    }
    fn payload<'a>(&self, s: &'a [u8]) -> Result<&'a [u8]> {
        if s.len() > abi::STATE_LIMIT {
            return Err(invalid());
        }
        s.strip_prefix(self.header.as_slice()).ok_or_else(invalid)
    }
    fn save(&self, r: Request<'_>, rows: Rows<'_>) -> Result<Vec<Arc<Saved>>> {
        let total = &self.call.binding()?.budget.state_bytes;
        let Output::States(states) = self.call.execute(r, rows)? else {
            return Err(invalid());
        };
        states
            .into_iter()
            .map(|s| {
                if self.header.len() + s.len() > abi::STATE_LIMIT {
                    return exec_err!("Wasm state exceeds 1 MiB");
                }
                let mut bytes = Vec::with_capacity(self.header.len() + s.len());
                bytes.extend(self.header);
                bytes.extend(s);
                Saved::new(bytes, total)
            })
            .collect()
    }
    fn initialize(&self, n: usize) -> Result<Vec<Arc<Saved>>> {
        self.save(
            Request {
                op: Op::Initialize,
                groups: n,
                rows: 0,
                columns: &self.constants,
                states: &[],
                ranges: &[],
            },
            Rows::Exact,
        )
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
        if total > 1_000_000
            || total < self.states.len()
            || ids.len() > 1_000_000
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
                for (a, p) in v.iter().zip(&d.params) {
                    if p.constant {
                        if argument_bytes(&ScalarValue::try_from_array(a, i)?)?
                            != self.call.options[0]
                        {
                            return Err(invalid());
                        }
                    } else {
                        if p.allowed.is_some() {
                            check_allowed(p, &ScalarValue::try_from_array(a, i)?)?
                        }
                        null |= a.is_null(i);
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
        // Keep previous states charged until every replacement, including
        // release of the last guest, has succeeded.
        let mut staged = self.states.clone();
        while staged.len() < total {
            staged.extend(self.initialize((total - staged.len()).min(8192))?);
        }
        let mut work = groups
            .iter()
            .map(|(&key, rows)| (key, rows.as_slice()))
            .collect::<Vec<_>>();
        while !work.is_empty() {
            let mut next = vec![];
            for batch in work.chunks(4096) {
                let mut offsets = vec![0];
                let mut rows = vec![];
                let mut inputs = vec![];
                let mut keys = vec![];
                let mut used = 0;
                for (key, indices) in batch {
                    let old = self.payload(&staged[*key].bytes)?;
                    if used + old.len() > 24 << 20 || rows.len() >= 8192 || inputs.len() >= 8192 {
                        next.push((*key, *indices));
                        continue;
                    }
                    used += old.len();
                    inputs.push(old);
                    keys.push(*key);
                    if let Some(a) = partial {
                        for (j, &i) in indices.iter().enumerate() {
                            let value = self.payload(a.value(i))?;
                            if inputs.len() >= 16384 || used + value.len() > 48 << 20 {
                                next.push((*key, &indices[j..]));
                                break;
                            }
                            inputs.push(value);
                            used += value.len();
                        }
                        offsets.push(inputs.len() as u32)
                    } else {
                        let count = indices.len().min(8192 - rows.len());
                        rows.extend_from_slice(&indices[..count]);
                        if count < indices.len() {
                            next.push((*key, &indices[count..]));
                        }
                        offsets.push(rows.len() as u32);
                    }
                }
                if keys.is_empty() {
                    continue;
                }
                let mut columns = vec![];
                let len = rows.len();
                if !merge {
                    for (a, p) in v.iter().zip(&d.params) {
                        if !p.constant {
                            columns.push(a.clone())
                        }
                    }
                }
                columns.extend(self.constants.iter().cloned());
                let saved = self.save(
                    Request {
                        op: if merge { Op::Merge } else { Op::Update },
                        groups: keys.len(),
                        rows: len,
                        columns: &columns,
                        states: &inputs,
                        ranges: &offsets,
                    },
                    Rows::Selected(&rows),
                )?;
                for (key, s) in keys.into_iter().zip(saved) {
                    staged[key] = s;
                }
            }
            work = next;
        }
        self.states = staged;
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
                .count();
            let (batch, rest) = remaining.split_at(n);
            remaining = rest;
            let bytes = batch
                .iter()
                .map(|s| self.payload(&s.bytes))
                .collect::<Result<Vec<_>>>()?;
            let Output::Column(array) = self.call.execute(
                Request {
                    op: Op::Finalize,
                    groups: batch.len(),
                    columns: &self.constants,
                    states: &bytes,
                    ranges: &[],
                    rows: 0,
                },
                Rows::Exact,
            )?
            else {
                return Err(invalid());
            };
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
        let states = emit.take_needed(&mut self.states);
        self.finish(&states)
    }
    fn state(&mut self, emit: EmitTo) -> Result<Vec<ArrayRef>> {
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
