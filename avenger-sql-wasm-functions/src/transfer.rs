//! Traverse Arrow in logical row order. First count a request with the unit
//! sink, then construct engine values directly. Keep no dynamic value tree
//! between calls or in accumulator state.
use super::*;
use avenger_sql_external_functions::table;
use avenger_sql_external_functions::{argument_bytes, check_allowed, decimal, time, MAX_BYTES};
use datafusion::{
    arrow::{
        array::{new_empty_array, Array, ArrayRef, AsArray, Float64Array, StructArray},
        datatypes::DataType,
    },
    common::ScalarValue,
};
use Type as T;
use ValueType as S;
mod input;
mod output;
mod state;

#[derive(Debug, Clone, Copy)]
pub enum Rows<'a> {
    Table(&'a table::Layout),
    Exact,
    Broadcast(&'a [bool]),
    Selected(&'a [usize]),
}
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    pub op: Op,
    pub rows: usize,
    pub columns: &'a [ArrayRef],
    pub groups: usize,
    pub ranges: &'a [u32],
    pub states: &'a [&'a [u8]],
}
#[derive(Debug)]
pub enum Output {
    Table(table::Reply),
    Column(ArrayRef),
    States(Vec<Vec<u8>>),
}

pub enum Atom<'a> {
    Bool(bool),
    U8(u8),
    U32(u32),
    U64(u64),
    S32(i32),
    S64(i64),
    F64(f64),
    String(&'a str),
}
pub trait Lower: Sized {
    fn atom(a: Atom<'_>) -> Self;
    fn optional(v: Option<Self>) -> Self;
    fn list(element: &T, items: impl ExactSizeIterator<Item = Result<Self>>) -> Result<Self>;
    fn record(fields: impl Iterator<Item = Result<(String, Self)>>) -> Result<Self>;
    /// A list of the bytes `bytes`. A host that can copy them at once does so here.
    fn bytes(bytes: &[u8]) -> Result<Self> {
        Self::list(&T::U8, bytes.iter().map(|b| Ok(Self::atom(Atom::U8(*b)))))
    }
}
impl Lower for () {
    fn bytes(_: &[u8]) -> Result<()> {
        Ok(())
    }
    fn atom(_: Atom<'_>) {}
    fn optional(_: Option<Self>) {}
    fn list(_: &T, mut items: impl ExactSizeIterator<Item = Result<Self>>) -> Result<()> {
        items.try_for_each(|i| i)
    }
    fn record(mut fields: impl Iterator<Item = Result<(String, Self)>>) -> Result<()> {
        fields.try_for_each(|i| i.map(drop))
    }
}
/// A borrowed Wasmtime Val or a browser handle to a jco value.
pub trait Lift: Sized + Clone {
    fn atom(&self, ty: &T) -> Result<ScalarValue>;
    fn present(&self) -> Result<Option<Self>>;
    fn length(&self) -> Result<usize>;
    fn item(&self, i: usize) -> Result<Self>;
    fn field(&self, i: usize, name: &str) -> Result<Self>;
    /// The bytes of a list of bytes. A host that can copy them at once does so here.
    fn bytes(&self) -> Result<Vec<u8>> {
        (0..self.length()?)
            .map(|i| match self.item(i)?.atom(&T::U8)? {
                ScalarValue::UInt8(Some(x)) => Ok(x),
                _ => Err(invalid()),
            })
            .collect()
    }
}

#[derive(Default)]
struct Cost(usize);
impl Cost {
    fn add(&mut self, n: usize) -> Result<()> {
        self.0 = self.0.checked_add(n).ok_or_else(invalid)?;
        if self.0 > MAX_BYTES {
            return Err(DataFusionError::ResourcesExhausted(format!(
                "Wasm conversion needs at least {} bytes, limit is {MAX_BYTES}",
                self.0
            )));
        }
        Ok(())
    }
    fn slots(&mut self, n: usize) -> Result<()> {
        self.add(n.checked_mul(40).ok_or_else(invalid)?)
    }
    fn field(&mut self, n: &str) -> Result<()> {
        self.add(n.len())
    }
}
pub struct Prepared<'a> {
    pub plan: &'a BindingPlan,
    pub request: Request<'a>,
    rows: Rows<'a>,
    cost: usize,
}
impl<'a> Prepared<'a> {
    pub fn new(plan: &'a BindingPlan, request: Request<'a>, rows: Rows<'a>) -> Result<Self> {
        // A successful result always needs at least one value per output
        // row, even for a nullary scalar or group initialization.
        Cost::default().slots(request.rows.max(request.groups))?;
        match rows {
            Rows::Selected(i) if i.len() != request.rows => return Err(invalid()),
            Rows::Broadcast(b) if b.len() != request.columns.len() => return Err(invalid()),
            _ => {}
        }
        let mut p = Self {
            plan,
            request,
            rows,
            cost: 0,
        };
        let mut cost = Cost::default();
        p.convert::<()>(&mut cost)?;
        p.cost = cost.0;
        Ok(p)
    }
    pub fn cost(&self) -> usize {
        self.cost
    }
    pub fn lower<V: Lower>(&self) -> Result<Vec<V>> {
        self.convert(&mut Cost::default())
    }
    pub fn lift<V: Lift>(&self, value: V) -> Result<Output> {
        let t = shape::success(self.plan.function(self.request.op)?)?;
        let mut cost = Cost::default();
        let r = self.request;
        if let Rows::Table(layout) = self.rows {
            let reply = output::table(layout, t, value, &mut cost)?;
            reply.validate(layout, r.rows)?;
            return Ok(Output::Table(reply));
        }
        if matches!(r.op, Op::Initialize | Op::Update | Op::Merge) {
            return state::save(t, &value, r.groups, &mut cost).map(Output::States);
        }
        let n = if r.op == Op::Finalize {
            r.groups
        } else {
            r.rows
        };
        output::column(&self.plan.definition.output, t, &value, n, &mut cost).map(Output::Column)
    }
}
pub fn guest_error(s: &str) -> DataFusionError {
    if s.len() > MAX_BYTES - 40 {
        return error("guest diagnostic exceeds output budget");
    }
    error(s.chars().take(1024).collect::<String>())
}
