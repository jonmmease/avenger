//! One lazily started owner thread per session. Only owned bytes cross the queue.
use avenger_js::{Definition, Executor, Failure, Policy, BRIDGE, MAX_BYTES};
use rquickjs::{Array, Context, Function, Module, Persistent, Runtime, TypedArray};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender, TrySendError},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
type Reply = Result<Vec<u8>, Failure>;

struct Job {
    def: Arc<Definition>,
    input: Vec<u8>,
    cancel: Arc<AtomicBool>,
    deadline: Instant,
    reply: SyncSender<Reply>,
}
impl Job {
    fn expired(&self) -> bool {
        self.cancel.load(Ordering::Acquire) || Instant::now() >= self.deadline
    }
    fn timeout(&self) -> Failure {
        self.def
            .failure("execution", "cancelled or exceeded the JavaScript deadline")
    }
}

#[derive(Debug)]
struct Native {
    worker: Mutex<Option<Arc<SyncSender<Job>>>>,
    timeout: Duration,
    #[cfg(feature = "wasm")]
    compiler: Option<avenger_wasmtime::Compiler>,
}

pub fn policy() -> Policy {
    policy_with_timeout(Duration::from_secs(5))
}
pub fn policy_with_timeout(timeout: Duration) -> Policy {
    native(
        timeout,
        #[cfg(feature = "wasm")]
        None,
    )
}
/// Authorizes embedded WebAssembly in every trusted JS module of this policy.
/// The caller supplies the compiler from the direct Wasmtime runtime.
#[cfg(feature = "wasm")]
pub fn policy_with_wasm(compiler: avenger_wasmtime::Compiler) -> Policy {
    native(Duration::from_secs(5), Some(compiler))
}
fn native(
    timeout: Duration,
    #[cfg(feature = "wasm")] compiler: Option<avenger_wasmtime::Compiler>,
) -> Policy {
    Policy(Arc::new(Native {
        #[cfg(feature = "wasm")]
        compiler,
        worker: Mutex::new(None),
        timeout: timeout.min(Duration::from_secs(5)),
    }))
}

impl Executor for Native {
    fn execute(
        &self,
        def: Arc<Definition>,
        input: Vec<u8>,
        operation: &avenger_js::Operation,
    ) -> Reply {
        let deadline = *operation.start.get_or_init(std::time::Instant::now) + self.timeout;
        let cancel = operation.cancelled.clone();
        let (reply, rx) = mpsc::sync_channel(1);
        let unavailable = || def.failure("dispatch", "native engine unavailable");
        let sender = {
            let mut slot = self.worker.lock().map_err(|_| unavailable())?;
            if slot.is_none() {
                let (tx, jobs) = mpsc::sync_channel::<Job>(1);
                #[cfg(feature = "wasm")]
                let compiler = self.compiler.clone();
                std::thread::Builder::new()
                    .name("avenger-js".into())
                    .stack_size(4 << 20)
                    .spawn(move || {
                        let mut cache = Cache::default();
                        #[cfg(feature = "wasm")]
                        let owner = compiler.map(|compiler| {
                            let idle = std::rc::Rc::downgrade(&cache.idle);
                            crate::wasm::Owner::new(compiler).on_pressure(move || {
                                if let Some(idle) = idle.upgrade() {
                                    idle.take();
                                }
                            })
                        });
                        for job in jobs {
                            let result = if job.expired() {
                                Err(job.timeout())
                            } else {
                                run(
                                    &job,
                                    &mut cache,
                                    #[cfg(feature = "wasm")]
                                    owner.as_ref(),
                                )
                            };
                            if result.is_err() {
                                cache.active = None
                            }
                            let _ = job.reply.send(result);
                        }
                    })
                    .map_err(|_| unavailable())?;
                *slot = Some(Arc::new(tx));
            }
            slot.as_ref().unwrap().clone()
        };
        let disconnected = || {
            if let Ok(mut slot) = self.worker.lock() {
                if slot.as_ref().is_some_and(|s| Arc::ptr_eq(s, &sender)) {
                    *slot = None;
                }
            }
            unavailable()
        };
        let mut job = Job {
            def: def.clone(),
            input,
            cancel: cancel.clone(),
            deadline,
            reply,
        };
        loop {
            if job.expired() {
                return Err(job.timeout());
            }
            match sender.try_send(job) {
                Ok(()) => break,
                Err(TrySendError::Disconnected(_)) => return Err(disconnected()),
                Err(TrySendError::Full(pending)) => {
                    job = pending;
                    std::thread::sleep(Duration::from_millis(1))
                }
            }
        }
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || cancel.load(Ordering::Acquire) {
                cancel.store(true, Ordering::Release);
                return Err(
                    def.failure("execution", "cancelled or exceeded the JavaScript deadline")
                );
            }
            match rx.recv_timeout(left.min(Duration::from_millis(20))) {
                Ok(result) => return result,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(disconnected()),
            }
        }
    }
}

