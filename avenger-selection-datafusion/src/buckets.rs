//! A bucket is the number of comparison boundaries the value passed.
//! At t the inclusive lower cut comes first, then the strict lower cut.
//! Together they distinguish values below, at, and above t.
use avenger_selection::{Condition, SelectionState};
use datafusion::{
    arrow::{
        array::{Array, AsArray, Int64Array},
        compute::cast,
        datatypes::{DataType, Float64Type},
    },
    common::{plan_err, Result},
    logical_expr::{ColumnarValue, ScalarFunctionArgs, ScalarUDFImpl, Signature, Volatility},
};
use std::{cmp::Ordering, sync::Arc};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Comparison {
    AtLeast,
    AtMost,
    EqualBin,
    Range,
    Above,
    Below,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Cuts(Arc<[(u64, bool)]>);
impl Cuts {
    /// Accept bounded rails on a binary lattice. Multiplication and repeated
    /// addition then give identical endpoints. Always include the last stop.
    pub fn new([low, high]: [f64; 2], step: f64, mode: Comparison) -> Option<Self> {
        use Comparison::*;
        if !(low < high && step > 0.) {
            return None;
        }
        let exact = |v: f64| v.abs() < (1u64 << 32) as f64 && (v * 65536.).fract() == 0.;
        if ![low, high, step].iter().copied().all(exact) {
            return None;
        }
        let n = ((high - low) / step).ceil() as usize;
        if n > 512 {
            return None;
        }
        let mut cuts = Vec::new();
        for i in 0..=n {
            // Integer readers lose the sign of zero. Publish only +0 cuts.
            // An actual -0 endpoint then fails the bitwise guard for every reader.
            let t = (low + i as f64 * step).min(high) + 0.;
            if matches!(mode, AtLeast | Below | Range | EqualBin) {
                cuts.push((t.to_bits(), false));
            }
            if matches!(mode, AtMost | Above | Range) {
                cuts.push((t.to_bits(), true));
            }
            if mode == EqualBin {
                cuts.push(((t + step + 0.).to_bits(), false));
            }
        }
        cuts.sort_by(|a, b| {
            f64::from_bits(a.0)
                .total_cmp(&f64::from_bits(b.0))
                .then(a.1.cmp(&b.1))
        });
        cuts.dedup();
        Some(Self(cuts.into()))
    }

    // Every threshold must survive the direct reader's conversion. For Int64
    // the thresholds are well inside the exact range of f64. Values outside
    // that range stay on the same side of every comparison after conversion.
    pub(crate) fn supports(&self, ty: &DataType) -> bool {
        self.0.iter().all(|&(bits, _)| {
            let t = f64::from_bits(bits);
            match ty {
                DataType::Float64 => true,
                DataType::Float32 => f64::from(t as f32) == t,
                DataType::Int64 | DataType::Int32 => {
                    t.fract() == 0.
                        && (ty == &DataType::Int64
                            || (t >= i32::MIN as f64 && t <= i32::MAX as f64))
                }
                _ => false,
            }
        })
    }

    fn key(&self, x: f64) -> i64 {
        self.0.partition_point(|&(bits, strict)| {
            let cmp = x.total_cmp(&f64::from_bits(bits));
            cmp == Ordering::Greater || (!strict && cmp == Ordering::Equal)
        }) as i64
    }

    /// Check the actual bound and its side even when the summary is cached.
    pub fn serves(&self, owner: &str, state: &SelectionState) -> bool {
        state
            .clauses
            .iter()
            .filter(|c| c.owner == owner)
            .flat_map(|c| &c.conditions)
            .all(|c| self.translate(c).is_some())
    }

    pub(crate) fn translate(&self, condition: &Condition) -> Option<Condition> {
        let Condition::Range {
            column,
            ends,
            exclude_start,
            exclude_end,
            cells: None,
            ..
        } = condition
        else {
            return None;
        };
        if ends.len() != 2
            || !matches!(
                ends.data_type(),
                DataType::Float64 | DataType::Float32 | DataType::Int64 | DataType::Int32
            )
        {
            return None;
        }
        let values = cast(ends, &DataType::Float64).ok()?;
        let floats = values.as_primitive::<Float64Type>();
        let mut ids = [None; 2];
        for (i, strict) in [*exclude_start, !*exclude_end].into_iter().enumerate() {
            if floats.is_valid(i) {
                let bits = floats.value(i).to_bits();
                ids[i] = Some(self.0.iter().position(|cut| *cut == (bits, strict))? as i64 + 1);
            }
        }
        Some(Condition::Range {
            column: column.clone(),
            channel: None,
            ends: Arc::new(Int64Array::from(ids.to_vec())),
            exclude_start: false,
            exclude_end: true,
            cells: None,
        })
    }
}

#[derive(Debug, PartialEq, Eq, Hash)]
pub(crate) struct Bucket {
    cuts: Cuts,
    input: DataType,
    signature: Signature,
}

impl Bucket {
    pub(crate) fn new(cuts: Cuts, input: DataType) -> Self {
        Self {
            cuts,
            input,
            signature: Signature::user_defined(Volatility::Immutable),
        }
    }
}

impl ScalarUDFImpl for Bucket {
    fn name(&self) -> &str {
        "comparison_bucket"
    }
    fn signature(&self) -> &Signature {
        &self.signature
    }
    fn return_type(&self, _: &[DataType]) -> Result<DataType> {
        Ok(DataType::Int64)
    }
    fn coerce_types(&self, types: &[DataType]) -> Result<Vec<DataType>> {
        if !matches!(types,[t] if t==&self.input) {
            return plan_err!("invalid comparison bucket input");
        }
        Ok(types.to_vec())
    }
    fn invoke_with_args(&self, args: ScalarFunctionArgs) -> Result<ColumnarValue> {
        let input = args.args[0].to_array(args.number_rows)?;
        let values = cast(&input, &DataType::Float64)?;
        let keys = Int64Array::from_iter(
            values
                .as_primitive::<Float64Type>()
                .iter()
                .map(|v| v.map(|x| self.cuts.key(x))),
        );
        Ok(ColumnarValue::Array(Arc::new(keys)))
    }
}

#[test]
fn cuts_preserve_the_direct_readers_conversion() {
    use Comparison::*;
    let cuts = Cuts::new([-1., -0.], 2., AtMost).unwrap();
    assert!(cuts.supports(&DataType::Int32));
    assert_eq!(cuts.key(0.), 1);
    let invalid = Condition::Range {
        column: "x".into(),
        channel: None,
        ends: Arc::new(datafusion::arrow::array::Float64Array::from(vec![
            None,
            Some(-0.),
        ])),
        exclude_start: false,
        exclude_end: false,
        cells: None,
    };
    assert!(cuts.translate(&invalid).is_none());
    let halves = Cuts::new([-1., 0.5], 0.5, Range).unwrap();
    assert!(!halves.supports(&DataType::Int64));
    assert!(halves.supports(&DataType::Float32));
    let large = Cuts::new([2147483647., 2147483649.], 1., Above).unwrap();
    assert!(!large.supports(&DataType::Float32));
    assert!(!large.supports(&DataType::Int32));
    assert!(large.supports(&DataType::Int64));
}
