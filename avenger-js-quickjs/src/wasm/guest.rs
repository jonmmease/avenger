use super::{
    limits::Limits,
    mailbox::{Event, Mailbox, Transfer},
    Clock,
};
use std::sync::Arc;
use wasmtime::{
    AsContextMut, Extern, Instance, Memory, Module, Store, StoreContextMut, UpdateDeadline, Val,
};

pub(super) struct Data {
    limits: Limits,
    clock: Option<Clock>,
    memory: Option<Memory>,
    route: Option<Arc<Mailbox>>,
    depth: usize,
    transfer: Transfer,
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
                route: None,
                depth: 0,
                transfer: Transfer::default(),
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
        let imports: Vec<Extern> = module
            .imports()
            .enumerate()
            .map(|(index, import)| {
                wasmtime::Func::new(
                    &mut store,
                    import.ty().unwrap_func().clone(),
                    move |mut caller, args, out| match callback(
                        caller.as_context_mut(),
                        index,
                        args,
                        out,
                    ) {
                        Some(Ok(())) => Ok(()),
                        Some(Err(())) => Err(wasmtime::Error::msg("JavaScript callback threw")),
                        None => {
                            if let Some(pipe) = &caller.data().route {
                                pipe.close();
                            }
                            Err(wasmtime::Error::msg("WebAssembly callback interrupted"))
                        }
                    },
                )
                .into()
            })
            .collect();
        let instance = Instance::new(&mut store, module, &imports)?;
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

fn snapshot(store: &mut StoreContextMut<'_, Data>) -> Option<Transfer> {
    let mut transfer = std::mem::take(&mut store.data_mut().transfer);
    if transfer.observed {
        transfer.copy(store.data().memory?.data(&*store))?;
    }
    Some(transfer)
}
fn restore(store: &mut StoreContextMut<'_, Data>, transfer: Transfer) -> Option<()> {
    if transfer.observed {
        let mem = store.data().memory?;
        if transfer.bytes.len() != mem.data_size(&*store) {
            return None;
        }
        mem.write(&mut *store, 0, &transfer.bytes).ok()?;
    }
    store.data_mut().transfer = transfer;
    Some(())
}

fn enter(
    mut store: StoreContextMut<'_, Data>,
    depth: usize,
    action: Action,
    transfer: Transfer,
) -> Option<(Outcome, Transfer)> {
    restore(&mut store, transfer)?;
    if matches!(action, Action::Read) {
        store.data_mut().transfer.observed = true
    }
    store.data_mut().depth = depth;
    let outcome = execute(store.as_context_mut(), action);
    store.data_mut().depth = depth - 1;
    Some((outcome, snapshot(&mut store)?))
}

// An import suspends the outer call. Nested calls must use this Caller,
// because Wasmtime still holds the outer mutable borrow of the store.
fn callback(
    mut store: StoreContextMut<'_, Data>,
    index: usize,
    args: &[Val],
    out: &mut [Val],
) -> Option<Result<(), ()>> {
    let pipe = store.data().route.clone()?;
    let depth = store.data().depth;
    pipe.send(
        depth,
        Event::Import(index, args.to_vec()),
        snapshot(&mut store)?,
    )?;
    loop {
        let (d, event, data) = pipe.receive(false)?;
        match event {
            Event::Return(value) if d == depth => {
                restore(&mut store, data)?;
                return match value {
                    Ok(Some(value)) => {
                        *out.first_mut()? = value;
                        Some(Ok(()))
                    }
                    Ok(None) => Some(Ok(())),
                    Err(()) => Some(Err(())),
                };
            }
            Event::Call(action)
                if d == depth + 1
                    && (d <= 4 || (d == 5 && !matches!(action, Action::Call(..)))) =>
            {
                let (result, data) = enter(store.as_context_mut(), d, action, data)?;
                pipe.send(d, Event::Done(result, None), data)?;
            }
            _ => {
                pipe.close();
                return None;
            }
        }
    }
}

pub(super) fn serve(mut guest: Box<Guest>, pipe: &Arc<Mailbox>) -> Option<()> {
    let (1, Event::Call(action), data) = pipe.receive(false)? else {
        return None;
    };
    guest.store.data_mut().route = Some(pipe.clone());
    guest.store.data_mut().clock = Some(pipe.clock.clone());
    guest.store.set_epoch_deadline(1);
    let (result, data) = enter(guest.store.as_context_mut(), 1, action, data)?;
    guest.store.data_mut().clock = None;
    guest.store.data_mut().route = None;
    pipe.send(1, Event::Done(result, Some(guest)), data)
}
