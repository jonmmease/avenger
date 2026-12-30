//! The forms of a function: its valid combinations of arguments, with their types, and the
//! resolution of a call's form.
//!
//! A form is declared as text in the shape of GoogleSQL's listing of signatures, with names:
//!
//! ```text
//! (value: T, position: INT64[, length: INT64]) -> T where T: STRING | BYTES
//! ```
//!
//! An argument in brackets is optional, `name: TYPE...` repeats, and `name => TYPE` takes its
//! argument only by name. A type is a GoogleSQL type, `ARRAY<...>`, `STRUCT<name TYPE, ...>`,
//! `ANY`, or a type variable that the `where` clause gives a set of types. An argument can also
//! take `PART(DATE)`, `PART(DATETIME)` or `PART(FIXED)`, a date part of the set; `CONST TYPE`, a
//! literal of the type; or a string-enum union `'a' | 'b'`, one of the strings.
//!
//! Resolution follows GoogleSQL's coercion. A literal coerces as its value can, as a string
//! literal to a `DATE`; `NULL` fits any type; `INT64` widens to `FLOAT64`, `NUMERIC` and
//! `BIGNUMERIC`, in that order of preference; `NUMERIC` to `BIGNUMERIC` and `FLOAT64`; and `DATE`
//! to `DATETIME`. A type variable takes the type of its set that its arguments coerce to at the
//! least cost, and a call takes the form of the least cost.

use std::{collections::BTreeMap, fmt, sync::Arc};

use datafusion::arrow::datatypes::{DataType, Field, Fields, IntervalUnit, TimeUnit};
use datafusion::{
    common::ScalarValue,
    logical_expr::{expr::Cast, Expr},
};

use super::DatePart;
use crate::types;

pub(crate) use crate::types::{geometry_field, is_geometry};

/// A `NULL` geometry, whose literal has the metadata of [`geometry_field`]: a cast of a `NULL`
/// to the storage of a geometry has no extension.
pub(crate) fn null_geometry() -> Expr {
    Expr::Literal(
        ScalarValue::BinaryView(None),
        Some(geometry_field("").metadata().clone().into()),
    )
}

/// `value` cast to the type of `field`, which a written type gives: a geometry, literal, enum,
/// or union keeps its extension.
pub(crate) fn cast_to_field(value: Expr, field: &Field) -> Expr {
    Expr::Cast(Cast::new_from_field(
        Box::new(value),
        Arc::new(field.clone().with_name("")),
    ))
}

/// Wrap `value` in `cast_to_field` when `field` carries top-level or nested Arrow extension metadata.
pub(crate) fn preserve_field(value: Expr, field: &Field) -> Expr {
    if types::has_extension(field) {
        cast_to_field(value, field)
    } else {
        value
    }
}

/// A typed `NULL` matching `field`, preserving geometry, literal, enum, union, and nested
/// Arrow extension metadata.
pub(crate) fn null_of_field(field: &Field) -> Expr {
    if types::is_geometry(field) {
        null_geometry()
    } else if types::has_extension(field) {
        cast_to_field(Expr::Literal(ScalarValue::Null, None), field)
    } else {
        datafusion::logical_expr::cast(
            Expr::Literal(ScalarValue::Null, None),
            field.data_type().clone(),
        )
    }
}

/// A type of a form.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Ty {
    Int64,
    Float64,
    Numeric,
    BigNumeric,
    Bool,
    String,
    Bytes,
    /// A chart of avenger's functions, the result of a mark or a composition: `BYTES` of the
    /// chart's message, in a field with the chart's extension.
    Chart,
    /// A plot or layer tool bundle (`TOOLS` parameter on `CREATE MARK` / `CREATE COMPONENT`).
    Tools,
    /// A geometry: `BYTES` of its well-known binary, in a field with a GeoArrow extension.
    Geometry,
    Date,
    Time,
    Datetime,
    Timestamp,
    /// An interval with unknown or mixed units. Also the signature constraint.
    Interval,
    /// A whole number of calendar months.
    Calendar,
    /// A fixed duration in microseconds.
    Fixed,
    /// A singleton string literal type, e.g. `'circle'`.
    StringLiteral(String),
    /// A closed union of canonically sorted, structurally distinct types (`A | B`).
    Union(Vec<Ty>),
    Array(Box<Ty>),
    Struct(Vec<(String, Ty)>),
    /// Open struct bound `STRUCT<field TYPE, ...>` valid only on table-function column selectors.
    OpenStruct(Vec<(String, Ty)>),
    /// A type variable of the form.
    Var(String),
    /// Any type.
    Any,
    /// The type of `NULL`, of an argument.
    Null,
    /// A table, the result of a table function.
    Table,
}

impl Ty {
    pub(crate) fn is_interval(&self) -> bool {
        matches!(self, Ty::Interval | Ty::Fixed | Ty::Calendar)
    }

    /// Whether this type is a pure union of string literals (`'a' | 'b'`), stored as `Utf8View`.
    pub fn is_string_enum(&self) -> bool {
        matches!(
            self,
            Ty::Union(variants)
                if !variants.is_empty()
                    && variants.iter().all(|v| matches!(v, Ty::StringLiteral(_)))
        )
    }

    /// The string values of a singleton string literal or pure string-enum union.
    pub fn string_enum_values(&self) -> Option<Vec<&str>> {
        match self {
            Ty::StringLiteral(s) => Some(vec![s.as_str()]),
            Ty::Union(variants)
                if !variants.is_empty()
                    && variants.iter().all(|v| matches!(v, Ty::StringLiteral(_))) =>
            {
                Some(
                    variants
                        .iter()
                        .filter_map(|v| match v {
                            Ty::StringLiteral(s) => Some(s.as_str()),
                            _ => None,
                        })
                        .collect(),
                )
            }
            _ => None,
        }
    }

    /// Build a canonical string-enum union (or singleton string literal) from literal values.
    pub fn string_enum(values: impl IntoIterator<Item = impl Into<String>>) -> Ty {
        let variants: Vec<Ty> = values
            .into_iter()
            .map(|v| Ty::StringLiteral(v.into()))
            .collect();
        Ty::union(variants).expect("string enum has valid distinct literals")
    }

    /// Whether this type is a singleton string literal or pure string-literal enum.
    pub fn is_narrow_string(&self) -> bool {
        matches!(self, Ty::StringLiteral(_)) || self.is_string_enum()
    }

    /// Whether this type is `STRING`, a singleton string literal, or a pure string-literal enum.
    pub(crate) fn is_string_like(&self) -> bool {
        *self == Ty::String || self.is_narrow_string()
    }

    /// Whether this type is a tagged-struct closed union (not a pure string-literal enum).
    pub(crate) fn is_tagged_union(&self) -> bool {
        matches!(self, Ty::Union(_)) && !self.is_string_enum()
    }

    /// Fields shared across every struct variant of a closed union, with their merged types.
    /// Returns `None` when the type is not an all-struct union or has no shared compatible fields.
    pub fn shared_fields(&self) -> Option<Vec<(String, Ty)>> {
        let Ty::Union(variants) = self else {
            return None;
        };
        let structs: Vec<&[(String, Ty)]> = variants
            .iter()
            .map(|v| match v {
                Ty::Struct(fs) => Some(fs.as_slice()),
                _ => None,
            })
            .collect::<Option<_>>()?;
        let first = *structs.first()?;
        let mut shared = Vec::new();
        for (name, _) in first {
            if name.is_empty() || name.starts_with("_field_") {
                continue;
            }
            let mut per_variant = Vec::with_capacity(structs.len());
            for fs in &structs {
                let mut matches = fs.iter().filter(|(n, _)| n.eq_ignore_ascii_case(name));
                match (matches.next(), matches.next()) {
                    (Some((_, f_ty)), None) => per_variant.push(f_ty.clone()),
                    _ => break,
                }
            }
            if per_variant.len() == structs.len() {
                if let Some(merged) = super::union::shared_field_ty(&per_variant) {
                    shared.push((name.clone(), merged));
                }
            }
        }
        (!shared.is_empty()).then_some(shared)
    }