const HEAP: usize = 128 << 20;
#[derive(Default)]
struct Cache {
    active: Option<Engine>,
    #[cfg(feature = "wasm")]
    idle: std::rc::Rc<std::cell::RefCell<Option<Engine>>>,
}

#[cfg(feature = "wasm")]
impl Cache {
    // Reuse the previous definition only when both runtimes fit the same
    // heap budget. Each retained store also needs room for future growth.
    fn select(&mut self, id: &str) -> usize {
        if let Some(engine) = self.active.as_ref().filter(|engine| engine.id == id) {
            if self.idle.borrow().is_none() {
                engine.runtime.set_memory_limit(HEAP);
            }
            // Only a newly created runtime needs the returned initial limit.
            return HEAP;
        }
        let prior = self.idle.take().filter(|engine| engine.id == id);
        let mut limit = HEAP;
        if let Some(previous) = self.active.take() {
            previous.runtime.run_gc();
            // Limit the cost of reuse to one eighth of the heap. The other
            // runtime is either new or was itself parked under this bound.
            let used = previous.runtime.memory_usage().malloc_size;
            if (0..=(HEAP / 8) as i64).contains(&used)
                && previous.realm.as_ref().is_none_or(|realm| realm.can_park())
            {
                limit -= used as usize;
                self.idle.replace(Some(previous));
            }
        }
        self.active = prior;
        if let Some(engine) = &self.active {
            engine.runtime.set_memory_limit(limit);
        }
        limit
    }
}
struct Engine {
    // Rust drops fields in declaration order. Release the root before its runtime.
    entry: Option<Persistent<Function<'static>>>,
    #[cfg(feature = "wasm")]
    realm: Option<std::rc::Rc<crate::wasm::Realm>>,
    id: String,
    context: Context,
    runtime: Runtime,
}
fn run(
    job: &Job,
    cache: &mut Cache,
    #[cfg(feature = "wasm")] owner: Option<&crate::wasm::Owner>,
) -> Reply {
    if matches!(job.def.origin, avenger_js::Source::Pending(_)) {
        return Err(job.def.failure("preparation", "unresolved npm libraries"));
    }
    let id = job.def.id();
    let compile = || {
        job.def
            .failure("compilation", "could not compile the JavaScript module")
    };
    let failed = || {
        job.def
            .failure("execution", "engine exception or resource limit exceeded")
    };
    #[cfg(feature = "wasm")]
    let limit = if owner.is_some() {
        cache.select(&id)
    } else {
        HEAP
    };
    #[cfg(not(feature = "wasm"))]
    let limit = HEAP;
    let slot = &mut cache.active;
    let source = if slot.as_ref().is_none_or(|e| e.id != id) {
        let source = avenger_js_analysis::entry(&job.def).map_err(|_| compile())?;
        *slot = None;
        let runtime = Runtime::new().map_err(|_| compile())?;
        runtime.set_memory_limit(limit);
        runtime.set_max_stack_size(512 * 1024);
        let context = Context::full(&runtime).map_err(|_| compile())?;
        *slot = Some(Engine {
            entry: None,
            #[cfg(feature = "wasm")]
            realm: owner.cloned().map(crate::wasm::Realm::new),
            id,
            context,
            runtime,
        });
        Some(source)
    } else {
        None
    };
    let engine = slot.as_mut().unwrap();
    let deadline = job.deadline;
    let cancel = job.cancel.clone();
    engine.runtime.set_interrupt_handler(Some(Box::new(move || {
        cancel.load(Ordering::Acquire) || Instant::now() >= deadline
    })));
    #[cfg(feature = "wasm")]
    if let Some(realm) = &engine.realm {
        realm.begin(job.cancel.clone(), deadline)
    }
    let result = engine.context.with(|ctx| -> Reply {
        if let Some(source) = source {
            crate::apis::register(
                &ctx,
                #[cfg(feature = "wasm")]
                engine.realm.clone(),
            )
            .map_err(|_| compile())?;
            let bind: Function = ctx.eval(BRIDGE).map_err(|_| compile())?;
            let bridge: Function = bind.call((job.def.descriptor(),)).map_err(|_| compile())?;
            let init = || {
                job.def.failure(
                    "initialization",
                    "module evaluation failed or did not settle",
                )
            };
            let module =
                Module::declare(ctx.clone(), "function.mjs", source).map_err(|_| compile())?;
            let (module, promise) = module.eval().map_err(|_| init())?;
            promise.finish::<()>().map_err(|_| init())?;
            let namespace = module.namespace().map_err(|_| compile())?;
            let link: Function = ctx
                .eval("(f,m) => input => f(m,input)")
                .map_err(|_| compile())?;
            let entry: Function = link.call((bridge, namespace)).map_err(|_| compile())?;
            engine.entry = Some(Persistent::save(&ctx, entry));
        }
        let entry = engine
            .entry
            .clone()
            .ok_or_else(failed)?
            .restore(&ctx)
            .map_err(|_| failed())?;
        let data = TypedArray::<u8>::new_copy(ctx.clone(), &job.input).map_err(|_| failed())?;
        let response: Array = entry.call((data,)).map_err(|_| failed())?;
        let status: i32 = response.get(0).map_err(|_| failed())?;
        if status != 0 {
            if response.len() != 3 || !(1..=3).contains(&status) {
                return Err(failed());
            }
            let path: String = response.get(2).map_err(|_| failed())?;
            return Err(job.def.reply_error(
                status,
                response.get::<Option<usize>>(1).map_err(|_| failed())?,
                &path,
            ));
        }
        if response.len() != 2 {
            return Err(failed());
        }
        let output: TypedArray<u8> = response.get(1).map_err(|_| failed())?;
        // SAFETY: the engine is confined to this thread, the array is rooted, and
        // no JavaScript can run between borrowing the slice and copying its bytes.
        let bytes = unsafe { output.as_bytes() }.ok_or_else(failed)?;
        if bytes.len() > MAX_BYTES {
            return Err(failed());
        }
        Ok(bytes.to_vec())
    });
    engine.runtime.set_interrupt_handler(None);
    #[cfg(feature = "wasm")]
    if let Some(realm) = &engine.realm {
        let (used, fatal) = realm.finish();
        if let Some(reason) = fatal {
            return Err(job.def.failure(
                if engine.entry.is_none() {
                    "initialization"
                } else {
                    "execution"
                },
                reason,
            ));
        }
        if used && engine.runtime.is_job_pending() {
            *slot = None;
        }
    }
    if job.expired() {
        Err(job.timeout())
    } else {
        result
    }
}

