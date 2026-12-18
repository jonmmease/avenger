//! Calls through Wasmtime's typed functions for exports whose parameters and result are lists.
//! Wasmtime copies a typed list of numbers or bytes at once, where a list of `Val` is one value
//! for each element.
//!
//! `Column` stands for a list of any supported element. It has the flat form of every list, a
//! pointer and a length, and it gives its elements to Wasmtime's own implementation for their
//! type. The traits that it implements are public and outside Wasmtime's stability guarantee,
//! so this module follows the pinned release.
use avenger_sql_wasm_functions::{
    error,
    transfer::{Atom, Lift as Read, Lower as Write},
    Function, Type,
};
use datafusion::common::{Result, ScalarValue};
use std::mem::MaybeUninit;
use wasmtime::{
    component::{
        __internal::{
            CanonicalAbiInfo, ComponentTypes, InstanceType, InterfaceType, LiftContext,
            LowerContext,
        },
        ComponentType, Func, Lift, Lower,
    },
    AsContextMut, ValRaw,
};

/// The element of a supported list, or what an `option` of it holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Bool,
    U8,
    U32,
    U64,
    S32,
    S64,
    F64,
    Text,
    Bytes,
}

impl Kind {
    fn of(ty: &Type) -> Option<Self> {
        Some(match ty {
            Type::Bool => Self::Bool,
            Type::U8 => Self::U8,
            Type::U32 => Self::U32,
            Type::U64 => Self::U64,
            Type::S32 => Self::S32,
            Type::S64 => Self::S64,
            Type::F64 => Self::F64,
            Type::String => Self::Text,
            Type::List(e) if **e == Type::U8 => Self::Bytes,
            _ => return None,
        })
    }

    fn of_interface(ty: InterfaceType, types: &ComponentTypes) -> Option<Self> {
        Some(match ty {
            InterfaceType::Bool => Self::Bool,
            InterfaceType::U8 => Self::U8,
            InterfaceType::U32 => Self::U32,
            InterfaceType::U64 => Self::U64,
            InterfaceType::S32 => Self::S32,
            InterfaceType::S64 => Self::S64,
            InterfaceType::Float64 => Self::F64,
            InterfaceType::String => Self::Text,
            InterfaceType::List(i) if matches!(types[i].element, InterfaceType::U8) => Self::Bytes,
            _ => return None,
        })
    }

    /// The kind of the elements of the list `ty`, and whether each is an `option`.
    fn of_list(ty: InterfaceType, types: &ComponentTypes) -> Option<(Self, bool)> {
        let InterfaceType::List(i) = ty else {
            return None;
        };
        match types[i].element {
            InterfaceType::Option(o) => Some((Self::of_interface(types[o].ty, types)?, true)),
            element => Some((Self::of_interface(element, types)?, false)),
        }
    }
}

/// Whether the element of a list is supported: a kind, or an `option` of one.
fn element(ty: &Type) -> Option<(Kind, bool)> {
    match ty {
        Type::Option(inner) => Some((Kind::of(inner)?, true)),
        other => Some((Kind::of(other)?, false)),
    }
}

/// Whether `function` takes the typed path: one to six parameters, each a supported list, and a
/// supported list for the value of a success.
pub(crate) fn eligible(function: &Function) -> bool {
    let list = |ty: &Type| matches!(ty, Type::List(e) if element(e).is_some());
    let success = match &function.result {
        Some(Type::Result {
            ok: Some(ok),
            err: Some(err),
        }) if **err == Type::String => list(ok),
        _ => false,
    };
    success
        && (1..=6).contains(&function.params.len())
        && function.params.iter().all(|(_, ty)| list(ty))
}