    /// Build a canonical, flattened, deduplicated closed union type.
    pub(crate) fn union(raw: Vec<Ty>) -> Result<Ty, String> {
        let items = raw.into_iter().map(|t| (t, ())).collect();
        let (ty, _) = Self::union_with_meta(items, |(), len| vec![(); len])?;
        Ok(ty)
    }

    /// Build a canonical, flattened, deduplicated closed union type while keeping per-variant
    /// metadata aligned with canonical variant order.
    pub fn union_with_meta<T>(
        raw: Vec<(Ty, T)>,
        mut flatten: impl FnMut(T, usize) -> Vec<T>,
    ) -> Result<(Ty, Vec<T>), String> {
        fn normalize_interval(ty: Ty) -> Ty {
            match ty {
                Ty::Calendar | Ty::Fixed => Ty::Interval,
                Ty::Array(el) => Ty::Array(Box::new(normalize_interval(*el))),
                Ty::Struct(fields) => Ty::Struct(
                    fields
                        .into_iter()
                        .map(|(name, t)| (name, normalize_interval(t)))
                        .collect(),
                ),
                other => other,
            }
        }
        fn collect<T>(
            items: Vec<(Ty, T)>,
            out: &mut Vec<(Ty, T)>,
            flatten: &mut impl FnMut(T, usize) -> Vec<T>,
        ) {
            for (item, meta) in items {
                match item {
                    Ty::Union(nested) => {
                        let metas = flatten(meta, nested.len());
                        let pairs = nested.into_iter().zip(metas).collect();
                        collect(pairs, out, flatten);
                    }
                    other => out.push((normalize_interval(other), meta)),
                }
            }
        }
        let mut flat: Vec<(Ty, T)> = Vec::new();
        collect(raw, &mut flat, &mut flatten);
        if flat.is_empty() {
            return Err("Union type requires at least one alternative".to_string());
        }
        if flat.iter().any(|(v, _)| v.contains_open_struct()) {
            return Err("Union type cannot contain an open STRUCT<..., ...> bound".to_string());
        }
        // Only reject symbolic overlap/duplicates on concrete types; if any variant contains
        // a type variable, keep flattened order until substitution.
        if flat.iter().any(|(v, _)| v.has_type_var()) {
            let (tys, metas): (Vec<_>, Vec<_>) = flat.into_iter().unzip();
            let ty = if tys.len() == 1 {
                tys.into_iter().next().unwrap()
            } else {
                Ty::Union(tys)
            };
            return Ok((ty, metas));
        }
        flat.sort_by_cached_key(|(v, _)| canonical_sort_key(v));
        for pair in flat.windows(2) {
            if same_type(&pair[0].0, &pair[1].0) {
                return Err(format!(
                    "Duplicate alternative `{}` in union type",
                    pair[1].0
                ));
            }
        }
        let has_string = flat.iter().any(|(v, _)| *v == Ty::String);
        if has_string {
            if let Some((Ty::StringLiteral(s), _)) =
                flat.iter().find(|(v, _)| matches!(v, Ty::StringLiteral(_)))
            {
                return Err(format!(
                    "Union type cannot combine STRING with string literal {}",
                    types::format_string_literal(s)
                ));
            }
        }
        if flat.len() > 128 {
            return Err("Union type cannot have more than 128 variants".to_string());
        }
        let (tys, metas): (Vec<_>, Vec<_>) = flat.into_iter().unzip();
        let ty = if tys.len() == 1 {
            tys.into_iter().next().unwrap()
        } else {
            Ty::Union(tys)
        };
        Ok((ty, metas))
    }

    /// Whether this type or any nested field/element contains a generic type variable.
    pub(crate) fn has_type_var(&self) -> bool {
        match self {
            Ty::Var(_) => true,
            Ty::Array(element) => element.has_type_var(),
            Ty::Struct(fields) | Ty::OpenStruct(fields) => {
                fields.iter().any(|(_, ty)| ty.has_type_var())
            }
            Ty::Union(variants) => variants.iter().any(Ty::has_type_var),
            _ => false,
        }
    }

    /// Whether this type or any nested field/element is an open struct bound.
    pub(crate) fn contains_open_struct(&self) -> bool {
        match self {
            Ty::OpenStruct(_) => true,
            Ty::Array(element) => element.contains_open_struct(),
            Ty::Struct(fields) => fields.iter().any(|(_, ty)| ty.contains_open_struct()),
            Ty::Union(variants) => variants.iter().any(Ty::contains_open_struct),
            _ => false,
        }
    }

    pub(crate) fn contains_interval(&self) -> bool {
        match self {
            Ty::Array(element) => element.contains_interval(),
            Ty::Struct(fields) | Ty::OpenStruct(fields) => {
                fields.iter().any(|(_, ty)| ty.contains_interval())
            }
            Ty::Union(variants) => variants.iter().any(Ty::contains_interval),
            _ => self.is_interval(),
        }
    }

    pub(crate) fn has_general(&self) -> bool {
        match self {
            Ty::Interval => true,
            Ty::Array(element) => element.has_general(),
            Ty::Struct(fields) | Ty::OpenStruct(fields) => {
                fields.iter().any(|(_, ty)| ty.has_general())
            }
            Ty::Union(variants) => variants.iter().any(Ty::has_general),
            _ => false,
        }
    }

    pub(crate) fn key(&self, operation: &str) -> Result<(), String> {
        if self.has_general() {
            return Err(format!("{operation} requires one known INTERVAL family. Cannot compare calendar months with fixed durations or use mixed or unknown units. Add both intervals to the same date to compare the resulting dates."));
        }
        Ok(())
    }

    pub(crate) fn generalize(&self) -> Self {
        self.join_intervals(&[])
    }

    /// Refine only interval leaves of a declared shape. A null provides
    /// no evidence, while an unknown interval forces a general result.
    pub(crate) fn join_intervals(&self, sources: &[&Ty]) -> Self {
        match self {
            Ty::Interval | Ty::Calendar | Ty::Fixed => {
                let mut known = sources.iter().copied().filter(|t| t.is_interval());
                match known.next() {
                    Some(first) if known.all(|ty| ty == first) => first.clone(),
                    _ => Ty::Interval,
                }
            }
            Ty::Array(element) => {
                let children = sources
                    .iter()
                    .filter_map(|ty| {
                        if let Ty::Array(child) = ty {
                            Some(child.as_ref())
                        } else {
                            None
                        }
                    })
                    .collect::<Vec<_>>();
                Ty::Array(Box::new(element.join_intervals(&children)))
            }
            Ty::Struct(fields) => Ty::Struct(
                fields
                    .iter()
                    .enumerate()
                    .map(|(i, (name, ty))| {
                        let children = sources
                            .iter()
                            .filter_map(|source| {
                                if let Ty::Struct(fs) = source {
                                    Some(&fs.get(i)?.1)
                                } else {
                                    None
                                }
                            })
                            .collect::<Vec<_>>();
                        (name.clone(), ty.join_intervals(&children))
                    })
                    .collect(),
            ),
            _ => self.clone(),
        }
    }

