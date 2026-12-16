//! Native implementation of the numeric WebAssembly API for QuickJS.
mod broker;
mod guest;
mod limits;
mod mailbox;
use avenger_wasmtime::{Compiler, Package, MAX_BINARY};
use guest::{Action, Guest, Outcome};
use rquickjs::{
    ArrayBuffer, BigInt, Ctx, Exception, Function, IntoJs, Object, Result, TypedArray, Value,
};
use serde_json::json;
use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    rc::{Rc, Weak},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Instant,
};
use wasmtime::{ExternType, Mutability, Val, ValType};

#[derive(Clone)]
struct Clock {
    cancel: Arc<AtomicBool>,
    deadline: Instant,
}
impl Clock {
    fn live(&self) -> bool {
        Instant::now() < self.deadline && !self.cancel.load(Ordering::Acquire)
    }
}

struct Image {
    address: usize,
    size: usize,
}
#[derive(Clone)]
pub(crate) struct Owner {
    compiler: Compiler,
    images: Rc<RefCell<Vec<Weak<Image>>>>,
    ledger: limits::Ledger,
    broker: Rc<broker::Broker>,
    tables: Rc<Cell<usize>>,
    evict: Rc<dyn Fn()>,
}
impl Owner {
    pub fn new(compiler: Compiler) -> Self {
        Self {
            compiler,
            images: Default::default(),
            ledger: Default::default(),
            broker: Default::default(),
            tables: Default::default(),
            evict: Rc::new(|| {}),
        }
    }
    pub fn on_pressure(mut self, evict: impl Fn() + 'static) -> Self {
        self.evict = Rc::new(evict);
        self
    }
    fn pin(&self, package: &Package) -> Option<Rc<Image>> {
        let range = package.module.image_range();
        let address = range.start as usize;
        let size = range.end as usize - address;
        let mut images = self.images.borrow_mut();
        images.retain(|w| w.strong_count() > 0);
        let mut total = size;
        for image in images.iter().filter_map(Weak::upgrade) {
            if image.address == address {
                return Some(image);
            }
            total += image.size;
        }
        if total > 64 << 20 {
            return None;
        }
        let image = Rc::new(Image { address, size });
        images.push(Rc::downgrade(&image));
        Some(image)
    }
}

pub(crate) struct Realm {
    owner: Owner,
    clock: RefCell<Option<Clock>>,
    fatal: Cell<Option<&'static str>>,
    requests: Cell<usize>,
    cold: RefCell<HashSet<[u8; 32]>>,
    modules: Rc<Cell<usize>>,
    instances: Rc<Cell<usize>>,
    used: Cell<bool>,
}
impl Realm {
    pub fn new(owner: Owner) -> Rc<Self> {
        Rc::new(Self {
            owner,
            clock: Default::default(),
            fatal: Cell::new(None),
            requests: Cell::new(0),
            cold: Default::default(),
            modules: Default::default(),
            instances: Default::default(),
            used: Cell::new(false),
        })
    }
    pub fn begin(&self, cancel: Arc<AtomicBool>, deadline: Instant) {
        self.requests.set(0);
        self.cold.borrow_mut().clear();
        self.clock.replace(Some(Clock { cancel, deadline }));
    }
    pub fn can_park(&self) -> bool {
        self.instances.get() <= 1
    }
    pub fn finish(&self) -> (bool, Option<&'static str>) {
        self.clock.take();
        self.owner.broker.finish();
        (self.used.get(), self.fatal.get())
    }
    fn fail(&self, ctx: &Ctx<'_>, reason: &'static str) -> rquickjs::Error {
        self.fatal.set(Some(reason));
        Exception::throw_message(ctx, reason)
    }
    fn check(&self, ctx: &Ctx<'_>) -> Result<Clock> {
        self.used.set(true);
        if let Some(reason) = self.fatal.get() {
            return Err(self.fail(ctx, reason));
        }
        self.clock
            .borrow()
            .clone()
            .filter(Clock::live)
            .ok_or_else(|| self.fail(ctx, "WebAssembly operation expired"))
    }
    fn charge(&self, ctx: &Ctx<'_>, count: &Rc<Cell<usize>>, limit: usize) -> Result<Permit> {
        // QuickJS cannot see the native allocations held by unreachable cycles.
        if count.get() >= limit {
            ctx.run_gc();
        }
        if count.get() >= limit {
            return Err(self.fail(ctx, "WebAssembly handle limit exceeded"));
        }
        Ok(Permit::new(count))
    }
}

