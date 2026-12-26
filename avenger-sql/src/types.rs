//! GoogleSQL's types as Arrow types.
//!
//! A type that a query writes, as in `CAST(x AS NUMERIC)` or `DECLARE n INT64`, maps to an Arrow
//! type with GoogleSQL's microsecond precision for time:
//!
//! | GoogleSQL | Arrow |
//! | --- | --- |
//! | `INT64` | `Int64` |
//! | `FLOAT64` | `Float64` |
//! | `NUMERIC`, `DECIMAL` | `Decimal128(38, 9)` |
//! | `BIGNUMERIC`, `BIGDECIMAL` | `Decimal256(76, 38)` |
//! | `BOOL` | `Boolean` |
//! | `STRING` | `Utf8View` |
//! | `BYTES` | `Binary` |
//! | `DATE` | `Date32` |
//! | `TIME` | `Time64(Microsecond)` |
//! | `DATETIME` | `Timestamp(Microsecond, None)` |
//! | `TIMESTAMP` | `Timestamp(Microsecond, "UTC")` |
//! | `INTERVAL` | `Interval(YearMonth)`, `Duration(Microsecond)` or `Interval(MonthDayNano)` |
//! | `GEOMETRY` | `BinaryView`, in a field with the extension `geoarrow.wkb` |
//! | `ARRAY<T>` | `List(T)` |
//! | `STRUCT<...>` | `Struct(...)` |
//!
//! `GEOMETRY` differs from `BYTES` by the extension of its field, so a type that a query writes
//! is a field: [`field`] gives it, and [`arrow_type`] gives its storage alone.
//!
//! Type names match without regard to case. `JSON`, `RANGE<T>`, an array of arrays, and type
//! parameters, as in `STRING(10)`, are errors at their text. The columns of the input tables keep
//! their own Arrow types, and [`googlesql_name`] names an Arrow type in GoogleSQL's terms.

use std::sync::Arc;

use avenger_sql_syntax::{ast, ast::AstNode, TextRange};
use datafusion::arrow::datatypes::{DataType, Field, Fields, IntervalUnit, TimeUnit};

/// An error in a type that a query writes: the range of its text and its message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeError {
    pub range: TextRange,
    pub message: String,
}

impl TypeError {
    pub(crate) fn new(range: TextRange, message: impl Into<String>) -> Self {
        Self {
            range,
            message: message.into(),
        }
    }
}

/// The time zone of GoogleSQL's `TIMESTAMP`, which is an instant.
pub const UTC: &str = "UTC";

/// The Arrow type of `TIMESTAMP`.
pub fn timestamp() -> DataType {
    zoned(UTC)
}

/// The Arrow type of an instant in the time zone `zone`, in microseconds.
pub fn zoned(zone: &str) -> DataType {
    DataType::Timestamp(TimeUnit::Microsecond, Some(Arc::from(zone)))
}

/// The Arrow type of `DATETIME`, a civil date and time.
pub fn datetime() -> DataType {
    DataType::Timestamp(TimeUnit::Microsecond, None)
}

/// Extension name for a singleton string literal type (`'circle'`).
pub const LITERAL_EXTENSION_NAME: &str = "avenger.literal";

/// Extension name for a pure string-literal union type (`'left' | 'center' | 'right'`).
pub const ENUM_EXTENSION_NAME: &str = "avenger.enum";

/// Extension name for a tagged-struct closed union type (`Idle | Loading | Ready`).
pub const UNION_EXTENSION_NAME: &str = "avenger.union";

fn extension_name(field: &Field) -> Option<&str> {
    field.metadata().get("ARROW:extension:name").map(String::as_str)
}

/// Whether `field` holds geometry: well-known binary, as its GeoArrow extension names it.
pub fn is_geometry(field: &Field) -> bool {
    extension_name(field) == Some("geoarrow.wkb")
}

/// A nullable field `name` of `GEOMETRY`: well-known binary, with its GeoArrow extension and no
/// CRS.
pub fn geometry_field(name: &str) -> Field {
    Field::new(name, DataType::BinaryView, true).with_metadata(
        [
            (
                "ARROW:extension:name".to_string(),
                "geoarrow.wkb".to_string(),
            ),
            ("ARROW:extension:metadata".to_string(), "{}".to_string()),
        ]
        .into(),
    )
}

