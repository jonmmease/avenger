use crate::{store::error, Digest};
use datafusion::common::Result;
use sha2::{Digest as _, Sha256};
use std::{
    collections::{HashSet, VecDeque},
    sync::atomic::{AtomicBool, Ordering},
    sync::{mpsc, Arc, Condvar, Mutex},
    time::{Duration, Instant},
};
use wasmtime::{Config, Engine, Module};

/// Maximum decoded size of a JavaScript dependency, in bytes.
pub const MAX_BINARY: usize = 2 << 20;

/// Code and export indices for a validated JavaScript dependency.
pub struct Package {
    /// Compiled on the runtime's epoch clock.
    pub module: Module,
    /// Original indices, in export order, preserve aliases within each index space.
    pub indices: Vec<u32>,
}

struct Code {
    digest: Digest,
    module: Module,
    bytes: usize,
    mapped: usize,
}

#[derive(Default)]
struct Cache {
    code: VecDeque<Code>,
    compiling: HashSet<Digest>,
    count: usize,
}
struct Shared {
    engine: Engine,
    cache: Mutex<Cache>,
    wake: Condvar,
}
/// A per-engine cache shared by direct guests and JavaScript dependencies.
#[derive(Clone)]
pub struct Compiler(Arc<Shared>);

impl std::fmt::Debug for Compiler {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Compiler")
    }
}

enum Admission {
    Hit(Module),
    Miss(Slot),
}
struct Slot {
    shared: Arc<Shared>,
    digest: Digest,
}
impl Drop for Slot {
    fn drop(&mut self) {
        let shared = &self.shared;
        shared
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .compiling
            .remove(&self.digest);
        shared.wake.notify_all();
    }
}
const POLL: Duration = Duration::from_millis(10);

