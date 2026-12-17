use super::*;
use datafusion::{
    arrow::datatypes::Field,
    common::{scalar::ScalarStructBuilder, utils::SingleRowListArrayBuilder},
};

pub(super) fn bitmap<V: Lift>(
    v: &V,
    n: usize,
    c: &mut Cost,
    mut emit: impl FnMut(usize, Option<f64>),
) -> Result<()> {
    let values = v.field(0, "values")?;
    let mask = v.field(1, "validity")?;
    let len = mask.length()?;
    if values.length()? != n || (len != 0 && len != n.div_ceil(8)) {
        return exec_err!("Invalid Wasm float64 column length");
    }
    c.slots(2)?;
    c.add(14)?;
    c.slots(n)?;
    c.slots(len)?;
    let mut bits = 255;
    for i in 0..n {
        if len != 0 && i % 8 == 0 {
            bits = byte(&mask.item(i / 8)?)?;
            if n - i < 8 && bits >> (n - i) != 0 {
                return exec_err!("Nonzero Wasm validity padding");
            }
        }
        if bits & (1 << (i % 8)) == 0 {
            emit(i, None)
        } else {
            let ScalarValue::Float64(Some(x)) = values.item(i)?.atom(&T::F64)? else {
                return Err(invalid());
            };
            emit(i, Some(x));
        }
    }
    Ok(())
}
fn byte<V: Lift>(v: &V) -> Result<u8> {
    match v.atom(&T::U8)? {
        ScalarValue::UInt8(Some(x)) => Ok(x),
        _ => Err(invalid()),
    }
}
pub(super) fn column<V: Lift>(s: &S, t: &T, v: &V, n: usize, c: &mut Cost) -> Result<ArrayRef> {
    c.slots(1)?;
    match (s, t) {
        (_, T::List(e)) => {
            if v.length()? != n {
                return exec_err!("Wasm result must have {n} rows");
            }
            if n == 0 {
                return Ok(new_empty_array(&s.arrow()));
            }
            let cells = (0..n)
                .map(|i| cell(s, e, &v.item(i)?, c))
                .collect::<Result<Vec<_>>>()?;
            ScalarValue::iter_to_array(cells)
        }
        (S::Float64, _) if shape::bitmap(t) => {
            let mut values = Float64Array::builder(n.min(MAX_BYTES / 40));
            bitmap(v, n, c, |_, x| values.append_option(x))?;
            Ok(Arc::new(values.finish()))
        }
        (S::Struct(fields), T::Record(w)) => {
            let arrays = w
                .iter()
                .enumerate()
                .map(|(i, (name, t))| {
                    c.field(name)?;
                    column(&fields[i].1, t, &v.field(i, name)?, n, c)
                })
                .collect::<Result<_>>()?;
            let DataType::Struct(fields) = s.arrow() else {
                unreachable!()
            };
            Ok(Arc::new(StructArray::try_new(fields, arrays, None)?))
        }
        _ => Err(invalid()),
    }
}
fn cell<V: Lift>(s: &S, t: &T, v: &V, c: &mut Cost) -> Result<ScalarValue> {
    c.slots(1)?;
    match (s, t) {
        (_, T::Option(e)) => match v.present()? {
            Some(x) => cell(s, e, &x, c),
            None => ScalarValue::try_new_null(&s.arrow()),
        },
        (S::Array(a), T::List(e)) => {
            Ok(
                SingleRowListArrayBuilder::new(column(a, &T::List(e.clone()), v, v.length()?, c)?)
                    .with_nullable(true)
                    .build_list_scalar(),
            )
        }
        (S::Bytes, T::List(_)) => {
            let n = v.length()?;
            c.slots(n)?;
            let b = (0..n).map(|i| byte(&v.item(i)?)).collect::<Result<_>>()?;
            Ok(ScalarValue::Binary(Some(b)))
        }
        (S::Struct(fields), T::Record(w)) => {
            let mut b = ScalarStructBuilder::new();
            for (i, (key, t)) in w.iter().enumerate() {
                c.field(key)?;
                let (name, s) = &fields[i];
                let a = cell(s, t, &v.field(i, key)?, c)?.to_array()?;
                b = b.with_array(Field::new(name, s.arrow(), true), a);
            }
            b.build()
        }
        _ => match (s, v.atom(t)?) {
            (S::Date, ScalarValue::Int32(Some(x))) => {
                Ok(ScalarValue::Date32(Some(time::day(x.into())?)))
            }
            (S::Timestamp, ScalarValue::Int64(Some(x))) => Ok(ScalarValue::TimestampMicrosecond(
                Some(time::instant(x)?),
                Some("UTC".into()),
            )),
            (S::String | S::Numeric | S::BigNumeric, ScalarValue::Utf8View(Some(x))) => {
                c.add(x.len())?;
                if *s == S::String {
                    Ok(ScalarValue::Utf8View(Some(x)))
                } else {
                    decimal::parse(&x, *s == S::BigNumeric)
                }
            }
            (_, x) if x.data_type() == s.arrow() && !x.is_null() => Ok(x),
            _ => Err(invalid()),
        },
    }
}

/// The first length-bearing leaf determines M when the result has no index map.
fn length<V: Lift>(t: &T, v: &V) -> Result<usize> {
    match t {
        T::List(_) => v.length(),
        T::Record(fields) => {
            let (name, ty) = fields.first().ok_or_else(invalid)?;
            length(ty, &v.field(0, name)?)
        }
        _ => Err(invalid()),
    }
}

pub(super) fn table<V: Lift>(
    layout: &table::Layout,
    t: &T,
    mut value: V,
    c: &mut Cost,
) -> Result<table::Reply> {
    use datafusion::arrow::array::UInt32Array;
    let T::Record(mut_fields) = t else {
        return Err(invalid());
    };
    let mut fields = mut_fields.as_slice();
    let n = length(t, &value)?;
    if n > table::MAX_ROWS {
        return exec_err!("Too many Wasm result rows");
    }
    let indices = if layout.gather {
        c.field("source-rows")?;
        c.add(n.checked_mul(4).ok_or_else(invalid)?)?;
        let map = value.field(0, "source-rows")?;
        c.slots(n)?;
        let data = (0..n)
            .map(|i| match map.item(i)?.atom(&T::U32)? {
                ScalarValue::UInt32(Some(v)) => Ok(v),
                _ => Err(invalid()),
            })
            .collect::<Result<Vec<_>>>()?;
        fields = if layout.outputs.is_empty() {
            &[]
        } else {
            let Some((_, T::Record(children))) = fields.get(1) else {
                return Err(invalid());
            };
            c.field("columns")?;
            value = value.field(1, "columns")?;
            children.as_slice()
        };
        Some(UInt32Array::from(data))
    } else {
        None
    };
    let columns = fields
        .iter()
        .zip(&layout.outputs)
        .enumerate()
        .map(|(i, ((name, t), (_, s)))| {
            c.field(name)?;
            column(s, t, &value.field(i, name)?, n, c)
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(table::Reply { indices, columns })
}
