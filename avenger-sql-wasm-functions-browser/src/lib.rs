//! Runs SQL functions through jco's JavaScript bindings in a browser worker.
//! DataFusion holds a registration ID. The worker owns the JavaScript handles.
#![cfg(target_arch = "wasm32")]

use avenger_sql_wasm_functions::{
    transfer::{Atom, Lift, Lower, Output, Prepared},
    Budget, Executor, Instance, Lease, Policy, Type,
};
use datafusion_common::{DataFusionError, Result, ScalarValue};
use js_sys::{Array, Function, Object, Reflect};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque},
    sync::Arc,
};
use wasm_bindgen::{JsCast, JsValue};

/// Marks a failed component call in the DataFusion error chain.
#[derive(Debug)]
pub struct Failure;
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Wasm component call failed")
    }
}
impl std::error::Error for Failure {}
fn failed() -> DataFusionError {
    DataFusionError::External(Box::new(Failure))
}

#[derive(Clone)]
struct Value(JsValue);
fn key(s: &str) -> JsValue {
    use heck::ToLowerCamelCase;
    JsValue::from_str(&s.to_lower_camel_case())
}

impl Lower for Value {
    fn atom(a: Atom<'_>) -> Self {
        Self(match a {
            Atom::Bool(x) => x.into(),
            Atom::U8(x) => x.into(),
            Atom::U32(x) => x.into(),
            Atom::U64(x) => x.into(),
            Atom::S32(x) => x.into(),
            Atom::S64(x) => x.into(),
            Atom::F64(x) => x.into(),
            Atom::String(x) => x.into(),
        })
    }
    fn optional(v: Option<Self>) -> Self {
        v.unwrap_or(Self(JsValue::UNDEFINED))
    }
    fn list(t: &Type, items: impl ExactSizeIterator<Item = Result<Self>>) -> Result<Self> {
        let n = u32::try_from(items.len()).map_err(|_| failed())?;
        let a: JsValue = match t {
            Type::U8 => js_sys::Uint8Array::new_with_length(n).into(),
            Type::U32 => js_sys::Uint32Array::new_with_length(n).into(),
            Type::U64 => js_sys::BigUint64Array::new_with_length(n).into(),
            Type::S32 => js_sys::Int32Array::new_with_length(n).into(),
            Type::S64 => js_sys::BigInt64Array::new_with_length(n).into(),
            Type::F64 => js_sys::Float64Array::new_with_length(n).into(),
            _ => Array::new_with_length(n).into(),
        };
        for (i, x) in items.enumerate() {
            Reflect::set_u32(&a, i as u32, &x?.0).map_err(|_| failed())?;
        }
        Ok(Self(a))
    }
    fn bytes(bytes: &[u8]) -> Result<Self> {
        u32::try_from(bytes.len()).map_err(|_| failed())?;
        Ok(Self(js_sys::Uint8Array::from(bytes).into()))
    }
    fn record(fields: impl Iterator<Item = Result<(String, Self)>>) -> Result<Self> {
        let record = Object::new();
        for f in fields {
            let (k, v) = f?;
            Reflect::set(&record, &key(&k), &v.0).map_err(|_| failed())?;
        }
        Ok(Self(record.into()))
    }
}
impl Lift for Value {
    fn atom(&self, t: &Type) -> Result<ScalarValue> {
        let n = || self.0.as_f64().ok_or_else(failed);
        Ok(match t {
            Type::Bool => ScalarValue::Boolean(Some(self.0.as_bool().ok_or_else(failed)?)),
            Type::U8 => ScalarValue::UInt8(Some(n()? as u8)),
            Type::U32 => ScalarValue::UInt32(Some(n()? as u32)),
            Type::U64 => {
                ScalarValue::UInt64(Some(self.0.clone().try_into().map_err(|_| failed())?))
            }
            Type::S32 => ScalarValue::Int32(Some(n()? as i32)),
            Type::S64 => ScalarValue::Int64(Some(self.0.clone().try_into().map_err(|_| failed())?)),
            Type::F64 => ScalarValue::Float64(Some(n()?)),
            Type::String => ScalarValue::Utf8View(Some(self.0.as_string().ok_or_else(failed)?)),
            _ => return Err(failed()),
        })
    }
    fn present(&self) -> Result<Option<Self>> {
        Ok((!self.0.is_undefined()).then(|| self.clone()))
    }
    fn length(&self) -> Result<usize> {
        let n = Reflect::get(&self.0, &"length".into())
            .map_err(|_| failed())?
            .as_f64()
            .ok_or_else(failed)?;
        if n != n as u32 as f64 {
            return Err(failed());
        }
        Ok(n as usize)
    }
    fn item(&self, i: usize) -> Result<Self> {
        Reflect::get_u32(&self.0, i as u32)
            .map(Self)
            .map_err(|_| failed())
    }
    fn bytes(&self) -> Result<Vec<u8>> {
        match self.0.dyn_ref::<js_sys::Uint8Array>() {
            Some(bytes) => Ok(bytes.to_vec()),
            None => (0..self.length()?)
                .map(|i| match self.item(i)?.atom(&Type::U8)? {
                    ScalarValue::UInt8(Some(x)) => Ok(x),
                    _ => Err(failed()),
                })
                .collect(),
        }
    }
    fn field(&self, _: usize, name: &str) -> Result<Self> {
        Reflect::get(&self.0, &key(name))
            .map(Self)
            .map_err(|_| failed())
    }
}

