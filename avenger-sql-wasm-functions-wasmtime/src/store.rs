use crate::values::{Arg, View};
use avenger_sql_wasm_functions::{
    error,
    transfer::{guest_error, Output, Prepared},
    Budget, Lease,
};
use datafusion::common::Result;
use wasmtime::{
    component::{Component, Instance, Linker, Val},
    Engine, ResourceLimiter, Store, UpdateDeadline,
};

struct State {
    operation: Option<(Lease, Budget)>,
    bytes: usize,
    pending: usize,
    maximum: Option<usize>,
}
impl ResourceLimiter for State {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        self.pending = 0;
        if maximum.is_some_and(|max| desired > max) {
            return Ok(false);
        }
        let delta = desired
            .checked_sub(current)
            .ok_or_else(|| wasmtime::Error::msg("Invalid memory growth"))?;
        let total = self
            .bytes
            .checked_add(delta)
            .filter(|&n| self.maximum.is_none_or(|limit| n <= limit))
            .ok_or_else(|| wasmtime::Error::msg("Component exceeded host memory policy"))?;
        self.bytes = total;
        self.pending = delta;
        Ok(true)
    }
    fn memory_grow_failed(&mut self, _: wasmtime::Error) -> wasmtime::Result<()> {
        self.bytes -= std::mem::take(&mut self.pending);
        Ok(())
    }
    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if maximum.is_some_and(|max| desired > max) {
            return Ok(false);
        }
        // Account for reference slots in both the live and retained store.
        let bytes = |slots: usize| {
            slots
                .checked_mul(size_of::<usize>())
                .ok_or_else(|| wasmtime::Error::msg("Table size overflow"))
        };
        self.memory_growing(bytes(current)?, bytes(desired)?, None)
    }
    fn table_grow_failed(&mut self, err: wasmtime::Error) -> wasmtime::Result<()> {
        self.memory_grow_failed(err)
    }
}
pub(crate) struct Guest {
    store: Store<State>,
    instance: Instance,
}
impl Guest {
    pub fn new(
        engine: &Engine,
        code: &Component,
        lease: &Lease,
        budget: &Budget,
        maximum: Option<usize>,
    ) -> Result<Self> {
        let state = State {
            operation: Some((lease.clone(), budget.clone())),
            bytes: 0,
            pending: 0,
            maximum,
        };
        let mut store = Store::new(engine, state);
        store.limiter(|s| s);
        // Dynamic lists are charged by Wasmtime in bytes per Val.
        store.set_hostcall_fuel(64 << 20);
        store.set_epoch_deadline(1);
        store.epoch_deadline_callback(|ctx| {
            let (lease, budget) = ctx
                .data()
                .operation
                .as_ref()
                .expect("active component lease");
            lease
                .check(budget)
                .map_err(|e| wasmtime::Error::msg(e.to_string()))?;
            Ok(UpdateDeadline::Continue(1))
        });
        let instance = Linker::new(engine)
            .instantiate(&mut store, code)
            .map_err(error)?;
        Ok(Self { store, instance })
    }
    pub fn attach(&mut self, lease: &Lease, budget: &Budget) {
        self.store.data_mut().operation = Some((lease.clone(), budget.clone()));
        self.store.set_epoch_deadline(1);
    }
    pub fn detach(&mut self) -> usize {
        self.store.data_mut().operation = None;
        self.store.data().bytes
    }
    pub fn invoke(
        &mut self,
        call: &Prepared<'_>,
        lease: &Lease,
        budget: &Budget,
    ) -> Result<Output> {
        let path = call.plan.path(call.request.op)?;
        let store = &mut self.store;
        let (parent, name) = if let Some((interface, name)) = path.split_once('#') {
            let index = self
                .instance
                .get_export_index(&mut *store, None, interface)
                .ok_or_else(|| error("missing component interface"))?;
            (Some(index), name)
        } else {
            (None, path.as_str())
        };
        let index = self
            .instance
            .get_export_index(&mut *store, parent.as_ref(), name)
            .ok_or_else(|| error("missing function"))?;
        let f = self
            .instance
            .get_func(&mut *store, index)
            .ok_or_else(|| error("invalid component function"))?;
        let function = call.plan.function(call.request.op)?;
        // Wasmtime copies a typed list at once, and a list of `Val` one element at a time.
        if let Some(results) = crate::typed::eligible(function) {
            let mut columns = Vec::new();
            for item in call.lower::<crate::typed::Item>()? {
                item.lists(&mut columns)?;
            }
            lease.check(budget)?;
            let out = crate::typed::call(&f, &mut *store, columns, results)
                .map_err(|e| error(format!("{path}: {e:#}")))?;
            lease.check(budget)?;
            return match out {
                Ok(columns) => {
                    let tree = crate::typed::tree(function, columns)?;
                    call.lift(crate::typed::Seen::Tree(&tree))
                }
                Err(message) => Err(guest_error(&message)),
            };
        }
        let params = call
            .lower::<Arg>()?
            .into_iter()
            .map(|a| a.0)
            .collect::<Vec<_>>();
        lease.check(budget)?;
        let mut out = [Val::Bool(false)];
        // Wasmtime 49 runs canonical post-return before returning the lifted value.
        f.call(&mut *store, &params, &mut out)
            .map_err(|e| error(format!("{path}: {e:#}")))?;
        lease.check(budget)?;
        match &out[0] {
            Val::Result(Ok(Some(v))) => call.lift(View(v)),
            Val::Result(Err(Some(v))) => match v.as_ref() {
                Val::String(msg) => Err(guest_error(msg)),
                _ => Err(error("invalid guest error")),
            },
            _ => Err(error("missing component result")),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cumulative_memory_and_failed_growth() {
        let mut s = State {
            bytes: 0,
            pending: 0,
            maximum: Some(3 << 16),
            operation: None,
        };
        assert!(s.memory_growing(0, 1 << 16, None).unwrap());
        assert!(s.memory_growing(0, 1 << 16, None).unwrap());
        assert!(s.memory_growing(1 << 16, 3 << 16, None).is_err());
        assert!(!s.memory_growing(1 << 16, 3 << 16, Some(2 << 16)).unwrap());
        assert!(s.memory_growing(1 << 16, 2 << 16, None).unwrap());
        s.memory_grow_failed(wasmtime::Error::msg("test")).unwrap();
        assert!(s.table_growing(0, 10, None).unwrap());
        assert_eq!(s.bytes, (2 << 16) + 10 * size_of::<usize>());
        s.table_grow_failed(wasmtime::Error::msg("test")).unwrap();
        assert!(s.table_growing(0, 1 << 16, None).is_err());
        assert_eq!(s.bytes, 2 << 16);
    }
}
