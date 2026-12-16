//! Pairwise statistics. Keep float moments centered and decimal products exact
//! until the final division. Null filtering always acts on the whole pair.

use std::sync::Arc;

use super::error::value_err;
use datafusion::{
    arrow::{
        array::{Array, ArrayRef, AsArray},
        datatypes::{
            DataType, Decimal128Type, Decimal256Type, Field, FieldRef, Float64Type, UInt64Type,
        },
    },
    common::{internal_err, Result, ScalarValue},
    logical_expr::{
        function::{AccumulatorArgs, StateFieldsArgs},
        utils::format_state_name,
        Accumulator, AggregateUDF, AggregateUDFImpl, ReversedUDAF, Signature, Volatility,
    },
};
use num_bigint::BigInt;
use num_traits::ToPrimitive;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Statistic {
    Correlation,
    Population,
    Sample,
}

impl Statistic {
    fn terms(self) -> usize {
        if self == Self::Correlation {
            5
        } else {
            3
        }
    }

    // The optimizer uses the physical name in the output schema, so
    // CORR(x,y) and SAFE.CORR(x,y) need different names in the same query.
    fn name(self, safe: bool) -> &'static str {
        match (self, safe) {
            (Self::Correlation, false) => "$corr",
            (Self::Correlation, true) => "$safe_corr",
            (Self::Population, false) => "$covar_pop",
            (Self::Population, true) => "$safe_covar_pop",
            (Self::Sample, false) => "$covar_samp",
            (Self::Sample, true) => "$safe_covar_samp",
        }
    }

    pub(super) fn named(name: &str) -> Option<Arc<AggregateUDF>> {
        let safe = name.starts_with("$safe_");
        [Self::Correlation, Self::Population, Self::Sample]
            .into_iter()
            .find(|k| k.name(safe) == name)
            .map(|k| k.udaf(safe))
    }

    pub(super) fn udaf(self, safe: bool) -> Arc<AggregateUDF> {
        Arc::new(AggregateUDF::new_from_impl(Pairs {
            kind: self,
            safe,
            signature: Signature::any(2, Volatility::Immutable),
        }))
    }
}

#[derive(Debug, PartialEq, Eq, Hash)]
pub(super) struct Pairs {
    kind: Statistic,
    safe: bool,
    signature: Signature,
}

impl AggregateUDFImpl for Pairs {
    fn name(&self) -> &str {
        self.kind.name(self.safe)
    }
    fn signature(&self) -> &Signature {
        &self.signature
    }
    fn return_type(&self, types: &[DataType]) -> Result<DataType> {
        match types {
            [x, y] if x == y && (*x == DataType::Float64 || x.is_decimal()) => {
                Ok(DataType::Float64)
            }
            _ => internal_err!("Invalid arguments to {}: {types:?}", self.name()),
        }
    }
    fn reverse_expr(&self) -> ReversedUDAF {
        ReversedUDAF::Identical
    }

    fn state_fields(&self, args: StateFieldsArgs) -> Result<Vec<FieldRef>> {
        let field = |name, ty| Arc::new(Field::new(format_state_name(args.name, name), ty, false));
        let mut fields = vec![field("count", DataType::UInt64)];
        let ty = if args.input_fields[0].data_type().is_decimal() {
            DataType::Binary
        } else {
            fields.push(field("nonfinite", DataType::UInt64));
            DataType::Float64
        };
        for name in ["x", "y", "xy", "xx", "yy"]
            .into_iter()
            .take(self.kind.terms())
        {
            fields.push(field(name, ty.clone()));
        }
        Ok(fields)
    }

    fn accumulator(&self, args: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
        let data = match args.expr_fields[0].data_type() {
            DataType::Decimal128(_, s) | DataType::Decimal256(_, s) => Data::Decimal(Exact {
                scale: *s,
                ..Default::default()
            }),
            _ => Data::Float(Moments::default()),
        };
        Ok(Box::new(State {
            kind: self.kind,
            safe: self.safe,
            data,
        }))
    }