struct Permit(Rc<Cell<usize>>);
impl Permit {
    fn new(count: &Rc<Cell<usize>>) -> Self {
        count.set(count.get() + 1);
        Self(count.clone())
    }
}
impl Drop for Permit {
    fn drop(&mut self) {
        self.0.set(self.0.get() - 1)
    }
}

enum Signature {
    Function(Vec<ValType>, usize),
    Global(ValType),
    Memory,
}

// The native closures hold only Rust state. QuickJS traces the JS objects,
// including cycles through the public buffer and retained exports.
pub(crate) fn register<'js>(
    ctx: &Ctx<'js>,
    install: Function<'js>,
    realm: Rc<Realm>,
) -> Result<()> {
    let prepare = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, source: TypedArray<'js, u8>, handle: Option<Object<'js>>| {
            let clock = realm.check(&ctx)?;
            // SAFETY: The facade checks for shared storage. Copy the rooted view
            // on its owner thread before any more QuickJS calls.
            let bytes = unsafe { source.as_bytes() }
                .filter(|b| b.len() <= MAX_BINARY)
                .map(<[u8]>::to_vec);
            let Some(bytes) = bytes else { return Ok(false) };
            let Some(handle) = handle else {
                return Ok(realm.owner.compiler.validate(&bytes));
            };
            realm.requests.set(realm.requests.get() + 1);
            if realm.requests.get() > 16 {
                return Err(realm.fail(&ctx, "WebAssembly compilation limit exceeded"));
            }
            let permit = realm.charge(&ctx, &realm.modules, 8)?;
            let compiled =
                realm
                    .owner
                    .compiler
                    .package(bytes, clock.deadline, &clock.cancel, |digest| {
                        let mut cold = realm.cold.borrow_mut();
                        cold.insert(digest);
                        cold.len() <= 8
                    });
            if realm.cold.borrow().len() > 8 {
                return Err(realm.fail(&ctx, "WebAssembly compilation limit exceeded"));
            }
            realm.check(&ctx)?;
            let Ok(package) = compiled else {
                return Ok(false);
            };
            let image = realm
                .owner
                .pin(&package)
                .or_else(|| {
                    ctx.run_gc();
                    (realm.owner.evict)();
                    realm.owner.pin(&package)
                })
                .ok_or_else(|| realm.fail(&ctx, "WebAssembly image limit exceeded"))?;
            bind(&ctx, handle, realm.clone(), package, image, permit)?;
            Ok(true)
        },
    )?;
    install.call((prepare, MAX_BINARY))
}
fn bind<'js>(
    ctx: &Ctx<'js>,
    handle: Object<'js>,
    realm: Rc<Realm>,
    package: Package,
    image: Rc<Image>,
    permit: Permit,
) -> Result<()> {
    let mut imports = vec![];
    let mut returns = vec![];
    for import in package.module.imports() {
        let result = import.ty().unwrap_func().results().next();
        imports.push(json!({"module":import.module(),"name":import.name(),"result":result.as_ref().map(ToString::to_string)}));
        returns.push(result);
    }
    handle.set("imports", serde_json::Value::Array(imports).to_string())?;
    let returns = Rc::new(returns);
    let mut exports = vec![];
    let mut signatures = vec![];
    for (export, index) in package.module.exports().zip(package.indices) {
        let name = export.name();
        let (sig, meta) = match export.ty() {
            ExternType::Func(t) => {
                let params = t.params().map(|t| t.to_string()).collect::<Vec<_>>();
                (
                    Signature::Function(t.params().collect(), t.results().len()),
                    json!({"kind":"function","name":name,"index":index,"params":params}),
                )
            }
            ExternType::Memory(_) => (
                Signature::Memory,
                json!({"kind":"memory","name":name,"index":index}),
            ),
            ExternType::Global(t) => (
                Signature::Global(t.content().clone()),
                json!({"kind":"global","name":name,"index":index,"type":t.content().to_string(),"mutable":t.mutability()==Mutability::Var}),
            ),
            _ => return Err(realm.fail(ctx, "Invalid WebAssembly export")),
        };
        exports.push(meta);
        signatures.push(sig);
    }
    handle.set("exports", serde_json::Value::Array(exports).to_string())?;
    let signatures = Rc::new(signatures);
    handle.set(
        "instantiate",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>| {
            let _ = &permit;
            instantiate(
                ctx,
                realm.clone(),
                &package.module,
                image.clone(),
                signatures.clone(),
                returns.clone(),
            )
        })?,
    )
}
fn instantiate<'js>(
    ctx: Ctx<'js>,
    realm: Rc<Realm>,
    module: &wasmtime::Module,
    image: Rc<Image>,
    signatures: Rc<Vec<Signature>>,
    returns: Rc<Vec<Option<ValType>>>,
) -> Result<Option<Function<'js>>> {
    let clock = realm.check(&ctx)?;
    // Two stores can each grow to 16 MiB, but one table can consume
    // the entire table budget. Even a zero-length table can grow later.
    let table = module.resources_required().max_initial_table_size.is_some();
    if realm.instances.get() > 0 || (table && realm.owner.tables.get() > 0) {
        (realm.owner.evict)();
    }
    let instance = realm.charge(&ctx, &realm.instances, 4)?;
    let result = Guest::new(module, realm.owner.ledger.store(), clock);
    realm.check(&ctx)?;
    let Ok(guest) = result else {
        return Ok(None);
    };
    let table = table.then(|| Permit::new(&realm.owner.tables));
    let exports = guest.exports.clone();
    let (direct, remote) = if returns.is_empty() {
        (Some(RefCell::new(guest)), None)
    } else {
        (
            None,
            Some(broker::Remote {
                guest: RefCell::new(Some(Box::new(guest))),
                returns,
            }),
        )
    };

    Function::new(
        ctx,
        move |ctx: Ctx<'js>, state: Object<'js>, i: usize, op: String, args: Object<'js>| {
            let _ = (&instance, &table, &image);
            let clock = realm.check(&ctx)?;
            let action = match (&signatures[i], &*op) {
                (Signature::Function(params, n), "call") => {
                    let vals = params
                        .iter()
                        .enumerate()
                        .map(|(k, t)| argument(&args, k, t))
                        .collect::<Result<Vec<_>>>()?;
                    Action::Call(exports[i].clone().into_func().unwrap(), vals, *n)
                }
                (Signature::Memory, "read") => Action::Read,
                (Signature::Memory, "grow") => Action::Grow(args.get(0)?),
                (Signature::Global(_), "get") => {
                    Action::Get(exports[i].clone().into_global().unwrap())
                }
                (Signature::Global(t), "set") => Action::Set(
                    exports[i].clone().into_global().unwrap(),
                    argument(&args, 0, t)?,
                ),
                _ => return Err(realm.fail(&ctx, "Invalid WebAssembly operation")),
            };
            let outcome = if let Some(remote) = &remote {
                realm
                    .owner
                    .broker
                    .invoke(&realm, &ctx, &state, remote, action)?
            } else {
                if realm.owner.broker.active() {
                    return Err(Exception::throw_type(
                        &ctx,
                        "Cross-instance WebAssembly callback",
                    ));
                }
                let mut guest = direct
                    .as_ref()
                    .unwrap()
                    .try_borrow_mut()
                    .map_err(|_| realm.fail(&ctx, "Invalid WebAssembly call"))?;
                let old: Option<ArrayBuffer> = if matches!(action, Action::Get(_) | Action::Set(..))
                {
                    None
                } else {
                    state.get("buffer")?
                };
                if let Some(buffer) = &old {
                    let memory = guest.memory().ok_or_else(|| realm.fail(&ctx, SYNC))?;
                    copy_in(buffer, memory).ok_or_else(|| realm.fail(&ctx, SYNC))?;
                }
                let outcome = guest.invoke(clock, action);
                realm.check(&ctx)?;
                if old.is_some() || op == "read" {
                    let replace = op == "grow" && matches!(outcome, Outcome::Value(_));
                    let memory = guest.memory().ok_or_else(|| realm.fail(&ctx, SYNC))?;
                    refresh(&ctx, &state, old, memory, replace)
                        .inspect_err(|_| realm.fatal.set(Some(SYNC)))?;
                }
                outcome
            };
            match outcome {
                Outcome::Value(Some(value)) => output(&ctx, value),
                Outcome::Value(None) => Ok(Value::new_undefined(ctx)),
                Outcome::GrowthFailed => "grow".into_js(&ctx),
                Outcome::Trap => "trap".into_js(&ctx),
            }
        },
    )
    .map(Some)
}
const SYNC: &str = "WebAssembly memory synchronization failed";
fn copy_in(buffer: &ArrayBuffer<'_>, memory: &mut [u8]) -> Option<()> {
    // SAFETY: No QuickJS code can run while the owner copies this fixed buffer.
    let src = unsafe { buffer.as_bytes() }?;
    if src.len() != memory.len() {
        return None;
    }
    memory.copy_from_slice(src);
    Some(())
}
fn refresh<'js>(
    ctx: &Ctx<'js>,
    state: &Object<'js>,
    old: Option<ArrayBuffer<'js>>,
    memory: &[u8],
    replace: bool,
) -> Result<()> {
    if let Some(mut buffer) = old {
        let mut ptr = buffer
            .as_raw()
            .ok_or_else(|| Exception::throw_message(ctx, SYNC))?;
        if !replace && ptr.len() == memory.len() {
            // SAFETY: Only the private installer supplies this fixed, writable
            // buffer. QuickJS is idle and no other slice survives the copy.
            unsafe { ptr.as_mut() }.copy_from_slice(memory);
            return Ok(());
        }
        buffer.detach();
    }
    let next = ArrayBuffer::new_copy(ctx.clone(), memory)?;
    state.get::<_, Function>("install")?.call((next,))
}
fn argument(args: &Object<'_>, i: usize, t: &ValType) -> Result<Val> {
    let i = i as u32;
    Ok(match t {
        ValType::I32 => Val::I32(args.get(i)?),
        ValType::I64 => Val::I64(args.get::<_, BigInt>(i)?.to_i64()?),
        ValType::F32 => Val::F32(args.get::<_, f32>(i)?.to_bits()),
        ValType::F64 => Val::F64(args.get::<_, f64>(i)?.to_bits()),
        _ => {
            return Err(Exception::throw_type(
                args.ctx(),
                "Expected numeric argument",
            ))
        }
    })
}
fn output<'js>(ctx: &Ctx<'js>, val: Val) -> Result<Value<'js>> {
    match val {
        Val::I32(x) => x.into_js(ctx),
        Val::I64(x) => BigInt::from_i64(ctx.clone(), x)?.into_js(ctx),
        Val::F32(x) => f32::from_bits(x).into_js(ctx),
        Val::F64(x) => f64::from_bits(x).into_js(ctx),
        _ => Err(Exception::throw_type(ctx, "Expected numeric result")),
    }
}

#[cfg(test)]
mod tests;
