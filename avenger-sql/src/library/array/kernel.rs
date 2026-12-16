//! Per-row array operations. Keep scalar lists as one list per batch. In
//! particular, a constant list of search candidates need only be read once.
use crate::library::error::value_err;
use std::{cmp::Ordering, ops::Range, sync::Arc};

use datafusion::{
    arrow::{
        array::{
            make_comparator, new_empty_array, Array, ArrayRef, AsArray, BooleanArray, Int64Array,
            ListArray, UInt32Array,
        },
        buffer::{NullBuffer, OffsetBuffer},
        compute::take,
        datatypes::{DataType, FieldRef, Float16Type, Float32Type, Float64Type, Int64Type},
    },
    common::{exec_err, Result},
    logical_expr::{
        ColumnarValue, Expr, ScalarFunctionArgs, ScalarUDF, ScalarUDFImpl, Signature, Volatility,
    },
};

use super::super::{cast, columnar, subquery::sql_equal, Call, CallError, Ty};
use Op::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Op {
    First,
    Last,
    Slice,
    FirstN,
    LastN,
    RemoveFirstN,
    RemoveLastN,
    Includes,
    Any,
    All,
    Find,
    Offset,
    FindAll,
    Offsets,
    Min,
    Max,
    Sum,
    Avg,
    Bucket,
    Distinct,
    IsDistinct,
}

impl Op {
    const NAMES: &'static [(Self, &'static str)] = &[
        (First, "ARRAY_FIRST"),
        (Last, "ARRAY_LAST"),
        (Slice, "ARRAY_SLICE"),
        (FirstN, "ARRAY_FIRST_N"),
        (LastN, "ARRAY_LAST_N"),
        (RemoveFirstN, "ARRAY_REMOVE_FIRST_N"),
        (RemoveLastN, "ARRAY_REMOVE_LAST_N"),
        (Includes, "ARRAY_INCLUDES"),
        (Any, "ARRAY_INCLUDES_ANY"),
        (All, "ARRAY_INCLUDES_ALL"),
        (Find, "ARRAY_FIND"),
        (Offset, "ARRAY_OFFSET"),
        (FindAll, "ARRAY_FIND_ALL"),
        (Offsets, "ARRAY_OFFSETS"),
        (Min, "ARRAY_MIN"),
        (Max, "ARRAY_MAX"),
        (Sum, "ARRAY_SUM"),
        (Avg, "ARRAY_AVG"),
        (Bucket, "RANGE_BUCKET"),
        (Distinct, "ARRAY_DISTINCT"),
        (IsDistinct, "ARRAY_IS_DISTINCT"),
    ];

    pub(crate) fn named(name: &str) -> Option<Self> {
        Self::NAMES.iter().find(|(_, n)| *n == name).map(|v| v.0)
    }

    pub(crate) fn name(self) -> &'static str {
        Self::NAMES.iter().find(|v| v.0 == self).unwrap().1
    }

    pub(in crate::library) fn decode(name: &str) -> Option<Arc<ScalarUDF>> {
        let name = name.strip_prefix('$')?;
        let plain = name.strip_prefix("safe_");
        Some(Self::named(plain.unwrap_or(name))?.udf(plain.is_some()))
    }

    #[cfg(test)]
    pub(in crate::library) fn test_functions() -> impl Iterator<Item = Arc<ScalarUDF>> {
        Self::NAMES
            .iter()
            .flat_map(|(op, _)| [op.udf(false), op.udf(true)])
    }

    fn udf(self, safe: bool) -> Arc<ScalarUDF> {
        let prefix = if safe { "$safe_" } else { "$" };
        Arc::new(ScalarUDF::new_from_impl(Kernel {
            name: format!("{prefix}{}", self.name()),
            op: self,
            safe,
            signature: Signature::any(
                match self {
                    Slice | Find | Offset => 3,
                    First | Last | Min | Max | Sum | Avg | Distinct | IsDistinct => 1,
                    _ => 2,
                },
                Volatility::Immutable,
            ),
        }))
    }

    pub(in crate::library) fn plan(self, call: &Call) -> Result<Expr, CallError> {
        if matches!(
            self,
            Includes
                | Any
                | All
                | Find
                | Offset
                | FindAll
                | Offsets
                | Min
                | Max
                | Bucket
                | Distinct
                | IsDistinct
        ) {
            call.key("T")?;
        }
        let mut args: Vec<_> = call.values().into_iter().flatten().collect();
        // The array kernels take the list first, even for RANGE_BUCKET(point, list).
        if self == Bucket {
            args.swap(0, 1);
        }
        let ty = call.type_of(&args[0])?;
        let field = element_field(&ty).ok_or_else(|| call.error_at(0, "Expected an array"))?;
        if matches!(self, Distinct | IsDistinct) && super::contains_chart(field) {
            return Err(call.error_at(0, "Cannot group chart values"));
        }
        if matches!(self, Min | Max | Bucket)
            && (crate::functions::composition::is_chart(field)
                || matches!(
                    Ty::of_arrow(field.data_type()),
                    Some(Ty::Array(_) | Ty::Struct(_))
                ))
        {
            return Err(call.error_at(0, format!("{} requires orderable elements", self.name())));
        }
        // Normalize the list container independently of its children. Access
        // and extrema should return the host's original values.
        let target = if matches!(self, Sum | Avg) {
            Ty::of_arrow(&ty)
                .ok_or_else(|| call.error_at(0, "Expected a numeric or interval array"))?
                .arrow()
        } else {
            DataType::List(decoded_field(field))
        };
        if ty != target {
            args[0] = cast(args[0].clone(), target);
        }
        if matches!(self, Find | Offset) {
            let last = if args.len() == 3 {
                args.pop().unwrap().eq(datafusion::prelude::lit("LAST"))
            } else {
                datafusion::prelude::lit(false)
            };
            args.push(last);
        }
        Ok(self.udf(call.safe).call(args))
    }
}

