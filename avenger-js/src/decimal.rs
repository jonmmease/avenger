//! Decimal option identity and exact rescaling for noncanonical Arrow inputs.
//! Work in base ten so that changes of scale never round a coefficient.
use super::*;
use datafusion::common::{DataFusionError, ScalarValue};

fn invalid() -> DataFusionError {
    DataFusionError::Execution("Invalid or out-of-range JavaScript decimal".into())
}

pub(super) fn parse(text: &str, wide: bool) -> Result<ScalarValue> {
    // Limit work before copying or expanding guest text.
    if text.is_empty() || text.len() > 512 {
        return Err(invalid());
    }
    let (precision, scale) = if wide { (76, 38) } else { (38, 9) };
    let unsigned = text.strip_prefix(['+', '-']).unwrap_or(text);
    let (base, exp) = match unsigned.split_once(['e', 'E']) {
        Some((base, e)) => (base, e.parse::<i16>().map_err(|_| invalid())? as i32),
        None => (unsigned, 0),
    };
    let (whole, frac) = base.split_once('.').unwrap_or((base, ""));
    if exp.abs() > 1024
        || whole.len() + frac.len() == 0
        || !whole
            .bytes()
            .chain(frac.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return Err(invalid());
    }
    let digits = format!("{whole}{frac}");
    let digits = digits.trim_start_matches('0');
    let mut coefficient = String::new();
    if digits.is_empty() {
        coefficient.push('0');
    } else {
        let significant = digits.trim_end_matches('0');
        let width = digits.len() as i32 + exp + scale as i32 - frac.len() as i32;
        if width < significant.len() as i32 || width > precision as i32 {
            return Err(invalid());
        }
        if text.starts_with('-') {
            coefficient.push('-');
        }
        coefficient.push_str(significant);
        coefficient.extend(std::iter::repeat_n('0', width as usize - significant.len()));
    }
    if wide {
        Ok(ScalarValue::Decimal256(
            Some(coefficient.parse().map_err(|_| invalid())?),
            precision,
            scale,
        ))
    } else {
        Ok(ScalarValue::Decimal128(
            Some(coefficient.parse().map_err(|_| invalid())?),
            precision,
            scale,
        ))
    }
}

pub(super) fn normalize(
    array: &datafusion::arrow::array::ArrayRef,
    row: usize,
    wide: bool,
    out: &mut Vec<u8>,
) -> Result<()> {
    let text = match ScalarValue::try_from_array(array, row)? {
        ScalarValue::Decimal32(Some(v), _, scale) => format!("{v}e{}", -i16::from(scale)),
        ScalarValue::Decimal64(Some(v), _, scale) => format!("{v}e{}", -i16::from(scale)),
        ScalarValue::Decimal128(Some(v), _, scale) => format!("{v}e{}", -i16::from(scale)),
        ScalarValue::Decimal256(Some(v), _, scale) => format!("{v}e{}", -i16::from(scale)),
        _ => return Err(invalid()),
    };
    match parse(&text, wide)? {
        ScalarValue::Decimal128(Some(v), _, _) => out.extend(v.to_le_bytes()),
        ScalarValue::Decimal256(Some(v), _, _) => out.extend(v.to_le_bytes()),
        _ => return Err(invalid()),
    }
    Ok(())
}

pub(super) fn encode(
    coefficient: impl fmt::Display,
    scale: i8,
    wide: bool,
    out: &mut Vec<u8>,
) -> Result<()> {
    let coefficient = coefficient.to_string();
    let digits = coefficient.trim_start_matches('-').trim_start_matches('0');
    let significant = digits.trim_end_matches('0');
    let point = digits.len() as i32 - scale as i32;
    let (max_whole, max_fraction) = if wide { (38, 38) } else { (29, 9) };
    if digits.is_empty() {
        return codec::encode(&ScalarValue::Float64(Some(0.0)), out);
    }
    if point > max_whole || significant.len() as i32 - point > max_fraction {
        return Err(invalid());
    }
    let mut text = String::new();
    if coefficient.starts_with('-') {
        text.push('-');
    }
    if point <= 0 {
        text.push_str("0.");
        text.extend(std::iter::repeat_n('0', (-point) as usize));
        text.push_str(significant);
    } else if (point as usize) < significant.len() {
        let (whole, fraction) = significant.split_at(point as usize);
        text.push_str(whole);
        text.push('.');
        text.push_str(fraction);
    } else {
        text.push_str(significant);
        text.extend(std::iter::repeat_n('0', point as usize - significant.len()));
        if let Ok(n @ -9007199254740991..=9007199254740991) = text.parse::<i64>() {
            return codec::encode(&ScalarValue::Float64(Some(n as f64)), out);
        }
    }
    codec::encode(&ScalarValue::Utf8View(Some(text)), out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_scale_and_precision() {
        for wide in [false, true] {
            let (precision, scale) = if wide { (76, 38) } else { (38, 9) };
            assert!(parse(&format!("{}e-{scale}", "9".repeat(precision)), wide).is_ok());
            assert!(parse(&format!("1e{}", precision - scale), wide).is_err());
            assert!(parse(&format!("1e-{}", scale + 1), wide).is_err());
            assert_eq!(
                parse("-1.2300e1", wide).unwrap(),
                parse("-12.3", wide).unwrap()
            );
        }
        for bad in ["", ".", " 1", "1..2", "2e", "1e999999", "NaN", "0x1"] {
            assert!(parse(bad, false).is_err());
        }
    }
}
