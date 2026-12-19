//! The interpreter threads of a session, started lazily, up to one for each core. An engine
//! never leaves the thread that created it. Only owned bytes cross the queues.
use avenger_sql_js_functions::{Definition, Executor, Failure, Policy, BRIDGE, MAX_BYTES};
use rquickjs::{Array, Context, Function, Module, Persistent, Runtime, TypedArray};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender},
        Arc, Condvar, Mutex, MutexGuard, Weak,
    },
    time::{Duration, Instant},
};
type Reply = Result<Vec<u8>, Failure>;

/// The engines that a thread keeps, one for each of the definitions that it ran last.
const KEPT: usize = 4;

struct Job {
    def: Arc<Definition>,
    id: String,
    reader: Option<String>,
    input: Vec<u8>,
    cancel: Arc<AtomicBool>,
    deadline: Instant,
    reply: SyncSender<Reply>,
    /// The queue of the thread that runs the job. The thread holds no other sender of its
    /// queue, so it ends when its pool is dropped.
    home: SyncSender<Job>,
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

/// A thread that runs no job, with the ids of the definitions whose engines it keeps.
#[derive(Debug)]
struct Idle {
    jobs: SyncSender<Job>,
    held: Vec<String>,
}

#[derive(Debug, Default)]
struct Threads {
    /// The least recently used thread first.
    idle: Vec<Idle>,
    started: usize,
}

#[derive(Debug)]
struct Pool {
    threads: Mutex<Threads>,
    /// Notified when a thread becomes idle or ends.
    ready: Condvar,
    limit: usize,
}
impl Pool {
    fn lock(&self) -> MutexGuard<'_, Threads> {
        self.threads.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Lowers the count of the pool's threads when its thread ends.
struct Started(Weak<Pool>);
impl Drop for Started {
    fn drop(&mut self) {
        if let Some(pool) = self.0.upgrade() {
            pool.lock().started -= 1;
            pool.ready.notify_all();
        }
    }
}

/// Run the jobs of one thread's queue. After each job, the thread goes back to its pool's
/// idle threads, also when the job's caller no longer waits for it.
fn serve(jobs: mpsc::Receiver<Job>, pool: Weak<Pool>) {
    let _started = Started(pool.clone());
    let mut engines: Vec<Engine> = Vec::new();
    for job in jobs {
        let result = if job.expired() {
            Err(job.timeout())
        } else {
            let at = engines.iter().position(|e| e.id == job.id);
            let mut engine = at.map(|at| engines.remove(at));
            if engine.is_none() && engines.len() == KEPT {
                engines.remove(0);
            }
            let result = run(&job, &mut engine);
            // A call that failed discards its engine.
            if result.is_ok() {
                engines.extend(engine)
            }
            result
        };
        let Job { reply, home, .. } = job;
        let _ = reply.send(result);
        let Some(pool) = pool.upgrade() else { return };
        let held = engines.iter().map(|e| e.id.clone()).collect();
        pool.lock().idle.push(Idle { jobs: home, held });
        pool.ready.notify_all();
    }
}

#[derive(Debug)]
struct Native {
    pool: Arc<Pool>,
    timeout: Duration,
}

pub fn policy() -> Policy {
    policy_with_timeout(Duration::from_secs(5))
}
pub fn policy_with_timeout(timeout: Duration) -> Policy {
    Policy(Arc::new(Native {
        pool: Arc::new(Pool {
            threads: Mutex::default(),
            ready: Condvar::new(),
            limit: avenger_sql_js_functions::parallelism(),
        }),
        timeout: timeout.min(Duration::from_secs(5)),
    }))
}

impl Native {
    /// The queue of a thread for a call of the definition `id`: an idle thread that keeps the
    /// definition's engine, else a new thread, else the idle thread that ran a job longest
    /// ago, else the first of these after a wait. `None` when `expired` holds first.
    fn thread(
        &self,
        id: &String,
        expired: impl Fn() -> bool,
    ) -> Option<std::io::Result<SyncSender<Job>>> {
        let mut threads = self.pool.lock();
        loop {
            if expired() {
                return None;
            }
            if let Some(at) = threads.idle.iter().rposition(|t| t.held.contains(id)) {
                return Some(Ok(threads.idle.remove(at).jobs));
            }
            if threads.started < self.pool.limit {
                threads.started += 1;
                drop(threads);
                let (tx, jobs) = mpsc::sync_channel::<Job>(1);
                let pool = Arc::downgrade(&self.pool);
                let spawned = std::thread::Builder::new()
                    .name("avenger-js".into())
                    .stack_size(4 << 20)
                    .spawn(move || serve(jobs, pool));
                return Some(spawned.map(|_| tx).inspect_err(|_| {
                    self.pool.lock().started -= 1;
                    self.pool.ready.notify_all();
                }));
            }
            if !threads.idle.is_empty() {
                return Some(Ok(threads.idle.remove(0).jobs));
            }
            let slice = Duration::from_millis(20);
            threads = (self.pool.ready.wait_timeout(threads, slice))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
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
        let timeout = || def.failure("execution", "cancelled or exceeded the JavaScript deadline");
        let expired = || cancel.load(Ordering::Acquire) || Instant::now() >= deadline;
        let id = def.id();
        // The waits for an interpreter's thread, off the tasks of the plan's partitions.
        avenger_sql_js_functions::blocking(|| {
            let Some(jobs) = self.thread(&id, expired) else {
                return Err(timeout());
            };
            let jobs = jobs.map_err(|_| unavailable())?;
            let job = Job {
                def: def.clone(),
                id,
                reader,
                input,
                cancel: cancel.clone(),
                deadline,
                reply,
                home: jobs.clone(),
            };
            // The thread runs no other job, so its queue has room. It can only have ended.
            jobs.try_send(job).map_err(|_| unavailable())?;
            drop(jobs);
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() || cancel.load(Ordering::Acquire) {
                    cancel.store(true, Ordering::Release);
                    return Err(timeout());
                }
                match rx.recv_timeout(left.min(Duration::from_millis(20))) {
                    Ok(result) => return result,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => return Err(unavailable()),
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
    let id = job.id.clone();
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
