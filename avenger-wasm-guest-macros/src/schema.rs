use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use serde_json::{json, Value};
use syn::{GenericArgument, PathArguments, Type};

pub struct TypeInfo {
    pub json: Value,
    pub arrow: TokenStream,
    pub class: String,
}

fn split(s: &str) -> Vec<&str> {
    let mut depth = 0;
    let mut start = 0;
    let mut parts = vec![];
    for (i, c) in s.char_indices() {
        match c {
            '<' => depth += 1,
            '>' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(s[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
        assert!(depth >= 0, "unbalanced schema")
    }
    assert_eq!(depth, 0, "unbalanced schema");
    if !s.is_empty() {
        parts.push(s[start..].trim())
    }
    parts
}
fn parse(s: &str) -> TypeInfo {
    let s = s.trim();
    let upper = s.to_ascii_uppercase();
    if upper.starts_with("ARRAY<") && upper.ends_with('>') {
        let inner = parse(&s[6..s.len() - 1]);
        assert_ne!(inner.class, "ListArray", "directly nested arrays");
        let t = inner.arrow;
        return TypeInfo {
            json: json!({"Array":inner.json}),
            arrow: quote!(::avenger_wasm_guest::schema::DataType::List(::avenger_wasm_guest::field("item",#t))),
            class: "ListArray".into(),
        };
    }
    if upper.starts_with("STRUCT<") && upper.ends_with('>') {
        let mut fields = vec![];
        let mut names = std::collections::HashSet::new();
        let mut schema = vec![];
        for part in split(&s[7..s.len() - 1]) {
            let (name, ty) = part
                .split_once(char::is_whitespace)
                .expect("name each struct field");
            assert!(names.insert(name.to_ascii_lowercase()), "duplicate field");
            let t = parse(ty);
            fields.push(json!([name, t.json]));
            let child = t.arrow;
            schema.push(quote!(::avenger_wasm_guest::field(#name,#child)));
        }
        assert!(!fields.is_empty(), "empty struct");
        return TypeInfo {
            json: json!({"Struct":fields}),
            arrow: quote!(::avenger_wasm_guest::schema::DataType::Struct(
                vec![#(#schema),*].into()
            )),
            class: "StructArray".into(),
        };
    }
    let (name, class, arrow) = match upper.as_str() {
        "BOOL" => ("Boolean", "BooleanArray", quote!(Boolean)),
        "FLOAT64" => ("Float64", "Float64Array", quote!(Float64)),
        "INT64" => ("Int64", "Int64Array", quote!(Int64)),
        "DATE" => ("Date", "Date32Array", quote!(Date32)),
        "TIMESTAMP" => (
            "Timestamp",
            "TimestampMicrosecondArray",
            quote!(Timestamp(
                ::avenger_wasm_guest::schema::TimeUnit::Microsecond,
                Some("UTC".into())
            )),
        ),
        "STRING" => ("String", "StringArray", quote!(Utf8)),
        "BYTES" => ("Bytes", "BinaryArray", quote!(Binary)),
        "NUMERIC" => ("Numeric", "Decimal128Array", quote!(Decimal128(38, 9))),
        "BIGNUMERIC" => ("BigNumeric", "Decimal256Array", quote!(Decimal256(76, 38))),
        _ => panic!("unsupported SQL type {s}"),
    };
    TypeInfo {
        json: json!(name),
        class: class.into(),
        arrow: quote!(::avenger_wasm_guest::schema::DataType::#arrow),
    }
}
pub fn name(t: &Type) -> String {
    match t {
        Type::Reference(r) => name(&r.elem),
        Type::Path(p) => p.path.segments.last().unwrap().ident.to_string(),
        _ => panic!("expected an Arrow type"),
    }
}
pub fn inner(t: &Type) -> &Type {
    if let Type::Path(p) = t {
        if let PathArguments::AngleBracketed(a) = &p.path.segments.last().unwrap().arguments {
            if let GenericArgument::Type(t) = a.args.first().unwrap() {
                return t;
            }
        }
    }
    panic!("expected Option<T> or Result<T>")
}
pub fn resolve(t: &Type, hint: Option<&str>) -> TypeInfo {
    let class = name(t);
    let scalar = class == "Option";
    let inferred = match if scalar {
        name(inner(t))
    } else {
        class.clone()
    }
    .as_str()
    {
        "Float64Array" | "f64" => "FLOAT64",
        "Int64Array" | "i64" => "INT64",
        "BooleanArray" | "bool" => "BOOL",
        "StringArray" | "String" => "STRING",
        "BinaryArray" => "BYTES",
        "TimestampMicrosecondArray" => "TIMESTAMP",
        "Date32Array" => "DATE",
        _ => "",
    };
    let info = parse(hint.unwrap_or_else(|| {
        assert!(
            !inferred.is_empty(),
            "declare the input or output SQL schema"
        );
        inferred
    }));
    if scalar {
        assert!(
            info.json == parse(inferred).json,
            "incompatible scalar type"
        )
    } else {
        assert_eq!(info.class, class, "schema disagrees with Rust array")
    }
    info
}
pub fn input_types(ts: &[Type], hint: Option<&str>) -> Vec<(TypeInfo, bool)> {
    let parts = hint.map(split);
    if let Some(p) = &parts {
        assert_eq!(p.len(), ts.len(), "wrong input count")
    }
    ts.iter()
        .enumerate()
        .map(|(i, t)| {
            let mut constant = name(t) == "Option";
            let hint = parts.as_ref().map(|p| {
                let s = p[i];
                let suffix = " NOT AGGREGATE";
                let flagged = s.to_ascii_uppercase().ends_with(suffix);
                assert!(!constant || flagged, "Option<T> requires NOT AGGREGATE");
                constant = flagged;
                if flagged {
                    &s[..s.len() - suffix.len()]
                } else {
                    s
                }
            });
            let ty = resolve(t, hint);
            assert!(
                constant || matches!(t, Type::Reference(r) if r.mutability.is_none()),
                "borrow input arrays"
            );
            (ty, constant)
        })
        .collect()
}
pub fn argument(info: &TypeInfo, constant: bool, ptr: TokenStream) -> TokenStream {
    let class = format_ident!("{}", info.class);
    let value = quote!(::avenger_wasm_guest::typed::<::avenger_wasm_guest::arrow::#class>(#ptr));
    if constant {
        if class == "StringArray" {
            quote!(::avenger_wasm_guest::constant(#value).map(str::to_owned))
        } else {
            quote!(::avenger_wasm_guest::constant(#value))
        }
    } else {
        value
    }
}
