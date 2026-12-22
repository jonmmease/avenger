//! Color conversions for CSS strings and data-driven canvas fills.
use super::{columnar, lit_f64, Function};
use avenger_color::{hsv, parse_color_string};
use datafusion::{
    arrow::{
        array::{Array, AsArray, Float64Array, StringArray, StructArray},
        buffer::NullBuffer,
        datatypes::{DataType, Field, Fields, Float64Type},
    },
    logical_expr::{create_udf, ColumnarValue, ScalarUDF, Volatility},
};
use std::sync::{Arc, LazyLock};

pub(super) fn functions() -> [Function; 3] {
    [
        Function::scalar("COLOR_HEX","Returns a CSS color in lowercase hex, including alpha when translucent. Invalid colors return NULL.")
            .param("color","A CSS color.")
            .form("(color: STRING) -> STRING",|c| Ok(HEX.call(vec![c.arg(0)]))),
        Function::scalar("COLOR_TO_HSV","Returns hue in degrees and unit saturation, brightness and alpha. Gray has hue zero. Invalid colors return NULL.")
            .param("color","A CSS color.")
            .form("(color: STRING) -> STRUCT<h FLOAT64, s FLOAT64, v FLOAT64, a FLOAT64>",|c| Ok(TO_HSV.call(vec![c.arg(0)]))),
        Function::scalar("COLOR_FROM_HSV","Returns a CSS hex color. Invalid channels return NULL.")
            .param("h","Hue in degrees, wrapping every 360 degrees.")
            .param("s","Saturation from 0 to 1.")
            .param("v","Brightness from 0 to 1.")
            .param("a","Alpha from 0 to 1. Defaults to 1.")
            .form("(h: FLOAT64, s: FLOAT64, v: FLOAT64[, a: FLOAT64]) -> STRING",|c|
                Ok(FROM_HSV.call(vec![c.arg(0),c.arg(1),c.arg(2),c.value(3).cloned().unwrap_or_else(||lit_f64(1.))]))),
    ]
}

pub(super) static HEX: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
    Arc::new(create_udf(
        "$color_hex",
        vec![DataType::Utf8],
        DataType::Utf8,
        Volatility::Immutable,
        Arc::new(|args| {
            let inputs = ColumnarValue::values_to_arrays(args)?;
            let out = inputs[0]
                .as_string::<i32>()
                .iter()
                .map(|s| s.and_then(parse_color_string).map(hsv::hex));
            columnar(Arc::new(StringArray::from_iter(out)), args)
        }),
    ))
});

pub(super) static TO_HSV: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
    let fields: Fields = ["h", "s", "v", "a"]
        .map(|name| Arc::new(Field::new(name, DataType::Float64, true)))
        .into();
    Arc::new(create_udf(
        "$color_to_hsv",
        vec![DataType::Utf8],
        DataType::Struct(fields.clone()),
        Volatility::Immutable,
        Arc::new(move |args| {
            let inputs = ColumnarValue::values_to_arrays(args)?;
            let rows: Vec<_> = inputs[0]
                .as_string::<i32>()
                .iter()
                .map(|s| s.and_then(parse_color_string).map(hsv::from_rgba))
                .collect();
            let channels = (0..4)
                .map(|i| {
                    Arc::new(Float64Array::from_iter(
                        rows.iter().map(|c| c.map(|v| v[i])),
                    )) as _
                })
                .collect();
            let valid = NullBuffer::from_iter(rows.iter().map(Option::is_some));
            columnar(
                Arc::new(StructArray::new(fields.clone(), channels, Some(valid))),
                args,
            )
        }),
    ))
});

pub(super) static FROM_HSV: LazyLock<Arc<ScalarUDF>> = LazyLock::new(|| {
    Arc::new(create_udf(
        "$color_from_hsv",
        vec![DataType::Float64; 4],
        DataType::Utf8,
        Volatility::Immutable,
        Arc::new(|args| {
            let arrays = ColumnarValue::values_to_arrays(args)?;
            let channels = [0, 1, 2, 3].map(|i| arrays[i].as_primitive::<Float64Type>());
            let out = (0..channels[0].len()).map(|i| {
                if channels.iter().any(|a| a.is_null(i)) {
                    return None;
                }
                hsv::to_rgba(channels.map(|a| a.value(i))).map(hsv::hex)
            });
            columnar(Arc::new(StringArray::from_iter(out)), args)
        }),
    ))
});
