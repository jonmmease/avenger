//! One lazily started owner thread per session. Only owned bytes cross the queue.
use avenger_sql_js_functions::{Definition, Executor, Failure, Policy, BRIDGE, MAX_BYTES};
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
    reader: Option<String>,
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
}

pub fn policy() -> Policy {
    policy_with_timeout(Duration::from_secs(5))
}
pub fn policy_with_timeout(timeout: Duration) -> Policy {
    Policy(Arc::new(Native {
        worker: Mutex::new(None),
        timeout: timeout.min(Duration::from_secs(5)),
    }))
}

impl Executor for Native {
    fn execute(
        &self,
        def: Arc<Definition>,
        reader: Option<String>,
        input: Vec<u8>,
        operation: &avenger_sql_js_functions::Operation,
    ) -> Reply {
        let deadline = *operation.start.get_or_init(std::time::Instant::now) + self.timeout;
        let cancel = operation.cancelled.clone();
        let (reply, rx) = mpsc::sync_channel(1);
        let unavailable = || def.failure("dispatch", "native engine unavailable");
        let sender = {
            let mut slot = self.worker.lock().map_err(|_| unavailable())?;
            if slot.is_none() {
                let (tx, jobs) = mpsc::sync_channel::<Job>(1);
                std::thread::Builder::new()
                    .name("avenger-js".into())
                    .stack_size(4 << 20)
                    .spawn(move || {
                        let mut engine = None;
                        for job in jobs {
                            let result = if job.expired() {
                                Err(job.timeout())
                            } else {
                                run(&job, &mut engine)
                            };
                            if result.is_err() {
                                engine = None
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
            reader,
            input,
            cancel: cancel.clone(),
            deadline,
            reply,
        };
        // The wait for the interpreter's thread, off the tasks of the plan's partitions.
        avenger_sql_js_functions::blocking(|| {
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
        })
    }
}

struct Engine {
    // Rust drops fields in declaration order. Release the root before its runtime.
    entry: Option<Persistent<Function<'static>>>,
    id: String,
    context: Context,
    runtime: Runtime,
}
fn run(job: &Job, slot: &mut Option<Engine>) -> Reply {
    if matches!(job.def.origin, avenger_sql_js_functions::Source::Pending(_)) {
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
    let fresh = slot.as_ref().is_none_or(|e| e.id != id);
    let source = if fresh {
        *slot = None;
        let source = avenger_sql_js_functions_analysis::entry(&job.def).map_err(|_| compile())?;
        let runtime = Runtime::new().map_err(|_| compile())?;
        runtime.set_memory_limit(128 * 1024 * 1024);
        runtime.set_max_stack_size(512 * 1024);
        let context = Context::full(&runtime).map_err(|_| compile())?;
        *slot = Some(Engine {
            entry: None,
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
    let result = engine.context.with(|ctx| -> Reply {
        if let Some(source) = source {
            crate::apis::register(&ctx).map_err(|_| compile())?;
            let bind: Function = ctx.eval(BRIDGE).map_err(|_| compile())?;
            let initial=job.reader.clone().unwrap_or_else(||job.def.descriptor());
            let reader:Function=bind.call((initial.clone(),)).map_err(|_| compile())?;

            let (module, promise) = Module::declare(ctx.clone(), "function.mjs", source)
                .and_then(|m| m.eval())
                .map_err(|_| compile())?;
            promise.finish::<()>().map_err(|_| compile())?;
            let namespace = module.namespace().map_err(|_| compile())?;
            let link: Function = ctx
                .eval("(bind,module,last,reader) => { return (input,key) => { if (key != null && key !== last) { reader=bind(key);last=key; } return reader(module,input); }; }")
                .map_err(|_| compile())?;
            let entry: Function = link.call((bind, namespace,initial,reader)).map_err(|_| compile())?;
            engine.entry = Some(Persistent::save(&ctx, entry));
        }
        let entry = engine
            .entry
            .clone()
            .ok_or_else(failed)?
            .restore(&ctx)
            .map_err(|_| failed())?;
        let data = TypedArray::<u8>::new_copy(ctx.clone(), &job.input).map_err(|_| failed())?;
        let response: Array = entry.call((data,job.reader.clone())).map_err(|_| failed())?;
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
    if job.expired() {
        Err(job.timeout())
    } else {
        result
    }
}