/// A nullable field `name` of a singleton string literal type, e.g. `'circle'`.
pub fn literal_field(name: &str, value: &str) -> Field {
    let encoded = serde_json::to_string(value).expect("string JSON encoding");
    Field::new(name, DataType::Utf8View, true).with_metadata(
        [
            (
                "ARROW:extension:name".to_string(),
                LITERAL_EXTENSION_NAME.to_string(),
            ),
            ("ARROW:extension:metadata".to_string(), encoded),
        ]
        .into(),
    )
}

/// The singleton string value when `field` has the `avenger.literal` extension.
pub fn literal_value(field: &Field) -> Option<String> {
    if extension_name(field) == Some(LITERAL_EXTENSION_NAME) {
        let meta = field.metadata().get("ARROW:extension:metadata")?;
        serde_json::from_str(meta).ok()
    } else {
        None
    }
}

/// Whether `field` has the `avenger.literal` extension.
pub fn is_literal(field: &Field) -> bool {
    extension_name(field) == Some(LITERAL_EXTENSION_NAME)
}

/// A nullable field `name` of a pure string-literal union (`'a' | 'b'`), stored as `Utf8View`.
pub fn enum_field(name: &str, values: &[String]) -> Field {
    let encoded = serde_json::to_string(values).expect("string array JSON encoding");
    Field::new(name, DataType::Utf8View, true).with_metadata(
        [
            (
                "ARROW:extension:name".to_string(),
                ENUM_EXTENSION_NAME.to_string(),
            ),
            ("ARROW:extension:metadata".to_string(), encoded),
        ]
        .into(),
    )
}

/// The allowed string values when `field` has the `avenger.enum` extension.
pub fn enum_values(field: &Field) -> Option<Vec<String>> {
    if extension_name(field) == Some(ENUM_EXTENSION_NAME) {
        let meta = field.metadata().get("ARROW:extension:metadata")?;
        serde_json::from_str(meta).ok()
    } else {
        None
    }
}

/// Whether `field` has the `avenger.enum` extension.
pub fn is_enum(field: &Field) -> bool {
    extension_name(field) == Some(ENUM_EXTENSION_NAME)
}

/// A nullable field `name` of a tagged-struct closed union (`Idle | Ready`).
/// Stores `ARROW:extension:name = "avenger.union"` on both the outer `Field` and the inner
/// `__tag` child field so the union identity survives DataFusion paths (such as `ScalarValue::List`
/// and `make_array`) that preserve `DataType::Struct(Fields)` but drop outer `List` item metadata.
pub fn union_field(name: &str, variants: &[Field]) -> Field {
    let mut fields = Vec::with_capacity(variants.len() + 1);
    fields.push(union_tag_field());
    fields.extend(variants.iter().cloned());
    Field::new(name, DataType::Struct(Fields::from(fields)), true).with_metadata(
        [
            (
                "ARROW:extension:name".to_string(),
                UNION_EXTENSION_NAME.to_string(),
            ),
            ("ARROW:extension:metadata".to_string(), "{}".to_string()),
        ]
        .into(),
    )
}

/// The internal `__tag` child field of a tagged-struct union.
pub(crate) fn union_tag_field() -> Field {
    Field::new("__tag", DataType::Int8, false).with_metadata(
        [(
            "ARROW:extension:name".to_string(),
            UNION_EXTENSION_NAME.to_string(),
        )]
        .into(),
    )
}

/// Whether `dt` is the Arrow `DataType::Struct` of a tagged-struct union (`avenger.union`).
pub fn is_union_data_type(dt: &DataType) -> bool {
    matches!(
        dt,
        DataType::Struct(fields)
            if fields.len() >= 2
                && fields[0].name() == "__tag"
                && extension_name(&fields[0]) == Some(UNION_EXTENSION_NAME)
    )
}

/// Whether `field` has the `avenger.union` extension (on the field itself or its `__tag` child).
pub fn is_union(field: &Field) -> bool {
    extension_name(field) == Some(UNION_EXTENSION_NAME) || is_union_data_type(field.data_type())
}

/// Whether `field` or any nested `List`/`Struct` child carries an `ARROW:extension:name`.
pub fn has_extension(field: &Field) -> bool {
    if field.metadata().contains_key("ARROW:extension:name") {
        return true;
    }
    match field.data_type() {
        DataType::List(child)
        | DataType::LargeList(child)
        | DataType::ListView(child)
        | DataType::FixedSizeList(child, _) => has_extension(child),
        DataType::Struct(fields) => fields.iter().any(|f| has_extension(f)),
        _ => false,
    }
}

