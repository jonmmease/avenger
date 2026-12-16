use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use wasmtime::{ResourceLimiter, Result};

#[derive(Clone, Default)]
pub(super) struct Ledger {
    memory: Arc<AtomicUsize>,
    table: Arc<AtomicUsize>,
}
struct Charge {
    total: Arc<AtomicUsize>,
    limit: usize,
    held: usize,
    last: usize,
}
impl Charge {
    fn new(total: Arc<AtomicUsize>, limit: usize) -> Self {
        Self {
            total,
            limit,
            held: 0,
            last: 0,
        }
    }
    fn grow(&mut self, current: usize, desired: usize, maximum: Option<usize>) -> bool {
        self.last = 0;
        if desired > maximum.unwrap_or(usize::MAX) || current != self.held || desired < current {
            return false;
        }
        let delta = desired - current;
        if self
            .total
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
                n.checked_add(delta).filter(|&n| n <= self.limit)
            })
            .is_err()
        {
            return false;
        }
        self.held = desired;
        self.last = delta;
        true
    }
    fn refund(&mut self) {
        self.held -= self.last;
        self.total.fetch_sub(self.last, Ordering::Relaxed);
        self.last = 0;
    }
}
impl Drop for Charge {
    fn drop(&mut self) {
        self.total.fetch_sub(self.held, Ordering::Relaxed);
    }
}

pub(super) struct Limits {
    memory: Charge,
    table: Charge,
}
impl Ledger {
    pub(super) fn store(&self) -> Limits {
        Limits {
            memory: Charge::new(self.memory.clone(), 32 << 20),
            table: Charge::new(self.table.clone(), 65536),
        }
    }
}
impl ResourceLimiter for Limits {
    fn memory_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> Result<bool> {
        Ok(self.memory.grow(
            current,
            desired,
            Some(maximum.unwrap_or(usize::MAX).min(16 << 20)),
        ))
    }
    fn table_growing(
        &mut self,
        current: usize,
        desired: usize,
        maximum: Option<usize>,
    ) -> Result<bool> {
        Ok(self.table.grow(current, desired, maximum))
    }
    fn memory_grow_failed(&mut self, _: wasmtime::Error) -> Result<()> {
        self.memory.refund();
        Ok(())
    }
    fn table_grow_failed(&mut self, _: wasmtime::Error) -> Result<()> {
        self.table.refund();
        Ok(())
    }
}
