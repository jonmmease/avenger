use super::*;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use transfer::{Output, Prepared};

#[derive(Clone, Debug, Default)]
pub struct Budget {
    pub state_bytes: Arc<std::sync::atomic::AtomicUsize>,
    pub cancelled: Arc<AtomicBool>,
    #[cfg(not(target_arch = "wasm32"))]
    pub start: Arc<std::sync::OnceLock<std::time::Instant>>,
}
#[derive(Clone, Debug)]
pub struct Policy(pub Arc<dyn Executor>);
pub trait Executor: std::fmt::Debug + Send + Sync {
    fn execute(&self, lease: &Lease, budget: &Budget, call: &Prepared<'_>) -> Result<Output>;
    fn revoke(&self, generation: u64);
}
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
    pub(crate) fn matches(&self, policy: &Policy) -> bool {
        !self.closed.load(Ordering::Acquire) && Arc::ptr_eq(&self.executor, &policy.0)
    }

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
    pub fn execute(&self, budget: &Budget, call: &Prepared<'_>) -> Result<Output> {
        self.check(budget)?;
        let output = self.executor.execute(self, budget, call)?;
        self.check(budget)?;
        Ok(output)
    }
}