    /// The type of a value of `field`: chart, geometry, singleton literal, string enum, or
    /// closed union by its extension, and the type of its Arrow type otherwise, as
    /// [`Ty::of_arrow`] gives it.
    pub fn of_field(field: &Field) -> Option<Self> {
        if crate::functions::composition::is_chart(field) {
            Some(Ty::Chart)
        } else if is_geometry(field) {
            Some(Ty::Geometry)
        } else if let Some(value) = types::literal_value(field) {
            Some(Ty::StringLiteral(value))
        } else if let Some(values) = types::enum_values(field) {
            if values.len() < 2 {
                return None;
            }
            Some(Ty::Union(
                values.into_iter().map(Ty::StringLiteral).collect(),
            ))
        } else if types::is_union(field) {
            let DataType::Struct(fields) = field.data_type() else {
                return None;
            };
            if fields.len() < 3 || fields[0].name() != "__tag" {
                return None;
            }
            let variants = fields[1..]
                .iter()
                .map(|variant| Self::of_field(variant))
                .collect::<Option<Vec<_>>>()?;
            Some(Ty::Union(variants))
        } else {
            Self::of_arrow(field.data_type())
        }
    }

    /// `value` cast to the type, which has no variables. Preserves extension metadata on
    /// geometries, literals, enums, unions, and nested struct/array fields.
    pub(crate) fn cast(&self, value: Expr) -> Expr {
        let field = self.field("");
        if types::has_extension(&field) {
            cast_to_field(value, &field)
        } else {
            datafusion::logical_expr::cast(value, field.data_type().clone())
        }
    }

    /// A nullable field `name` of the type, with extension metadata for charts, geometries,
    /// singleton literals, string enums, and closed unions.
    pub(crate) fn field(&self, name: &str) -> Field {
        match self {
            Ty::Chart => avenger_chart::chart_field(name, true),
            Ty::Geometry => geometry_field(name),
            Ty::StringLiteral(value) => types::literal_field(name, value),
            Ty::Union(variants) if self.is_string_enum() => {
                let values: Vec<String> = variants
                    .iter()
                    .filter_map(|v| match v {
                        Ty::StringLiteral(s) => Some(s.clone()),
                        _ => None,
                    })
                    .collect();
                types::enum_field(name, &values)
            }
            Ty::Union(variants) => {
                let variant_fields: Vec<Field> = variants
                    .iter()
                    .enumerate()
                    .map(|(i, variant)| variant.field(&format!("_{i}")))
                    .collect();
                types::union_field(name, &variant_fields)
            }
            _ => Field::new(name, self.arrow(), true),
        }
    }

    /// The type of a value of the Arrow type `ty`, or `None` for a type that GoogleSQL lacks.
    /// Integers and floats of any width are `INT64` and `FLOAT64`, and every string type is a
    /// `STRING`.
    pub fn of_arrow(ty: &DataType) -> Option<Ty> {
        let ty = match ty {
            DataType::Null => Ty::Null,
            DataType::Boolean => Ty::Bool,
            DataType::Int8
            | DataType::Int16
            | DataType::Int32
            | DataType::Int64
            | DataType::UInt8
            | DataType::UInt16
            | DataType::UInt32
            | DataType::UInt64 => Ty::Int64,
            DataType::Float16 | DataType::Float32 | DataType::Float64 => Ty::Float64,
            DataType::Decimal32(..) | DataType::Decimal64(..) | DataType::Decimal128(..) => {
                Ty::Numeric
            }
            DataType::Decimal256(..) => Ty::BigNumeric,
            DataType::Utf8 | DataType::Utf8View | DataType::LargeUtf8 => Ty::String,
            DataType::Binary
            | DataType::BinaryView
            | DataType::LargeBinary
            | DataType::FixedSizeBinary(_) => Ty::Bytes,
            DataType::Date32 | DataType::Date64 => Ty::Date,
            DataType::Time32(_) | DataType::Time64(_) => Ty::Time,
            DataType::Timestamp(_, None) => Ty::Datetime,
            DataType::Timestamp(_, Some(_)) => Ty::Timestamp,
            DataType::Interval(IntervalUnit::YearMonth) => Ty::Calendar,
            DataType::Interval(IntervalUnit::DayTime) | DataType::Duration(_) => Ty::Fixed,
            DataType::Interval(IntervalUnit::MonthDayNano) => Ty::Interval,
            DataType::List(field)
            | DataType::LargeList(field)
            | DataType::ListView(field)
            | DataType::FixedSizeList(field, _) => Ty::Array(Box::new(Ty::of_field(field)?)),
            DataType::Struct(fields) if types::is_union_data_type(ty) => Ty::Union(
                fields[1..]
                    .iter()
                    .map(|field| Ty::of_field(field))
                    .collect::<Option<_>>()?,
            ),
            DataType::Struct(fields) => Ty::Struct(
                fields
                    .iter()
                    .map(|field| Some((field.name().clone(), Ty::of_field(field)?)))
                    .collect::<Option<_>>()?,
            ),
            DataType::Dictionary(_, value) => Ty::of_arrow(value)?,
            _ => return None,
        };
        Some(ty)
    }

    /// The Arrow type of the type, which has no variables.
    pub fn arrow(&self) -> DataType {
        match self {
            Ty::Int64 | Ty::Null | Ty::Any | Ty::Var(_) | Ty::Table | Ty::OpenStruct(_) => {
                DataType::Int64
            }
            Ty::Float64 => DataType::Float64,
            Ty::Numeric => DataType::Decimal128(38, 9),
            Ty::BigNumeric => DataType::Decimal256(76, 38),
            Ty::Bool => DataType::Boolean,
            Ty::String | Ty::StringLiteral(_) => DataType::Utf8View,
            Ty::Bytes => DataType::Binary,
            Ty::Chart | Ty::Tools | Ty::Geometry => DataType::BinaryView,
            Ty::Date => DataType::Date32,
            Ty::Time => DataType::Time64(TimeUnit::Microsecond),
            Ty::Datetime => types::datetime(),
            Ty::Timestamp => types::timestamp(),
            Ty::Calendar => DataType::Interval(IntervalUnit::YearMonth),
            Ty::Fixed => DataType::Duration(TimeUnit::Microsecond),
            Ty::Interval => DataType::Interval(IntervalUnit::MonthDayNano),
            Ty::Union(_) => self.field("").data_type().clone(),
            Ty::Array(element) => DataType::List(Arc::new(element.field("item"))),
            Ty::Struct(fields) => DataType::Struct(Fields::from(
                fields
                    .iter()
                    .map(|(name, ty)| ty.field(name))
                    .collect::<Vec<_>>(),
            )),
        }
    }

    /// Concrete Arrow struct type for a typed `NULL` matching an open struct bound.
    pub(crate) fn open_null_arrow(&self) -> DataType {
        match self {
            Ty::OpenStruct(fields) | Ty::Struct(fields) => DataType::Struct(Fields::from(
                fields
                    .iter()
                    .map(|(name, ty)| {
                        if ty.contains_open_struct() {
                            Field::new(name, ty.open_null_arrow(), true)
                        } else {
                            ty.field(name)
                        }
                    })
                    .collect::<Vec<_>>(),
            )),
            other => other.arrow(),
        }
    }

    /// The first variable of the type that `vars` doesn't declare.
    fn undeclared(&self, vars: &[(String, Vec<Ty>)]) -> Option<&str> {
        match self {
            Ty::Var(name) => (!vars.iter().any(|(var, _)| var == name)).then_some(name.as_str()),
            Ty::Array(element) => element.undeclared(vars),
            Ty::Struct(fields) | Ty::OpenStruct(fields) => {
                fields.iter().find_map(|(_, ty)| ty.undeclared(vars))
            }
            Ty::Union(variants) => variants.iter().find_map(|ty| ty.undeclared(vars)),
            _ => None,
        }
    }

    /// The type with the variables of `vars` replaced, and other variables kept.
    pub(crate) fn substitute(&self, vars: &BTreeMap<String, Ty>) -> Ty {
        match self {
            Ty::Var(name) => vars.get(name).cloned().unwrap_or_else(|| self.clone()),
            Ty::Array(element) => Ty::Array(Box::new(element.substitute(vars))),
            Ty::Struct(fields) => Ty::Struct(
                fields
                    .iter()
                    .map(|(name, ty)| (name.clone(), ty.substitute(vars)))
                    .collect(),
            ),
            Ty::OpenStruct(fields) => Ty::OpenStruct(
                fields
                    .iter()
                    .map(|(name, ty)| (name.clone(), ty.substitute(vars)))
                    .collect(),
            ),
            Ty::Union(variants) => {
                let substituted: Vec<Ty> = variants.iter().map(|ty| ty.substitute(vars)).collect();
                Ty::union(substituted.clone()).unwrap_or(Ty::Union(substituted))
            }
            other => other.clone(),
        }
    }
}