#[cfg(all(test, feature = "wasm"))]
mod tests {
    use super::*;
    fn test_engine(id: &str) -> Engine {
        let runtime = Runtime::new().unwrap();
        let context = Context::full(&runtime).unwrap();
        Engine {
            id: id.into(),
            entry: None,
            realm: None,
            context,
            runtime,
        }
    }
    #[test]
    fn alternate_retain_and_evict() {
        let mut cache = Cache {
            active: Some(test_engine("a")),
            ..Cache::default()
        };
        cache
            .active
            .as_ref()
            .unwrap()
            .context
            .with(|ctx| ctx.eval::<(), _>("globalThis.marker=42").unwrap());
        let heap = cache.select("b");
        assert!((112 << 20..HEAP).contains(&heap));
        cache.active = Some(test_engine("b"));
        cache.select("a");
        assert_eq!(
            cache
                .active
                .as_ref()
                .unwrap()
                .context
                .with(|ctx| ctx.eval::<i32, _>("marker").unwrap()),
            42
        );
        cache.select("c");
        cache.active = Some(test_engine("c"));
        cache.select("b");
        assert!(cache.active.is_none());
        assert_eq!(cache.idle.borrow().as_ref().unwrap().id, "c");
        cache.select("c");
        cache.active.as_ref().unwrap().context.with(|ctx| {
            ctx.eval::<(), _>("globalThis.large = new ArrayBuffer(17 << 20)")
                .unwrap();
        });
        assert_eq!(cache.select("a"), HEAP);
        assert!(cache.idle.borrow().is_none());
    }
}
