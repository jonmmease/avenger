//! The library's functions in a plan that travels, such as to a page: each travels as its name and
//! the bytes of its state, so a reader that knows the library builds the function that the planner
//! built. A function without state, such as `$format`, travels as its name alone. avenger-sql's
//! host, [`bake::host`](crate::bake::host), calls these for its functions.

use std::{any::Any, sync::Arc};

use avenger_format_datetime_googlesql::{Kind, Locale, Zone};
use avenger_format_locales_d3::DateTimeLocaleSpec;
use datafusion::{
    common::{exec_datafusion_err, Result},
    logical_expr::{AggregateUDF, ScalarUDF},
};
use prost::Message;

use super::{
    bytes, cast_string, datetime_format, encoding, error, interval, like, percentile, re2, string,
    string_format, subquery,
};

/// The state of a function of dates and times: its time zone by its name, its locale, and whether
/// it gives `NULL` where it fails.
#[derive(Clone, PartialEq, Message)]
struct State {
    #[prost(string, tag = "1")]
    zone: String,
    #[prost(message, optional, tag = "2")]
    locale: Option<LocaleState>,
    #[prost(bool, tag = "3")]
    safe: bool,
}

/// A locale, by the d3 time locale of its names and composites.
#[derive(Clone, PartialEq, Message)]
struct LocaleState {
    #[prost(string, tag = "1")]
    date_time: String,
    #[prost(string, tag = "2")]
    date: String,
    #[prost(string, tag = "3")]
    time: String,
    #[prost(string, repeated, tag = "4")]
    periods: Vec<String>,
    #[prost(string, repeated, tag = "5")]
    days: Vec<String>,
    #[prost(string, repeated, tag = "6")]
    short_days: Vec<String>,
    #[prost(string, repeated, tag = "7")]
    months: Vec<String>,
    #[prost(string, repeated, tag = "8")]
    short_months: Vec<String>,
}

fn invalid(error: impl std::fmt::Display) -> datafusion::common::DataFusionError {
    exec_datafusion_err!("the bytes of a function of avenger-sql's library: {error}")
}

impl LocaleState {
    fn of(locale: &Locale) -> LocaleState {
        let spec = locale.spec();
        LocaleState {
            date_time: spec.date_time,
            date: spec.date,
            time: spec.time,
            periods: spec.periods.to_vec(),
            days: spec.days.to_vec(),
            short_days: spec.short_days.to_vec(),
            months: spec.months.to_vec(),
            short_months: spec.short_months.to_vec(),
        }
    }

    fn locale(self) -> Result<Locale> {
        fn names<const N: usize>(names: Vec<String>) -> Result<[String; N]> {
            names
                .try_into()
                .map_err(|names: Vec<String>| invalid(format!("{} names", names.len())))
        }
        let spec = DateTimeLocaleSpec {
            date_time: self.date_time,
            date: self.date,
            time: self.time,
            periods: names(self.periods)?,
            days: names(self.days)?,
            short_days: names(self.short_days)?,
            months: names(self.months)?,
            short_months: names(self.short_months)?,
        };
        Locale::new(&spec).map_err(invalid)
    }
}

impl State {
    fn bytes(zone: Zone, locale: Option<&Locale>, safe: bool) -> Vec<u8> {
        let state = State {
            zone: zone.name(),
            locale: locale.map(LocaleState::of),
            safe,
        };
        state.encode_to_vec()
    }

    fn zone(&self) -> Result<Zone> {
        Zone::parse(&self.zone).ok_or_else(|| invalid(format!("the time zone {}", self.zone)))
    }

    fn locale(&self) -> Result<Locale> {
        match self.locale.clone() {
            Some(locale) => locale.locale(),
            None => Ok(Locale::default()),
        }
    }
}

