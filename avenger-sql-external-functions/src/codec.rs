use super::*;
use datafusion::common::{DataFusionError, ScalarValue};

pub fn check(ty: &ValueType, physical: &DataType) -> Result<()> {
    if !ty.accepts(physical) {
        return exec_err!(
            "external function argument expected {:?}, found {physical}",
            ty
        );
    }
    Ok(())
}

pub fn encode(value: &ScalarValue, out: &mut Vec<u8>) -> Result<()> {
    match value {
        v if v.is_null() => out.push(0),
        ScalarValue::Boolean(Some(v)) => out.push(1 + u8::from(*v)),
        ScalarValue::Int64(Some(v)) => {
            out.push(3);
            out.extend(v.to_le_bytes())
        }
        ScalarValue::Float64(Some(v)) => {
            out.push(4);
            out.extend(v.to_le_bytes())
        }
        ScalarValue::Decimal32(Some(v), _, s) => decimal::encode(v, *s, false, out)?,
        ScalarValue::Decimal64(Some(v), _, s) => decimal::encode(v, *s, false, out)?,
        ScalarValue::Decimal128(Some(v), _, s) => decimal::encode(v, *s, false, out)?,
        ScalarValue::Decimal256(Some(v), _, s) => decimal::encode(v, *s, true, out)?,
        ScalarValue::Binary(Some(v))
        | ScalarValue::BinaryView(Some(v))
        | ScalarValue::LargeBinary(Some(v))
        | ScalarValue::FixedSizeBinary(_, Some(v)) => {
            if v.len() > MAX_BYTES.saturating_sub(out.len() + 5) {
                return exec_err!("external function input exceeds 64 MiB");
            }
            out.push(8);
            out.extend((v.len() as u32).to_le_bytes());
            out.extend(v);
        }
        ScalarValue::Date32(_)
        | ScalarValue::Date64(_)
        | ScalarValue::TimestampSecond(..)
        | ScalarValue::TimestampMillisecond(..)
        | ScalarValue::TimestampMicrosecond(..)
        | ScalarValue::TimestampNanosecond(..) => time::encode(value, out)?,
        ScalarValue::Utf8(Some(v))
        | ScalarValue::Utf8View(Some(v))
        | ScalarValue::LargeUtf8(Some(v)) => {
            if v.len() > MAX_BYTES.saturating_sub(out.len() + 5) {
                return exec_err!("external function input exceeds 64 MiB");
            }
            out.push(5);
            out.extend((v.len() as u32).to_le_bytes());
            out.extend(v.as_bytes())
        }
        _ => return exec_err!("Unsupported external function argument type"),
    }
    Ok(())
}
pub fn decode(input: &mut &[u8], ty: &ValueType) -> Result<ScalarValue> {
    if matches!(ty, ValueType::Array(_) | ValueType::Struct(_)) {
        let mut output = nested::Output::new(ty);
        let mut left = nested::LIMIT;
        output.append(input, &mut left)?;
        return ScalarValue::try_from_array(&output.finish()?, 0);
    }
    fn take<'a>(input: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
        let Some((head, rest)) = input.split_at_checked(n) else {
            return exec_err!("Incomplete external function result");
        };
        *input = rest;
        Ok(head)
    }
    Ok(match (take(input, 1)?[0], &ty.arrow()) {
        (0, _) => ScalarValue::try_new_null(&ty.arrow())?,
        (t @ (1 | 2), DataType::Boolean) => ScalarValue::Boolean(Some(t == 2)),
        (3, DataType::Int64) => ScalarValue::Int64(Some(i64::from_le_bytes(
            take(input, 8)?.try_into().unwrap(),
        ))),
        (4, DataType::Float64) => ScalarValue::Float64(Some(f64::from_le_bytes(
            take(input, 8)?.try_into().unwrap(),
        ))),
        (4, DataType::Decimal128(..) | DataType::Decimal256(..)) => {
            let n = f64::from_le_bytes(take(input, 8)?.try_into().unwrap());
            if !n.is_finite() || n.abs() > 9007199254740991.0 {
                return exec_err!("Unsafe external function decimal result");
            }
            decimal::parse(&n.to_string(), matches!(ty, ValueType::BigNumeric))?
        }
        (5, DataType::Decimal128(..) | DataType::Decimal256(..)) => {
            let n = u32::from_le_bytes(take(input, 4)?.try_into().unwrap()) as usize;
            let s = std::str::from_utf8(take(input, n)?)
                .map_err(|_| DataFusionError::Execution("Invalid decimal text".into()))?;
            decimal::parse(s, matches!(ty, ValueType::BigNumeric))?
        }
        (8, DataType::Binary) => {
            let n = u32::from_le_bytes(take(input, 4)?.try_into().unwrap()) as usize;
            ScalarValue::Binary(Some(take(input, n)?.to_vec()))
        }
        (9, DataType::Date32) => ScalarValue::Date32(Some(time::day(i32::from_le_bytes(
            take(input, 4)?.try_into().unwrap(),
        ) as i64)?)),
        (10, DataType::Timestamp(_, Some(zone))) => ScalarValue::TimestampMicrosecond(
            Some(time::instant(i64::from_le_bytes(
                take(input, 8)?.try_into().unwrap(),
            ))?),
            Some(zone.clone()),
        ),
        (5, DataType::Utf8View | DataType::Utf8 | DataType::LargeUtf8) => {
            let n = u32::from_le_bytes(take(input, 4)?.try_into().unwrap()) as usize;
            let value = std::str::from_utf8(take(input, n)?)
                .map_err(|_| DataFusionError::Execution("Invalid external function string".into()))?
                .to_owned();
            ScalarValue::Utf8View(Some(value))
        }
        _ => return exec_err!("Invalid external function result type"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_incomplete_or_mistyped_cells() {
        for bytes in [&[][..], &[5, 4, 0, 0, 0, 65], &[5, 1, 0, 0, 0, 255], &[1]] {
            assert!(decode(&mut &bytes[..], &ValueType::String).is_err());
        }
    }
}