impl Compiler {
    pub(super) fn new() -> Result<Self> {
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
        let engine = Engine::new(&config).map_err(error)?;
        let weak = engine.weak();
        std::thread::Builder::new()
            .name("avenger-wasm-epoch".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_millis(10));
                let Some(engine) = weak.upgrade() else { break };
                engine.increment_epoch();
            })
            .map_err(error)?;

        Ok(Self(Arc::new(Shared {
            engine,
            cache: Mutex::default(),
            wake: Condvar::new(),
        })))
    }
    pub(super) fn count(&self) -> usize {
        self.0.cache.lock().unwrap_or_else(|e| e.into_inner()).count
    }
    fn admit(&self, digest: Digest, check: &impl Fn() -> Result<()>) -> Result<Admission> {
        let mut cache = self.0.cache.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            check()?;
            if let Some(i) = cache.code.iter().position(|c| c.digest == digest) {
                let code = cache.code.remove(i).unwrap();
                let module = code.module.clone();
                cache.code.push_back(code);
                return Ok(Admission::Hit(module));
            }
            if cache.compiling.len() < 2 && cache.compiling.insert(digest) {
                return Ok(Admission::Miss(Slot {
                    shared: self.0.clone(),
                    digest,
                }));
            }
            cache = self
                .0
                .wake
                .wait_timeout(cache, POLL)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
    fn publish(
        &self,
        slot: Slot,
        module: Module,
        bytes: usize,
        check: impl Fn() -> Result<()>,
    ) -> Result<Module> {
        let range = module.image_range();
        let mapped = range.end as usize - range.start as usize;
        let mut old = vec![];
        let mut c = self.0.cache.lock().unwrap_or_else(|e| e.into_inner());
        check()?;
        c.count += 1;
        if bytes > 64 << 20 || mapped > 128 << 20 {
            return Ok(module);
        }
        c.code.push_back(Code {
            digest: slot.digest,
            module: module.clone(),
            bytes,
            mapped,
        });
        while c.code.len() > 16
            || c.code.iter().map(|x| x.bytes).sum::<usize>() > 64 << 20
            || c.code.iter().map(|x| x.mapped).sum::<usize>() > 128 << 20
        {
            old.push(c.code.pop_front().unwrap());
        }
        drop(c);
        Ok(module)
    }
    pub(super) fn direct(
        &self,
        m: &avenger_wasm::Module,
        check: impl Fn() -> Result<()>,
    ) -> Result<Module> {
        match self.admit(m.digest(), &check)? {
            Admission::Hit(m) => Ok(m),
            Admission::Miss(slot) => {
                check()?;
                let module = Module::from_binary(&self.0.engine, m.bytes()).map_err(error)?;
                self.publish(slot, module, m.bytes().len(), check)
            }
        }
    }
    fn inspect(&self, bytes: &[u8]) -> Result<Vec<u32>> {
        let indices = crate::package::inspect(bytes)
            .ok_or_else(|| error("unsupported WebAssembly dependency"))?;
        Module::validate(&self.0.engine, bytes).map_err(error)?;
        Ok(indices)
    }
    /// Tests the package interface without compiling or instantiating the bytes.
    pub fn validate(&self, bytes: &[u8]) -> bool {
        self.inspect(bytes).is_ok()
    }

    /// Validates before lookup. The caller supplies the current operation check and
    /// charges a cold digest only when this request owns a compilation slot.
    pub fn package(
        &self,
        bytes: Vec<u8>,
        deadline: Instant,
        cancel: &AtomicBool,
        cold: impl FnOnce([u8; 32]) -> bool,
    ) -> Result<Package> {
        let check = || {
            if Instant::now() < deadline && !cancel.load(Ordering::Acquire) {
                Ok(())
            } else {
                Err(error("operation expired"))
            }
        };
        check()?;
        let indices = self.inspect(&bytes)?;
        let digest = Sha256::digest(&bytes).into();
        let module = match self.admit(digest, &check)? {
            Admission::Hit(m) => m,
            Admission::Miss(slot) => {
                check()?;
                if !cold(digest) {
                    return Err(error("compilation limit exceeded"));
                }
                let len = bytes.len();
                check()?;
                self.background(slot, len, check, move |engine| {
                    Module::from_binary(engine, &bytes).map_err(error)
                })?
            }
        };
        Ok(Package { module, indices })
    }

    // Cranelift cannot be interrupted. The worker retains the slot even if the
    // requesting thread abandons the result. Only a live requester can publish.
    fn background(
        &self,
        slot: Slot,
        len: usize,
        check: impl Fn() -> Result<()>,
        compile: impl FnOnce(&Engine) -> Result<Module> + Send + 'static,
    ) -> Result<Module> {
        let (tx, rx) = mpsc::sync_channel(1);
        let engine = self.0.engine.clone();
        std::thread::Builder::new()
            .name("avenger-wasm-compile".into())
            .stack_size(4 << 20)
            .spawn(move || {
                let result = compile(&engine);
                let _ = tx.send((slot, result));
            })
            .map_err(error)?;
        loop {
            check()?;
            match rx.recv_timeout(POLL) {
                Ok((slot, module)) => return self.publish(slot, module?, len, check),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => return Err(error("compilation stopped")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const EMPTY: &[u8] = b"\0asm\x01\0\0\0";
    #[test]
    fn single_flight() {
        let c = Compiler::new().unwrap();
        let gate = std::sync::Barrier::new(4);
        std::thread::scope(|s| {
            for _ in 0..4 {
                s.spawn(|| {
                    gate.wait();
                    c.package(
                        EMPTY.to_vec(),
                        Instant::now() + Duration::from_secs(5),
                        &AtomicBool::new(false),
                        |_| true,
                    )
                    .unwrap();
                });
            }
        });
        assert_eq!(c.count(), 1);
    }
    #[test]
    fn abandonment_retains_slot_but_discards_code() {
        let c = Compiler::new().unwrap();
        let digest = Sha256::digest(EMPTY).into();
        let deadline = Instant::now() + Duration::from_secs(5);
        let cancel = AtomicBool::new(false);
        let Admission::Miss(slot) = c.admit(digest, &|| Ok(())).unwrap() else {
            panic!()
        };
        let (send, wait) = mpsc::channel();
        assert!(c
            .background(
                slot,
                8,
                || Err(error("timeout")),
                move |engine| {
                    wait.recv().unwrap();
                    Module::from_binary(engine, EMPTY).map_err(error)
                }
            )
            .is_err());
        assert_eq!(c.0.cache.lock().unwrap().compiling.len(), 1);
        assert!(c
            .package(EMPTY.to_vec(), deadline, &AtomicBool::new(true), |_| true)
            .is_err());
        let other = b"\0asm\x01\0\0\0\0\x01\0";
        c.package(other.to_vec(), deadline, &cancel, |_| true)
            .unwrap();
        send.send(()).unwrap();
        c.package(EMPTY.to_vec(), deadline, &cancel, |_| true)
            .unwrap();
        c.package(EMPTY.to_vec(), deadline, &cancel, |_| false)
            .unwrap();
        assert_eq!(c.count(), 2);
    }
}