macro_rules! columns {
    ($($kind:ident $plain:ident $maybe:ident $rust:ty;)*) => {
        /// A list of one supported element type.
        #[derive(Clone, Debug, PartialEq)]
        pub(crate) enum Column {
            $($plain(Vec<$rust>), $maybe(Vec<Option<$rust>>),)*
        }

        impl Column {
            fn shape(&self) -> (Kind, bool) {
                match self {
                    $(Self::$plain(_) => (Kind::$kind, false), Self::$maybe(_) => (Kind::$kind, true),)*
                }
            }

            fn len(&self) -> usize {
                match self {
                    $(Self::$plain(v) => v.len(), Self::$maybe(v) => v.len(),)*
                }
            }

            /// The list of `items`, each of the kind `kind`, or an `option` of it when `maybe`.
            fn pack(
                kind: Kind,
                maybe: bool,
                items: impl Iterator<Item = Result<Item>>,
            ) -> Result<Self> {
                match (kind, maybe) {
                    $(
                        (Kind::$kind, false) => Ok(Self::$plain(
                            items
                                .map(|item| match item? {
                                    Item::$kind(x) => Ok(x),
                                    _ => Err(error("unexpected list element")),
                                })
                                .collect::<Result<_>>()?,
                        )),
                        (Kind::$kind, true) => Ok(Self::$maybe(
                            items
                                .map(|item| match item? {
                                    Item::Maybe(None) => Ok(None),
                                    Item::Maybe(Some(x)) => match *x {
                                        Item::$kind(x) => Ok(Some(x)),
                                        _ => Err(error("unexpected list element")),
                                    },
                                    _ => Err(error("unexpected list element")),
                                })
                                .collect::<Result<_>>()?,
                        )),
                    )*
                }
            }

            fn lower_flat<T>(
                &self,
                cx: &mut LowerContext<'_, T>,
                ty: InterfaceType,
                dst: &mut MaybeUninit<[ValRaw; 2]>,
            ) -> wasmtime::Result<()> {
                match self {
                    $(
                        Self::$plain(v) => v[..].linear_lower_to_flat(cx, ty, dst),
                        Self::$maybe(v) => v[..].linear_lower_to_flat(cx, ty, dst),
                    )*
                }
            }

            fn lower_memory<T>(
                &self,
                cx: &mut LowerContext<'_, T>,
                ty: InterfaceType,
                offset: usize,
            ) -> wasmtime::Result<()> {
                match self {
                    $(
                        Self::$plain(v) => v[..].linear_lower_to_memory(cx, ty, offset),
                        Self::$maybe(v) => v[..].linear_lower_to_memory(cx, ty, offset),
                    )*
                }
            }

            fn lift_flat(
                shape: (Kind, bool),
                cx: &mut LiftContext<'_>,
                ty: InterfaceType,
                src: &[ValRaw; 2],
            ) -> wasmtime::Result<Self> {
                Ok(match shape {
                    $(
                        (Kind::$kind, false) => Self::$plain(Lift::linear_lift_from_flat(cx, ty, src)?),
                        (Kind::$kind, true) => Self::$maybe(Lift::linear_lift_from_flat(cx, ty, src)?),
                    )*
                })
            }

            fn lift_memory(
                shape: (Kind, bool),
                cx: &mut LiftContext<'_>,
                ty: InterfaceType,
                bytes: &[u8],
            ) -> wasmtime::Result<Self> {
                Ok(match shape {
                    $(
                        (Kind::$kind, false) => Self::$plain(Lift::linear_lift_from_memory(cx, ty, bytes)?),
                        (Kind::$kind, true) => Self::$maybe(Lift::linear_lift_from_memory(cx, ty, bytes)?),
                    )*
                })
            }

            fn item(&self, i: usize) -> Option<Seen<'_>> {
                Some(match self {
                    $(
                        Self::$plain(v) => Seen::Value(Scalar::from(v.get(i)?)),
                        Self::$maybe(v) => Seen::Maybe(v.get(i)?.as_ref().map(Scalar::from)),
                    )*
                })
            }
        }
    };
}

columns! {
    Bool Bools MaybeBools bool;
    U8 U8s MaybeU8s u8;
    U32 U32s MaybeU32s u32;
    U64 U64s MaybeU64s u64;
    S32 S32s MaybeS32s i32;
    S64 S64s MaybeS64s i64;
    F64 F64s MaybeF64s f64;
    Text Texts MaybeTexts String;
    Bytes Rows MaybeRows Vec<u8>;
}

// SAFETY: a list of any element lowers to a pointer and a length, which is the form declared
// here, and `typecheck` admits only a list. Lowering and lifting check the element type of the
// function against the variant before Wasmtime's implementation for that type reads or writes
// memory, so no implementation meets a type other than its own.
unsafe impl ComponentType for Column {
    type Lower = [ValRaw; 2];