/// The library's functions without state.
fn stateless() -> impl Iterator<Item = Arc<ScalarUDF>> {
    [
        super::array::lambda::DEPENDENT.clone(),
        super::array::concat::ARRAY_CONCAT.clone(),
        super::array::concat::CONCAT.clone(),
        super::array::concat::SORT_KEY.clone(),
        Arc::new(string_format::FORMAT.clone()),
        string::INITCAP.clone(),
        bytes::BYTES_BITWISE.clone(),
        bytes::FINGERPRINT.clone(),
        super::bitwise::COUNT.clone(),
        super::bitwise::bytes::FINISH.clone(),
        super::bitwise::bytes::SAFE_FINISH.clone(),
        super::color::HEX.clone(),
        super::color::TO_HSV.clone(),
        super::color::FROM_HSV.clone(),
        super::math::TRIG.clone(),
        like::LIKE_UNNEST.clone(),
        error::ERROR_WHEN.clone(),
        super::decimal::DECIMAL.clone(),
        super::decimal::SAFE_DECIMAL.clone(),
        interval::MONTHS.clone(),
        interval::MICROS.clone(),
        interval::MONTH_COUNT.clone(),
        interval::MULTIPLY.clone(),
        interval::DIVIDE.clone(),
        re2::CONTAINS.clone(),
        re2::EXTRACT.clone(),
        re2::REPLACE.clone(),
        subquery::NULLABLE.clone(),
        subquery::SINGLE.clone(),
        subquery::READ_ROWS.clone(),
        super::structure::POSITIONAL.clone(),
        super::union::PACK.clone(),
        super::union::UNPACK.clone(),
        subquery::STRUCT_EQUAL.clone(),
        subquery::STRUCT_SAME.clone(),
        subquery::COMPONENT.clone(),
        super::geo::GEOMETRY_OF_WKB.clone(),
    ]
    .into_iter()
    .chain(super::geo::kernels())
    .chain(super::generate::functions())
    .chain(super::numeric::functions())
    .chain([true, false].map(super::bucket::udf))
    .chain(error::checked_functions())
    .chain(super::array::fold::checked_functions())
}

/// The bytes of the state of `udf`, when it is one of the library's functions.
pub(crate) fn encode_udf(udf: &ScalarUDF) -> Option<Result<Vec<u8>>> {
    let inner = udf.inner().as_ref() as &dyn Any;
    if let Some(update) = inner.downcast_ref::<super::replace::Replace>() {
        return Some(Ok(update.paths.encode_to_vec()));
    }
    if let Some(sort) = inner.downcast_ref::<super::array::sort::Sort>() {
        return Some(Ok(sort.options.encode_to_vec()));
    }
    if let Some(zip) = inner.downcast_ref::<super::array::zip::Zip>() {
        return Some(Ok(zip.options.encode_to_vec()));
    }
    if inner.is::<super::array::Kernel>() {
        return Some(Ok(Vec::new()));
    }
    if let Some(format) = inner.downcast_ref::<datetime_format::FormatDatetime>() {
        return Some(Ok(State::bytes(
            format.zone,
            Some(&format.locale),
            format.safe,
        )));
    }
    if let Some(parse) = inner.downcast_ref::<datetime_format::ParseDatetime>() {
        return Some(Ok(State::bytes(
            parse.zone,
            Some(&parse.locale),
            parse.safe,
        )));
    }
    if let Some(cast) = inner.downcast_ref::<cast_string::CastToString>() {
        return Some(Ok(State::bytes(cast.zone, None, false)));
    }
    if inner.downcast_ref::<encoding::Encode>().is_some() {
        return Some(Ok(Vec::new()));
    }
    if let Some(decode) = inner.downcast_ref::<encoding::Decode>() {
        return Some(Ok(State::bytes(Zone::UTC, None, decode.safe)));
    }
    stateless()
        .any(|function| function.name() == udf.name())
        .then(|| Ok(Vec::new()))
}

