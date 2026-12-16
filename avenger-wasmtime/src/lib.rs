//! Native core WebAssembly execution. All compilation and mutable stores
//! are local to a runtime. Every checkout removes its store from the LRU.
#![cfg(not(target_arch = "wasm32"))]
mod compiler;
mod package;
mod store;
use avenger_wasm::{
    abi::Lifetime,
    frame::{Frame, Output},
    Budget, Executor, Lease, Module,
};
pub use compiler::{Compiler, Package, MAX_BINARY};
use datafusion::common::Result;
use std::{
    collections::VecDeque,
    sync::{Condvar, Mutex},
    time::Duration,
};
use store::Guest;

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
#[derive(Default)]
struct Cache {
    idle: VecDeque<Entry>,
    active: usize,
    created: usize,
}
pub struct Runtime {
    compiler: Compiler,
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
        Ok(Self {
            compiler: Compiler::new()?,
            idle_limit: bytes.min(32 << 20),
            cache: Mutex::default(),
            wake: Condvar::new(),
        })
    }
    pub fn stats(&self) -> Stats {
        let c = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        Stats {
            created: c.created,
            compilations: self.compiler.count(),
            active: c.active,
            idle: c.idle.len(),
            idle_bytes: c.idle.iter().map(|e| e.size).sum(),
        }
    }
    /// Shares compiled code without granting access to the direct guest pool.
    pub fn compiler(&self) -> Compiler {
        self.compiler.clone()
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
        let code = self.compiler.direct(module, || lease.check(budget))?;
        let (_permit, idle) = self.acquire(&key, lease, budget)?;
        let frame = build()?;
        lease.check(budget)?;
        let mut guest = if let Some(mut guest) = idle {
            guest.attach(lease, budget);
            guest
        } else {
            lease.check(budget)?;
            let guest = Guest::new(code.engine(), &code, lease, budget)?;
            self.cache.lock().unwrap_or_else(|e| e.into_inner()).created += 1;
            guest
        };
        let lifetime = module.metadata().lifetime;
        let result = avenger_wasm::invoke(&mut guest, lease, budget, frame, lifetime);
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
