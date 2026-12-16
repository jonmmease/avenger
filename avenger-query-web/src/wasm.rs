//! The portable executor only carries a key. JS handles never leave this worker.
use avenger_sql_wasm_functions::{
    abi::Lifetime,
    frame::{Frame, Memory, Output},
    Budget, Executor, Instance, Lease, Module, Policy,
};
use datafusion_common::{DataFusionError, Result};
use js_sys::{Function, Uint8Array};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque},
    sync::Arc,
};
use wasm_bindgen::{JsCast, JsValue};

#[derive(Debug)]
pub(crate) struct Failure;
impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Wasm function failed")
    }
}
impl std::error::Error for Failure {}
fn failed() -> DataFusionError {
    DataFusionError::External(Box::new(Failure))
}

struct Guest(Function);
impl Guest {
    // All JS operations, even memory access, pass through a catching call.
    fn op(&self, name: &str, arg: u32, value: JsValue) -> Result<JsValue> {
        self.0
            .call3(&JsValue::UNDEFINED, &name.into(), &arg.into(), &value)
            .map_err(|_| failed())
    }
    fn word(&self, name: &str, arg: u32) -> Result<u32> {
        let value = self
            .op(name, arg, JsValue::UNDEFINED)?
            .as_f64()
            .ok_or_else(failed)?;
        let word = value as u32;
        if f64::from(word) != value {
            return Err(failed());
        }
        Ok(word)
    }
}
impl Instance for Guest {
    fn alloc(&mut self, n: u32) -> Result<u32> {
        self.word("alloc", n)
    }
    fn write(&mut self, p: u32, bytes: &[u8]) -> Result<()> {
        self.op("write", p, Uint8Array::from(bytes).into())?;
        Ok(())
    }
    fn call(&mut self, p: u32) -> Result<u32> {
        self.word("call", p)
    }
    fn decode(&self, frame: &Frame, reply: u32) -> Result<Output> {
        frame.decode(self, reply)
    }
    fn release(&mut self) -> Result<()> {
        self.op("release", 0, JsValue::UNDEFINED)?;
        Ok(())
    }
}
impl Memory for Guest {
    fn size(&self) -> usize {
        self.word("size", 0).unwrap_or(0) as usize
    }
    fn copy(&self, start: usize, out: &mut [u8]) -> Result<()> {
        let bytes = self
            .op("read", start as u32, (out.len() as u32).into())?
            .dyn_into::<Uint8Array>()
            .map_err(|_| failed())?;
        if bytes.length() as usize != out.len() {
            return Err(failed());
        }
        bytes.copy_to(out);
        Ok(())
    }
}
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
pub(crate) struct Registration(u64);
impl Registration {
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
    fn execute(
        &self,
        lease: &Lease,
        id: &str,
        module: &Module,
        budget: &Budget,
        build: Box<dyn FnOnce() -> Result<Frame> + '_>,
    ) -> Result<Output> {
        let generation = lease.generation();
        let factory = FACTORIES
            .with_borrow(|r| r.get(&self.0)?.get(id).cloned())
            .ok_or_else(failed)?;
        let frame = build().map_err(|_| failed())?;
        let idle = IDLE.with_borrow_mut(|cache| {
            let i = cache.iter().position(|e| {
                e.registration == self.0 && e.generation == generation && e.id == id
            })?;
            cache.remove(i)
        });
        let mut instance = match idle {
            Some(e) => e.instance,
            None => Guest(
                factory
                    .call0(&JsValue::UNDEFINED)
                    .and_then(|v| v.dyn_into())
                    .map_err(|_| failed())?,
            ),
        };
        let lifetime = module.metadata().lifetime;
        let output =
            avenger_sql_wasm_functions::invoke(&mut instance, lease, budget, frame, lifetime)
                .map_err(|_| failed())?;
        if lifetime == Lifetime::Reusable {
            let size = instance.word("size", 0)? as usize;
            if size <= 8 << 20 {
                IDLE.with_borrow_mut(|cache| {
                    cache.push_back(Idle {
                        registration: self.0,
                        generation,
                        id: id.to_owned(),
                        size,
                        instance,
                    });
                    while cache.len() > 8 || cache.iter().map(|e| e.size).sum::<usize>() > 32 << 20
                    {
                        cache.pop_front();
                    }
                });
            }
        }
        Ok(output)
    }
}
