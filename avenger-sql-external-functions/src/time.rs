//! Civil dates are epoch days. Instants have microsecond precision.
use super::*;
use datafusion::common::{DataFusionError, ScalarValue};

fn invalid() -> DataFusionError {
    DataFusionError::Execution(
        "external function date or timestamp outside SQL range or precision".into(),
    )
}

pub fn day(d: i64) -> Result<i32> {
    // 0001-01-01 through 9999-12-31.
    if !(-719162..=2932896).contains(&d) {
        return Err(invalid());
    }
    Ok(d as i32)
}

pub fn instant(us: i64) -> Result<i64> {
    day(us.div_euclid(86_400_000_000))?;
    Ok(us)
}

pub fn encode(value: &ScalarValue, out: &mut Vec<u8>) -> Result<()> {
    let us = match value {
        ScalarValue::Date32(Some(d)) => {
            out.push(9);
            out.extend(day(i64::from(*d))?.to_le_bytes());
            return Ok(());
        }
        ScalarValue::Date64(Some(ms)) if ms % 86_400_000 == 0 => {
            out.push(9);
            out.extend(day(ms / 86_400_000)?.to_le_bytes());
            return Ok(());
        }
        ScalarValue::TimestampSecond(Some(n), Some(_)) => n.checked_mul(1_000_000),
        ScalarValue::TimestampMillisecond(Some(n), Some(_)) => n.checked_mul(1_000),
        ScalarValue::TimestampMicrosecond(Some(n), Some(_)) => Some(*n),
        ScalarValue::TimestampNanosecond(Some(n), Some(_)) if n % 1000 == 0 => Some(n / 1000),
        _ => None,
    }
    .ok_or_else(invalid)?;
    out.push(10);
    out.extend(instant(us)?.to_le_bytes());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn require_exact_microseconds() {
        for n in [-1000, -1, 0, 1, 1000] {
            let v = ScalarValue::TimestampNanosecond(Some(n), Some("UTC".into()));
            assert_eq!(encode(&v, &mut vec![]).is_ok(), n % 1000 == 0);
        }
        assert!(instant(253402300799999999).is_ok());
        assert!(instant(253402300800000000).is_err());
    }
}