#[derive(Debug, PartialEq, Eq, Hash)]
pub(in crate::library) struct Kernel {
    name: String,
    op: Op,
    safe: bool,
    signature: Signature,
}

impl ScalarUDFImpl for Kernel {
    fn name(&self) -> &str {
        &self.name
    }
    fn signature(&self) -> &Signature {
        &self.signature
    }

    fn return_type(&self, types: &[DataType]) -> Result<DataType> {
        let Some(DataType::List(field)) = types.first() else {
            return exec_err!("{} requires a list", self.name);
        };
        // Check the physical inputs of a decoded plan before any Arrow downcast.
        let item = field.data_type();
        Ok(match (self.op, &types[1..]) {
            (Distinct, []) => types[0].clone(),
            (IsDistinct, []) => DataType::Boolean,
            (First | Last | Min | Max | Sum, []) => item.clone(),
            (Avg, []) if item == &DataType::Int64 => DataType::Float64,
            (Avg, []) if Ty::of_arrow(item) == Some(Ty::Calendar) => Ty::Interval.arrow(),
            (Avg, []) => item.clone(),
            (Slice, [DataType::Int64, DataType::Int64])
            | (FirstN | LastN | RemoveFirstN | RemoveLastN, [DataType::Int64]) => types[0].clone(),
            (Any | All, [DataType::List(other)]) if item == other.data_type() => DataType::Boolean,
            (Includes, [value]) if item == value => DataType::Boolean,
            (Find, [value, DataType::Boolean]) if item == value => item.clone(),
            (Offset, [value, DataType::Boolean]) | (Bucket, [value]) if item == value => {
                DataType::Int64
            }
            (FindAll, [value]) if item == value => types[0].clone(),
            (Offsets, [value]) if item == value => Ty::Array(Box::new(Ty::Int64)).arrow(),
            _ => return exec_err!("Invalid argument types for {}: {types:?}", self.name),
        })
    }

    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let ty = args.return_field.data_type();
        if args.number_rows == 0 {
            return Ok(ColumnarValue::Array(new_empty_array(ty)));
        }
        let rows = args
            .args
            .iter()
            .find_map(|v| match v {
                ColumnarValue::Array(a) => Some(a.len()),
                _ => None,
            })
            .unwrap_or(1);
        let array = args.args[0].to_array(1)?;
        let list = array.as_list::<i32>();
        let out = match self.op {
            Distinct | IsDistinct => super::distinct::apply(list, self.op == IsDistinct, ty)?,
            First | Last => self.endpoint(list)?,
            Slice | FirstN | LastN | RemoveFirstN | RemoveLastN => {
                self.slice(list, &args.args[1..], rows, ty)?
            }
            Includes | Any | All | Find | FindAll | Offset | Offsets => {
                self.search(list, &args.args[1..], rows, ty)?
            }
            Bucket => bucket(list, &args.args[1].to_array(1)?, rows, self.safe)?,
            Min | Max => extreme(list, self.op == Max)?,
            Sum | Avg => super::reduce::reduce(list, self.op == Avg, self.safe, ty)?,
        };
        columnar(out, &args.args)
    }
}