    const ABI: CanonicalAbiInfo = CanonicalAbiInfo::POINTER_PAIR;

    fn typecheck(ty: &InterfaceType, _: &InstanceType<'_>) -> wasmtime::Result<()> {
        match ty {
            InterfaceType::List(_) => Ok(()),
            _ => Err(wasmtime::Error::msg("expected a list")),
        }
    }
}

impl Column {
    fn check(&self, ty: InterfaceType, types: &ComponentTypes) -> wasmtime::Result<()> {
        match Kind::of_list(ty, types) == Some(self.shape()) {
            true => Ok(()),
            false => Err(wasmtime::Error::msg("a list of another element type")),
        }
    }
}

// SAFETY: see `ComponentType for Column`.
unsafe impl Lower for Column {
    fn linear_lower_to_flat<T>(
        &self,
        cx: &mut LowerContext<'_, T>,
        ty: InterfaceType,
        dst: &mut MaybeUninit<Self::Lower>,
    ) -> wasmtime::Result<()> {
        self.check(ty, cx.types)?;
        self.lower_flat(cx, ty, dst)
    }

    fn linear_lower_to_memory<T>(
        &self,
        cx: &mut LowerContext<'_, T>,
        ty: InterfaceType,
        offset: usize,
    ) -> wasmtime::Result<()> {
        self.check(ty, cx.types)?;
        self.lower_memory(cx, ty, offset)
    }
}

// SAFETY: see `ComponentType for Column`.
unsafe impl Lift for Column {
    fn linear_lift_from_flat(
        cx: &mut LiftContext<'_>,
        ty: InterfaceType,
        src: &Self::Lower,
    ) -> wasmtime::Result<Self> {
        let shape = Kind::of_list(ty, cx.types)
            .ok_or_else(|| wasmtime::Error::msg("a list of another element type"))?;
        Self::lift_flat(shape, cx, ty, src)
    }

    fn linear_lift_from_memory(
        cx: &mut LiftContext<'_>,
        ty: InterfaceType,
        bytes: &[u8],
    ) -> wasmtime::Result<Self> {
        let shape = Kind::of_list(ty, cx.types)
            .ok_or_else(|| wasmtime::Error::msg("a list of another element type"))?;
        Self::lift_memory(shape, cx, ty, bytes)
    }
}

/// A value on its way into a column.
pub(crate) enum Item {
    Bool(bool),
    U8(u8),
    U32(u32),
    U64(u64),
    S32(i32),
    S64(i64),
    F64(f64),
    Text(String),
    Bytes(Vec<u8>),
    Maybe(Option<Box<Item>>),
    Column(Column),
}

impl Item {
    /// The column of a parameter.
    pub(crate) fn column(self) -> Result<Column> {
        match self {
            Self::Column(column) => Ok(column),
            // A list of bytes at the top is a column of them.
            Self::Bytes(bytes) => Ok(Column::U8s(bytes)),
            _ => Err(error("expected a list parameter")),
        }
    }
}

impl Write for Item {
    fn atom(a: Atom<'_>) -> Self {
        match a {
            Atom::Bool(x) => Self::Bool(x),
            Atom::U8(x) => Self::U8(x),
            Atom::U32(x) => Self::U32(x),
            Atom::U64(x) => Self::U64(x),
            Atom::S32(x) => Self::S32(x),
            Atom::S64(x) => Self::S64(x),
            Atom::F64(x) => Self::F64(x),
            Atom::String(x) => Self::Text(x.into()),
        }
    }
    fn optional(v: Option<Self>) -> Self {
        Self::Maybe(v.map(Box::new))
    }
    fn list(ty: &Type, items: impl ExactSizeIterator<Item = Result<Self>>) -> Result<Self> {
        let (kind, maybe) = element(ty).ok_or_else(|| error("unsupported list element"))?;
        Column::pack(kind, maybe, items).map(Self::Column)
    }
    fn record(_: impl Iterator<Item = Result<(String, Self)>>) -> Result<Self> {
        Err(error("unsupported record"))
    }
    fn bytes(bytes: &[u8]) -> Result<Self> {
        Ok(Self::Bytes(bytes.to_vec()))
    }
}

