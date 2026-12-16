//! Build a relocatable request. Decode the reply while the guest is stopped.
use super::*;
use abi::{Op, FRAME_LIMIT};
use avenger_sql_external_functions::columnar::{self, Buffers, Selection, Tree};
use datafusion::arrow::{
    array::{ArrayRef, ListArray, StructArray},
    buffer::{NullBuffer, OffsetBuffer},
    datatypes::DataType,
};

pub struct Request<'a> {
    pub op: Op,
    pub rows: usize,
    pub columns: &'a [ArrayRef],
    pub groups: usize,
    pub ranges: &'a [u32],
    pub states: &'a [&'a [u8]],
}

#[derive(Debug)]
pub enum Output {
    Column(ArrayRef),
    States(Vec<Vec<u8>>),
}

pub struct Frame {
    bytes: Vec<u8>,
    pointers: Option<Vec<usize>>,
    op: Op,
    count: usize,
    pub(crate) output: ValueType,
}

fn word(bytes: &[u8], index: usize) -> usize {
    u32::from_le_bytes(bytes[index * 4..][..4].try_into().unwrap()) as usize
}

pub(crate) enum Rows<'a> {
    Exact,
    Selected(&'a [usize]),
    Broadcast(&'a [bool]),
}
impl Frame {
    pub fn build(entry: (usize, &super::Signature), r: Request<'_>) -> Result<Self> {
        Self::gather(entry, r, Rows::Exact)
    }
    // Gather directly from original Arrow storage. In particular, a repeated
    // scalar or dictionary key can expand beyond the transfer budget.
    pub(crate) fn gather(
        entry: (usize, &super::Signature),
        r: Request<'_>,
        selection: Rows<'_>,
    ) -> Result<Self> {
        let (index, m) = entry;
        let mut left = 1024;
        m.output.validate(1, &mut left)?;
        for arg in &m.inputs {
            arg.ty.validate(1, &mut left)?;
        }
        let kind = match r.op {
            Op::Scalar => Kind::Scalar,
            Op::Partition => Kind::Window,
            _ => Kind::Aggregate,
        };
        let aggregate = kind == Kind::Aggregate;
        let ranged = matches!(r.op, Op::Update | Op::Merge);
        if (kind == Kind::Scalar && m.inputs.iter().any(|a| a.constant))
            || m.kind != kind
            || r.rows > 1_000_000
            || r.groups > 1_000_000
            || aggregate != (r.groups > 0)
            || (!r.op.columns() && r.rows != 0)
            || (if ranged {
                r.ranges.len() != r.groups + 1
                    || r.ranges[0] != 0
                    || !r.ranges.is_sorted()
                    || r.ranges[r.groups] as usize
                        != if r.op == Op::Update {
                            r.rows
                        } else {
                            r.states.len()
                        }
            } else {
                !r.ranges.is_empty()
            })
            || (match r.op {
                Op::Update | Op::Finalize => r.states.len() != r.groups,
                Op::Merge => r.states.len() > 1_000_000,
                _ => !r.states.is_empty(),
            })
            || r.columns.len()
                != m.inputs
                    .iter()
                    .filter(|p| p.constant || r.op.columns())
                    .count()
        {
            return Err(invalid());
        }
        let mut f = Self {
            bytes: vec![0; abi::REQUEST],
            pointers: Some(vec![]),
            op: r.op,
            count: if aggregate { r.groups } else { r.rows },
            output: m.output.clone(),
        };
        f.set(0, r.op as usize);
        f.set(4, r.rows);
        f.set(8, r.groups);
        f.set(12, m.inputs.len());
        let args = f.reserve(4 * m.inputs.len())?;
        f.link(16, args);
        let mut cols = r.columns.iter();
        for (i, p) in m.inputs.iter().enumerate() {
            if !p.constant && !r.op.columns() {
                continue;
            }
            let a = cols.next().ok_or_else(invalid)?;
            let len = if p.constant { 1 } else { r.rows };
            let repeat;
            let rows = match &selection {
                Rows::Selected(rows) if !p.constant => Some(*rows),
                Rows::Broadcast(flags) if !p.constant && flags[i] => {
                    repeat = vec![0; len];
                    Some(repeat.as_slice())
                }
                _ => None,
            };
            if rows.map_or(a.len(), |v| v.len()) != len {
                return Err(invalid());
            }
            let mut tree = Tree {
                buffers: vec![],
                left: usize::MAX,
                bytes: FRAME_LIMIT - f.bytes.len(),
            };
            tree.gather(
                &p.ty,
                a,
                &Selection {
                    start: 0,
                    len,
                    rows,
                },
            )?;
            let d = f.column(&p.ty, &mut tree.buffers.into_iter())?;
            f.link(args + 4 * i, d);
        }
        let ranges = f.reserve(r.ranges.len() * 4)?;
        f.link(20, ranges);
        for (i, v) in r.ranges.iter().enumerate() {
            f.set(ranges + 4 * i, *v as usize)
        }
        f.set(24, r.states.len());
        f.set(40, index);
        if !r.states.is_empty() {
            let offsets = f.reserve((r.states.len() + 1) * 4)?;
            f.link(28, offsets);
            let mut total = 0;
            for (i, s) in r.states.iter().enumerate() {
                if s.len() > abi::STATE_LIMIT || s.len() > FRAME_LIMIT - total {
                    return Err(invalid());
                }
                total += s.len();
                f.set(offsets + 4 * (i + 1), total);
            }
            let mut pos = f.reserve(total)?;
            f.link(32, pos);
            f.set(36, total);
            for s in r.states {
                f.bytes[pos..pos + s.len()].copy_from_slice(s);
                pos += s.len();
            }
        }
        Ok(f)
    }
    pub fn size(&self) -> u32 {
        self.bytes.len() as u32
    }
    pub fn relocate(&mut self, address: u32) -> Result<&[u8]> {
        if address == 0
            || !address.is_multiple_of(16)
            || address as u64 + self.bytes.len() as u64 > abi::MEMORY_PAGES * 65536
        {
            return Err(invalid());
        }
        for i in self.pointers.take().ok_or_else(invalid)? {
            self.set(i, word(&self.bytes, i / 4) + address as usize)
        }
        Ok(&self.bytes)
    }
    fn reserve(&mut self, size: usize) -> Result<usize> {
        if size == 0 {
            return Ok(0);
        }
        let start = self.bytes.len().next_multiple_of(16);
        if size > FRAME_LIMIT - start {
            return Err(invalid());
        }
        self.bytes.resize(start + size, 0);
        Ok(start)
    }
    fn set(&mut self, at: usize, value: usize) {
        self.bytes[at..at + 4].copy_from_slice(&(value as u32).to_le_bytes())
    }
    fn link(&mut self, at: usize, value: usize) {
        if value != 0 {
            self.set(at, value);
            self.pointers.as_mut().unwrap().push(at)
        }
    }
    fn column(
        &mut self,
        ty: &ValueType,
        tree: &mut impl Iterator<Item = Buffers>,
    ) -> Result<usize> {
        let b = tree.next().ok_or_else(invalid)?;
        let d = self.reserve(abi::DESCRIPTOR)?;
        let (nb, nc) = shape(ty);
        self.set(d, b.len);
        self.set(d + 8, b.nulls);
        self.set(d + 24, nb);
        self.set(d + 32, nc);
        let buffers = self.reserve(4 * nb)?;
        self.link(d + 40, buffers);
        let children = self.reserve(4 * nc)?;
        self.link(d + 44, children);
        for (i, data) in [
            &b.validity,
            if b.offsets.is_empty() {
                &b.values
            } else {
                &b.offsets
            },
            &b.values,
        ]
        .into_iter()
        .take(nb)
        .enumerate()
        {
            let start = self.reserve(data.len())?;
            self.link(buffers + 4 * i, start);
            self.bytes[start..start + data.len()].copy_from_slice(data);
        }
        match ty {
            ValueType::Array(child) => {
                let pos = self.column(child, tree)?;
                self.link(children, pos);
            }
            ValueType::Struct(fields) => {
                for (i, (_, t)) in fields.iter().enumerate() {
                    let pos = self.column(t, tree)?;
                    self.link(children + 4 * i, pos);
                }
            }
            _ => {}
        }
        Ok(d)
    }
    pub fn decode(&self, memory: &impl Memory, address: u32) -> Result<Output> {
        let mut r = Reader {
            memory,
            left: FRAME_LIMIT,
        };
        let reply = r.read(address as usize, abi::REPLY, 4)?;
        let w = |i| word(&reply, i);
        if reply[20..].iter().any(|b| *b != 0) {
            return Err(invalid());
        }
        match w(0) as u32 {
            abi::ERROR if w(1) > 0 && w(3) <= abi::MESSAGE_LIMIT && w(4) == 0 => {
                let bytes = r.read(w(2), w(3), 1)?;
                exec_err!(
                    "Wasm guest error {}: {}",
                    w(1),
                    std::str::from_utf8(&bytes).map_err(|_| invalid())?
                )
            }
            abi::ARRAY
                if !self.op.returns_states() && w(1) == self.count && w(3) == 0 && w(4) == 0 =>
            {
                Ok(Output::Column(r.column(
                    &self.output,
                    self.count,
                    w(2),
                    None,
                )?))
            }
            abi::STATES if self.op.returns_states() && w(1) == self.count => {
                let offsets = r.read(w(2), (self.count + 1) * 4, 4)?;
                if word(&offsets, 0) != 0 || word(&offsets, self.count) != w(4) {
                    return Err(invalid());
                }
                let data = r.read(w(3), w(4), 1)?;
                let mut states = Vec::with_capacity(self.count);
                for i in 0..self.count {
                    let span = data
                        .get(word(&offsets, i)..word(&offsets, i + 1))
                        .ok_or_else(invalid)?;
                    if span.len() > abi::STATE_LIMIT {
                        return Err(invalid());
                    }
                    states.push(span.to_vec());
                }
                Ok(Output::States(states))
            }
            _ => Err(invalid()),
        }
    }
}
fn shape(ty: &ValueType) -> (usize, usize) {
    match ty {
        ValueType::Array(_) => (2, 1),
        ValueType::Struct(fields) => (1, fields.len()),
        ValueType::Bytes | ValueType::String => (3, 0),
        _ => (2, 0),
    }
}

/// The engine must keep memory stable until decode returns.
pub trait Memory {
    fn size(&self) -> usize;
    fn copy(&self, start: usize, out: &mut [u8]) -> Result<()>;
}
impl Memory for &[u8] {
    fn size(&self) -> usize {
        self.len()
    }
    fn copy(&self, start: usize, out: &mut [u8]) -> Result<()> {
        out.copy_from_slice(
            self.get(start..)
                .and_then(|s| s.get(..out.len()))
                .ok_or_else(invalid)?,
        );
        Ok(())
    }
}
struct Reader<'a, M> {
    memory: &'a M,
    left: usize,
}
impl<M: Memory> Reader<'_, M> {
    fn read(&mut self, pos: usize, n: usize, align: usize) -> Result<Vec<u8>> {
        self.left = self.left.checked_sub(n).ok_or_else(invalid)?;
        if (n == 0) != (pos == 0)
            || !pos.is_multiple_of(align)
            || pos
                .checked_add(n)
                .is_none_or(|end| end > self.memory.size())
        {
            return Err(invalid());
        }
        let mut bytes = vec![0; n];
        if n > 0 {
            self.memory.copy(pos, &mut bytes)?;
        }
        Ok(bytes)
    }
    fn column(
        &mut self,
        ty: &ValueType,
        n: usize,
        d: usize,
        parent: Option<&NullBuffer>,
    ) -> Result<ArrayRef> {
        use ValueType::*;
        let desc = self.read(d, abi::DESCRIPTOR, 8)?;
        let w = |i| word(&desc, i);
        let (nb, nc) = shape(ty);
        if n > FRAME_LIMIT * 8
            || w(0) != n
            || w(2) > n
            || w(6) != nb
            || w(8) != nc
            || [1, 3, 4, 5, 7, 9, 12, 13, 14, 15]
                .iter()
                .any(|i| w(*i) != 0)
        {
            return Err(invalid());
        }
        let buffers = self.read(w(10), nb * 4, 4)?;
        let children = self.read(w(11), nc * 4, 4)?;
        let buf = |i| word(&buffers, i);
        let bits = self.read(buf(0), if w(2) == 0 { 0 } else { n.div_ceil(8) }, 1)?;
        let nulls = columnar::validity(&bits, n, w(2))?;
        if let Some(mask) = parent {
            if !nulls.as_ref().is_some_and(|v| v.contains(mask)) {
                return Err(invalid());
            }
        }
        if let Struct(fields) = ty {
            let arrays = fields
                .iter()
                .enumerate()
                .map(|(i, (_, t))| self.column(t, n, word(&children, i), nulls.as_ref()))
                .collect::<Result<Vec<_>>>()?;
            let DataType::Struct(schema) = ty.arrow() else {
                unreachable!()
            };
            return Ok(Arc::new(StructArray::try_new(schema, arrays, nulls)?));
        }
        if matches!(ty, Array(_) | String | Bytes) {
            if n >= FRAME_LIMIT / 4 {
                return Err(invalid());
            }
            let offsets = self.read(buf(1), (n + 1) * 4, 4)?;
            let len = word(&offsets, n);
            if word(&offsets, 0) != 0 || len > i32::MAX as usize {
                return Err(invalid());
            }
            if let Array(child) = ty {
                let mut indices = Vec::with_capacity(n + 1);
                indices.push(0i32);
                for i in 0..n {
                    let end = word(&offsets, i + 1);
                    if end > len
                        || end < indices[i] as usize
                        || (nulls.as_ref().is_some_and(|v| v.is_null(i))
                            && end != indices[i] as usize)
                    {
                        return Err(invalid());
                    }
                    indices.push(end as i32);
                }
                let values = self.column(child, len, word(&children, 0), None)?;
                let DataType::List(field) = ty.arrow() else {
                    unreachable!()
                };
                return Ok(Arc::new(ListArray::try_new(
                    field,
                    OffsetBuffer::new(indices.into()),
                    values,
                    nulls,
                )?));
            }
            // Utf8View uses 16 bytes per row even for empty strings.
            if ty == &String {
                self.left = self.left.checked_sub(n * 12).ok_or_else(invalid)?;
            }
            let data = self.read(buf(2), len, 1)?;
            return columnar::array(ty, n, nulls, &offsets, &data);
        }
        let width: usize = match ty {
            Boolean => 1,
            Date => 4,
            Numeric => 16,
            BigNumeric => 32,
            _ => 8,
        };
        let len = if ty == &Boolean {
            n.div_ceil(8)
        } else {
            n.checked_mul(width).ok_or_else(invalid)?
        };
        let data = self.read(buf(1), len, width.min(16))?;
        columnar::array(ty, n, nulls, &[], &data)
    }
}
