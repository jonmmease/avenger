//! Calls through Wasmtime's typed functions for exports whose parameters and result are lists.
//! Wasmtime copies a typed list of numbers or bytes at once, where a list of `Val` is one value
//! for each element.
//!
//! `Column` stands for a list of any supported element, and gives its elements to Wasmtime's
//! own implementation for their type. `Lists` stands for the lists of the parameters or of a
//! result: every list has the same flat form, a pointer and a length, so one type covers any
//! record or tuple of them. The traits that `Lists` implements are public and outside
//! Wasmtime's stability guarantee, so this module follows the pinned release.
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
        ComponentNamedList, ComponentType, Func, Lift, Lower,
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

/// The number of lists in `ty`: one for a supported list, and those of the fields of a record.
/// `None` when anything else is in it.
fn lists(ty: &Type) -> Option<usize> {
    match ty {
        Type::List(e) => element(e).map(|_| 1),
        Type::Record(fields) => fields.iter().map(|(_, ty)| lists(ty)).sum(),
        _ => None,
    }
}

/// The value of a success of `function`.
fn success(function: &Function) -> Option<&Type> {
    match &function.result {
        Some(Type::Result {
            ok: Some(ok),
            err: Some(err),
        }) if **err == Type::String => Some(ok),
        _ => None,
    }
}

