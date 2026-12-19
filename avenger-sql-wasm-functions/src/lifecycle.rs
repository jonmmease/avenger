use super::*;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use transfer::{Output, Prepared};

#[cfg(not(target_arch = "wasm32"))]
pub use avenger_sql_external_functions::parallelism;
pub use avenger_sql_external_functions::Budget;
#[derive(Clone, Debug)]
pub struct Policy(pub Arc<dyn Executor>);
pub trait Executor: std::fmt::Debug + Send + Sync {
    fn execute(&self, lease: &Lease, budget: &Budget, call: &Prepared<'_>) -> Result<Output>;
    fn revoke(&self, generation: u64);
    /// Wake the calls that wait or run, so each checks its lease and its budget again. A host
    /// whose calls never wait has nothing to wake.
    fn wake(&self) {}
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
    /// Wake the calls of the executor, after a change that a call's check reports.
    pub fn wake(&self) {
        self.executor.wake()
    }
    /// The time until the deadline of `budget`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn remaining(&self, budget: &Budget) -> std::time::Duration {
        let elapsed = budget.start.get_or_init(std::time::Instant::now).elapsed();
        std::time::Duration::from_secs(30).saturating_sub(elapsed)
    }
    pub fn execute(&self, budget: &Budget, call: &Prepared<'_>) -> Result<Output> {
        self.check(budget)?;
        let output =
            avenger_sql_external_functions::blocking(|| self.executor.execute(self, budget, call))?;
        self.check(budget)?;
        Ok(output)
    }
}