/// One value of a column.
#[derive(Clone, Copy)]
pub(crate) enum Scalar<'a> {
    Bool(bool),
    U8(u8),
    U32(u32),
    U64(u64),
    S32(i32),
    S64(i64),
    F64(f64),
    Text(&'a str),
    Bytes(&'a [u8]),
}

macro_rules! scalars {
    ($($variant:ident $rust:ty;)*) => {$(
        impl<'a> From<&'a $rust> for Scalar<'a> {
            fn from(x: &'a $rust) -> Self {
                Self::$variant(*x)
            }
        }
    )*};
}
scalars! { Bool bool; U8 u8; U32 u32; U64 u64; S32 i32; S64 i64; F64 f64; }
impl<'a> From<&'a String> for Scalar<'a> {
    fn from(x: &'a String) -> Self {
        Self::Text(x)
    }
}
impl<'a> From<&'a Vec<u8>> for Scalar<'a> {
    fn from(x: &'a Vec<u8>) -> Self {
        Self::Bytes(x)
    }
}

/// A view of a column or of a value in one.
#[derive(Clone, Copy)]
pub(crate) enum Seen<'a> {
    Column(&'a Column),
    Value(Scalar<'a>),
    Maybe(Option<Scalar<'a>>),
}

impl Read for Seen<'_> {
    fn atom(&self, ty: &Type) -> Result<ScalarValue> {
        Ok(match (self, ty) {
            (Self::Value(Scalar::Bool(x)), Type::Bool) => ScalarValue::Boolean(Some(*x)),
            (Self::Value(Scalar::U8(x)), Type::U8) => ScalarValue::UInt8(Some(*x)),
            (Self::Value(Scalar::U32(x)), Type::U32) => ScalarValue::UInt32(Some(*x)),
            (Self::Value(Scalar::U64(x)), Type::U64) => ScalarValue::UInt64(Some(*x)),
            (Self::Value(Scalar::S32(x)), Type::S32) => ScalarValue::Int32(Some(*x)),
            (Self::Value(Scalar::S64(x)), Type::S64) => ScalarValue::Int64(Some(*x)),
            (Self::Value(Scalar::F64(x)), Type::F64) => ScalarValue::Float64(Some(*x)),
            (Self::Value(Scalar::Text(x)), Type::String) => {
                ScalarValue::Utf8View(Some((*x).to_owned()))
            }
            _ => return Err(error("unexpected scalar type")),
        })
    }
    fn present(&self) -> Result<Option<Self>> {
        match self {
            Self::Maybe(x) => Ok(x.map(Self::Value)),
            _ => Err(error("expected option")),
        }
    }
    fn length(&self) -> Result<usize> {
        match self {
            Self::Column(column) => Ok(column.len()),
            Self::Value(Scalar::Bytes(bytes)) => Ok(bytes.len()),
            _ => Err(error("expected list")),
        }
    }
    fn item(&self, i: usize) -> Result<Self> {
        match self {
            Self::Column(column) => column.item(i),
            Self::Value(Scalar::Bytes(bytes)) => bytes.get(i).map(|b| Self::Value(Scalar::U8(*b))),
            _ => return Err(error("expected list")),
        }
        .ok_or_else(|| error("invalid list index"))
    }
    fn field(&self, _: usize, _: &str) -> Result<Self> {
        Err(error("expected record"))
    }
    fn bytes(&self) -> Result<Vec<u8>> {
        match self {
            Self::Value(Scalar::Bytes(bytes)) => Ok(bytes.to_vec()),
            Self::Column(Column::U8s(bytes)) => Ok(bytes.clone()),
            _ => Err(error("expected list")),
        }
    }
}

/// The result of `function` for the parameters `columns`: the column of a success, or the
/// message of the guest's error.
pub(crate) fn call(
    function: &Func,
    mut store: impl AsContextMut,
    columns: Vec<Column>,
) -> wasmtime::Result<std::result::Result<Column, String>> {
    type Out = (std::result::Result<Column, String>,);
    let count = columns.len();
    let mut columns = columns.into_iter();
    let mut next = || columns.next().expect("a column for each parameter");
    macro_rules! typed {
        ($($ty:ty)*) => {{
            let params = ($({ let column: $ty = next(); column },)*);
            function.typed::<($($ty,)*), Out>(&store)?.call(&mut store, params)?.0
        }};
    }
    Ok(match count {
        1 => typed!(Column),
        2 => typed!(Column Column),
        3 => typed!(Column Column Column),
        4 => typed!(Column Column Column Column),
        5 => typed!(Column Column Column Column Column),
        6 => typed!(Column Column Column Column Column Column),
        _ => return Err(wasmtime::Error::msg("unsupported parameter count")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasmtime::{
        component::{Component, Instance, Linker, Val},
        Engine, Store,
    };

    const LISTS: &[u8] =
        include_bytes!("../../avenger-sql-wasm-functions-interface/tests/fixtures/lists.wasm");

    fn guest() -> (Store<()>, Instance) {
        static CODE: std::sync::OnceLock<(Engine, Component)> = std::sync::OnceLock::new();
        let (engine, component) = CODE.get_or_init(|| {
            let engine = Engine::default();
            let component = Component::new(&engine, LISTS).unwrap();
            (engine, component)
        });
        let mut store = Store::new(engine, ());
        let instance = Linker::new(engine)
            .instantiate(&mut store, component)
            .unwrap();
        (store, instance)
    }

    trait AsVal {
        fn val(&self) -> Val;
    }
    macro_rules! vals {
        ($($rust:ty => $variant:ident;)*) => {$(
            impl AsVal for $rust {
                fn val(&self) -> Val {
                    Val::$variant(self.clone())
                }
            }
        )*};
    }
    vals! { bool => Bool; u8 => U8; u32 => U32; u64 => U64; i32 => S32; i64 => S64; f64 => Float64; String => String; }
    impl<T: AsVal> AsVal for Vec<T> {
        fn val(&self) -> Val {
            Val::List(self.iter().map(AsVal::val).collect())
        }
    }
    impl<T: AsVal> AsVal for Option<T> {
        fn val(&self) -> Val {
            Val::Option(self.as_ref().map(|x| Box::new(x.val())))
        }
    }

    macro_rules! each {
        ($column:expr, $v:ident => $body:expr) => {
            match $column {
                Column::Bools($v) => $body,
                Column::MaybeBools($v) => $body,
                Column::U8s($v) => $body,
                Column::MaybeU8s($v) => $body,
                Column::U32s($v) => $body,
                Column::MaybeU32s($v) => $body,
                Column::U64s($v) => $body,
                Column::MaybeU64s($v) => $body,
                Column::S32s($v) => $body,
                Column::MaybeS32s($v) => $body,
                Column::S64s($v) => $body,
                Column::MaybeS64s($v) => $body,
                Column::F64s($v) => $body,
                Column::MaybeF64s($v) => $body,
                Column::Texts($v) => $body,
                Column::MaybeTexts($v) => $body,
                Column::Rows($v) => $body,
                Column::MaybeRows($v) => $body,
            }
        };
    }

    fn val(column: &Column) -> Val {
        each!(column, v => v.val())
    }

    fn reversed(mut column: Column) -> Column {
        each!(&mut column, v => v.reverse());
        column
    }

    /// A column of each supported list, by the name of the export that reverses it.
    fn columns() -> Vec<(&'static str, Column)> {
        let text = |s: &str| s.to_owned();
        vec![
            ("bools", Column::Bools(vec![true, false, false])),
            (
                "maybe-bools",
                Column::MaybeBools(vec![Some(true), None, Some(false)]),
            ),
            ("u8s", Column::U8s(vec![0, 7, 255])),
            (
                "maybe-u8s",
                Column::MaybeU8s(vec![Some(0), None, Some(255)]),
            ),
            ("u32s", Column::U32s(vec![0, 7, u32::MAX])),
            (
                "maybe-u32s",
                Column::MaybeU32s(vec![Some(7), None, Some(u32::MAX)]),
            ),
            ("u64s", Column::U64s(vec![0, 7, u64::MAX])),
            (
                "maybe-u64s",
                Column::MaybeU64s(vec![Some(7), None, Some(u64::MAX)]),
            ),
            ("s32s", Column::S32s(vec![i32::MIN, -1, i32::MAX])),
            (
                "maybe-s32s",
                Column::MaybeS32s(vec![Some(i32::MIN), None, Some(3)]),
            ),
            ("s64s", Column::S64s(vec![i64::MIN, -1, i64::MAX])),
            (
                "maybe-s64s",
                Column::MaybeS64s(vec![Some(i64::MIN), None, Some(3)]),
            ),
            ("f64s", Column::F64s(vec![-0.5, 0.0, f64::INFINITY])),
            (
                "maybe-f64s",
                Column::MaybeF64s(vec![Some(-0.5), None, Some(1e300)]),
            ),
            (
                "texts",
                Column::Texts(vec![text(""), text("a"), text("é水")]),
            ),
            (
                "maybe-texts",
                Column::MaybeTexts(vec![Some(text("é水")), None, Some(text(""))]),
            ),
            (
                "rows",
                Column::Rows(vec![vec![], vec![1], (0..=255).collect()]),
            ),
            (
                "maybe-rows",
                Column::MaybeRows(vec![Some((0..=255).collect()), None, Some(vec![])]),
            ),
        ]
    }

    #[test]
    fn a_typed_list_gives_the_result_of_the_dynamic_call() {
        let (mut store, instance) = guest();
        for (name, column) in columns() {
            let export = format!("reverse-{name}");
            let function = instance.get_func(&mut store, &export).unwrap();
            let mut dynamic = [Val::Bool(false)];
            (function.call(&mut store, &[val(&column)], &mut dynamic)).unwrap();
            let typed = call(&function, &mut store, vec![column.clone()])
                .unwrap()
                .unwrap();
            assert_eq!(typed, reversed(column.clone()), "{name}");
            assert_eq!(
                Val::Result(Ok(Some(Box::new(val(&typed))))),
                dynamic[0],
                "{name}"
            );
            // A list with no elements has no memory to read.
            let mut empty = column;
            each!(&mut empty, v => v.clear());
            let typed = call(&function, &mut store, vec![empty.clone()]).unwrap();
            assert_eq!(typed, Ok(empty), "{name}");
        }
    }

    #[test]
    fn two_lists_and_a_guest_error_pass_through_a_typed_call() {
        let (mut store, instance) = guest();
        let lengths = instance.get_func(&mut store, "lengths").unwrap();
        let rows = Column::MaybeRows(vec![Some(vec![1, 2, 3]), None, Some(vec![])]);
        let add = Column::MaybeS64s(vec![Some(10), Some(10), None]);
        let out = call(&lengths, &mut store, vec![rows.clone(), add]).unwrap();
        assert_eq!(out, Ok(Column::MaybeS64s(vec![Some(13), None, None])));
        let short = Column::MaybeS64s(vec![Some(10)]);
        let out = call(&lengths, &mut store, vec![rows, short]).unwrap();
        assert_eq!(out, Err("lists of different lengths".to_owned()));
        let fail = instance.get_func(&mut store, "fail").unwrap();
        let out = call(&fail, &mut store, vec![Column::MaybeF64s(vec![None, None])]).unwrap();
        assert_eq!(out, Err("failed with 2 rows".to_owned()));
    }

    #[test]
    fn a_list_of_another_element_type_is_an_error() {
        for (name, _) in columns() {
            for (other, column) in columns() {
                if name == other {
                    continue;
                }
                // The store of a failed call is not used again.
                let (mut store, instance) = guest();
                let export = format!("reverse-{name}");
                let function = instance.get_func(&mut store, &export).unwrap();
                let error = call(&function, &mut store, vec![column]).unwrap_err();
                let error = format!("{error:#}");
                assert!(
                    error.contains("another element type"),
                    "{name} {other}: {error}"
                );
            }
        }
    }

    #[test]
    fn a_wrong_number_of_lists_is_an_error() {
        let (mut store, instance) = guest();
        let function = instance.get_func(&mut store, "lengths").unwrap();
        let one = vec![Column::MaybeRows(vec![None])];
        assert!(call(&function, &mut store, one).is_err());
        assert!(call(&function, &mut store, vec![]).is_err());
    }
}