impl fmt::Display for Ty {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Ty::Int64 => f.write_str("INT64"),
            Ty::Float64 => f.write_str("FLOAT64"),
            Ty::Numeric => f.write_str("NUMERIC"),
            Ty::BigNumeric => f.write_str("BIGNUMERIC"),
            Ty::Bool => f.write_str("BOOL"),
            Ty::String => f.write_str("STRING"),
            Ty::Bytes => f.write_str("BYTES"),
            Ty::Chart => f.write_str("CHART"),
            Ty::Tools => f.write_str("TOOLS"),
            Ty::Geometry => f.write_str("GEOMETRY"),
            Ty::Date => f.write_str("DATE"),
            Ty::Time => f.write_str("TIME"),
            Ty::Datetime => f.write_str("DATETIME"),
            Ty::Timestamp => f.write_str("TIMESTAMP"),
            Ty::Fixed | Ty::Calendar | Ty::Interval => f.write_str("INTERVAL"),
            Ty::StringLiteral(value) => f.write_str(&types::format_string_literal(value)),
            Ty::Union(variants) => {
                let parts: Vec<String> = variants.iter().map(ToString::to_string).collect();
                f.write_str(&parts.join(" | "))
            }
            Ty::Array(element) => write!(f, "ARRAY<{element}>"),
            Ty::Struct(fields) => {
                let fields: Vec<String> = fields
                    .iter()
                    .map(|(name, ty)| format!("{name} {ty}"))
                    .collect();
                write!(f, "STRUCT<{}>", fields.join(", "))
            }
            Ty::OpenStruct(fields) => {
                if fields.is_empty() {
                    f.write_str("STRUCT<...>")
                } else {
                    let fields: Vec<String> = fields
                        .iter()
                        .map(|(name, ty)| format!("{name} {ty}"))
                        .collect();
                    write!(f, "STRUCT<{}, ...>", fields.join(", "))
                }
            }
            Ty::Var(name) => f.write_str(name),
            Ty::Any => f.write_str("ANY"),
            Ty::Null => f.write_str("NULL"),
            Ty::Table => f.write_str("TABLE"),
        }
    }
}

/// A set of date parts that an argument takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PartSet {
    /// The parts of a date: `DAY`, `WEEK`, `WEEK(day)`, `ISOWEEK`, `MONTH`, `QUARTER`, `YEAR`
    /// and `ISOYEAR`.
    Date,
    /// The parts of a date and of a time, from `MICROSECOND` to `ISOYEAR`.
    Datetime,
    /// The parts of a fixed length, from `MICROSECOND` to `DAY`.
    Fixed,
}

impl PartSet {
    pub fn contains(self, part: DatePart) -> bool {
        let date = matches!(
            part,
            DatePart::Day
                | DatePart::Week(_)
                | DatePart::IsoWeek
                | DatePart::Month
                | DatePart::Quarter
                | DatePart::Year
                | DatePart::IsoYear
        );
        let time = matches!(
            part,
            DatePart::Microsecond
                | DatePart::Millisecond
                | DatePart::Second
                | DatePart::Minute
                | DatePart::Hour
        );
        match self {
            PartSet::Date => date,
            PartSet::Datetime => date || time,
            PartSet::Fixed => time || part == DatePart::Day,
        }
    }

    /// The names of the parts of the set, for completion.
    pub fn names(self) -> Vec<&'static str> {
        let all = [
            ("MICROSECOND", DatePart::Microsecond),
            ("MILLISECOND", DatePart::Millisecond),
            ("SECOND", DatePart::Second),
            ("MINUTE", DatePart::Minute),
            ("HOUR", DatePart::Hour),
            ("DAY", DatePart::Day),
            ("WEEK", DatePart::Week(super::Weekday::Sunday)),
            ("ISOWEEK", DatePart::IsoWeek),
            ("MONTH", DatePart::Month),
            ("QUARTER", DatePart::Quarter),
            ("YEAR", DatePart::Year),
            ("ISOYEAR", DatePart::IsoYear),
        ];
        all.iter()
            .filter(|(_, part)| self.contains(*part))
            .map(|(name, _)| *name)
            .collect()
    }
}

/// What an argument of a form takes.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Accept {
    /// The parameters and result of a lambda.
    Lambda { params: Vec<Ty>, result: Ty },
    /// A measure parameter (`MEASURE<T>`), evaluated with `AGG(m)` or passed to `rasterize`.
    Measure(Ty),
    /// A column-list selector (`COLUMNS` or `COLUMNS<T>`).
    Columns(Option<Ty>),
    /// A value of the type.
    Value(Ty),
    /// A literal of the type.
    Const(Ty),
    /// A date part of the set.
    Part(PartSet),
}

impl Accept {
    pub fn string_enum_values(&self) -> Option<Vec<&str>> {
        match self {
            Self::Value(ty) | Self::Const(ty) => ty.string_enum_values(),
            _ => None,
        }
    }

    pub fn is_string_enum(&self) -> bool {
        matches!(self, Self::Value(ty) | Self::Const(ty) if ty.is_narrow_string())
    }
}

/// How many arguments an argument of a form takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Arity {
    Required,
    Optional,
    /// Any number, as the last argument that a call gives by position. Only arguments that a call
    /// names follow it, such as the options of `layer(chart, ..., tools => ...)`.
    Repeated,
}

/// An argument of a form.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FormArg {
    /// The parameter of the function that the argument takes.
    pub param: String,
    pub accept: Accept,
    pub arity: Arity,
    /// Whether a call gives the argument only by name.
    pub named_only: bool,
    /// Whether the argument is the target that a call writes, which the call marks with `&`, as
    /// the target of a widget.
    pub writes: bool,
}

/// The arguments and the result of a form, without its mapping.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Signature {
    pub args: Vec<FormArg>,
    pub result: Ty,
    /// The type variables and their sets of types. An empty set is any type.
    pub vars: Vec<(String, Vec<Ty>)>,
}

impl Signature {
    /// The index of the repeated argument, when the form has one.
    pub fn repeated(&self) -> Option<usize> {
        (self.args.iter()).position(|arg| arg.arity == Arity::Repeated)
    }

