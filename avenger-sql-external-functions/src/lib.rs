//! Host types, SQL constants and normalized Arrow buffers for external functions.
pub mod codec;
pub mod columnar;
mod decimal;
pub mod nested;
mod time;
use datafusion::{
    arrow::datatypes::{DataType, Field},
    common::{exec_err, Result},
};
use serde::{Deserialize, Serialize};
use std::{fmt, sync::Arc};
pub const MAX_BYTES: usize = 64 << 20;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Kind {
    Scalar,
    Aggregate,
    Window,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Parameter {
    pub name: String,
    pub ty: ValueType,
    pub constant: bool,
    pub allowed: Option<Vec<Vec<u8>>>,
}

/// SQL types as seen by guest functions. Physical Arrow layouts are resolved at invocation.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ValueType {
    Boolean,
    Int64,
    Float64,
    String,
    Numeric,
    BigNumeric,
    Bytes,
    Date,
    Timestamp,
    Array(Box<ValueType>),
    Struct(#[serde(deserialize_with = "read_fields")] Vec<(String, ValueType)>),
}

// Limit wide signatures while serde_json is decoding the publication. Its
// recursion limit also applies before the complete definition is validated.
fn read_fields<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Vec<(String, ValueType)>, D::Error> {
    struct Fields;
    impl<'de> serde::de::Visitor<'de> for Fields {
        type Value = Vec<(String, ValueType)>;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("named external function struct fields")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> std::result::Result<Self::Value, A::Error> {
            let mut fields = Vec::new();
            let mut left = 1023;
            while let Some((name, ty)) = seq.next_element::<(String, ValueType)>()? {
                ty.validate(2, &mut left)
                    .map_err(serde::de::Error::custom)?;
                fields.push((name, ty));
            }
            Ok(fields)
        }
    }
    d.deserialize_seq(Fields)
}

impl ValueType {
    pub fn arrow(&self) -> DataType {
        match self {
            Self::Boolean => DataType::Boolean,
            Self::Int64 => DataType::Int64,
            Self::Float64 => DataType::Float64,
            Self::Numeric => DataType::Decimal128(38, 9),
            Self::BigNumeric => DataType::Decimal256(76, 38),
            Self::Bytes => DataType::Binary,
            Self::Date => DataType::Date32,
            Self::Timestamp => DataType::Timestamp(
                datafusion::arrow::datatypes::TimeUnit::Microsecond,
                Some("UTC".into()),
            ),
            Self::Array(t) => DataType::List(Arc::new(Field::new("item", t.arrow(), true))),
            Self::Struct(fields) => DataType::Struct(
                fields
                    .iter()
                    .map(|(name, t)| Field::new(name, t.arrow(), true))
                    .collect(),
            ),
            Self::String => DataType::Utf8View,
        }
    }

    pub fn validate(&self, depth: usize, left: &mut usize) -> Result<()> {
        if depth > 32 || *left == 0 {
            return exec_err!("external function signature exceeds nesting or field limit");
        }
        *left -= 1;
        match self {
            Self::Array(t) => {
                if matches!(**t, Self::Array(_)) {
                    return exec_err!(
                        "external function SQL arrays cannot directly contain arrays"
                    );
                }
                t.validate(depth + 1, left)?;
            }
            Self::Struct(fields) => {
                let mut seen = std::collections::HashSet::new();
                if fields.is_empty() {
                    return exec_err!("Empty external function struct");
                }
                for (name, t) in fields {
                    if name.is_empty() || !seen.insert(name.to_ascii_lowercase()) {
                        return exec_err!("external function structs require unique named fields");
                    }
                    t.validate(depth + 1, left)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    pub fn accepts(&self, physical: &DataType) -> bool {
        if let DataType::Dictionary(_, value) = physical {
            return self.accepts(value);
        }
        match self {
            Self::Array(element) => match physical {
                DataType::List(f)
                | DataType::LargeList(f)
                | DataType::ListView(f)
                | DataType::LargeListView(f)
                | DataType::FixedSizeList(f, _) => element.accepts(f.data_type()),
                _ => false,
            },
            Self::Struct(fields) => {
                matches!(physical,DataType::Struct(cols) if cols.len()==fields.len() && fields.iter().zip(cols).all(|((_,t),c)| t.accepts(c.data_type())))
            }
            Self::Int64 => physical.is_integer(),
            Self::Float64 => physical.is_floating(),
            Self::Numeric => matches!(
                physical,
                DataType::Decimal32(..) | DataType::Decimal64(..) | DataType::Decimal128(..)
            ),
            Self::BigNumeric => matches!(physical, DataType::Decimal256(..)),
            Self::Bytes => matches!(
                physical,
                DataType::Binary
                    | DataType::BinaryView
                    | DataType::LargeBinary
                    | DataType::FixedSizeBinary(_)
            ),
            Self::Date => matches!(physical, DataType::Date32 | DataType::Date64),
            Self::Timestamp => matches!(physical, DataType::Timestamp(_, Some(_))),
            Self::String => matches!(
                physical,
                DataType::Utf8 | DataType::LargeUtf8 | DataType::Utf8View
            ),
            _ => self.arrow() == *physical,
        }
    }
}
mod options;
pub use options::*;
pub mod visit;
use std::sync::atomic::{AtomicUsize, Ordering};
/// One operation spans all guest calls, partitions and aggregation stages.
#[derive(Clone, Debug)]
pub struct Budget {
    pub state_bytes: Arc<std::sync::atomic::AtomicUsize>,
    pub cancelled: Arc<std::sync::atomic::AtomicBool>,
    #[cfg(not(target_arch = "wasm32"))]
    pub start: Arc<std::sync::OnceLock<std::time::Instant>>,
}
impl Default for Budget {
    fn default() -> Self {
        Self {
            state_bytes: Default::default(),
            cancelled: Default::default(),
            #[cfg(not(target_arch = "wasm32"))]
            start: Default::default(),
        }
    }
}

/// All accumulators of an operation share this budget. Keep the charge
/// with the bytes through staging, rollback, partial emission and drop.
#[derive(Debug)]
pub struct Saved {
    pub bytes: Vec<u8>,
    charged: usize,
    total: Arc<AtomicUsize>,
}
impl Saved {
    pub fn new(bytes: Vec<u8>, total: &Arc<AtomicUsize>) -> Result<Arc<Self>> {
        if total
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                n.checked_add(bytes.capacity())
                    .filter(|&sum| sum <= MAX_BYTES)
            })
            .is_err()
        {
            return exec_err!("External aggregate states exceed 64 MiB per operation");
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