/// Format a string literal type in single-quoted GoogleSQL spelling, e.g. `'circle'`.
pub fn format_string_literal(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('\'');
    out
}

/// The Arrow type of the type `ty`, or the error at its text. The type of a `GEOMETRY` is its
/// storage, without the extension that [`field`] keeps.
pub fn arrow_type(ty: &ast::Type) -> Result<DataType, TypeError> {
    field(ty).map(|field| field.data_type().clone())
}

/// A nullable field without a name of the type `ty`, or the error at its text.
pub fn field(ty: &ast::Type) -> Result<Field, TypeError> {
    resolve(ty, &mut |named| named_type(named))
}

/// A nullable field without a name of the Arrow type `data`.
pub(crate) fn plain(data: DataType) -> Field {
    Field::new("", data, true)
}

pub(crate) fn resolve(
    ty: &ast::Type,
    lookup: &mut dyn FnMut(&ast::NamedType) -> Result<Field, TypeError>,
) -> Result<Field, TypeError> {
    match ty {
        ast::Type::NamedType(named) => lookup(named),
        ast::Type::ArrayType(array) => {
            let Some(element) = array.ty() else {
                return Err(TypeError::new(
                    array.range(),
                    "an ARRAY needs its element type",
                ));
            };
            if matches!(element, ast::Type::ArrayType(_)) {
                return Err(TypeError::new(
                    element.range(),
                    "an array can't hold arrays, as in GoogleSQL",
                ));
            }
            let element = resolve(&element, lookup)?;
            if matches!(element.data_type(), DataType::List(_)) {
                return Err(TypeError::new(
                    array.range(),
                    "an array can't hold arrays, as in GoogleSQL",
                ));
            }
            Ok(plain(DataType::List(Arc::new(element.with_name("item")))))
        }
        ast::Type::StructType(structure) => {
            if let Some(rest) = structure.struct_rest() {
                return Err(TypeError::new(
                    rest.range(),
                    "Open STRUCT<..., ...> bounds are only valid in SQL input parameters",
                ));
            }
            let fields = structure
                .struct_entries()
                .map(|entry| match entry {
                    ast::StructEntry::StructField(field) => {
                        // A field without a name is anonymous, as in GoogleSQL.
                        let name = field
                            .name()
                            .and_then(|name| name.text())
                            .unwrap_or_default();
                        let Some(ty) = field.ty() else {
                            return Err(TypeError::new(field.range(), "a field needs a type"));
                        };
                        Ok(resolve(&ty, lookup)?.with_name(name))
                    }
                    ast::StructEntry::StructSpread(spread) => Err(TypeError::new(
                        spread.range(),
                        "Struct field expansion requires a resolved type alias",
                    )),
                })
                .collect::<Result<Fields, _>>()?;
            Ok(plain(DataType::Struct(fields)))
        }
        ast::Type::RangeType(range) => Err(TypeError::new(
            range.range(),
            "avenger-sql doesn't support the RANGE type",
        )),
        ast::Type::LiteralType(lit) => {
            let value = lit.string_value().ok_or_else(|| {
                TypeError::new(lit.range(), "Invalid string literal in type")
            })?;
            Ok(literal_field("", &value))
        }
        ast::Type::UnionType(union) => {
            let mut members = Vec::new();
            for member in union.types() {
                let field = resolve(&member, lookup)?;
                let ty = crate::library::Ty::of_field(&field).ok_or_else(|| {
                    TypeError::new(member.range(), "Unsupported SQL type in union")
                })?;
                members.push(ty);
            }
            let ty = crate::library::Ty::union(members)
                .map_err(|msg| TypeError::new(union.range(), msg))?;
            Ok(ty.field(""))
        }
    }
}