    /// The indices of the arguments other than a repeated one that a call gives by position, in
    /// order.
    pub fn positional(&self) -> impl Iterator<Item = usize> + '_ {
        let repeated = self.repeated();
        (0..self.args.len())
            .filter(move |&index| !self.args[index].named_only && Some(index) != repeated)
    }

    /// The signature of the declaration `text`, as the module describes it.
    pub fn parse(text: &str) -> Result<Signature, String> {
        Parser::new(text).signature()
    }

    /// The signature as GoogleSQL writes it, with the names of the parameters, and a variable of
    /// one type written as its type: `SUBSTR(value: STRING, position: INT64[, length: INT64]) ->
    /// STRING`.
    pub fn render(&self, name: &str) -> String {
        self.label(name).text
    }

    /// The signature as [`Signature::render`] writes it, and the range of each argument in it,
    /// such as `position: INT64`, which signature help marks while a call is at that argument.
    pub fn label(&self, name: &str) -> Label {
        let single: BTreeMap<String, Ty> = (self.vars.iter())
            .filter(|(_, set)| set.len() == 1)
            .map(|(var, set)| (var.clone(), set[0].clone()))
            .collect();
        let accept = |accept: &Accept| match accept {
            Accept::Lambda { params, result } => {
                let mut names = params
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(", ");
                if params.len() != 1 {
                    names = format!("({names})");
                }
                format!("FUNCTION<{names}->{result}>")
            }
            Accept::Measure(ty) => format!("MEASURE<{}>", ty.substitute(&single)),
            Accept::Columns(None) => "COLUMNS".to_string(),
            Accept::Columns(Some(ty)) => format!("COLUMNS<{}>", ty.substitute(&single)),
            Accept::Value(ty) => ty.substitute(&single).to_string(),
            Accept::Const(ty) => format!("CONST {}", ty.substitute(&single)),
            Accept::Part(set) => match set {
                PartSet::Date => "DATE PART".to_string(),
                PartSet::Datetime => "DATE OR TIME PART".to_string(),
                PartSet::Fixed => "TIME PART OR DAY".to_string(),
            },
        };
        let mut label = Label::new(name);
        for arg in &self.args {
            let core = match (arg.named_only, arg.writes) {
                (true, true) => format!("{} => &{}", arg.param, accept(&arg.accept)),
                (true, false) => format!("{} => {}", arg.param, accept(&arg.accept)),
                (false, true) => format!("&{}: {}", arg.param, accept(&arg.accept)),
                (false, false) => format!("{}: {}", arg.param, accept(&arg.accept)),
            };
            label.parameter(&core, arg.arity);
        }
        label
            .text
            .push_str(&format!(") -> {}", self.result.substitute(&single)));
        let multi: Vec<String> = (self.vars.iter())
            .filter(|(_, set)| set.len() != 1)
            .map(|(var, set)| match set.is_empty() {
                true => format!("{var}: ANY"),
                false => {
                    let set: Vec<String> = set.iter().map(Ty::to_string).collect();
                    format!("{var}: {}", set.join(" | "))
                }
            })
            .collect();
        if !multi.is_empty() {
            label.text.push_str(&format!(" where {}", multi.join(", ")));
        }
        label
    }
}

/// A signature as text, and the byte range of each of its arguments in the text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Label {
    pub text: String,
    pub args: Vec<std::ops::Range<usize>>,
}

impl Label {
    pub fn new(name: &str) -> Self {
        Self {
            text: format!("{name}("),
            args: Vec::new(),
        }
    }
    /// Record byte ranges before adding any optional or repetition punctuation.
    pub fn parameter(&mut self, text: &str, arity: Arity) {
        if arity == Arity::Optional {
            self.text.push('[');
        }
        if !self.args.is_empty() {
            self.text.push_str(", ");
        }
        let start = self.text.len();
        self.text.push_str(text);
        self.args.push(start..self.text.len());
        match arity {
            Arity::Required => {}
            Arity::Optional => self.text.push(']'),
            Arity::Repeated => self.text.push_str(", ..."),
        }
    }
}

/// What resolution knows of an argument of a call.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Observed {
    /// A value of the type, which is a literal when `literal` holds.
    Value(super::inference::Input),
    /// A date part.
    Part(DatePart),
}

/// Return `(index, cost)` of the unique minimum-cost item in `items`, or `None` if no item
/// matches or two items tie at the lowest cost.
pub(crate) fn unique_min_cost<T>(
    items: &[T],
    mut cost: impl FnMut(&T) -> Option<u32>,
) -> Option<(usize, u32)> {
    let mut best: Option<(usize, u32)> = None;
    let mut tied = false;
    for (i, item) in items.iter().enumerate() {
        let Some(c) = cost(item) else { continue };
        match best {
            None => {
                best = Some((i, c));
                tied = false;
            }
            Some((_, bc)) if c < bc => {
                best = Some((i, c));
                tied = false;
            }
            Some((_, bc)) if c == bc => tied = true,
            _ => {}
        }
    }
    (!tied).then_some(best?)
}

/// Find the unique lowest-cost variant in `variants` that accepts `(from, literal, string_literal)`.
/// Returns `None` if no variant accepts it or if two variants tie at the lowest cost.
pub(crate) fn unique_union_variant(
    from: &Ty,
    literal: bool,
    string_literal: Option<&str>,
    variants: &[Ty],
) -> Option<(usize, u32)> {
    unique_min_cost(variants, |variant| {
        coercion_value(from, literal, string_literal, variant)
    })
}

/// The cost of coercing a value of `from` to `to`, or `None` when it doesn't coerce.
pub fn coercion(from: &Ty, literal: bool, to: &Ty) -> Option<u32> {
    coercion_value(from, literal, None, to)
}

/// Like [`coercion`], additionally carrying the text of a string literal expression when known
/// so `'circle'` can coerce into `Ty::StringLiteral("circle")` or `'left' | 'right'`.
pub fn coercion_value(
    from: &Ty,
    literal: bool,
    string_literal: Option<&str>,
    to: &Ty,
) -> Option<u32> {
    if same_type(from, to) || *to == Ty::Any {
        return Some(0);
    }
    let cost = match (from, to) {
        (Ty::Null, _) => 1,
        (Ty::Calendar | Ty::Fixed, Ty::Interval) => 1,
        (Ty::String, Ty::StringLiteral(b)) if string_literal == Some(b.as_str()) => 0,
        (Ty::StringLiteral(_), Ty::String) => 1,
        (Ty::Union(_), Ty::String) if from.is_string_enum() => 1,
        (Ty::Union(from_vs), Ty::Union(to_vs)) => {
            let mut total = 0u32;
            for fv in from_vs {
                let (_, c) = unique_union_variant(fv, false, None, to_vs)?;
                total += c;
            }
            total + 1
        }
        (other, Ty::Union(to_vs)) => {
            let (_, c) = unique_union_variant(other, literal, string_literal, to_vs)?;
            c + 1
        }
        (Ty::Array(a), Ty::Array(b)) if **a == Ty::Null => {
            let _ = b;
            1
        }
        (Ty::Array(a), Ty::Array(b)) if same_type(&a.generalize(), &b.generalize()) => {
            coercion(a, false, b)?
        }
        (Ty::Array(a), Ty::Array(b))
            if matches!(b.as_ref(), Ty::Union(_))
                || (a.is_narrow_string() && **b == Ty::String) =>
        {
            coercion_value(a, literal, None, b)? + 1
        }
        (Ty::Int64, Ty::Float64) => 1,
        (Ty::Int64, Ty::Numeric) => 2,
        (Ty::Int64, Ty::BigNumeric) => 3,
        // A float literal coerces to a decimal beside one, as `NUMERIC '1.5' + 1.5` is a
        // `NUMERIC`.
        (Ty::Float64, Ty::Numeric | Ty::BigNumeric) if literal => 1,
        (Ty::Numeric, Ty::BigNumeric) => 1,
        (Ty::Numeric, Ty::Float64) => 2,
        (Ty::BigNumeric, Ty::Float64) => 1,
        (Ty::Date, Ty::Datetime) => 1,
        (Ty::String | Ty::StringLiteral(_), Ty::Date | Ty::Datetime | Ty::Time | Ty::Timestamp)
            if literal =>
        {
            1
        }
        // A struct coerces field by field, by place; an anonymous field, `_field_1` and so on,
        // takes the name of the other struct's field.
        (Ty::Struct(a), Ty::Struct(b)) if a.len() == b.len() => {
            let mut total = 0;
            for ((an, at), (bn, bt)) in a.iter().zip(b) {
                let anonymous = |name: &str| name.is_empty() || name.starts_with("_field_");
                if !an.eq_ignore_ascii_case(bn) && !anonymous(an) && !anonymous(bn) {
                    return None;
                }
                total += coercion(at, literal, bt)?;
            }
            total
        }
        (Ty::Struct(found) | Ty::OpenStruct(found), Ty::OpenStruct(want)) => {
            let mut total = 0;
            for (wn, wt) in want {
                let mut matches = found.iter().filter(|(fn_, _)| fn_.eq_ignore_ascii_case(wn));
                let (_, ft) = matches.next()?;
                if matches.next().is_some() {
                    return None;
                }
                total += coercion(ft, false, wt)?;
            }
            total
        }
        _ => return None,
    };
    Some(cost)
}

