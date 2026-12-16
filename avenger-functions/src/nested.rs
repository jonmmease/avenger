//! Encode arrays by offset and validity. On decode, collect each Arrow child
//! column once across the batch, including hidden children of null structs.
use super::*;
use datafusion::{
    arrow::{
        array::{new_empty_array, Array, ArrayRef, AsArray, ListArray, StructArray},
        buffer::{NullBuffer, OffsetBuffer},
    },
    common::{DataFusionError, ScalarValue},
};

pub const LIMIT: usize = 1_000_000;
fn invalid() -> DataFusionError {
    DataFusionError::Execution(
        "Invalid nested external function value or element limit exceeded".into(),
    )
}

pub struct Writer<'a> {
    pub bytes: &'a mut Vec<u8>,
    pub left: usize,
    pub normalize_floats: bool,
}
impl Writer<'_> {
    fn count(&mut self, n: usize) -> Result<()> {
        self.left = self.left.checked_sub(n).ok_or_else(invalid)?;
        Ok(())
    }
    pub fn scalar(&mut self, v: &ScalarValue) -> Result<()> {
        if v.is_null() {
            self.bytes.push(0);
            return Ok(());
        }
        if let ScalarValue::Int8(_)
        | ScalarValue::Int16(_)
        | ScalarValue::Int32(_)
        | ScalarValue::UInt8(_)
        | ScalarValue::UInt16(_)
        | ScalarValue::UInt32(_)
        | ScalarValue::UInt64(_) = v
        {
            let value = v.cast_to(&DataType::Int64)?;
            if value.is_null() {
                return Err(invalid());
            }
            return codec::encode(&value, self.bytes);
        }
        if matches!(v, ScalarValue::Float16(_) | ScalarValue::Float32(_)) {
            return self.scalar(&v.cast_to(&DataType::Float64)?);
        }
        match v {
            ScalarValue::Struct(_)
            | ScalarValue::List(_)
            | ScalarValue::LargeList(_)
            | ScalarValue::FixedSizeList(_)
            | ScalarValue::ListView(_)
            | ScalarValue::LargeListView(_) => self.cell(&v.to_array()?, 0),
            ScalarValue::Dictionary(_, inner) => self.scalar(inner),
            ScalarValue::Float64(Some(x)) if self.normalize_floats && *x == 0.0 => {
                codec::encode(&ScalarValue::Float64(Some(0.0)), self.bytes)
            }
            ScalarValue::Float64(Some(x)) if self.normalize_floats && x.is_nan() => {
                codec::encode(&ScalarValue::Float64(Some(f64::NAN)), self.bytes)
            }
            _ => codec::encode(v, self.bytes),
        }
    }
    pub fn cell(&mut self, a: &ArrayRef, i: usize) -> Result<()> {
        if a.is_null(i) {
            self.bytes.push(0);
            return Ok(());
        }
        let children = match a.data_type() {
            DataType::Struct(fields) => {
                self.count(fields.len())?;
                self.bytes.push(13);
                for col in a.as_struct().columns() {
                    self.cell(col, i)?;
                    if self.bytes.len() > MAX_BYTES {
                        return Err(invalid());
                    }
                }
                return Ok(());
            }
            DataType::List(_) => a.as_list::<i32>().value(i),
            DataType::LargeList(_) => a.as_list::<i64>().value(i),
            DataType::ListView(_) => a.as_list_view::<i32>().value(i),
            DataType::LargeListView(_) => a.as_list_view::<i64>().value(i),
            DataType::FixedSizeList(_, _) => a.as_fixed_size_list().value(i),
            DataType::Dictionary(..) => {
                let dict = a.as_any_dictionary();
                let key =
                    ScalarValue::try_from_array(dict.keys(), i)?.cast_to(&DataType::UInt64)?;
                let ScalarValue::UInt64(Some(index)) = key else {
                    return Err(invalid());
                };
                let index = usize::try_from(index).map_err(|_| invalid())?;
                if index >= dict.values().len() {
                    return Err(invalid());
                }
                return self.cell(dict.values(), index);
            }
            _ => return self.scalar(&ScalarValue::try_from_array(a, i)?),
        };
        self.count(children.len())?;
        self.bytes.push(12);
        self.bytes.extend((children.len() as u32).to_le_bytes());
        for j in 0..children.len() {
            self.cell(&children, j)?;
            if self.bytes.len() > MAX_BYTES {
                return Err(invalid());
            }
        }
        Ok(())
    }
}

pub enum Output<'a> {
    Leaf(&'a ValueType, Vec<ScalarValue>),
    List(Box<Output<'a>>, Vec<i32>, Vec<bool>),
    Struct(&'a ValueType, Vec<Output<'a>>, Vec<bool>),
}
impl<'a> Output<'a> {
    pub fn new(ty: &'a ValueType) -> Self {
        match ty {
            ValueType::Array(t) => Self::List(Box::new(Self::new(t)), vec![0], vec![]),
            ValueType::Struct(fields) => Self::Struct(
                ty,
                fields.iter().map(|(_, t)| Self::new(t)).collect(),
                vec![],
            ),
            _ => Self::Leaf(ty, vec![]),
        }
    }
    pub fn append(&mut self, input: &mut &[u8], left: &mut usize) -> Result<()> {
        if let Self::Leaf(t, values) = self {
            values.push(codec::decode(input, t)?);
            return Ok(());
        }
        let (&tag, rest) = input.split_first().ok_or_else(invalid)?;
        *input = rest;
        match self {
            Self::List(child, offsets, valid) if matches!(tag, 0 | 12) => {
                let n = if tag == 0 {
                    0
                } else {
                    let (bytes, rest) = input.split_at_checked(4).ok_or_else(invalid)?;
                    *input = rest;
                    u32::from_le_bytes(bytes.try_into().unwrap()) as usize
                };
                *left = left.checked_sub(n).ok_or_else(invalid)?;
                offsets.push(
                    offsets
                        .last()
                        .unwrap()
                        .checked_add(n as i32)
                        .ok_or_else(invalid)?,
                );
                valid.push(tag != 0);
                for _ in 0..n {
                    child.append(input, left)?;
                }
            }
            Self::Struct(_, columns, valid) if matches!(tag, 0 | 13) => {
                *left = left.checked_sub(columns.len()).ok_or_else(invalid)?;
                valid.push(tag != 0);
                for col in columns {
                    if tag == 0 {
                        col.append(&mut &[0][..], left)?;
                    } else {
                        col.append(input, left)?;
                    }
                }
            }
            _ => return Err(invalid()),
        }
        Ok(())
    }
    pub fn finish(self) -> Result<ArrayRef> {
        Ok(match self {
            Self::Leaf(t, values) if values.is_empty() => new_empty_array(&t.arrow()),
            Self::Leaf(_, values) => ScalarValue::iter_to_array(values)?,
            Self::List(child, offsets, valid) => {
                let values = child.finish()?;
                let field = Arc::new(Field::new("item", values.data_type().clone(), true));
                Arc::new(ListArray::try_new(
                    field,
                    OffsetBuffer::new(offsets.into()),
                    values,
                    Some(NullBuffer::from(valid)),
                )?)
            }
            Self::Struct(t, columns, valid) => {
                let DataType::Struct(fields) = t.arrow() else {
                    unreachable!()
                };
                let columns = columns
                    .into_iter()
                    .map(Self::finish)
                    .collect::<Result<_>>()?;
                Arc::new(StructArray::try_new(
                    fields,
                    columns,
                    Some(NullBuffer::from(valid)),
                )?)
            }
        })
    }
}