// A dictionary can encode either whole lists or their elements. Decode
// without changing the precision of the values used for ordering.
fn unpack(mut ty: &DataType) -> &DataType {
    while let DataType::Dictionary(_, value) = ty {
        ty = value;
    }
    ty
}

pub(crate) fn decoded_field(field: &FieldRef) -> FieldRef {
    if matches!(field.data_type(), DataType::Dictionary(..)) {
        Arc::new(
            field
                .as_ref()
                .clone()
                .with_data_type(unpack(field.data_type()).clone()),
        )
    } else {
        field.clone()
    }
}

pub(crate) fn element_field(ty: &DataType) -> Option<&FieldRef> {
    match unpack(ty) {
        DataType::List(f)
        | DataType::LargeList(f)
        | DataType::FixedSizeList(f, _)
        | DataType::ListView(f) => Some(f),
        _ => None,
    }
}

// Scalar arguments have one slot. A column has one slot per row.
pub(super) fn slot(a: &dyn Array, i: usize) -> usize {
    if a.len() == 1 {
        0
    } else {
        i
    }
}
pub(super) fn range(list: &ListArray, i: usize) -> Range<usize> {
    let offsets = list.value_offsets();
    offsets[i] as usize..offsets[i + 1] as usize
}
fn integer(a: &ArrayRef, row: usize) -> Option<i64> {
    let i = slot(a, row);
    a.is_valid(i)
        .then(|| a.as_primitive::<Int64Type>().value(i))
}

impl Kernel {
    fn endpoint(&self, list: &ListArray) -> Result<ArrayRef> {
        let mut indices = Vec::with_capacity(list.len());
        for i in 0..list.len() {
            let mut items = range(list, i);
            let index = if list.is_null(i) {
                None
            } else if items.is_empty() && !self.safe {
                return value_err!("{} cannot read an empty array", self.op.name());
            } else if self.op == First {
                items.next()
            } else {
                items.next_back()
            };
            indices.push(index.map(|i| i as u32));
        }
        Ok(take(list.values(), &UInt32Array::from(indices), None)?)
    }

    fn slice(
        &self,
        list: &ListArray,
        args: &[ColumnarValue],
        rows: usize,
        ty: &DataType,
    ) -> Result<ArrayRef> {
        let start = args[0].to_array(1)?;
        let end = args.get(1).map(|v| v.to_array(1)).transpose()?;
        let mut out = Lists::new(rows);
        for row in 0..rows {
            let i = slot(list, row);
            let n = i64::from(list.value_length(i));
            let Some(a) = integer(&start, row).filter(|_| list.is_valid(i)) else {
                out.null();
                continue;
            };
            let part = if let Some(end) = &end {
                let Some(b) = integer(end, row) else {
                    out.null();
                    continue;
                };
                let offset = |x: i64| if x < 0 { x + n } else { x };
                offset(a).max(0)..offset(b).saturating_add(1).min(n)
            } else {
                if a < 0 {
                    if self.safe {
                        out.null();
                        continue;
                    }
                    return value_err!("{} requires a nonnegative count", self.op.name());
                }
                let count = a.min(n);
                match self.op {
                    FirstN => 0..count,
                    LastN => n - count..n,
                    RemoveFirstN => count..n,
                    RemoveLastN => 0..n - count,
                    _ => unreachable!(),
                }
            };
            let base = list.value_offsets()[i] as u32;
            out.extend(part.map(|v| base + v as u32))?;
        }
        out.finish(ty, Some(list.values()))
    }