/// The library's function named `name` with the state `bytes`, when the library has one.
pub(crate) fn decode_udf(name: &str, bytes: &[u8]) -> Option<Result<Arc<ScalarUDF>>> {
    if let Some(array) = super::array::Op::decode(name) {
        return Some(if bytes.is_empty() {
            Ok(array)
        } else {
            Err(invalid(format!("the state of {name}")))
        });
    }
    let state = || State::decode(bytes).map_err(invalid);
    let parse = |kind: Kind| {
        let state = state()?;
        let udf = datetime_format::parse_udf(kind, state.zone()?, state.locale()?, state.safe);
        Ok(Arc::new(udf))
    };
    let decoded = match name {
        "$array_sort" => super::array::sort::Options::decode(bytes)
            .map_err(invalid)
            .and_then(|o| o.udf()),
        "$array_zip" => super::array::zip::Options::decode(bytes)
            .map_err(invalid)
            .and_then(|o| o.udf()),
        "$replace_fields" => super::replace::Paths::decode(bytes)
            .map(|paths| Arc::new(super::replace::udf(paths.paths)))
            .map_err(invalid),
        "$format_datetime" => (|| {
            let state = state()?;
            let udf = datetime_format::format_udf(state.zone()?, state.locale()?, state.safe);
            Ok(Arc::new(udf))
        })(),
        "$parse_date" => parse(Kind::Date),
        "$parse_time" => parse(Kind::Time),
        "$parse_datetime" => parse(Kind::Datetime),
        "$parse_timestamp" => parse(Kind::Timestamp),
        "$cast_to_string" => (|| Ok(Arc::new(cast_string::udf(state()?.zone()?))))(),
        "$to_hex" => Ok(Arc::new(encoding::encode_udf(encoding::Encoding::Hex))),
        "$to_base64" => Ok(Arc::new(encoding::encode_udf(encoding::Encoding::Base64))),
        "$from_hex" => (|| {
            let udf = encoding::decode_udf(encoding::Encoding::Hex, state()?.safe);
            Ok(Arc::new(udf))
        })(),
        "$from_base64" => (|| {
            let udf = encoding::decode_udf(encoding::Encoding::Base64, state()?.safe);
            Ok(Arc::new(udf))
        })(),
        _ => {
            let fun = stateless().find(|f| f.name() == name)?;
            if !bytes.is_empty() {
                return Some(Err(invalid(format!("the state of {name}"))));
            }
            return Some(Ok(fun));
        }
    };
    Some(decoded)
}

/// Encode the options of a library aggregate independently of its running state.
pub(crate) fn encode_udaf(udaf: &AggregateUDF) -> Option<Result<Vec<u8>>> {
    let inner = udaf.inner().as_ref() as &dyn Any;
    if inner.is::<super::statistics::Pairs>() {
        return Some(Ok(vec![]));
    }
    if inner.is::<super::bitwise::Masks>() || inner.is::<super::bitwise::bytes::Bytes>() {
        return Some(Ok(vec![]));
    }
    if inner.is::<super::geo::aggregate::Geometries>() {
        return Some(Ok(vec![]));
    }
    let percentile = inner.downcast_ref::<percentile::Percentile>()?;
    Some(Ok(vec![u8::from(percentile.respect_nulls)]))
}

