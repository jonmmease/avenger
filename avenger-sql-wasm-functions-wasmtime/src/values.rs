use avenger_sql_wasm_functions::{
    error,
    transfer::{Atom, Lift, Lower},
    Type,
};
use datafusion::common::{Result, ScalarValue};
use wasmtime::component::Val;
pub struct Arg(pub Val);
impl Lower for Arg {
    fn atom(a: Atom<'_>) -> Self {
        Self(match a {
            Atom::Bool(x) => Val::Bool(x),
            Atom::U8(x) => Val::U8(x),
            Atom::U32(x) => Val::U32(x),
            Atom::U64(x) => Val::U64(x),
            Atom::S32(x) => Val::S32(x),
            Atom::S64(x) => Val::S64(x),
            Atom::F64(x) => Val::Float64(x),
            Atom::String(x) => Val::String(x.into()),
        })
    }
    fn optional(v: Option<Self>) -> Self {
        Self(Val::Option(v.map(|x| Box::new(x.0))))
    }
    fn list(_: &Type, items: impl ExactSizeIterator<Item = Result<Self>>) -> Result<Self> {
        Ok(Self(Val::List(
            items.map(|x| x.map(|v| v.0)).collect::<Result<_>>()?,
        )))
    }
    fn bytes(bytes: &[u8]) -> Result<Self> {
        // Wasmtime's values have no list of bytes, so each byte is still a value of its own.
        Ok(Self(Val::List(bytes.iter().map(|b| Val::U8(*b)).collect())))
    }
    fn record(fields: impl Iterator<Item = Result<(String, Self)>>) -> Result<Self> {
        Ok(Self(Val::Record(
            fields
                .map(|x| x.map(|(k, v)| (k, v.0)))
                .collect::<Result<_>>()?,
        )))
    }
}
#[derive(Clone, Copy)]
pub struct View<'a>(pub &'a Val);
impl Lift for View<'_> {
    fn atom(&self, t: &Type) -> Result<ScalarValue> {
        Ok(match (self.0, t) {
            (Val::Bool(x), Type::Bool) => ScalarValue::Boolean(Some(*x)),
            (Val::U8(x), Type::U8) => ScalarValue::UInt8(Some(*x)),
            (Val::U32(x), Type::U32) => ScalarValue::UInt32(Some(*x)),
            (Val::U64(x), Type::U64) => ScalarValue::UInt64(Some(*x)),
            (Val::S32(x), Type::S32) => ScalarValue::Int32(Some(*x)),
            (Val::S64(x), Type::S64) => ScalarValue::Int64(Some(*x)),
            (Val::Float64(x), Type::F64) => ScalarValue::Float64(Some(*x)),
            (Val::String(x), Type::String) => ScalarValue::Utf8View(Some(x.clone())),
            _ => return Err(error("unexpected scalar type")),
        })
    }
    fn present(&self) -> Result<Option<Self>> {
        match self.0 {
            Val::Option(x) => Ok(x.as_deref().map(Self)),
            _ => Err(error("expected option")),
        }
    }
    fn length(&self) -> Result<usize> {
        match self.0 {
            Val::List(v) => Ok(v.len()),
            _ => Err(error("expected list")),
        }
    }
    fn item(&self, i: usize) -> Result<Self> {
        match self.0 {
            Val::List(v) => v
                .get(i)
                .map(Self)
                .ok_or_else(|| error("invalid list index")),
            _ => Err(error("expected list")),
        }
    }
    fn bytes(&self) -> Result<Vec<u8>> {
        let Val::List(items) = self.0 else {
            return Err(error("expected list"));
        };
        (items.iter())
            .map(|item| match item {
                Val::U8(x) => Ok(*x),
                _ => Err(error("unexpected scalar type")),
            })
            .collect()
    }
    fn field(&self, i: usize, name: &str) -> Result<Self> {
        match self.0 {
            Val::Record(v) => v
                .get(i)
                .filter(|(k, _)| k == name)
                .map(|(_, v)| Self(v))
                .ok_or_else(|| error("missing record field")),
            _ => Err(error("expected record")),
        }
    }
}