/// The common supertype of values of the types `observed`, each with whether it is a literal, by
/// the rule of a type variable of any type: the type of one of the values to which the others
/// coerce at the least cost, the first of them on a tie. Values that are all `NULL` take `INT64`.
pub fn supertype(observed: &[(Ty, bool)]) -> Option<Ty> {
    let mut candidates: Vec<&Ty> = Vec::new();
    for (ty, _) in observed {
        if *ty != Ty::Null && !candidates.contains(&ty) {
            candidates.push(ty);
        }
    }
    if candidates.is_empty() {
        return Some(Ty::Int64);
    }
    // A combination can have a family that none of the inputs had.
    let joined;
    if candidates.len() > 1 && candidates.iter().any(|t| t.contains_interval()) {
        joined = candidates
            .iter()
            .map(|ty| ty.join_intervals(&candidates))
            .collect::<Vec<_>>();
        candidates = joined.iter().collect();
    }
    let string_ty = Ty::String;
    if candidates.len() > 1
        && candidates.iter().all(|t| t.is_string_like())
        && !candidates.contains(&&string_ty)
    {
        candidates.push(&string_ty);
    }
    candidates
        .into_iter()
        .filter_map(|candidate| {
            let total = observed.iter().try_fold(0, |total, (ty, literal)| {
                Some(total + coercion(ty, *literal, candidate)?)
            })?;
            Some((total, candidate.clone()))
        })
        .min_by_key(|(total, _)| *total)
        .map(|(_, ty)| ty)
}

/// Flatten `Ty::Union` variants across `candidates`, deduplicating with [`same_type`], and
/// construct a canonical closed union.
fn flatten_variants<'a>(ty: &'a Ty, out: &mut Vec<&'a Ty>) {
    match ty {
        Ty::Union(variants) => {
            for v in variants {
                flatten_variants(v, out);
            }
        }
        other => out.push(other),
    }
}

fn literal_set(ty: &Ty) -> Option<Vec<&str>> {
    match ty {
        Ty::StringLiteral(s) => Some(vec![s.as_str()]),
        Ty::Union(vs) if ty.is_string_enum() => Some(
            vs.iter()
                .filter_map(|v| match v {
                    Ty::StringLiteral(s) => Some(s.as_str()),
                    _ => None,
                })
                .collect(),
        ),
        _ => None,
    }
}

/// Whether every pair of distinct struct variants across `candidates` (from different candidates)
/// is separated by a named literal/string-enum discriminant field whose value sets are disjoint.
pub(crate) fn has_disjoint_literal_discriminant(candidates: &[&Ty]) -> bool {
    let mut structs: Vec<(usize, &[(String, Ty)])> = Vec::new();
    for (origin, candidate) in candidates.iter().enumerate() {
        let mut flat = Vec::new();
        flatten_variants(candidate, &mut flat);
        for v in flat {
            match v {
                Ty::Struct(fs) => structs.push((origin, fs.as_slice())),
                _ => return false,
            }
        }
    }
    if structs.len() < 2 {
        return false;
    }
    for i in 0..structs.len() {
        for j in (i + 1)..structs.len() {
            if structs[i].0 == structs[j].0 {
                continue;
            }
            let same = structs[i].1.len() == structs[j].1.len()
                && structs[i]
                    .1
                    .iter()
                    .zip(structs[j].1)
                    .all(|((na, ta), (nb, tb))| na.eq_ignore_ascii_case(nb) && same_type(ta, tb));
            if same {
                continue;
            }
            let disjoint = structs[i].1.iter().any(|(name_a, ty_a)| {
                let Some(set_a) = literal_set(ty_a) else {
                    return false;
                };
                let Some((_, ty_b)) = structs[j]
                    .1
                    .iter()
                    .find(|(name_b, _)| name_b.eq_ignore_ascii_case(name_a))
                else {
                    return false;
                };
                let Some(set_b) = literal_set(ty_b) else {
                    return false;
                };
                set_a.iter().all(|a| !set_b.contains(a))
            });
            if !disjoint {
                return false;
            }
        }
    }
    true
}

/// Widen compatible string literals/enums, disjointly-tagged structs/sub-unions, or values
/// already contained in a superset union. Rejects unrelated mixed types such as `'a' | 'b'` +
/// `INT64`, tagged struct union + `INT64`, or untagged incompatible structs.
pub(crate) fn union_widen(candidates: &[&Ty]) -> Option<Ty> {
    if candidates.len() < 2
        || candidates
            .iter()
            .any(|t| matches!(t, Ty::Any | Ty::Table | Ty::OpenStruct(_) | Ty::Null))
    {
        return None;
    }
    let contains_ty = |sup_vs: &[Ty], target: &Ty| {
        sup_vs.iter().any(|sv| {
            same_type(sv, target) || (*sv == Ty::String && matches!(target, Ty::StringLiteral(_)))
        })
    };
    let has_superset_union = candidates.iter().any(|cand| {
        let Ty::Union(sup_vs) = cand else {
            return false;
        };
        candidates.iter().all(|other| {
            let mut flat = Vec::new();
            flatten_variants(other, &mut flat);
            flat.into_iter().all(|v| contains_ty(sup_vs, v))
        })
    });
    if candidates.iter().all(|t| t.is_narrow_string())
        || (candidates
            .iter()
            .all(|t| matches!(t, Ty::Struct(_)) || t.is_tagged_union())
            && has_disjoint_literal_discriminant(candidates))
        || has_superset_union
    {
        return Ty::union(candidates.iter().copied().cloned().collect()).ok();
    }
    None
}

/// Common column supertype for `STREAM_MERGE` and set operations (`UNION`, `INTERSECT`, `EXCEPT`).
/// Pure string-literal/enum inputs widen to a string-enum union, mixed `STRING` widens to `STRING`,
/// standard numeric coercions stay intact, and compatible tagged structs or sub-unions widen to a
/// canonical closed union.
pub fn column_supertype(observed: &[(Ty, bool)]) -> Option<Ty> {
    let mut candidates: Vec<&Ty> = Vec::new();
    for (ty, _) in observed {
        if *ty != Ty::Null && !candidates.contains(&ty) {
            candidates.push(ty);
        }
    }
    if candidates.is_empty() {
        return Some(Ty::Int64);
    }
    if candidates.len() == 1 {
        return Some(candidates[0].clone());
    }
    if candidates.iter().all(|t| t.is_narrow_string())
        || has_disjoint_literal_discriminant(&candidates)
    {
        return union_widen(&candidates);
    }
    supertype(observed).or_else(|| union_widen(&candidates))
}

/// The resolution of a call to a form: its cost, the type of each variable, and the type to
/// which each value argument coerces.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Resolution {
    // Count nonliteral conversions before comparing literal conversions.
    pub cost: [u32; 4],
    pub vars: BTreeMap<String, Ty>,
}

