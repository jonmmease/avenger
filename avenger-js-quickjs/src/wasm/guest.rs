use super::{limits::Limits, Clock};
use wasmtime::{
    AsContextMut, Extern, Instance, Memory, Module, Store, StoreContextMut, UpdateDeadline, Val,
};

pub(super) struct Data {
    limits: Limits,
    clock: Option<Clock>,
    memory: Option<Memory>,
}
pub(super) struct Guest {
    store: Store<Data>,
    pub exports: Vec<Extern>,
}
pub(super) enum Action {
    Read,
    Grow(u32),
    Call(wasmtime::Func, Vec<Val>, usize),
    Get(wasmtime::Global),
    Set(wasmtime::Global, Val),
}
pub(super) enum Outcome {
    Value(Option<Val>),
    GrowthFailed,
    Trap,
}

impl Guest {
    pub fn new(module: &Module, limits: Limits, clock: Clock) -> wasmtime::Result<Self> {
        let mut store = Store::new(
            module.engine(),
            Data {
                limits,
                clock: Some(clock),
                memory: None,
            },
        );
        store.limiter(|data| &mut data.limits);
        store.set_epoch_deadline(1);
        store.epoch_deadline_callback(|ctx| {
            if ctx.data().clock.as_ref().is_some_and(Clock::live) {
                Ok(UpdateDeadline::Continue(1))
            } else {
                Err(wasmtime::Error::msg("expired JavaScript operation"))
            }
        });
        let instance = Instance::new(&mut store, module, &[])?;
        let exports: Vec<_> = module
            .exports()
            .map(|e| instance.get_export(&mut store, e.name()).unwrap())
            .collect();
        store.data_mut().memory = exports.iter().find_map(|e| e.clone().into_memory());
        store.data_mut().clock = None;
        Ok(Self { store, exports })
    }
    pub fn invoke(&mut self, clock: Clock, action: Action) -> Outcome {
        self.store.data_mut().clock = Some(clock);
        self.store.set_epoch_deadline(1);
        let result = execute(self.store.as_context_mut(), action);
        self.store.data_mut().clock = None;
        result
    }
    pub fn memory(&mut self) -> Option<&mut [u8]> {
        self.store
            .data()
            .memory
            .map(|m| m.data_mut(&mut self.store))
    }
}
fn execute(mut store: StoreContextMut<'_, Data>, action: Action) -> Outcome {
    match action {
        Action::Read => Outcome::Value(None),
        Action::Grow(pages) => {
            let Some(memory) = store.data().memory else {
                return Outcome::Trap;
            };
            match memory.grow(&mut store, pages.into()) {
                Ok(old) => Outcome::Value(Some(Val::I32(old as i32))),
                Err(_) => Outcome::GrowthFailed,
            }
        }
        Action::Get(g) => Outcome::Value(Some(g.get(store))),
        Action::Set(g, v) => match g.set(store, v) {
            Ok(()) => Outcome::Value(None),
            Err(_) => Outcome::Trap,
        },
        Action::Call(f, args, count) => {
            let mut out = [Val::I32(0)];
            if f.call(store, &args, &mut out[..count]).is_err() {
                Outcome::Trap
            } else {
                Outcome::Value((count > 0).then(|| out[0]))
            }
        }
    }
}