    fn create_sliding_accumulator(&self, args: AccumulatorArgs) -> Result<Box<dyn Accumulator>> {
        if args.expr_fields[0].data_type().is_decimal() {
            return self.accumulator(args);
        }
        Ok(Box::new(State {
            kind: self.kind,
            safe: self.safe,
            data: Data::Sliding(Queue::default()),
        }))
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct Moments {
    n: u64,
    nonfinite: u64,
    x: f64,
    y: f64,
    xy: f64,
    xx: f64,
    yy: f64,
}

impl Moments {
    fn pair(x: f64, y: f64) -> Self {
        if x.is_finite() && y.is_finite() {
            Self {
                n: 1,
                x,
                y,
                ..Default::default()
            }
        } else {
            Self {
                nonfinite: 1,
                ..Default::default()
            }
        }
    }

    // Parallel centered moments. A single pair is the same update as a
    // partial group of size one. Never subtract two rounded sums of squares.
    fn merge(self, other: Self) -> Self {
        let nonfinite = self.nonfinite + other.nonfinite;
        if self.n == 0 {
            return Self { nonfinite, ..other };
        }
        if other.n == 0 {
            return Self { nonfinite, ..self };
        }
        let n = self.n + other.n;
        let ratio = other.n as f64 / n as f64;
        let weight = self.n as f64 * ratio;
        let dx = other.x - self.x;
        let dy = other.y - self.y;
        Self {
            n,
            nonfinite,
            x: self.x + dx * ratio,
            y: self.y + dy * ratio,
            // A constant coordinate contributes zero even if subtracting
            // opposite finite extremes in the other coordinate overflows.
            xy: self.xy
                + other.xy
                + if dx == 0. || dy == 0. {
                    0.
                } else {
                    dx * weight * dy
                },
            xx: self.xx + other.xx + dx * weight * dx,
            yy: self.yy + other.yy + dy * weight * dy,
        }
    }
}

// Only bounded windows retain pairs. A transfer computes each suffix once.
// Popping an outgoing row then restores the remaining moments exactly as
// calculated without it, even after a constant frame or an overflow.
#[derive(Debug, Default)]
struct Queue {
    front: Vec<Moments>,
    back: Vec<(f64, f64)>,
    tail: Moments,
}
impl Queue {
    fn push(&mut self, x: f64, y: f64) {
        self.back.push((x, y));
        self.tail = self.tail.merge(Moments::pair(x, y));
    }
    fn pop(&mut self) -> Result<()> {
        if self.front.is_empty() {
            let mut suffix = Moments::default();
            for (x, y) in self.back.drain(..).rev() {
                suffix = Moments::pair(x, y).merge(suffix);
                self.front.push(suffix);
            }
            self.tail = Moments::default();
        }
        if self.front.pop().is_none() {
            return internal_err!("Cannot remove a pair from an empty frame");
        }
        Ok(())
    }
    fn moments(&self) -> Moments {
        self.front
            .last()
            .copied()
            .unwrap_or_default()
            .merge(self.tail)
    }
}

#[derive(Debug, Default)]
struct Exact {
    scale: i8,
    n: u64,
    sums: [BigInt; 5],
}

impl Exact {
    fn add(&mut self, x: BigInt, y: BigInt, remove: bool, corr: bool) {
        let [sx, sy, xy, xx, yy] = &mut self.sums;
        let sign = if remove {
            self.n -= 1;
            -1i32
        } else {
            self.n += 1;
            1
        };
        *xy += &x * &y * sign;
        if corr {
            *xx += &x * &x * sign;
            *yy += &y * &y * sign;
        }
        *sx += x * sign;
        *sy += y * sign;
    }

    // n * sum(xy) - sum(x) * sum(y) is n times the centered product.
    // The same factor cancels between numerator and denominator of CORR.
    fn moments(&self, corr: bool) -> Moments {
        let [x, y, xy, xx, yy] = &self.sums;
        let centered = |a: &BigInt, b: &BigInt, ab: &BigInt| {
            (ab * self.n - a * b)
                .to_f64()
                .expect("decimal moments fit in a float")
        };
        let divisor = self.n.max(1) as f64 * 10f64.powi(2 * i32::from(self.scale));
        Moments {
            n: self.n,
            xy: centered(x, y, xy) / divisor,
            xx: if corr {
                centered(x, x, xx) / divisor
            } else {
                0.
            },
            yy: if corr {
                centered(y, y, yy) / divisor
            } else {
                0.
            },
            ..Default::default()
        }
    }
}

#[derive(Debug)]
enum Data {
    Float(Moments),
    Sliding(Queue),
    Decimal(Exact),
}
#[derive(Debug)]
struct State {
    kind: Statistic,
    safe: bool,
    data: Data,
}

impl State {
    fn moments(&self) -> Moments {
        match &self.data {
            Data::Float(m) => *m,
            Data::Sliding(q) => q.moments(),
            Data::Decimal(d) => d.moments(self.kind == Statistic::Correlation),
        }
    }

    fn update(&mut self, values: &[ArrayRef], remove: bool) -> Result<()> {
        let (x, y) = (&values[0], &values[1]);
        let corr = self.kind == Statistic::Correlation;
        match &mut self.data {
            Data::Decimal(d) => match x.data_type() {
                DataType::Decimal128(..) => {
                    let (x, y) = (
                        x.as_primitive::<Decimal128Type>(),
                        y.as_primitive::<Decimal128Type>(),
                    );
                    for (x, y) in x.iter().zip(y) {
                        if let (Some(x), Some(y)) = (x, y) {
                            d.add(x.into(), y.into(), remove, corr)
                        }
                    }
                }
                DataType::Decimal256(..) => {
                    let (x, y) = (
                        x.as_primitive::<Decimal256Type>(),
                        y.as_primitive::<Decimal256Type>(),
                    );
                    for (x, y) in x.iter().zip(y) {
                        if let (Some(x), Some(y)) = (x, y) {
                            d.add(
                                BigInt::from_signed_bytes_le(&x.to_le_bytes()),
                                BigInt::from_signed_bytes_le(&y.to_le_bytes()),
                                remove,
                                corr,
                            )
                        }
                    }
                }
                _ => return internal_err!("Expected decimal inputs"),
            },
            data => {
                let (x, y) = (
                    x.as_primitive::<Float64Type>(),
                    y.as_primitive::<Float64Type>(),
                );
                for (x, y) in x.iter().zip(y) {
                    if let (Some(x), Some(y)) = (x, y) {
                        match data {
                            Data::Float(m) if !remove => *m = m.merge(Moments::pair(x, y)),
                            Data::Sliding(q) if remove => q.pop()?,
                            Data::Sliding(q) => q.push(x, y),
                            _ => return internal_err!("Only a sliding statistic can remove rows"),
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

impl Accumulator for State {
    fn update_batch(&mut self, values: &[ArrayRef]) -> Result<()> {
        self.update(values, false)
    }
    fn supports_retract_batch(&self) -> bool {
        !matches!(self.data, Data::Float(_))
    }
    fn retract_batch(&mut self, values: &[ArrayRef]) -> Result<()> {
        self.update(values, true)
    }

    fn state(&mut self) -> Result<Vec<ScalarValue>> {
        if let Data::Decimal(d) = &self.data {
            let mut fields = vec![ScalarValue::from(d.n)];
            fields.extend(
                d.sums
                    .iter()
                    .take(self.kind.terms())
                    .map(|v| ScalarValue::Binary(Some(v.to_signed_bytes_le()))),
            );
            return Ok(fields);
        }
        let m = self.moments();
        let mut fields = vec![m.n.into(), m.nonfinite.into()];
        fields.extend(
            [m.x, m.y, m.xy, m.xx, m.yy]
                .into_iter()
                .take(self.kind.terms())
                .map(ScalarValue::from),
        );
        Ok(fields)
    }

    fn merge_batch(&mut self, states: &[ArrayRef]) -> Result<()> {
        let counts = states[0].as_primitive::<UInt64Type>();
        for (i, n) in counts.iter().enumerate() {
            let Some(n) = n else { continue };
            match &mut self.data {
                Data::Float(m) => {
                    let get = |j: usize| states[j].as_primitive::<Float64Type>().value(i);
                    *m = m.merge(Moments {
                        n,
                        nonfinite: states[1].as_primitive::<UInt64Type>().value(i),
                        x: get(2),
                        y: get(3),
                        xy: get(4),
                        xx: if self.kind == Statistic::Correlation {
                            get(5)
                        } else {
                            0.
                        },
                        yy: if self.kind == Statistic::Correlation {
                            get(6)
                        } else {
                            0.
                        },
                    });
                }
                Data::Decimal(d) => {
                    d.n += n;
                    for (sum, col) in d.sums.iter_mut().zip(&states[1..]) {
                        *sum += BigInt::from_signed_bytes_le(col.as_binary::<i32>().value(i));
                    }
                }
                Data::Sliding(_) => return internal_err!("Cannot merge a sliding window"),
            }
        }
        Ok(())
    }

    fn evaluate(&mut self) -> Result<ScalarValue> {
        let m = self.moments();
        let min = if self.kind == Statistic::Population {
            1
        } else {
            2
        };
        let null = ScalarValue::Float64(None);
        if m.n + m.nonfinite < min {
            return Ok(null);
        }
        if m.nonfinite != 0 {
            return Ok(f64::NAN.into());
        }
        let finite = m.xy.is_finite()
            && (self.kind != Statistic::Correlation || (m.xx.is_finite() && m.yy.is_finite()));
        if !finite {
            if self.safe {
                return Ok(null);
            }
            return value_err!(
                "Floating point overflow in {}",
                self.kind
                    .name(self.safe)
                    .trim_start_matches('$')
                    .to_uppercase()
            );
        }
        let value = match self.kind {
            Statistic::Population => m.xy / m.n as f64,
            Statistic::Sample => m.xy / (m.n - 1) as f64,
            Statistic::Correlation if m.xx == 0. || m.yy == 0. => f64::NAN,
            Statistic::Correlation => {
                let product = m.xx * m.yy;
                let r = if product.is_normal() {
                    m.xy / product.sqrt()
                } else {
                    m.xy / m.xx.sqrt() / m.yy.sqrt()
                };
                r.clamp(-1., 1.)
            }
        };
        Ok(value.into())
    }

    fn size(&self) -> usize {
        size_of_val(self)
            + match &self.data {
                Data::Decimal(d) => d.sums.iter().map(|v| v.bits().div_ceil(8) as usize).sum(),
                Data::Sliding(q) => {
                    q.front.capacity() * size_of::<Moments>()
                        + q.back.capacity() * size_of::<(f64, f64)>()
                }
                Data::Float(_) => 0,
            }
    }
}