/// The library's aggregate named `name` with the state `bytes`, when the library has one.
pub(crate) fn decode_udaf(name: &str, bytes: &[u8]) -> Option<Result<Arc<AggregateUDF>>> {
    if let Some(stat) = super::statistics::Statistic::named(name) {
        return Some(match bytes {
            [] => Ok(stat),
            _ => Err(invalid(format!("the state of {name}"))),
        });
    }
    if let Some(udaf) = super::bitwise::Op::named(name)
        .map(|op| op.integer())
        .or_else(|| super::bitwise::bytes::named(name))
    {
        return Some(if bytes.is_empty() {
            Ok(udaf)
        } else {
            Err(invalid(format!("the state of {name}")))
        });
    }
    if let Some(kind) = super::geo::aggregate::Kind::of(name) {
        return Some(match bytes {
            [] => Ok(super::geo::aggregate::udaf(kind)),
            _ => Err(invalid(format!("the state of {name}"))),
        });
    }
    let kind = percentile::Kind::of(name)?;
    Some(match bytes {
        [respect_nulls @ (0 | 1)] => Ok(percentile::udaf(kind, *respect_nulls == 1)),
        _ => Err(invalid(format!("the state of {name}"))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paired_statistics_are_identified_by_name() {
        for name in ["$corr", "$safe_corr", "$covar_pop", "$safe_covar_samp"] {
            let udf = decode_udaf(name, &[]).unwrap().unwrap();
            assert_eq!(udf.name(), name);
            assert_eq!(encode_udaf(&udf).unwrap().unwrap(), Vec::<u8>::new());
            assert!(decode_udaf(name, &[2]).unwrap().is_err());
        }
    }

    #[test]
    fn stateless_functions_reject_unexpected_state() {
        assert!(decode_udf("$safe_add", &[1]).unwrap().is_err());
    }

    #[test]
    fn mask_descriptors_reject_unknown_state() {
        for name in ["$bit_and", "$bit_xor_bytes", "$bit_or_bytes"] {
            let udf = decode_udaf(name, &[]).unwrap().unwrap();
            assert_eq!(udf.name(), name);
            assert!(decode_udaf(name, &[1]).unwrap().is_err());
        }
        assert!(decode_udaf("$bit_and_bad", &[]).is_none());
    }

    /// Each function of the library decodes from its name and bytes into the function that
    /// encoded them.
    #[test]
    fn each_function_decodes_from_its_bytes() {
        let zone = Zone::parse("America/New_York").unwrap();
        let us = Locale::bundled("en-US").unwrap();
        let mut functions: Vec<Arc<ScalarUDF>> = vec![
            Arc::new(datetime_format::format_udf(zone, us.clone(), true)),
            Arc::new(datetime_format::format_udf(
                Zone::UTC,
                Locale::default(),
                false,
            )),
            Arc::new(cast_string::udf(Zone::parse("+05:30").unwrap())),
            Arc::new(encoding::encode_udf(encoding::Encoding::Hex)),
            Arc::new(encoding::encode_udf(encoding::Encoding::Base64)),
            Arc::new(encoding::decode_udf(encoding::Encoding::Hex, true)),
            Arc::new(encoding::decode_udf(encoding::Encoding::Base64, false)),
        ];
        for kind in [Kind::Date, Kind::Time, Kind::Datetime, Kind::Timestamp] {
            functions.push(Arc::new(datetime_format::parse_udf(
                kind,
                zone,
                us.clone(),
                false,
            )));
        }
        functions.push(Arc::new(crate::library::replace::udf(vec![
            crate::library::replace::Path { fields: vec![1, 0] },
        ])));
        use crate::library::array::sort;
        let sort = sort::Options {
            keys: vec![sort::Key::default(); 2],
            payload: Some(sort::Payload {
                name: "position".into(),
                nullable: false,
                metadata: [("unit".into(), "px".into())].into(),
            }),
            null_flag: false,
        };
        functions.push(sort.clone().udf().unwrap());
        for invalid in [
            sort::Options::default(),
            sort::Options {
                payload: None,
                ..sort.clone()
            },
            sort::Options {
                null_flag: true,
                ..sort
            },
        ] {
            assert!(decode_udf("$array_sort", &invalid.encode_to_vec())
                .unwrap()
                .is_err());
        }
        use crate::library::array::zip::{Mode, Options};
        let zip = Options {
            mode: Mode::Pad as i32,
            names: vec!["id".into(), "value".into()],
            safe: true,
        };
        functions.push(zip.clone().udf().unwrap());
        for (count, mode) in [(1, 1), (5, 1), (2, 99)] {
            let bytes = Options {
                names: vec!["x".into(); count],
                mode,
                ..zip.clone()
            }
            .encode_to_vec();
            assert!(decode_udf("$array_zip", &bytes).unwrap().is_err());
        }
        functions.extend(stateless());
        functions.extend(crate::library::array::Op::test_functions());
        assert!(decode_udf("$ARRAY_MIN", &[1]).unwrap().is_err());
        for function in functions {
            let bytes = encode_udf(&function).unwrap().unwrap();
            let decoded = decode_udf(function.name(), &bytes).unwrap().unwrap();
            assert_eq!(decoded, function, "{}", function.name());
        }
        let other = datafusion::functions::string::upper();
        assert!(encode_udf(&other).is_none());
        assert!(decode_udf("upper", &[]).is_none());
    }
}
