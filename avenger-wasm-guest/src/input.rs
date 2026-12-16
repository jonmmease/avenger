use super::*;
use abi::Op;
use arrow_buffer::{BooleanBuffer, Buffer, NullBuffer, OffsetBuffer, ScalarBuffer};
use std::ptr::NonNull;

pub struct Call {
    pub op: Op,
    pub rows: usize,
    pub groups: usize,
    pub columns: Vec<Option<ArrayRef>>,
    pub ranges: Vec<usize>,
    pub states: Vec<Vec<u8>>,
}
impl Call {
    pub fn arg(&self, index: usize) -> &ArrayRef {
        self.columns[index].as_ref().unwrap()
    }
    pub fn read(input: &Arc<Vec<u128>>, kind: &str, schema: &[(DataType, bool)]) -> Result<Self> {
        let reader = Reader(input);
        let root = input.as_ptr() as usize;
        let w = |i| reader.word(root, i);
        let op = Op::from_word(w(0) as u32).ok_or("unknown operation")?;
        let rows = w(1);
        let groups = w(2);
        let count = w(6);
        assert_eq!(schema.len(), w(3));
        assert!(rows <= 1_000_000 && groups <= 1_000_000 && count <= 1_000_000);
        assert_eq!(
            kind,
            match op {
                Op::Scalar => "Scalar",
                Op::Partition => "Window",
                _ => "Aggregate",
            }
        );
        assert_eq!(groups != 0, kind == "Aggregate");
        assert!(op.columns() || rows == 0);
        let columns = schema
            .iter()
            .enumerate()
            .map(|(i, (t, c))| {
                let ptr = reader.word(w(4), i);
                if !*c && !op.columns() {
                    assert_eq!(ptr, 0);
                    None
                } else {
                    Some(reader.array(ptr, t, if *c { 1 } else { rows }))
                }
            })
            .collect();
        let ranges = if matches!(op, Op::Update | Op::Merge) {
            reader.offsets(w(5), groups, if op == Op::Update { rows } else { count })
        } else {
            vec![]
        };
        match op {
            Op::Update | Op::Finalize => assert_eq!(count, groups),
            Op::Merge => (),
            _ => assert_eq!(count, 0),
        }
        let mut states = Vec::with_capacity(count);
        if count > 0 {
            let offsets = reader.offsets(w(7), count, w(9));
            let bytes = reader.span(w(8), w(9));
            for pair in offsets.windows(2) {
                assert!(pair[1] - pair[0] <= abi::STATE_LIMIT);
                states.push(bytes[pair[0]..pair[1]].to_vec());
            }
        }
        Ok(Self {
            op,
            rows,
            groups,
            columns,
            ranges,
            states,
        })
    }
}

struct Reader<'a>(&'a Arc<Vec<u128>>);
impl Reader<'_> {
    fn span(&self, p: usize, len: usize) -> &[u8] {
        if len == 0 {
            return &[];
        }
        let start = p.checked_sub(self.0.as_ptr() as usize).unwrap();
        // The host filled this zero-initialized allocation before entry. The
        // allocation stays immutable while any input buffer refers to it.
        let all =
            unsafe { std::slice::from_raw_parts(self.0.as_ptr().cast::<u8>(), self.0.len() * 16) };
        &all[start..][..len]
    }
    fn word(&self, p: usize, i: usize) -> usize {
        let pos = p.checked_add(i * 4).unwrap();
        u32::from_le_bytes(self.span(pos, 4).try_into().unwrap()) as usize
    }
    fn offsets(&self, p: usize, n: usize, end: usize) -> Vec<usize> {
        let v = (0..=n).map(|i| self.word(p, i)).collect::<Vec<_>>();
        assert!(v[0] == 0 && v.is_sorted() && v[n] == end);
        v
    }
    fn buffer(&self, p: usize, len: usize) -> Buffer {
        if len == 0 {
            return Buffer::default();
        }
        let bytes = self.span(p, len);
        // The checked slice supplies provenance. Every Arrow clone retains
        // this owner, even after the original column is dropped.
        unsafe { Buffer::from_custom_allocation(NonNull::from(bytes).cast(), len, self.0.clone()) }
    }
    fn array(&self, p: usize, t: &DataType, n: usize) -> ArrayRef {
        assert!(n <= abi::FRAME_LIMIT * 8);
        let w = |i| self.word(p, i);
        assert_eq!(w(0), n);
        assert!(w(2) <= n);
        assert_eq!(
            w(6),
            match t {
                DataType::Utf8 | DataType::Binary => 3,
                DataType::Struct(_) => 1,
                _ => 2,
            }
        );
        assert_eq!(
            w(8),
            match t {
                DataType::List(_) => 1,
                DataType::Struct(f) => f.len(),
                _ => 0,
            }
        );
        let b = |i| self.word(w(10), i);
        let child = |i| self.word(w(11), i);
        let bitmap = |i| BooleanBuffer::new(self.buffer(b(i), n.div_ceil(8)), 0, n);
        let mask = (w(2) > 0).then(|| NullBuffer::new(bitmap(0)));
        let offsets = || {
            OffsetBuffer::new(ScalarBuffer::<i32>::new(
                self.buffer(b(1), (n + 1).checked_mul(4).unwrap()),
                0,
                n + 1,
            ))
        };
        macro_rules! primitive {
            ($a:ty,$width:literal) => {
                <$a>::new(
                    ScalarBuffer::new(self.buffer(b(1), n.checked_mul($width).unwrap()), 0, n),
                    mask,
                )
            };
        }
        use DataType::*;
        match t {
            Int64 => Arc::new(primitive!(Int64Array, 8)),
            Float64 => Arc::new(primitive!(Float64Array, 8)),
            Date32 => Arc::new(primitive!(Date32Array, 4)),
            Timestamp(..) => {
                Arc::new(primitive!(TimestampMicrosecondArray, 8).with_timezone("UTC"))
            }
            Decimal128(..) => Arc::new(
                primitive!(Decimal128Array, 16)
                    .with_precision_and_scale(38, 9)
                    .unwrap(),
            ),
            Decimal256(..) => Arc::new(
                primitive!(Decimal256Array, 32)
                    .with_precision_and_scale(76, 38)
                    .unwrap(),
            ),
            Boolean => Arc::new(BooleanArray::new(bitmap(1), mask)),
            Utf8 | Binary => {
                let offsets = offsets();
                let data = self.buffer(b(2), offsets[n] as usize);
                if t == &Utf8 {
                    Arc::new(StringArray::new(offsets, data, mask))
                } else {
                    Arc::new(BinaryArray::new(offsets, data, mask))
                }
            }
            List(field) => {
                let offsets = offsets();
                let values = self.array(child(0), field.data_type(), offsets[n] as usize);
                Arc::new(ListArray::new(field.clone(), offsets, values, mask))
            }
            Struct(fields) => {
                let columns = fields
                    .iter()
                    .enumerate()
                    .map(|(i, f)| self.array(child(i), f.data_type(), n))
                    .collect();
                Arc::new(StructArray::new(fields.clone(), columns, mask))
            }
            _ => panic!("unsupported guest type"),
        }
    }
}