    fn search(
        &self,
        list: &ListArray,
        args: &[ColumnarValue],
        rows: usize,
        ty: &DataType,
    ) -> Result<ArrayRef> {
        let target = args[0].to_array(1)?;
        let needles = matches!(self.op, Any | All).then(|| target.as_list::<i32>());
        let right = needles.map_or(&target, |l| l.values());
        let equal = sql_equal(list.values().as_ref(), right.as_ref(), false)?;
        let mode = args.get(1).map(|arg| arg.to_array(1)).transpose()?;
        let mut matches = Vec::new();
        let mut singles = Vec::new();
        let mut many = Lists::new(if matches!(self.op, FindAll | Offsets) {
            rows
        } else {
            0
        });
        for row in 0..rows {
            let i = slot(list, row);
            let j = slot(&target, row);
            let invalid = list.is_null(i)
                || target.is_null(j)
                || mode.as_ref().is_some_and(|a| a.is_null(slot(a, row)));
            let items = range(list, i);
            let base = items.start;
            let hit = |k: &usize| equal(*k, j) == Some(true);
            if let Some(needles) = needles {
                let found = |q| items.clone().any(|k| equal(k, q) == Some(true));
                matches.push((!invalid).then(|| {
                    if self.op == All {
                        range(needles, j).all(found)
                    } else {
                        range(needles, j).any(found)
                    }
                }));
            } else if self.op == Includes {
                matches.push((!invalid).then(|| items.into_iter().any(|k| hit(&k))));
            } else if matches!(self.op, FindAll | Offsets) {
                if invalid {
                    many.null();
                    continue;
                }
                let shift = if self.op == Offsets { base } else { 0 };
                many.extend(items.filter(hit).map(|k| (k - shift) as u32))?;
            } else {
                let last = mode
                    .as_ref()
                    .is_some_and(|a| a.as_boolean().value(slot(a, row)));
                let index = if invalid {
                    None
                } else if last {
                    items.rev().find(hit)
                } else {
                    items.into_iter().find(hit)
                };
                singles.push(index.map(|k| {
                    if self.op == Offset {
                        (k - base) as u32
                    } else {
                        k as u32
                    }
                }));
            }
        }
        Ok(match self.op {
            Includes | Any | All => Arc::new(BooleanArray::from(matches)),
            Offset => Arc::new(Int64Array::from_iter(
                singles.into_iter().map(|x| x.map(i64::from)),
            )),
            Find => take(list.values(), &UInt32Array::from(singles), None)?,
            FindAll | Offsets => many.finish(ty, (self.op == FindAll).then_some(list.values()))?,
            _ => unreachable!(),
        })
    }
}

// A null list and an empty list have the same offsets but different validity.
pub(super) struct Lists {
    indices: Vec<u32>,
    offsets: Vec<i32>,
    valid: Vec<bool>,
}
impl Lists {
    pub(super) fn new(rows: usize) -> Self {
        let mut offsets = Vec::with_capacity(rows + 1);
        offsets.push(0);
        Self {
            indices: Vec::new(),
            offsets,
            valid: Vec::with_capacity(rows),
        }
    }
    pub(super) fn null(&mut self) {
        self.valid.push(false);
        self.offsets.push(self.indices.len() as i32);
    }
    pub(super) fn extend(&mut self, items: impl Iterator<Item = u32>) -> Result<()> {
        let minimum = items.size_hint().0;
        if minimum > i32::MAX as usize - self.indices.len() {
            return exec_err!("Too many elements in array result");
        }
        self.indices.try_reserve(minimum).map_err(|e| {
            datafusion::common::exec_datafusion_err!("Cannot allocate array result: {e}")
        })?;
        for index in items {
            if self.indices.len() == i32::MAX as usize {
                return exec_err!("Too many elements in array result");
            }
            self.indices.push(index);
        }
        self.valid.push(true);
        self.offsets.push(self.indices.len() as i32);
        Ok(())
    }
    pub(super) fn finish(self, ty: &DataType, source: Option<&ArrayRef>) -> Result<ArrayRef> {
        let DataType::List(field) = ty else {
            return exec_err!("Expected a list result");
        };
        let values = match source {
            Some(a) => take(a, &UInt32Array::from(self.indices), None)?,
            None => Arc::new(Int64Array::from_iter_values(
                self.indices.into_iter().map(i64::from),
            )),
        };
        Ok(Arc::new(ListArray::try_new(
            field.clone(),
            OffsetBuffer::new(self.offsets.into()),
            values,
            self.valid
                .contains(&false)
                .then(|| NullBuffer::from(self.valid)),
        )?))
    }
}

fn nan(a: &ArrayRef, i: usize) -> bool {
    match a.data_type() {
        DataType::Float64 => a.as_primitive::<Float64Type>().value(i).is_nan(),
        DataType::Float16 => a.as_primitive::<Float16Type>().value(i).is_nan(),
        DataType::Float32 => a.as_primitive::<Float32Type>().value(i).is_nan(),
        _ => false,
    }
}

