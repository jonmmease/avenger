use avenger_sql_wasm_functions::{
    frame::{Frame, Output},
    Budget, Instance, Lease,
};
use datafusion::common::{DataFusionError, Result};
use wasmtime::{Engine, Memory, Module, Store, TypedFunc, UpdateDeadline};

pub(crate) fn error(e: impl std::fmt::Display) -> DataFusionError {
    DataFusionError::Execution(format!("Wasm execution failed: {e}"))
}

pub(crate) struct Guest {
    store: Store<Option<(Lease, Budget)>>,
    memory: Memory,
    allocate: TypedFunc<u32, u32>,
    call: TypedFunc<u32, u32>,
    release: Option<TypedFunc<(), ()>>,
}
impl Guest {
    pub fn new(engine: &Engine, module: &Module, lease: &Lease, budget: &Budget) -> Result<Self> {
        // Each store holds one import-free instance. Validation already requires
        // one memory with a declared maximum within the ABI limit.
        let mut store = Store::new(engine, Some((lease.clone(), budget.clone())));
        store.set_epoch_deadline(1);
        store.epoch_deadline_callback(|ctx| {
            let (lease, budget) = ctx.data().as_ref().unwrap();
            lease
                .check(budget)
                .map_err(|e| wasmtime::Error::msg(e.to_string()))?;
            Ok(UpdateDeadline::Continue(1))
        });
        let instance = wasmtime::Instance::new(&mut store, module, &[]).map_err(error)?;
        if let Ok(f) = instance.get_typed_func::<(), ()>(&mut store, "_initialize") {
            lease.check(budget)?;
            f.call(&mut store, ()).map_err(error)?;
        }
        Ok(Self {
            memory: instance
                .get_memory(&mut store, "memory")
                .ok_or_else(|| error("missing memory"))?,
            allocate: instance
                .get_typed_func(&mut store, "av_alloc")
                .map_err(error)?,
            call: instance
                .get_typed_func(&mut store, "av_call")
                .map_err(error)?,
            release: instance.get_typed_func(&mut store, "av_release").ok(),
            store,
        })
    }
    pub fn attach(&mut self, lease: &Lease, budget: &Budget) {
        *self.store.data_mut() = Some((lease.clone(), budget.clone()));
        self.store.set_epoch_deadline(1);
    }
    pub fn detach(&mut self) -> usize {
        *self.store.data_mut() = None;
        self.memory.data_size(&self.store)
    }
}
impl Instance for Guest {
    fn alloc(&mut self, size: u32) -> Result<u32> {
        self.allocate.call(&mut self.store, size).map_err(error)
    }
    fn write(&mut self, address: u32, bytes: &[u8]) -> Result<()> {
        self.memory
            .write(&mut self.store, address as usize, bytes)
            .map_err(error)
    }
    fn call(&mut self, address: u32) -> Result<u32> {
        self.call.call(&mut self.store, address).map_err(error)
    }
    fn decode(&self, frame: &Frame, reply: u32) -> Result<Output> {
        frame.decode(&self.memory.data(&self.store), reply)
    }
    fn release(&mut self) -> Result<()> {
        self.release
            .as_ref()
            .ok_or_else(|| error("missing release"))?
            .call(&mut self.store, ())
            .map_err(error)
    }
}
