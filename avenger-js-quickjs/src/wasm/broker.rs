use super::{
    guest::{serve, Action, Guest, Outcome},
    mailbox::{Event, Mailbox, Transfer},
    output, refresh, Clock, Realm, SYNC,
};
use rquickjs::{function::Args, ArrayBuffer, Ctx, Exception, Function, Object, Result, Value};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{mpsc, Arc},
    thread,
};
use wasmtime::{Val, ValType};

const CLOSED: &str = "WebAssembly callback interrupted";
type Start = (Box<Guest>, Arc<Mailbox>);

// Only the outer call transfers the store. The idle worker holds no store,
// JS reference or sender back to the owner.
struct Worker {
    tx: Option<mpsc::SyncSender<Start>>,
    thread: Option<thread::JoinHandle<()>>,
}
impl Worker {
    fn start() -> std::io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel::<Start>(1);
        let thread = thread::Builder::new()
            .name("avenger-wasm-callback".into())
            .stack_size(4 << 20)
            .spawn(move || {
                for (guest, pipe) in rx {
                    if !matches!(
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| serve(
                            guest, &pipe
                        ))),
                        Ok(Some(()))
                    ) {
                        pipe.close();
                    }
                }
            })?;
        Ok(Self {
            tx: Some(tx),
            thread: Some(thread),
        })
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[derive(Default)]
pub(super) struct Broker {
    worker: RefCell<Option<Worker>>,
    active: RefCell<Option<Arc<Mailbox>>>,
    depth: Cell<usize>,
    scratch: RefCell<Transfer>,
}
pub(super) struct Remote {
    pub guest: RefCell<Option<Box<Guest>>>,
    pub returns: Rc<Vec<Option<ValType>>>,
}
struct Frame<'a> {
    broker: &'a Broker,
    pipe: Arc<Mailbox>,
    depth: usize,
}
impl Drop for Frame<'_> {
    fn drop(&mut self) {
        self.broker.depth.set(self.depth - 1);
        if self.depth == 1 {
            self.pipe.close();
            self.broker.active.take();
        }
    }
}
impl Broker {
    pub fn finish(&self) {
        self.scratch.take();
    }
    pub fn active(&self) -> bool {
        self.depth.get() != 0
    }
    fn frame(&self, remote: &Remote, clock: Clock) -> Option<Frame<'_>> {
        let depth = self.depth.get() + 1;
        let pipe = if depth == 1 {
            let pipe = Mailbox::new(clock);
            let mut worker = self.worker.borrow_mut();
            if worker.is_none() {
                *worker = Some(Worker::start().ok()?);
            }
            let store = remote.guest.take()?;
            if let Err(err) = worker
                .as_ref()?
                .tx
                .as_ref()?
                .try_send((store, pipe.clone()))
            {
                let (store, _) = match err {
                    mpsc::TrySendError::Full(data) => data,
                    mpsc::TrySendError::Disconnected(data) => {
                        worker.take();
                        data
                    }
                };
                remote.guest.replace(Some(store));
                return None;
            }
            self.active.replace(Some(pipe.clone()));
            pipe
        } else {
            self.active.borrow().clone()?
        };
        self.depth.set(depth);
        Some(Frame {
            broker: self,
            pipe,
            depth,
        })
    }
    fn capture(&self, state: &Object<'_>) -> Result<Transfer> {
        let mut data = self.scratch.take();
        data.observed = false;
        if let Some(buffer) = state.get::<_, Option<ArrayBuffer>>("buffer")? {
            // SAFETY: The JS owner holds this fixed buffer and cannot execute JS
            // between obtaining the view and copying it to the transfer buffer.
            let src = unsafe { buffer.as_bytes() }.ok_or(rquickjs::Error::Allocation)?;
            data.copy(src).ok_or(rquickjs::Error::Allocation)?;
        }
        Ok(data)
    }
    fn receive<'js>(
        &self,
        ctx: &Ctx<'js>,
        state: &Object<'js>,
        data: Transfer,
        replace: bool,
    ) -> Result<()> {
        if data.observed {
            refresh(ctx, state, state.get("buffer")?, &data.bytes, replace)?;
            self.scratch.replace(data);
        }
        Ok(())
    }
    pub fn invoke<'js>(
        &self,
        realm: &Realm,
        ctx: &Ctx<'js>,
        state: &Object<'js>,
        remote: &Remote,
        action: Action,
    ) -> Result<Outcome> {
        // The executing instance alone has lent its store to the helper.
        if self.active() && remote.guest.borrow().is_some() {
            return Err(Exception::throw_type(
                ctx,
                "Cross-instance WebAssembly callback",
            ));
        }
        if self.depth.get() >= 4 && matches!(action, Action::Call(..)) {
            return Err(Exception::throw_range(
                ctx,
                "WebAssembly callback nesting limit",
            ));
        }
        let clock = realm.check(ctx)?;
        let frame = self
            .frame(remote, clock)
            .ok_or_else(|| realm.fail(ctx, CLOSED))?;
        let result = self.exchange(realm, ctx, state, remote, action, &frame);
        if realm.fatal.get().is_some() {
            frame.pipe.close();
            if frame.depth == 1 {
                // The helper owns no other stores. Let the interrupted guest
                // release its charges before the next operation can start.
                self.worker.take();
                self.scratch.take();
            }
        }
        result
    }
    fn exchange<'js>(
        &self,
        realm: &Realm,
        ctx: &Ctx<'js>,
        state: &Object<'js>,
        remote: &Remote,
        action: Action,
        frame: &Frame<'_>,
    ) -> Result<Outcome> {
        let pipe = &frame.pipe;
        let closed = || realm.fail(ctx, CLOSED);
        let sync = || realm.fail(ctx, SYNC);
        let grow = matches!(action, Action::Grow(_));
        let data = if matches!(action, Action::Get(_) | Action::Set(..)) {
            Transfer::default()
        } else {
            self.capture(state).map_err(|_| sync())?
        };
        pipe.send(frame.depth, Event::Call(action), data)
            .ok_or_else(closed)?;
        let mut thrown = None;
        loop {
            let (depth, event, data) = pipe.receive(true).ok_or_else(closed)?;
            if depth != frame.depth {
                return Err(closed());
            }
            match event {
                Event::Import(index, args) => {
                    self.receive(ctx, state, data, false).map_err(|_| sync())?;
                    let result = match callback(ctx, state, index, args, &remote.returns[index]) {
                        Ok(v) => Ok(v),
                        Err(rquickjs::Error::Exception) => {
                            let value = ctx.catch();
                            if value.is_uncatchable_error() {
                                realm.fatal.set(Some(CLOSED));
                                return Err(ctx.throw(value));
                            }
                            thrown = Some(value);
                            Err(())
                        }
                        Err(_) => return Err(closed()),
                    };
                    realm.check(ctx)?;
                    let data = self.capture(state).map_err(|_| sync())?;
                    pipe.send(depth, Event::Return(result), data)
                        .ok_or_else(closed)?;
                }
                Event::Done(outcome, guest) if guest.is_some() == (depth == 1) => {
                    if let Some(g) = guest {
                        remote.guest.replace(Some(g));
                    }
                    self.receive(
                        ctx,
                        state,
                        data,
                        grow && matches!(outcome, Outcome::Value(_)),
                    )
                    .map_err(|_| sync())?;
                    realm.check(ctx)?;
                    if let Some(value) = thrown {
                        return Err(ctx.throw(value));
                    }
                    return Ok(outcome);
                }
                _ => return Err(closed()),
            }
        }
    }
}

fn callback<'js>(
    ctx: &Ctx<'js>,
    state: &Object<'js>,
    index: usize,
    args: Vec<Val>,
    ty: &Option<ValType>,
) -> Result<Option<Val>> {
    let mut js = Args::new(ctx.clone(), args.len() + 1);
    js.push_arg(index)?;
    for v in args {
        js.push_arg(output(ctx, v)?)?;
    }
    let value: Value = js.apply(&state.get::<_, Function>("invoke")?)?;
    if value.is_promise() {
        return Err(Exception::throw_type(
            ctx,
            "WebAssembly callbacks must be synchronous",
        ));
    }
    let Some(ty) = ty else { return Ok(None) };
    // Coercion can reenter the same instance or throw before we resume Wasm.
    let converted: Object = state.get::<_, Function>("convert")?.call((index, value))?;
    super::argument(&converted, 0, ty).map(Some)
}