impl Signature {
    /// The resolution of the arguments `args`, each bound to the argument of the form at its
    /// index, or `None` when they don't fit. A repeated argument binds every argument at and
    /// after its index.
    pub(crate) fn resolve(&self, args: &[(usize, Observed)]) -> Option<Resolution> {
        use super::inference::{bounded, infer};
        let mut by_var = BTreeMap::new();
        for (index, observed) in args {
            // A writable argument carries the binding name and value together.
            // The binding checks the declared type without coercing the struct.
            if self.args[*index].writes {
                continue;
            }
            match (&self.args[*index].accept, observed) {
                (Accept::Part(_), Observed::Part(_)) => {}
                (Accept::Columns(_), Observed::Value(_)) => {}
                (
                    Accept::Value(want) | Accept::Const(want) | Accept::Measure(want),
                    Observed::Value(input),
                ) => {
                    if !(want.is_narrow_string()
                        && input.literal
                        && matches!(input.ty, Ty::String | Ty::StringLiteral(_)))
                    {
                        input.collect(want, &mut by_var).then_some(())?;
                    }
                }
                _ => return None,
            }
        }
        let mut resolution = Resolution {
            cost: [0; 4],
            vars: BTreeMap::new(),
        };
        for (name, allowed) in &self.vars {
            let values = by_var.get(name)?;
            let target = bounded(values, infer(values)?, allowed)?;
            resolution.vars.insert(name.clone(), target);
        }
        for (slot, observed) in args {
            if let Observed::Value(input) = observed {
                let target = self.arg_type(*slot, &resolution)?;
                let distance = match input.cost(&target) {
                    Some(distance) => distance,
                    None if target.is_narrow_string()
                        && input.literal
                        && matches!(input.ty, Ty::String | Ty::StringLiteral(_)) =>
                    {
                        100
                    }
                    None => return None,
                };
                if distance > 0 {
                    let offset = if input.literal || input.ty == Ty::Null {
                        2
                    } else {
                        0
                    };
                    resolution.cost[offset] += 1;
                    resolution.cost[offset + 1] += distance;
                }
            }
        }
        Some(resolution)
    }

    /// The type that the argument at `index` coerces to under `resolution`.
    pub(crate) fn arg_type(&self, index: usize, resolution: &Resolution) -> Option<Ty> {
        if self.args[index].writes {
            return Some(Ty::Any);
        }
        match &self.args[index].accept {
            Accept::Value(ty) | Accept::Const(ty) | Accept::Measure(ty) => {
                Some(ty.substitute(&resolution.vars))
            }
            Accept::Columns(_) => Some(Ty::Any),
            Accept::Lambda { .. } | Accept::Part(_) => None,
        }
    }

    /// The type of the result under `resolution`.
    pub(crate) fn result_type(&self, resolution: &Resolution) -> Ty {
        self.result.substitute(&resolution.vars)
    }
}

/// The parser of the declaration of a form.
struct Parser<'a> {
    text: &'a str,
    position: usize,
}

impl<'a> Parser<'a> {
    fn new(text: &'a str) -> Self {
        Self { text, position: 0 }
    }

    fn rest(&self) -> &'a str {
        &self.text[self.position..]
    }

    fn skip_space(&mut self) {
        let trimmed = self.rest().trim_start();
        self.position = self.text.len() - trimmed.len();
    }

    fn eat(&mut self, token: &str) -> bool {
        self.skip_space();
        match self.rest().starts_with(token) {
            true => {
                self.position += token.len();
                true
            }
            false => false,
        }
    }

    fn expect(&mut self, token: &str) -> Result<(), String> {
        match self.eat(token) {
            true => Ok(()),
            false => Err(format!(
                "expected `{token}` at `{}` in `{}`",
                self.rest(),
                self.text
            )),
        }
    }

    fn word(&mut self) -> Result<String, String> {
        self.skip_space();
        let length = self
            .rest()
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(self.rest().len());
        if length == 0 {
            return Err(format!(
                "expected a name at `{}` in `{}`",
                self.rest(),
                self.text
            ));
        }
        let word = self.rest()[..length].to_string();
        self.position += length;
        Ok(word)
    }

    fn signature(mut self) -> Result<Signature, String> {
        self.expect("(")?;
        let mut args = Vec::new();
        if !self.eat(")") {
            loop {
                let optional = self.eat("[");
                if optional && !args.is_empty() {
                    self.expect(",")?;
                }
                let mut arg = self.arg()?;
                if optional {
                    arg.arity = Arity::Optional;
                    self.expect("]")?;
                }
                args.push(arg);
                if self.eat(")") {
                    break;
                }
                // An optional argument after the first writes its comma inside its brackets.
                self.skip_space();
                if self.rest().starts_with('[') {
                    continue;
                }
                self.expect(",")?;
            }
        }
        if let Some(index) = (args.iter()).position(|arg: &FormArg| arg.arity == Arity::Repeated) {
            if !args[index + 1..].iter().all(|arg| arg.named_only) {
                return Err("only named arguments follow a repeated one".to_string());
            }
        }
        self.expect("->")?;
        let result = self.ty()?;
        let mut vars = Vec::new();
        if self.eat("where") {
            loop {
                let name = self.word()?;
                self.expect(":")?;
                let mut set = Vec::new();
                if !self.eat("ANY") {
                    loop {
                        set.push(self.ty_atom()?);
                        if !self.eat("|") {
                            break;
                        }
                    }
                }
                vars.push((name, set));
                if !self.eat(",") {
                    break;
                }
            }
        }
        self.skip_space();
        if !self.rest().is_empty() {
            return Err(format!("unexpected `{}` in `{}`", self.rest(), self.text));
        }
        let signature = Signature { args, result, vars };
        let types = (signature.args.iter())
            .filter_map(|arg| match &arg.accept {
                Accept::Value(ty) | Accept::Const(ty) | Accept::Measure(ty) => Some(ty),
                Accept::Columns(Some(ty)) => Some(ty),
                _ => None,
            })
            .chain([&signature.result])
            .chain(signature.vars.iter().flat_map(|(_, set)| set));
        for ty in types {
            if let Some(name) = ty.undeclared(&signature.vars) {
                return Err(format!("`{name}` is not a type in `{}`", self.text));
            }
        }
        Ok(signature)
    }

    fn arg(&mut self) -> Result<FormArg, String> {
        let param = self.word()?;
        let named_only = match (self.eat("=>"), self.eat(":")) {
            (true, _) => true,
            (false, true) => false,
            _ => {
                return Err(format!(
                    "expected `:` or `=>` after `{param}` in `{}`",
                    self.text
                ))
            }
        };
        let accept = if self.eat("PART(") {
            let set = match self.word()?.as_str() {
                "DATE" => PartSet::Date,
                "DATETIME" => PartSet::Datetime,
                "FIXED" => PartSet::Fixed,
                other => return Err(format!("no part set {other}")),
            };
            self.expect(")")?;
            Accept::Part(set)
        } else if self.eat("CONST ") {
            Accept::Const(self.ty()?)
        } else if self.eat("MEASURE<") {
            let ty = self.ty()?;
            self.expect(">")?;
            Accept::Measure(ty)
        } else if self.eat("COLUMNS<") {
            let ty = self.ty()?;
            self.expect(">")?;
            Accept::Columns(Some(ty))
        } else {
            let bare_columns = {
                self.skip_space();
                self.rest().starts_with("COLUMNS")
                    && !self.rest()["COLUMNS".len()..]
                        .starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
            };
            if bare_columns {
                self.position += "COLUMNS".len();
                Accept::Columns(None)
            } else {
                Accept::Value(self.ty()?)
            }
        };
        let arity = match self.eat("...") {
            true => Arity::Repeated,
            false => Arity::Required,
        };
        Ok(FormArg {
            param,
            accept,
            arity,
            named_only,
            writes: false,
        })
    }

    fn ty(&mut self) -> Result<Ty, String> {
        let first = self.ty_atom()?;
        if !self.eat("|") {
            return Ok(first);
        }
        let mut variants = vec![first];
        loop {
            variants.push(self.ty_atom()?);
            if !self.eat("|") {
                break;
            }
        }
        Ty::union(variants)
    }

    fn string_literal(&mut self) -> Result<String, String> {
        let mut out = String::new();
        let mut chars = self.rest().char_indices();
        while let Some((idx, ch)) = chars.next() {
            match ch {
                '\\' => {
                    let (_, escaped) = chars.next().ok_or("an unclosed string")?;
                    out.push(escaped);
                }
                '\'' => {
                    self.position += idx + 1;
                    return Ok(out);
                }
                other => out.push(other),
            }
        }
        Err("an unclosed string".to_string())
    }

    fn ty_atom(&mut self) -> Result<Ty, String> {
        if self.eat("'") {
            return Ok(Ty::StringLiteral(self.string_literal()?));
        }
        let word = self.word()?;
        let ty = match word.as_str() {
            "INT64" => Ty::Int64,
            "FLOAT64" => Ty::Float64,
            "NUMERIC" => Ty::Numeric,
            "BIGNUMERIC" => Ty::BigNumeric,
            "BOOL" => Ty::Bool,
            "STRING" => Ty::String,
            "BYTES" => Ty::Bytes,
            "CHART" => Ty::Chart,
            "TOOLS" => Ty::Tools,
            "GEOMETRY" => Ty::Geometry,
            "DATE" => Ty::Date,
            "TIME" => Ty::Time,
            "DATETIME" => Ty::Datetime,
            "TIMESTAMP" => Ty::Timestamp,
            "INTERVAL" => Ty::Interval,
            "ANY" => Ty::Any,
            "TABLE" => Ty::Table,
            "ARRAY" => {
                self.expect("<")?;
                let element = self.ty()?;
                self.expect(">")?;
                Ty::Array(Box::new(element))
            }
            "STRUCT" => {
                self.expect("<")?;
                let mut fields = Vec::new();
                loop {
                    let name = self.word()?;
                    fields.push((name, self.ty()?));
                    if !self.eat(",") {
                        break;
                    }
                }
                self.expect(">")?;
                Ty::Struct(fields)
            }
            // Another name is a variable, which the `where` clause declares.
            name => Ty::Var(name.to_string()),
        };
        Ok(ty)
    }
}

