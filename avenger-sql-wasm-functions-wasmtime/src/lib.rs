//! Native WebAssembly component execution. All compilation and mutable stores
//! are local to a runtime. Every checkout removes its store from the LRU.
#![cfg(not(target_arch = "wasm32"))]
mod store;
mod typed;
mod values;
use avenger_sql_wasm_functions::{
    error,
    transfer::{Output, Prepared},
    Budget, Checked, Executor, Instance, Lease,
};
use datafusion::common::Result;
use std::{
    collections::{HashSet, VecDeque},
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};
use store::Guest;
use wasmtime::{Config, Engine};

type Digest = [u8; 32];
#[derive(PartialEq, Eq, Clone)]
struct Key {
    generation: u64,
    id: String,
    digest: Digest,
}
struct Entry {
    key: Key,
    guest: Guest,
    size: usize,
}
struct Code {
    digest: Digest,
    compiled: wasmtime::component::Component,
    size: usize,
}
#[derive(Default)]
struct Cache {
    code: VecDeque<Code>,
    compiling: HashSet<Digest>,
    idle: VecDeque<Entry>,
    active: usize,
    created: usize,
    compilations: usize,
}
pub struct Runtime {
    engine: Arc<Engine>,
    memory_limit: Option<usize>,
    ticker: Mutex<Option<std::thread::Thread>>,
    active: Arc<std::sync::atomic::AtomicUsize>,
    idle_limit: usize,
    cache: Mutex<Cache>,
    wake: Condvar,
}
impl std::fmt::Debug for Runtime {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Wasmtime")
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Stats {
    pub created: usize,
    pub compilations: usize,
    pub active: usize,
    pub idle: usize,
    pub idle_bytes: usize,
}

impl Runtime {
    pub fn new() -> Result<Self> {
        Self::with_idle_limit(32 << 20)
    }
    pub fn with_idle_limit(bytes: usize) -> Result<Self> {
        Self::with_limits(bytes, Some(256 << 20))
    }
    pub fn with_limits(bytes: usize, memory_limit: Option<usize>) -> Result<Self> {
        let mut config = Config::new();
        config
            .epoch_interruption(true)
            .max_wasm_stack(512 << 10)
            .memory_reservation(256 << 20)
            .wasm_tail_call(false)
            .wasm_component_model(true)
            .wasm_gc(false)
            .wasm_exceptions(true)
            // Canonical adapters can combine multiple independent core memories.
            .wasm_multi_memory(true)
            .wasm_memory64(false)
            .wasm_relaxed_simd(false)
            .wasm_extended_const(false);
        let engine = Arc::new(Engine::new(&config).map_err(error)?);
        Ok(Self {
            engine,
            memory_limit,
            ticker: Mutex::default(),
            active: Default::default(),
            idle_limit: bytes.min(32 << 20),
            cache: Mutex::default(),
            wake: Condvar::new(),
        })
    }
    fn tick(&self) -> Result<()> {
        use std::sync::atomic::Ordering;
        let mut ticker = self.ticker.lock().unwrap_or_else(|e| e.into_inner());
        if ticker.is_none() {
            let weak = Arc::downgrade(&self.engine);
            let active = self.active.clone();
            let handle = std::thread::Builder::new()
                .name("avenger-component-epoch".into())
                .spawn(move || loop {
                    if weak.strong_count() == 0 {
                        break;
                    }
                    if active.load(Ordering::Acquire) == 0 {
                        std::thread::park();
                        continue;
                    }
                    std::thread::sleep(Duration::from_millis(10));
                    let Some(engine) = weak.upgrade() else { break };
                    engine.increment_epoch();
                })
                .map_err(error)?;
            *ticker = Some(handle.thread().clone());
        }
        self.active.fetch_add(1, Ordering::Release);
        ticker.as_ref().unwrap().unpark();
        Ok(())
    }
    pub fn stats(&self) -> Stats {
        let c = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        Stats {
            created: c.created,
            compilations: c.compilations,
            active: c.active,
            idle: c.idle.len(),
            idle_bytes: c.idle.iter().map(|e| e.size).sum(),
        }
    }
    fn compiled(
        &self,
        m: &Checked,
        lease: &Lease,
        budget: &Budget,
    ) -> Result<wasmtime::component::Component> {
        let digest = m.interface().digest;
        let mut c = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            lease.check(budget)?;
            if let Some(i) = c.code.iter().position(|item| item.digest == digest) {
                let hit = c.code.remove(i).unwrap();
                let result = hit.compiled.clone();
                c.code.push_back(hit);
                return Ok(result);
            }
            if c.compiling.len() < 2 && c.compiling.insert(digest) {
                break;
            }
            c = self
                .wake
                .wait_timeout(c, Duration::from_millis(10))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        drop(c);
        // Admission for compilation is separate from the active store pool.
        // Release the slot even if the compiler unwinds.
        let slot = CompileSlot {
            runtime: self,
            digest,
        };
        let result = wasmtime::component::Component::new(&self.engine, m.bytes()).map_err(error);

        let mut c = self.cache.lock().unwrap_or_else(|e| e.into_inner());

        let compiled = result?;
        c.compilations += 1;
        let image = compiled.image_range();
        let size = image
            .end
            .addr()
            .saturating_sub(image.start.addr())
            .saturating_add(m.bytes().len())
            .saturating_add(std::mem::size_of::<Code>());
        if size > 64 << 20 {
            drop(c);
            drop(slot);
            lease.check(budget)?;
            return Ok(compiled);
        }
        c.code.push_back(Code {
            digest,
            compiled: compiled.clone(),
            size,
        });
        let mut old = vec![];
        while c.code.len() > 16 || c.code.iter().map(|e| e.size).sum::<usize>() > 64 << 20 {
            old.push(c.code.pop_front().unwrap());
        }
        drop(c);
        drop(slot);
        lease.check(budget)?;
        Ok(compiled)
    }
    fn acquire(
        &self,
        key: &Key,
        lease: &Lease,
        budget: &Budget,
    ) -> Result<(Permit<'_>, Option<Guest>)> {
        let mut c = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        while c.active >= 4 {
            lease.check(budget)?;
            c = self
                .wake
                .wait_timeout(c, Duration::from_millis(10))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        lease.check(budget)?;
        self.tick()?;
        c.active += 1;
        let guest = c
            .idle
            .iter()
            .position(|entry| &entry.key == key)
            .map(|i| c.idle.remove(i).unwrap().guest);
        Ok((Permit(self), guest))
    }
    fn retain(&self, key: Key, mut guest: Guest, lease: &Lease, budget: &Budget) -> Result<()> {
        let size = guest.detach();
        let mut evicted = vec![];
        let mut c = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        lease.check(budget)?;
        if self.idle_limit > 0
            && size <= self.idle_limit.min(8 << 20)
            && !c.idle.iter().any(|entry| entry.key == key)
        {
            c.idle.push_back(Entry { key, guest, size });
            while c.idle.len() > 8
                || c.idle.iter().map(|entry| entry.size).sum::<usize>() > self.idle_limit
            {
                evicted.push(c.idle.pop_front().unwrap());
            }
        }
        drop(c);
        Ok(())
    }
}
struct CompileSlot<'a> {
    runtime: &'a Runtime,
    digest: Digest,
}
impl Drop for CompileSlot<'_> {
    fn drop(&mut self) {
        self.runtime
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .compiling
            .remove(&self.digest);
        self.runtime.wake.notify_all();
    }
}
struct Permit<'a>(&'a Runtime);
impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.0
            .active
            .fetch_sub(1, std::sync::atomic::Ordering::Release);
        self.0
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active -= 1;
        self.0.wake.notify_all();
    }
}
impl Executor for Runtime {
    fn execute(&self, lease: &Lease, budget: &Budget, call: &Prepared<'_>) -> Result<Output> {
        let d = call.plan.definition();
        let module = d.checked()?;
        let id = call.plan.id();
        let key = Key {
            generation: lease.generation(),
            id: id.to_owned(),
            digest: module.interface().digest,
        };
        let code = self.compiled(module, lease, budget)?;
        let (_permit, idle) = self.acquire(&key, lease, budget)?;

        lease.check(budget)?;
        let mut guest = if let Some(mut guest) = idle {
            guest.attach(lease, budget);
            guest
        } else {
            lease.check(budget)?;
            let guest = Guest::new(&self.engine, &code, lease, budget, self.memory_limit)?;
            self.cache.lock().unwrap_or_else(|e| e.into_inner()).created += 1;
            guest
        };
        let result = guest.invoke(call, lease, budget)?;
        lease.check(budget)?;
        if d.instance == Instance::Reuse {
            self.retain(key, guest, lease, budget)?
        }
        Ok(result)
    }
    fn revoke(&self, generation: u64) {
        let mut c = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let (evicted, live): (Vec<_>, _) = c
            .idle
            .drain(..)
            .partition(|e| e.key.generation == generation);
        c.idle = live.into();
        drop(c);
        drop(evicted);
        self.wake.notify_all();
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        // Wake the parked ticker even when the last guest was dropped at idle.
        self.active.store(1, std::sync::atomic::Ordering::Release);
        if let Some(thread) = self
            .ticker
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            thread.unpark()
        }
    }
}