pub(crate) fn named_type(named: &ast::NamedType) -> Result<Field, TypeError> {
    if let Some(args) = named.type_args() {
        return Err(TypeError::new(
            args.range(),
            "This type does not accept type arguments",
        ));
    }
    if let Some(params) = named.type_params() {
        return Err(TypeError::new(
            params.range(),
            "avenger-sql's types take no parameters",
        ));
    }
    if named.interval_kw().is_some() {
        return Ok(plain(DataType::Interval(IntervalUnit::MonthDayNano)));
    }
    let Some(name) = named.name_ref() else {
        return Err(TypeError::new(named.range(), "expected a type"));
    };
    let text = name.text().unwrap_or_default();
    let ty = match text.to_ascii_uppercase().as_str() {
        "INT64" => DataType::Int64,
        "FLOAT64" => DataType::Float64,
        "NUMERIC" | "DECIMAL" => DataType::Decimal128(38, 9),
        "BIGNUMERIC" | "BIGDECIMAL" => DataType::Decimal256(76, 38),
        "BOOL" => DataType::Boolean,
        "STRING" => DataType::Utf8View,
        "BYTES" => DataType::Binary,
        "DATE" => DataType::Date32,
        "TIME" => DataType::Time64(TimeUnit::Microsecond),
        "DATETIME" => datetime(),
        "TIMESTAMP" => timestamp(),
        "GEOMETRY" => return Ok(geometry_field("")),
        "JSON" => {
            return Err(TypeError::new(
                name.range(),
                "avenger-sql doesn't support the JSON type",
            ))
        }
        _ => {
            return Err(TypeError::new(
                name.range(),
                format!("`{text}` is not a type of avenger-sql"),
            ))
        }
    };
    Ok(plain(ty))
}

/// The name of the type of `field` in GoogleSQL's terms: `GEOMETRY`, singleton literal,
/// string enum, or closed union by its extension, and the name of its Arrow type otherwise.
pub fn field_name(field: &Field) -> String {
    if is_geometry(field) {
        return "GEOMETRY".to_string();
    }
    if let Some(value) = literal_value(field) {
        return format_string_literal(&value);
    }
    if let Some(values) = enum_values(field) {
        return values
            .iter()
            .map(|value| format_string_literal(value))
            .collect::<Vec<_>>()
            .join(" | ");
    }
    if is_union(field) {
        if let DataType::Struct(fields) = field.data_type() {
            if fields.len() >= 2 {
                return fields[1..]
                    .iter()
                    .map(|variant| field_name(variant))
                    .collect::<Vec<_>>()
                    .join(" | ");
            }
        }
    }
    googlesql_name(field.data_type())
}

/// The name of the Arrow type `ty` in GoogleSQL's terms, such as `INT64` for `Int64`, or its
/// Arrow name for a type that GoogleSQL doesn't have, such as `Int32`. A field of geometry in an
/// array or a struct is `GEOMETRY`, and [`field_name`] names a field itself.
pub fn googlesql_name(ty: &DataType) -> String {
    match ty {
        DataType::Int64 => "INT64".to_string(),
        DataType::Float64 => "FLOAT64".to_string(),
        DataType::Decimal128(..) => "NUMERIC".to_string(),
        DataType::Decimal256(..) => "BIGNUMERIC".to_string(),
        DataType::Boolean => "BOOL".to_string(),
        DataType::Utf8 | DataType::Utf8View | DataType::LargeUtf8 => "STRING".to_string(),
        DataType::Binary | DataType::BinaryView | DataType::LargeBinary => "BYTES".to_string(),
        DataType::Date32 => "DATE".to_string(),
        DataType::Time64(TimeUnit::Microsecond) => "TIME".to_string(),
        DataType::Timestamp(_, None) => "DATETIME".to_string(),
        DataType::Timestamp(_, Some(_)) => "TIMESTAMP".to_string(),
        DataType::Interval(_) | DataType::Duration(_) => "INTERVAL".to_string(),
        DataType::List(field) | DataType::LargeList(field) | DataType::ListView(field) => {
            format!("ARRAY<{}>", field_name(field))
        }
        DataType::Struct(fields) if is_union_data_type(ty) => fields[1..]
            .iter()
            .map(|variant| field_name(variant))
            .collect::<Vec<_>>()
            .join(" | "),
        DataType::Struct(fields) => {
            let fields: Vec<String> = fields
                .iter()
                .map(|field| match field.name().is_empty() {
                    true => field_name(field),
                    false => format!("{} {}", field.name(), field_name(field)),
                })
                .collect();
            format!("STRUCT<{}>", fields.join(", "))
        }
        other => other.to_string(),
    }
}
