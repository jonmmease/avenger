//! A registration belongs to a live graph or a standalone query. Leases
//! can outlive the owner, but cannot resurrect a closed generation.
use super::*;
pub use avenger_sql_external_functions::Budget;
use frame::{Frame, Output, Request};
use std::fmt::Debug;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
#[derive(Clone, Debug)]
pub struct Owner(Arc<Registration>);
#[derive(Debug)]
struct Registration {
    lease: Lease,
}
#[derive(Clone, Debug)]
pub struct Lease {
    executor: Arc<dyn Executor>,
    generation: u64,
    closed: Arc<AtomicBool>,
}
impl Owner {
    pub fn new(executor: Arc<dyn Executor>) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let generation = NEXT.fetch_add(1, Ordering::Relaxed);
        Self(Arc::new(Registration {
            lease: Lease {
                executor,
                generation,
                closed: Default::default(),
            },
        }))
    }
    pub fn lease(&self) -> Lease {
        self.0.lease.clone()
    }
    pub fn close(&self) {
        self.0.close()
    }
}
impl Registration {
    fn close(&self) {
        if !self.lease.closed.swap(true, Ordering::AcqRel) {
            self.lease.executor.revoke(self.lease.generation)
        }
    }
}
impl Drop for Registration {
    fn drop(&mut self) {
        self.close()
    }
}
impl Lease {
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn check(&self, budget: &Budget) -> Result<()> {
        if self.closed.load(Ordering::Acquire) {
            return exec_err!("Wasm registration expired");
        }
        if budget.cancelled.load(Ordering::Acquire) {
            return exec_err!("Wasm operation cancelled");
        }
        #[cfg(not(target_arch = "wasm32"))]
        if budget.start.get_or_init(std::time::Instant::now).elapsed()
            >= std::time::Duration::from_secs(30)
        {
            return exec_err!("Wasm deadline exceeded");
        }
        Ok(())
    }
    pub fn call(
        &self,
        id: &str,
        module: &Module,
        entry_point: &str,
        budget: &Budget,
        request: Request<'_>,
    ) -> Result<Output> {
        self.check(budget)?;
        self.execute(id, module, budget, || {
            Frame::build(module.entry(entry_point)?, request)
        })
    }
    pub(crate) fn execute(
        &self,
        id: &str,
        module: &Module,
        budget: &Budget,
        build: impl FnOnce() -> Result<Frame>,
    ) -> Result<Output> {
        self.check(budget)?;
        self.executor
            .execute(self, id, module, budget, Box::new(build))
    }
}
pub trait Executor: Send + Sync + Debug {
    fn execute(
        &self,
        lease: &Lease,
        id: &str,
        module: &Module,
        budget: &Budget,
        build: Box<dyn FnOnce() -> Result<Frame> + '_>,
    ) -> Result<Output>;
    fn revoke(&self, generation: u64);
}
pub trait Instance {
    fn alloc(&mut self, size: u32) -> Result<u32>;
    fn write(&mut self, address: u32, bytes: &[u8]) -> Result<()>;
    fn call(&mut self, address: u32) -> Result<u32>;
    fn decode(&self, frame: &Frame, reply: u32) -> Result<Output>;
    fn release(&mut self) -> Result<()>;
}

/// On any error the caller drops the instance without further guest calls.
pub fn invoke(
    instance: &mut impl Instance,
    lease: &Lease,
    budget: &Budget,
    mut frame: Frame,
    lifetime: abi::Lifetime,
) -> Result<Output> {
    lease.check(budget)?;
    let p = instance.alloc(frame.size())?;
    instance.write(p, frame.relocate(p)?)?;
    lease.check(budget)?;
    let reply = instance.call(p)?;
    lease.check(budget)?;
    let result = instance.decode(&frame, reply)?;
    lease.check(budget)?;
    if lifetime == abi::Lifetime::Reusable {
        instance.release()?;
        lease.check(budget)?;
    }
    Ok(result)
}
