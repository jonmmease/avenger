//! Preorder traversal follows the declared schema. A null struct masks
//! every child. A null list contributes no child positions at all.
use super::*;
use datafusion::common::ScalarValue;

pub const HIDDEN: usize = usize::MAX;

pub fn nodes(ty: &ValueType) -> usize {
    match ty {
        ValueType::Array(child) => 1 + nodes(child),
        ValueType::Struct(fields) => 1 + fields.iter().map(|(_, t)| nodes(t)).sum::<usize>(),
        _ => 1,
    }
}

pub struct Tree {
    pub buffers: Vec<Buffers>,
    pub left: usize,
    pub bytes: usize,
}

impl Tree {
    fn store(&mut self, b: Buffers) -> Result<()> {
        let size = b.validity.len() + b.offsets.len() + b.values.len();
        self.bytes = self.bytes.checked_sub(size).ok_or_else(invalid)?;
        self.buffers.push(b);
        Ok(())
    }

    pub fn gather(&mut self, ty: &ValueType, a: &ArrayRef, s: &Selection<'_>) -> Result<()> {
        self.gather_inner(ty, a, s, crate::MAX_BYTES)
    }

    fn gather_inner(
        &mut self,
        ty: &ValueType,
        a: &ArrayRef,
        s: &Selection<'_>,
        scratch: usize,
    ) -> Result<()> {
        let remaining = |n: usize| {
            scratch
                .checked_sub(n.checked_mul(8).ok_or_else(invalid)?)
                .ok_or_else(invalid)
        };
        if s.start
            .checked_add(s.len)
            .is_none_or(|end| end > s.rows.map_or(a.len(), |r| r.len()))
            || !ty.accepts(a.data_type())
            || (0..s.len).any(|i| s.index(i) != HIDDEN && s.index(i) >= a.len())
        {
            return Err(invalid());
        }
        if let DataType::Dictionary(..) = a.data_type() {
            let dict = a.as_any_dictionary();
            let scratch = remaining(s.len)?;
            let mut rows = Vec::with_capacity(s.len);
            for i in 0..s.len {
                let j = s.index(i);
                if j == HIDDEN || a.is_null(j) {
                    rows.push(HIDDEN);
                    continue;
                }
                let key =
                    ScalarValue::try_from_array(dict.keys(), j)?.cast_to(&DataType::UInt64)?;
                let ScalarValue::UInt64(Some(k)) = key else {
                    return Err(invalid());
                };
                let k = usize::try_from(k).map_err(|_| invalid())?;
                if k >= dict.values().len() {
                    return Err(invalid());
                }
                rows.push(k);
            }
            return self.gather_inner(ty, dict.values(), &Selection::from_rows(&rows), scratch);
        }
        let mut b = Buffers::gather(ty, a, s, self.bytes)?;
        match ty {
            ValueType::Struct(fields) => {
                self.left = self
                    .left
                    .checked_sub(s.len.checked_mul(fields.len()).ok_or_else(invalid)?)
                    .ok_or_else(invalid)?;
                if b.nulls == 0 {
                    self.store(b)?;
                    for ((_, t), col) in fields.iter().zip(a.as_struct().columns()) {
                        self.gather_inner(t, col, s, scratch)?;
                    }
                    return Ok(());
                }
                let scratch = remaining(s.len)?;
                let rows = (0..s.len)
                    .map(|i| {
                        if b.nulls == 0 || bit(&b.validity, i) {
                            s.index(i)
                        } else {
                            HIDDEN
                        }
                    })
                    .collect::<Vec<_>>();
                self.store(b)?;
                for ((_, t), col) in fields.iter().zip(a.as_struct().columns()) {
                    self.gather_inner(t, col, &Selection::from_rows(&rows), scratch)?;
                }
            }
            ValueType::Array(child) => {
                if s.len >= self.bytes.saturating_sub(b.validity.len()) / 4 {
                    return Err(invalid());
                }
                let mut rows = Vec::new();
                let mut count = 0usize;
                let mut contiguous = true;
                let mut first = 0usize;
                b.offsets.reserve_exact((s.len + 1) * 4);
                b.offsets.extend(0i32.to_le_bytes());
                // Views can overlap or go backwards. Gather only referenced spans,
                // charging repeated child positions before expanding them.
                macro_rules! list {
                    ($a:expr,$span:expr) => {{
                        let list = $a;
                        for emit in [false, true] {
                            if emit {
                                if minimum(child, count)?
                                    > self
                                        .bytes
                                        .saturating_sub(b.offsets.len() + b.validity.len())
                                {
                                    return Err(invalid());
                                }
                                if contiguous {
                                    break;
                                }
                                remaining(count)?;
                                rows.reserve_exact(count);
                            }
                            for i in 0..s.len {
                                if b.nulls == 0 || bit(&b.validity, i) {
                                    let row = s.index(i);
                                    let (start, len) = ($span)(list, row);
                                    let start = usize::try_from(start).map_err(|_| invalid())?;
                                    let len = usize::try_from(len).map_err(|_| invalid())?;
                                    let end = start.checked_add(len).ok_or_else(invalid)?;
                                    if end > list.values().len() {
                                        return Err(invalid());
                                    }
                                    if emit {
                                        rows.extend(start..end);
                                        continue;
                                    }
                                    self.left = self.left.checked_sub(len).ok_or_else(invalid)?;
                                    if len > 0 {
                                        if count == 0 {
                                            first = start;
                                        }
                                        contiguous &= first.checked_add(count) == Some(start);
                                    }
                                    count = count
                                        .checked_add(len)
                                        .filter(|&n| n <= i32::MAX as usize)
                                        .ok_or_else(invalid)?;
                                }
                                if !emit {
                                    b.offsets.extend((count as i32).to_le_bytes());
                                }
                            }
                        }
                        list.values()
                    }};
                }
                use datafusion::arrow::array::*;
                let child_array = match a.data_type() {
                    DataType::List(_) => list!(a.as_list::<i32>(), |l: &ListArray, i| (
                        l.value_offsets()[i],
                        l.value_length(i)
                    )),
                    DataType::LargeList(_) => list!(a.as_list::<i64>(), |l: &LargeListArray, i| (
                        l.value_offsets()[i],
                        l.value_length(i)
                    )),
                    DataType::ListView(_) => list!(
                        a.as_list_view::<i32>(),
                        |l: &ListViewArray, i| (l.value_offsets()[i], l.value_sizes()[i])
                    ),
                    DataType::LargeListView(_) => list!(
                        a.as_list_view::<i64>(),
                        |l: &LargeListViewArray, i| (l.value_offsets()[i], l.value_sizes()[i])
                    ),
                    DataType::FixedSizeList(_, _) => list!(
                        a.as_fixed_size_list(),
                        |l: &FixedSizeListArray, i| (l.value_offset(i), l.value_length())
                    ),
                    _ => return Err(invalid()),
                };
                self.store(b)?;
                if contiguous {
                    self.gather_inner(
                        child,
                        child_array,
                        &Selection {
                            start: first,
                            len: count,
                            rows: None,
                        },
                        scratch,
                    )?;
                } else {
                    self.gather_inner(
                        child,
                        child_array,
                        &Selection::from_rows(&rows),
                        remaining(count)?,
                    )?;
                }
            }
            _ => self.store(b)?,
        }
        Ok(())
    }
}
impl<'a> Selection<'a> {
    fn from_rows(rows: &'a [usize]) -> Self {
        Self {
            start: 0,
            len: rows.len(),
            rows: Some(rows),
        }
    }
}

fn minimum(ty: &ValueType, n: usize) -> Result<usize> {
    use ValueType::*;
    let width = match ty {
        Boolean => return Ok(n.div_ceil(8)),
        Struct(fields) => {
            return fields.iter().try_fold(0usize, |total, (_, t)| {
                total.checked_add(minimum(t, n)?).ok_or_else(invalid)
            })
        }
        String | Bytes | Array(_) => {
            return n
                .checked_add(1)
                .and_then(|v| v.checked_mul(4))
                .ok_or_else(invalid)
        }
        Numeric => 16,
        BigNumeric => 32,
        Date => 4,
        _ => 8,
    };
    n.checked_mul(width).ok_or_else(invalid)
}
