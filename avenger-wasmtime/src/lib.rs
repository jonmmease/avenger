//! Native core WebAssembly execution. All compilation and mutable stores
//! are local to a runtime. Every checkout removes its store from the LRU.
#![cfg(not(target_arch = "wasm32"))]
mod store;
use avenger_sql_wasm_functions::{
    abi::Lifetime,
    frame::{Frame, Output},
    Budget, Executor, Lease, Module,
};
use datafusion::common::Result;
use std::{
    collections::{HashSet, VecDeque},
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};
use store::{error, Guest};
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
    compiled: wasmtime::Module,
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
        let mut config = Config::new();
        config
            .epoch_interruption(true)
            .max_wasm_stack(512 << 10)
            .memory_reservation(256 << 20)
            .wasm_tail_call(false)
            .wasm_multi_memory(false)
            .wasm_memory64(false)
            .wasm_relaxed_simd(false)
            .wasm_extended_const(false);
        let engine = Arc::new(Engine::new(&config).map_err(error)?);
        let weak = Arc::downgrade(&engine);
        std::thread::Builder::new()
            .name("avenger-wasm-epoch".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_millis(10));
                let Some(engine) = weak.upgrade() else { break };
                engine.increment_epoch();
            })
            .map_err(error)?;
        Ok(Self {
            engine,
            idle_limit: bytes.min(32 << 20),
            cache: Mutex::default(),
            wake: Condvar::new(),
        })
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
    fn compiled(&self, m: &Module, lease: &Lease, budget: &Budget) -> Result<wasmtime::Module> {
        let digest = m.digest();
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
                .unwrap()
                .0;
        }
        drop(c);
        // Admission for compilation is separate from the active store pool.
        // Release the slot even if the compiler unwinds.
        let slot = CompileSlot {
            runtime: self,
            digest,
        };
        let result = wasmtime::Module::new(&self.engine, m.bytes()).map_err(error);

        let mut c = self.cache.lock().unwrap_or_else(|e| e.into_inner());

        let compiled = result?;
        c.compilations += 1;
        c.code.push_back(Code {
            digest,
            compiled: compiled.clone(),
            size: m.bytes().len(),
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
                .unwrap()
                .0;
        }
        lease.check(budget)?;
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
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active -= 1;
        self.0.wake.notify_all();
    }
}
impl Executor for Runtime {
    fn execute(
        &self,
        lease: &Lease,
        id: &str,
        module: &Module,
        budget: &Budget,
        build: Box<dyn FnOnce() -> Result<Frame> + '_>,
    ) -> Result<Output> {
        let key = Key {
            generation: lease.generation(),
            id: id.to_owned(),
            digest: module.digest(),
        };
        let code = self.compiled(module, lease, budget)?;
        let (_permit, idle) = self.acquire(&key, lease, budget)?;
        let frame = build()?;
        lease.check(budget)?;
        let mut guest = if let Some(mut guest) = idle {
            guest.attach(lease, budget);
            guest
        } else {
            lease.check(budget)?;
            let guest = Guest::new(&self.engine, &code, lease, budget)?;
            self.cache.lock().unwrap_or_else(|e| e.into_inner()).created += 1;
            guest
        };
        let lifetime = module.metadata().lifetime;
        let result = avenger_sql_wasm_functions::invoke(&mut guest, lease, budget, frame, lifetime);
        lease.check(budget)?;
        let result = result?;
        if lifetime == Lifetime::Reusable {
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