/// The number of lists in the value of a success of `function`, when it takes the typed path:
/// its parameters hold one to eight supported lists and nothing else, and the value of a
/// success holds one to three. A record counts for the lists of its fields.
pub(crate) fn eligible(function: &Function) -> Option<usize> {
    let params: Option<usize> = (function.params.iter()).map(|(_, ty)| lists(ty)).sum();
    let results = success(function).and_then(lists)?;
    (matches!(params, Some(1..=8)) && (1..=3).contains(&results)).then_some(results)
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

impl Column {
    fn check(&self, ty: InterfaceType, types: &ComponentTypes) -> wasmtime::Result<()> {
        match Kind::of_list(ty, types) == Some(self.shape()) {
            true => Ok(()),
            false => Err(wasmtime::Error::msg("a list of another element type")),
        }
    }
}

/// The lists of `ty`, in order: `ty` when it is a list, and the lists of the fields of a
/// record and of the types of a tuple. False when anything else is in it.
fn leaves(ty: InterfaceType, types: &ComponentTypes, out: &mut Vec<InterfaceType>) -> bool {
    match ty {
        InterfaceType::List(_) => {
            out.push(ty);
            Kind::of_list(ty, types).is_some()
        }
        InterfaceType::Record(r) => (types[r].fields.iter()).all(|f| leaves(f.ty, types, out)),
        InterfaceType::Tuple(t) => (types[t].types.iter()).all(|ty| leaves(*ty, types, out)),
        _ => false,
    }
}

/// The `K` lists of `ty`.
fn lists_of<const K: usize>(
    ty: InterfaceType,
    types: &ComponentTypes,
) -> wasmtime::Result<Vec<InterfaceType>> {
    let mut out = Vec::with_capacity(K);
    match leaves(ty, types, &mut out) && out.len() == K {
        true => Ok(out),
        false => Err(wasmtime::Error::msg(format!(
            "expected {K} lists of supported elements and nothing else"
        ))),
    }
}

/// The `K` lists of the parameters of a function, or of the value of its success. Records and
/// tuples of lists have the layout of their lists in order, so one type stands for any of them.
pub(crate) struct Lists<const K: usize>([Column; K]);

// SAFETY: a list lowers to a pointer and a length, with a size of eight bytes and an alignment
// of four. A record or a tuple whose leaves are all lists therefore lowers to the pairs of its
// lists in order, with no padding, which is the form declared here. `typecheck` admits only a
// type with exactly `K` lists and nothing else. Lowering and lifting check the element type of
// each list against its column before Wasmtime's implementation for that type reads or writes
// memory, so no implementation meets a type other than its own.
unsafe impl<const K: usize> ComponentType for Lists<K> {
    type Lower = [[ValRaw; 2]; K];

    const ABI: CanonicalAbiInfo =
        CanonicalAbiInfo::record_static(&[CanonicalAbiInfo::POINTER_PAIR; K]);

    fn typecheck(ty: &InterfaceType, types: &InstanceType<'_>) -> wasmtime::Result<()> {
        lists_of::<K>(*ty, types.types).map(drop)
    }
}

// SAFETY: see `ComponentType for Lists`. As the parameters of a function, the type is the
// tuple of them, which `typecheck` takes like any other.
unsafe impl<const K: usize> ComponentNamedList for Lists<K> {}

/// The bytes of one list in memory: its address and its length, of 32 bits each. The engine
/// allows no 64-bit memory, where each would take 64 bits.
const PAIR: usize = 8;
const _: () = assert!(CanonicalAbiInfo::POINTER_PAIR.size32 as usize == PAIR);

// SAFETY: see `ComponentType for Lists`.
unsafe impl<const K: usize> Lower for Lists<K> {
    fn linear_lower_to_flat<T>(
        &self,
        cx: &mut LowerContext<'_, T>,
        ty: InterfaceType,
        dst: &mut MaybeUninit<Self::Lower>,
    ) -> wasmtime::Result<()> {
        let types = lists_of::<K>(ty, cx.types)?;
        let dst = dst.as_mut_ptr().cast::<MaybeUninit<[ValRaw; 2]>>();
        for (i, (column, ty)) in self.0.iter().zip(types).enumerate() {
            column.check(ty, cx.types)?;
            // SAFETY: `dst` is an array of `K` pairs, and `i` is under `K`.
            column.lower_flat(cx, ty, unsafe { &mut *dst.add(i) })?;
        }
        Ok(())
    }

    fn linear_lower_to_memory<T>(
        &self,
        cx: &mut LowerContext<'_, T>,
        ty: InterfaceType,
        offset: usize,
    ) -> wasmtime::Result<()> {
        let types = lists_of::<K>(ty, cx.types)?;
        for (i, (column, ty)) in self.0.iter().zip(types).enumerate() {
            column.check(ty, cx.types)?;
            column.lower_memory(cx, ty, offset + i * PAIR)?;
        }
        Ok(())
    }
}

impl<const K: usize> Lists<K> {
    fn of(columns: Vec<Column>) -> wasmtime::Result<Self> {
        (columns.try_into().map(Self)).map_err(|_| wasmtime::Error::msg("another number of lists"))
    }

    fn lift(
        cx: &mut LiftContext<'_>,
        ty: InterfaceType,
        mut column: impl FnMut(
            &mut LiftContext<'_>,
            (Kind, bool),
            InterfaceType,
            usize,
        ) -> wasmtime::Result<Column>,
    ) -> wasmtime::Result<Self> {
        let types = lists_of::<K>(ty, cx.types)?;
        let mut columns = Vec::with_capacity(K);
        for (i, ty) in types.into_iter().enumerate() {
            let shape = Kind::of_list(ty, cx.types)
                .ok_or_else(|| wasmtime::Error::msg("a list of another element type"))?;
            columns.push(column(cx, shape, ty, i)?);
        }
        Self::of(columns)
    }
}

// SAFETY: see `ComponentType for Lists`.
unsafe impl<const K: usize> Lift for Lists<K> {
    fn linear_lift_from_flat(
        cx: &mut LiftContext<'_>,
        ty: InterfaceType,
        src: &Self::Lower,
    ) -> wasmtime::Result<Self> {
        Self::lift(cx, ty, |cx, shape, ty, i| {
            Column::lift_flat(shape, cx, ty, &src[i])
        })
    }

    fn linear_lift_from_memory(
        cx: &mut LiftContext<'_>,
        ty: InterfaceType,
        bytes: &[u8],
    ) -> wasmtime::Result<Self> {
        Self::lift(cx, ty, |cx, shape, ty, i| {
            Column::lift_memory(shape, cx, ty, &bytes[i * PAIR..][..PAIR])
        })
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
    Record(Vec<Item>),
}

impl Item {
    /// Adds the lists of a parameter to `columns`, in order.
    pub(crate) fn lists(self, columns: &mut Vec<Column>) -> Result<()> {
        match self {
            Self::Column(column) => columns.push(column),
            // A list of bytes outside a list is a column of them.
            Self::Bytes(bytes) => columns.push(Column::U8s(bytes)),
            Self::Record(fields) => {
                for field in fields {
                    field.lists(columns)?;
                }
            }
            _ => return Err(error("expected a list parameter")),
        }
        Ok(())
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
    fn record(fields: impl Iterator<Item = Result<(String, Self)>>) -> Result<Self> {
        // The fields come in the order of the record's type.
        (fields.map(|field| field.map(|(_, item)| item)))
            .collect::<Result<_>>()
            .map(Self::Record)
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

/// The value of a success: a list, or a record of them.
pub(crate) enum Tree {
    Column(Column),
    Record(Vec<(String, Tree)>),
}

/// A view of a result or of a value in one of its lists.
#[derive(Clone, Copy)]
pub(crate) enum Seen<'a> {
    Tree(&'a Tree),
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
            Self::Tree(Tree::Column(column)) => Ok(column.len()),
            Self::Value(Scalar::Bytes(bytes)) => Ok(bytes.len()),
            _ => Err(error("expected list")),
        }
    }
    fn item(&self, i: usize) -> Result<Self> {
        match self {
            Self::Tree(Tree::Column(column)) => column.item(i),
            Self::Value(Scalar::Bytes(bytes)) => bytes.get(i).map(|b| Self::Value(Scalar::U8(*b))),
            _ => return Err(error("expected list")),
        }
        .ok_or_else(|| error("invalid list index"))
    }
    fn field(&self, i: usize, name: &str) -> Result<Self> {
        match self {
            Self::Tree(Tree::Record(fields)) => (fields.get(i))
                .filter(|(key, _)| key == name)
                .map(|(_, tree)| Self::Tree(tree))
                .ok_or_else(|| error("missing record field")),
            _ => Err(error("expected record")),
        }
    }
    fn bytes(&self) -> Result<Vec<u8>> {
        match self {
            Self::Value(Scalar::Bytes(bytes)) => Ok(bytes.to_vec()),
            Self::Tree(Tree::Column(Column::U8s(bytes))) => Ok(bytes.clone()),
            _ => Err(error("expected list")),
        }
    }
}

/// The result of `function` for `columns`, the lists of its parameters in order: the lists of
/// a success, or the message of the guest's error.
pub(crate) fn call(
    function: &Func,
    store: impl AsContextMut,
    columns: Vec<Column>,
    results: usize,
) -> wasmtime::Result<std::result::Result<Vec<Column>, String>> {
    fn typed<const P: usize, const R: usize>(
        function: &Func,
        mut store: impl AsContextMut,
        columns: Vec<Column>,
    ) -> wasmtime::Result<std::result::Result<Vec<Column>, String>> {
        type Out<const R: usize> = (std::result::Result<Lists<R>, String>,);
        let params = Lists::<P>::of(columns)?;
        let function = function.typed::<Lists<P>, Out<R>>(&store)?;
        let (out,) = function.call(&mut store, params)?;
        Ok(out.map(|lists| lists.0.into()))
    }
    macro_rules! by_count {
        ($($p:literal)*) => {
            match (columns.len(), results) {
                $(
                    ($p, 1) => typed::<$p, 1>(function, store, columns),
                    ($p, 2) => typed::<$p, 2>(function, store, columns),
                    ($p, 3) => typed::<$p, 3>(function, store, columns),
                )*
                _ => Err(wasmtime::Error::msg("another number of lists")),
            }
        };
    }
    by_count!(1 2 3 4 5 6 7 8)
}

/// The value of a success of `function`, of `columns`, its lists in order.
pub(crate) fn tree(function: &Function, columns: Vec<Column>) -> Result<Tree> {
    fn grow(ty: &Type, columns: &mut std::vec::IntoIter<Column>) -> Result<Tree> {
        match ty {
            Type::Record(fields) => (fields.iter())
                .map(|(name, ty)| Ok((name.clone(), grow(ty, columns)?)))
                .collect::<Result<_>>()
                .map(Tree::Record),
            _ => (columns.next().map(Tree::Column)).ok_or_else(|| error("missing list")),
        }
    }
    let success = success(function).ok_or_else(|| error("missing component result"))?;
    grow(success, &mut columns.into_iter())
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

    /// The one list of the result of a call.
    fn one(
        out: wasmtime::Result<std::result::Result<Vec<Column>, String>>,
    ) -> std::result::Result<Column, String> {
        out.unwrap().map(|mut columns| {
            assert_eq!(columns.len(), 1);
            columns.remove(0)
        })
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
            let typed = one(call(&function, &mut store, vec![column.clone()], 1)).unwrap();
            assert_eq!(typed, reversed(column.clone()), "{name}");
            assert_eq!(
                Val::Result(Ok(Some(Box::new(val(&typed))))),
                dynamic[0],
                "{name}"
            );
            // A list with no elements has no memory to read.
            let mut empty = column;
            each!(&mut empty, v => v.clear());
            let typed = one(call(&function, &mut store, vec![empty.clone()], 1));
            assert_eq!(typed, Ok(empty), "{name}");
        }
    }

    #[test]
    fn two_lists_and_a_guest_error_pass_through_a_typed_call() {
        let (mut store, instance) = guest();
        let lengths = instance.get_func(&mut store, "lengths").unwrap();
        let rows = Column::MaybeRows(vec![Some(vec![1, 2, 3]), None, Some(vec![])]);
        let add = Column::MaybeS64s(vec![Some(10), Some(10), None]);
        let out = one(call(&lengths, &mut store, vec![rows.clone(), add], 1));
        assert_eq!(out, Ok(Column::MaybeS64s(vec![Some(13), None, None])));
        let short = Column::MaybeS64s(vec![Some(10)]);
        let out = one(call(&lengths, &mut store, vec![rows, short], 1));
        assert_eq!(out, Err("lists of different lengths".to_owned()));
        let fail = instance.get_func(&mut store, "fail").unwrap();
        let out = one(call(
            &fail,
            &mut store,
            vec![Column::MaybeF64s(vec![None, None])],
            1,
        ));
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
                let error = call(&function, &mut store, vec![column], 1).unwrap_err();
                let error = format!("{error:#}");
                assert!(
                    error.contains("another element type"),
                    "{name} {other}: {error}"
                );
            }
        }
    }

    #[test]
    fn three_lists_come_back_from_a_typed_call() {
        let (mut store, instance) = guest();
        let spread = instance.get_func(&mut store, "spread").unwrap();
        let columns = vec![
            Column::F64s(vec![1.5, -2.]),
            Column::MaybeTexts(vec![Some("a".to_owned()), None, Some("c".to_owned())]),
            Column::U32s(vec![]),
        ];
        let mut dynamic = [Val::Bool(false)];
        let params: Vec<Val> = columns.iter().map(val).collect();
        spread.call(&mut store, &params, &mut dynamic).unwrap();
        let typed = call(&spread, &mut store, columns.clone(), 3).unwrap();
        let typed = typed.unwrap();
        let reversed: Vec<Column> = columns.into_iter().map(reversed).collect();
        assert_eq!(typed, reversed);
        let fields = ["numbers", "texts", "counts"];
        let record = Val::Record(
            (fields.iter().zip(&typed))
                .map(|(name, column)| ((*name).to_owned(), val(column)))
                .collect(),
        );
        assert_eq!(Val::Result(Ok(Some(Box::new(record)))), dynamic[0]);
    }

    #[test]
    fn only_lists_of_supported_elements_are_eligible() {
        let list = |element: Type| Type::List(Box::new(element));
        let option = |inner: Type| Type::Option(Box::new(inner));
        let record = |fields: Vec<Type>| {
            Type::Record(
                (fields.into_iter().enumerate())
                    .map(|(i, ty)| (format!("f{i}"), ty))
                    .collect(),
            )
        };
        let function = |params: Vec<Type>, ok: Option<Type>, err: Option<Type>| Function {
            params: (params.into_iter().enumerate())
                .map(|(i, ty)| (format!("p{i}"), ty))
                .collect(),
            result: Some(Type::Result {
                ok: ok.map(Box::new),
                err: err.map(Box::new),
            }),
        };
        let floats = || list(Type::F64);
        let of =
            |params: Vec<Type>, ok: Type| eligible(&function(params, Some(ok), Some(Type::String)));

        assert_eq!(of(vec![floats()], floats()), Some(1));
        assert_eq!(
            of(vec![list(option(Type::String))], list(list(Type::U8))),
            Some(1)
        );
        assert_eq!(of(vec![list(option(list(Type::U8)))], floats()), Some(1));
        // A record counts for the lists of its fields.
        let pair = || record(vec![floats(), list(Type::U8)]);
        assert_eq!(of(vec![pair(), floats()], pair()), Some(2));
        assert_eq!(
            of(vec![floats()], record(vec![floats(), floats(), floats()])),
            Some(3)
        );
        assert_eq!(of(vec![floats(); 8], floats()), Some(1));

        // Another number of lists.
        assert_eq!(of(vec![], floats()), None);
        assert_eq!(of(vec![floats(); 9], floats()), None);
        assert_eq!(of(vec![floats()], record(vec![])), None);
        assert_eq!(of(vec![floats()], record(vec![floats(); 4])), None);
        // Anything other than a list of a supported element.
        assert_eq!(of(vec![floats(), Type::U32], floats()), None);
        assert_eq!(of(vec![floats()], Type::F64), None);
        assert_eq!(of(vec![list(list(Type::S64))], floats()), None);
        assert_eq!(of(vec![list(option(option(Type::F64)))], floats()), None);
        assert_eq!(of(vec![list(pair())], floats()), None);
        assert_eq!(of(vec![option(floats())], floats()), None);
        // Another result.
        assert_eq!(
            eligible(&function(vec![floats()], None, Some(Type::String))),
            None
        );
        assert_eq!(
            eligible(&function(vec![floats()], Some(floats()), Some(Type::U32))),
            None
        );
        assert_eq!(
            eligible(&function(vec![floats()], Some(floats()), None)),
            None
        );
        let plain = Function {
            params: vec![("x".to_owned(), floats())],
            result: Some(floats()),
        };
        assert_eq!(eligible(&plain), None);
    }

    #[test]
    fn a_wrong_number_of_lists_is_an_error() {
        let (mut store, instance) = guest();
        let function = instance.get_func(&mut store, "lengths").unwrap();
        let one = vec![Column::MaybeRows(vec![None])];
        assert!(call(&function, &mut store, one, 1).is_err());
        assert!(call(&function, &mut store, vec![], 1).is_err());
        let two = || vec![Column::MaybeRows(vec![None]), Column::MaybeS64s(vec![None])];
        assert!(call(&function, &mut store, two(), 2).is_err());
        assert!(call(&function, &mut store, two(), 4).is_err());
    }

    const DEMO: &[u8] =
        include_bytes!("../../avenger-sql-wasm-functions-interface/tests/fixtures/demo.wasm");

    /// The function `name` of the interface `interface` of the demo fixture.
    fn demo(interface: &str, name: &str) -> (Store<()>, Func) {
        let engine = Engine::default();
        let component = Component::new(&engine, DEMO).unwrap();
        let mut store = Store::new(&engine, ());
        let instance = Linker::new(&engine)
            .instantiate(&mut store, &component)
            .unwrap();
        let parent = instance
            .get_export_index(&mut store, None, interface)
            .unwrap();
        let index = instance
            .get_export_index(&mut store, Some(&parent), name)
            .unwrap();
        let function = instance.get_func(&mut store, index).unwrap();
        (store, function)
    }

    fn record(fields: &[(&str, Val)]) -> Val {
        Val::Record(
            (fields.iter())
                .map(|(name, val)| ((*name).to_owned(), val.clone()))
                .collect(),
        )
    }

    fn floats(values: &Column, validity: &Column) -> Val {
        record(&[("values", val(values)), ("validity", val(validity))])
    }

    fn strings(lists: &[Column]) -> Val {
        record(&[
            ("offsets", val(&lists[0])),
            ("utf8", val(&lists[1])),
            ("validity", val(&lists[2])),
        ])
    }

    fn success(value: Val) -> Val {
        Val::Result(Ok(Some(Box::new(value))))
    }

    #[test]
    fn records_of_lists_give_the_result_of_the_dynamic_call() {
        // One record in and out.
        let (mut store, square) = demo("avenger:demo/functions", "square");
        let columns = vec![Column::F64s(vec![1.5, -2., 3.]), Column::U8s(vec![0b101])];
        let mut dynamic = [Val::Bool(false)];
        let params = [floats(&columns[0], &columns[1])];
        square.call(&mut store, &params, &mut dynamic).unwrap();
        let typed = call(&square, &mut store, columns, 2).unwrap().unwrap();
        assert_eq!(typed[0], Column::F64s(vec![2.25, 4., 9.]));
        assert_eq!(success(floats(&typed[0], &typed[1])), dynamic[0]);

        // A record in a record, and eight lists in all.
        let (mut store, degrees) = demo("avenger:demo/functions", "degrees");
        let columns = vec![
            Column::U32s(vec![0, 1, 3]),
            Column::U8s(b"abc".to_vec()),
            Column::U8s(vec![]),
            Column::U32s(vec![0, 2, 2]),
            Column::U32s(vec![0, 1, 2]),
            Column::U8s(b"xy".to_vec()),
            Column::U8s(vec![]),
            Column::U8s(vec![0b01]),
        ];
        let parents = record(&[
            ("offsets", val(&columns[3])),
            ("elements", strings(&columns[4..7])),
            ("validity", val(&columns[7])),
        ]);
        let params = [strings(&columns[0..3]), parents];
        degrees.call(&mut store, &params, &mut dynamic).unwrap();
        let typed = call(&degrees, &mut store, columns, 2).unwrap().unwrap();
        assert_eq!(typed[0], Column::F64s(vec![1., 2.]));
        assert_eq!(typed[1], Column::F64s(vec![2., 0.]));
        let positions = record(&[("x", val(&typed[0])), ("y", val(&typed[1]))]);
        assert_eq!(success(positions), dynamic[0]);

        // A list between two records.
        let (mut store, update) = demo("avenger:demo/grouped-sum", "update");
        let columns = vec![
            Column::F64s(vec![10., 0.]),
            Column::U8s(vec![0b01]),
            Column::U32s(vec![0, 2, 3]),
            Column::F64s(vec![1., 2., 4.]),
            Column::U8s(vec![0b101]),
        ];
        let params = [
            floats(&columns[0], &columns[1]),
            val(&columns[2]),
            floats(&columns[3], &columns[4]),
        ];
        update.call(&mut store, &params, &mut dynamic).unwrap();
        let typed = call(&update, &mut store, columns, 2).unwrap().unwrap();
        assert_eq!(typed[0], Column::F64s(vec![11., 4.]));
        assert_eq!(typed[1], Column::U8s(vec![0b11]));
        assert_eq!(success(floats(&typed[0], &typed[1])), dynamic[0]);
    }

    #[test]
    fn a_record_of_other_lists_is_an_error() {
        let wrong = [
            // Another element type in a field.
            (vec![Column::F64s(vec![1.]), Column::U32s(vec![1])], 2),
            (vec![Column::U8s(vec![1]), Column::F64s(vec![1.])], 2),
            // Another number of lists.
            (vec![Column::F64s(vec![1.])], 2),
            (
                vec![
                    Column::F64s(vec![1.]),
                    Column::U8s(vec![]),
                    Column::U8s(vec![]),
                ],
                2,
            ),
            (vec![Column::F64s(vec![1.]), Column::U8s(vec![])], 1),
            (vec![Column::F64s(vec![1.]), Column::U8s(vec![])], 3),
        ];
        for (columns, results) in wrong {
            let (mut store, square) = demo("avenger:demo/functions", "square");
            assert!(call(&square, &mut store, columns, results).is_err());
        }
        // A parameter that is no list has no typed call.
        let (mut store, project) = demo("avenger:demo/functions", "project");
        let columns = vec![Column::U32s(vec![2]), Column::F64s(vec![1., 2.])];
        assert!(call(&project, &mut store, columns, 2).is_err());
    }
}