// NaNs are handled by the caller. SQL ties the two signs of zero.
fn ordering<'a>(
    a: &'a ArrayRef,
    b: &'a ArrayRef,
) -> Result<Box<dyn Fn(usize, usize) -> Ordering + 'a>> {
    macro_rules! floats {
        ($t:ty) => {{
            let a = a.as_primitive::<$t>();
            let b = b.as_primitive::<$t>();
            Box::new(move |i, j| {
                a.value(i)
                    .partial_cmp(&b.value(j))
                    .unwrap_or(Ordering::Equal)
            })
        }};
    }
    Ok(match a.data_type() {
        DataType::Float64 => floats!(Float64Type),
        DataType::Float16 => floats!(Float16Type),
        DataType::Float32 => floats!(Float32Type),
        _ => make_comparator(a.as_ref(), b.as_ref(), Default::default())?,
    })
}

fn extreme(list: &ListArray, max: bool) -> Result<ArrayRef> {
    let keys = list.values();
    let cmp = ordering(keys, keys)?;
    let mut indices = Vec::with_capacity(list.len());
    for row in 0..list.len() {
        let mut best = None;
        if list.is_valid(row) {
            for i in range(list, row).filter(|i| keys.is_valid(*i)) {
                if nan(keys, i) {
                    best = Some(i);
                    break;
                }
                if best.is_none_or(|j| {
                    cmp(i, j)
                        == if max {
                            Ordering::Greater
                        } else {
                            Ordering::Less
                        }
                }) {
                    best = Some(i);
                }
            }
        }
        indices.push(best.map(|i| i as u32));
    }
    Ok(take(list.values(), &UInt32Array::from(indices), None)?)
}

/// Validate even the suffix beyond the first greater bound. A null point
/// skips validation, including for a shared invalid boundary array.
fn bucket(list: &ListArray, points: &ArrayRef, rows: usize, safe: bool) -> Result<ArrayRef> {
    let bounds = list.values();
    let adjacent = ordering(bounds, bounds)?;
    let compare = ordering(bounds, points)?;
    let shared = list.len() == 1 && rows > 1;
    let mut shared_valid = None;
    let mut result = Vec::with_capacity(rows);
    for row in 0..rows {
        let i = slot(list, row);
        let p = slot(points, row);
        if list.is_null(i) || points.is_null(p) || nan(points, p) {
            result.push(None);
            continue;
        }
        let items = range(list, i);
        let mut count = 0;
        let valid = if let Some(valid) = shared_valid {
            valid
        } else {
            let mut valid = true;
            for (at, j) in items.clone().enumerate() {
                let problem = if bounds.is_null(j) {
                    Some("is NULL")
                } else if nan(bounds, j) {
                    Some("is NaN")
                } else if at > 0 && adjacent(j - 1, j).is_gt() {
                    Some("is less than the previous boundary")
                } else {
                    None
                };
                if let Some(problem) = problem {
                    if !safe {
                        return value_err!(
                            "RANGE_BUCKET boundary at position {} {problem}",
                            at + 1
                        );
                    }
                    valid = false;
                    break;
                }
                if !shared && !compare(j, p).is_gt() {
                    count += 1
                }
            }
            if shared {
                shared_valid = Some(valid);
            }
            valid
        };
        if !valid {
            result.push(None);
            continue;
        }
        if shared {
            // Upper bound, including all duplicates. Reuse the validation
            // above for every point in the batch.
            let (mut lo, mut hi) = (items.start, items.end);
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if compare(mid, p).is_gt() {
                    hi = mid
                } else {
                    lo = mid + 1
                }
            }
            count = (lo - items.start) as i64;
        }
        result.push(Some(count));
    }
    Ok(Arc::new(Int64Array::from(result)))
}

#[test]
fn decoded_kernels_require_matching_inputs() {
    let list = Ty::Array(Box::new(Ty::Float64)).arrow();
    assert!(Bucket
        .udf(false)
        .return_type(&[list.clone(), DataType::Int64])
        .is_err());
    assert!(Slice
        .udf(false)
        .return_type(std::slice::from_ref(&list))
        .is_err());
    assert!(Any
        .udf(false)
        .return_type(&[list.clone(), DataType::Float64])
        .is_err());
    assert!(Find
        .udf(false)
        .return_type(&[list, DataType::Float64, DataType::Int64])
        .is_err());
}

#[test]
fn list_offsets_fit_in_i32() {
    let mut lists = Lists::new(2);
    lists.extend([0].into_iter()).unwrap();
    assert!(lists.extend(0..i32::MAX as u32).is_err());
}