struct Guest(Function);
struct Idle {
    registration: u64,
    generation: u64,
    id: String,
    size: usize,
    instance: Guest,
}
thread_local! {
    static NEXT:Cell<u64>=const{Cell::new(0)};
    static FACTORIES:RefCell<BTreeMap<u64,BTreeMap<String,Function>>>=const{RefCell::new(BTreeMap::new())};
    static IDLE:RefCell<VecDeque<Idle>>=const{RefCell::new(VecDeque::new())};
}

/// Owns the component factories and idle instances for one graph in this worker.
pub struct Registration(u64);
impl Registration {
    /// Register factories by SQL function ID. Keep the registration alive while
    /// the graph uses the returned execution policy.
    pub fn new(factories: BTreeMap<String, Function>) -> (Self, Policy) {
        let key = NEXT.with(|n| {
            let key = n.get() + 1;
            n.set(key);
            key
        });
        FACTORIES.with_borrow_mut(|r| r.insert(key, factories));
        (Self(key), Policy(Arc::new(Browser(key))))
    }
}
impl Drop for Registration {
    fn drop(&mut self) {
        FACTORIES.with_borrow_mut(|r| r.remove(&self.0));
        IDLE.with_borrow_mut(|cache| cache.retain(|e| e.registration != self.0));
    }
}
#[derive(Debug)]
struct Browser(u64);
impl Executor for Browser {
    fn revoke(&self, generation: u64) {
        IDLE.with_borrow_mut(|cache| {
            cache.retain(|e| e.registration != self.0 || e.generation != generation)
        })
    }

    fn execute(&self, lease: &Lease, budget: &Budget, call: &Prepared<'_>) -> Result<Output> {
        let id = call.plan.id();
        let generation = lease.generation();
        let idle = IDLE.with_borrow_mut(|cache| {
            let i = cache.iter().position(|x| {
                x.registration == self.0 && x.generation == generation && x.id == id
            })?;
            cache.remove(i)
        });
        let instance = if let Some(entry) = idle {
            entry.instance
        } else {
            let factory = FACTORIES
                .with_borrow(|all| all.get(&self.0)?.get(id).cloned())
                .ok_or_else(failed)?;
            Guest(
                factory
                    .call0(&JsValue::UNDEFINED)
                    .map_err(|_| failed())?
                    .dyn_into()
                    .map_err(|_| failed())?,
            )
        };
        let args = Array::new();
        for v in call.lower::<Value>()? {
            args.push(&v.0);
        }
        lease.check(budget)?;
        let path = call.plan.path(call.request.op)?;
        let result = instance
            .0
            .call2(&JsValue::UNDEFINED, &path.into(), &args)
            .map_err(|_| failed())?;
        let output = call.lift(Value(result)).map_err(|_| failed())?;
        lease.check(budget)?;
        if call.plan.definition().instance == Instance::Reuse {
            let size = instance
                .0
                .call0(&JsValue::UNDEFINED)
                .map_err(|_| failed())?
                .as_f64()
                .ok_or_else(failed)?;
            if (0.0..=8_388_608.).contains(&size) {
                IDLE.with_borrow_mut(|cache| {
                    cache.push_back(Idle {
                        registration: self.0,
                        generation,
                        id: id.to_owned(),
                        size: size as usize,
                        instance,
                    });
                    while cache.len() > 8 || cache.iter().map(|x| x.size).sum::<usize>() > 32 << 20
                    {
                        cache.pop_front();
                    }
                });
            }
        }
        Ok(output)
    }
}
