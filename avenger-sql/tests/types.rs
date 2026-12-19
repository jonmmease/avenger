//! GoogleSQL's types as Arrow types.

use std::sync::Arc;

use avenger_sql::types::{arrow_type, googlesql_name};
use avenger_sql_syntax::ast::{self, AstNode};
use datafusion::arrow::datatypes::{DataType, Field, Fields, IntervalUnit, TimeUnit};

/// The type of `DECLARE v <text>`.
fn ty(text: &str) -> ast::Type {
    let parse = avenger_sql_syntax::parse(&format!("DECLARE v {text}"));
    assert!(parse.ok(), "{text}: {:?}", parse.diagnostics());
    parse
        .syntax()
        .descendants()
        .find_map(ast::DeclareStmt::cast)
        .and_then(|declare| declare.ty())
        .expect("a type")
}

fn arrow(text: &str) -> DataType {
    arrow_type(&ty(text)).unwrap_or_else(|error| panic!("{text}: {error:?}"))
}

#[test]
fn each_type_maps_to_its_arrow_type() {
    let utc = DataType::Timestamp(TimeUnit::Microsecond, Some(Arc::from("UTC")));
    let cases = [
        ("INT64", DataType::Int64),
        ("int64", DataType::Int64),
        ("FLOAT64", DataType::Float64),
        ("NUMERIC", DataType::Decimal128(38, 9)),
        ("DECIMAL", DataType::Decimal128(38, 9)),
        ("BIGNUMERIC", DataType::Decimal256(76, 38)),
        ("BIGDECIMAL", DataType::Decimal256(76, 38)),
        ("BOOL", DataType::Boolean),
        ("STRING", DataType::Utf8View),
        ("BYTES", DataType::Binary),
        ("DATE", DataType::Date32),
        ("TIME", DataType::Time64(TimeUnit::Microsecond)),
        ("DATETIME", DataType::Timestamp(TimeUnit::Microsecond, None)),
        ("TIMESTAMP", utc.clone()),
        ("INTERVAL", DataType::Interval(IntervalUnit::MonthDayNano)),
        (
            "ARRAY<STRING>",
            DataType::List(Arc::new(Field::new("item", DataType::Utf8View, true))),
        ),
        (
            "STRUCT<a INT64, TIMESTAMP>",
            DataType::Struct(Fields::from(vec![
                Field::new("a", DataType::Int64, true),
                Field::new("", utc, true),
            ])),
        ),
    ];
    for (text, expected) in cases {
        assert_eq!(arrow(text), expected, "{text}");
        // The GoogleSQL name of the Arrow type names it again.
        assert_eq!(arrow(&googlesql_name(&expected)), expected, "{text}");
    }
}

#[test]
fn a_geometry_is_a_field_with_its_extension() {
    use avenger_sql::types::{field, field_name, is_geometry};
    // The storage of a GEOMETRY is that of BYTES in a view, and its field names the extension.
    let geometry = field(&ty("GEOMETRY")).unwrap();
    assert_eq!(geometry.data_type(), &DataType::BinaryView);
    assert_eq!(geometry.metadata()["ARROW:extension:name"], "geoarrow.wkb");
    assert_eq!(field_name(&geometry), "GEOMETRY");
    assert!(!is_geometry(&field(&ty("BYTES")).unwrap()));
    // An array and a struct keep the extension on the fields of their elements, so their names
    // name the type again.
    for text in ["ARRAY<GEOMETRY>", "STRUCT<outline GEOMETRY, mass FLOAT64>"] {
        let nested = field(&ty(text)).unwrap();
        assert_eq!(field_name(&nested), text);
        let child = match nested.data_type() {
            DataType::List(child) => child,
            DataType::Struct(fields) => &fields[0],
            other => panic!("{text}: {other}"),
        };
        assert!(is_geometry(child), "{text}");
    }
}

#[test]
fn types_outside_avenger_sql_are_errors_at_their_text() {
    let cases = [
        ("JSON", "JSON", "doesn't support the JSON type"),
        (
            "RANGE<DATE>",
            "RANGE<DATE>",
            "doesn't support the RANGE type",
        ),
        ("ARRAY<ARRAY<INT64>>", "ARRAY<INT64>", "can't hold arrays"),
        ("STRING(10)", "(10)", "take no parameters"),
        ("INT32", "INT32", "`INT32` is not a type of avenger-sql"),
        ("STRUCT<a JSON>", "JSON", "JSON"),
    ];
    for (text, at, message) in cases {
        let declare = format!("DECLARE v {text}");
        let error = arrow_type(&ty(text)).expect_err(text);
        assert_eq!(&declare[error.range], at, "{text}: {error:?}");
        assert!(error.message.contains(message), "{text}: {error:?}");
    }
}