/// Deterministic, case-insensitive, anonymous-field-normalized sort key for canonicalizing
/// closed union variants so equivalent unions always share identical `__tag` indices.
pub(crate) fn canonical_sort_key(ty: &Ty) -> String {
    match ty {
        Ty::Bool => "00:bool".to_string(),
        Ty::Int64 => "01:int64".to_string(),
        Ty::Float64 => "02:float64".to_string(),
        Ty::Numeric => "03:numeric".to_string(),
        Ty::BigNumeric => "04:bignumeric".to_string(),
        Ty::String => "05:string".to_string(),
        Ty::Bytes => "06:bytes".to_string(),
        Ty::Date => "07:date".to_string(),
        Ty::Time => "08:time".to_string(),
        Ty::Datetime => "09:datetime".to_string(),
        Ty::Timestamp => "10:timestamp".to_string(),
        Ty::Interval | Ty::Calendar | Ty::Fixed => "11:interval".to_string(),
        Ty::Geometry => "12:geometry".to_string(),
        Ty::Chart => "13:chart".to_string(),
        Ty::Null => "14:null".to_string(),
        Ty::Any => "15:any".to_string(),
        Ty::Table => "16:table".to_string(),
        Ty::Tools => "18:tools".to_string(),
        Ty::Var(name) => format!("17:var:{}", name.to_ascii_uppercase()),
        Ty::StringLiteral(s) => format!(
            "20:lit:{}",
            serde_json::to_string(s).expect("string JSON encoding")
        ),
        Ty::Array(el) => format!("30:arr:[{}]", canonical_sort_key(el)),
        Ty::Struct(fs) => {
            let parts: Vec<String> = fs
                .iter()
                .map(|(n, t)| {
                    let norm = if n.is_empty() || n.starts_with("_field_") {
                        String::new()
                    } else {
                        n.to_ascii_lowercase()
                    };
                    format!("{norm}:{}", canonical_sort_key(t))
                })
                .collect();
            format!("40:struct:{{{}}}", parts.join(","))
        }
        Ty::OpenStruct(fs) => {
            let parts: Vec<String> = fs
                .iter()
                .map(|(n, t)| format!("{}:{}", n.to_ascii_lowercase(), canonical_sort_key(t)))
                .collect();
            format!("41:open_struct:{{{}}}", parts.join(","))
        }
        Ty::Union(vs) => {
            let parts: Vec<String> = vs.iter().map(canonical_sort_key).collect();
            format!("50:union:({})", parts.join("|"))
        }
    }
}

pub(crate) fn same_type(a: &Ty, b: &Ty) -> bool {
    match (a, b) {
        (Ty::Array(a), Ty::Array(b)) => same_type(a, b),
        (Ty::Struct(a), Ty::Struct(b)) => {
            a.len() == b.len()
                && a.iter().zip(b).all(|((an, at), (bn, bt))| {
                    let anonymous = |n: &str| n.is_empty() || n.starts_with("_field_");
                    (an.eq_ignore_ascii_case(bn) || (anonymous(an) && anonymous(bn)))
                        && same_type(at, bt)
                })
        }
        (Ty::OpenStruct(a), Ty::OpenStruct(b)) => {
            a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|((an, at), (bn, bt))| an.eq_ignore_ascii_case(bn) && same_type(at, bt))
        }
        (Ty::Union(a), Ty::Union(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same_type(x, y))
        }
        _ => a == b,
    }
}

#[cfg(test)]
mod union_tests {
    use super::*;

    #[test]
    fn union_canonicalization_and_limits() {
        let a = Ty::union(vec![
            Ty::Struct(vec![("X".into(), Ty::Int64)]),
            Ty::Struct(vec![("a".into(), Ty::Int64)]),
        ])
        .unwrap();
        let b = Ty::union(vec![
            Ty::Struct(vec![("a".into(), Ty::Int64)]),
            Ty::Struct(vec![("x".into(), Ty::Int64)]),
        ])
        .unwrap();
        assert!(same_type(&a, &b));
        assert_eq!(canonical_sort_key(&a), canonical_sort_key(&b));

        assert!(Ty::union(vec![
            Ty::Struct(vec![("X".into(), Ty::Int64)]),
            Ty::Struct(vec![("x".into(), Ty::Int64)]),
        ])
        .is_err());
        assert!(Ty::union(vec![
            Ty::Array(Box::new(Ty::Calendar)),
            Ty::Array(Box::new(Ty::Interval)),
        ])
        .is_err());
        assert!(Ty::union(vec![
            Ty::OpenStruct(vec![("x".into(), Ty::Int64)]),
            Ty::Int64,
        ])
        .is_err());

        let too_many: Vec<Ty> = (0..129)
            .map(|i| Ty::StringLiteral(format!("v{i}")))
            .collect();
        assert!(Ty::union(too_many).is_err());
    }

    #[test]
    fn arrow_field_round_trips_literal_enum_union_and_nested() {
        let lit = Ty::StringLiteral("circle".into());
        assert_eq!(Ty::of_field(&lit.field("k")), Some(lit.clone()));

        let align = Ty::union(vec![
            Ty::StringLiteral("right".into()),
            Ty::StringLiteral("left".into()),
            Ty::StringLiteral("center".into()),
        ])
        .unwrap();
        assert!(align.is_string_enum());
        let align_field = align.field("align");
        assert_eq!(align_field.data_type(), &DataType::Utf8View);
        assert_eq!(Ty::of_field(&align_field), Some(align.clone()));

        let status = Ty::union(vec![
            Ty::Struct(vec![
                ("kind".into(), Ty::StringLiteral("ready".into())),
                ("n".into(), Ty::Int64),
            ]),
            Ty::Struct(vec![("kind".into(), Ty::StringLiteral("idle".into()))]),
        ])
        .unwrap();
        assert!(status.is_tagged_union());
        let status_field = status.field("status");
        assert!(types::is_union(&status_field));
        assert_eq!(Ty::of_field(&status_field), Some(status.clone()));

        let nested = Ty::Struct(vec![
            ("items".into(), Ty::Array(Box::new(status.clone()))),
            ("align".into(), align.clone()),
        ]);
        assert_eq!(Ty::of_field(&nested.field("s")), Some(nested));
    }
}
