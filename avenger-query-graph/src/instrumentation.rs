//! Counts work in a single-threaded Tokio test, including spawned graph tasks.
use std::{cell::Cell, future::Future};

#[derive(Debug, Copy, Clone, Default)]
pub(crate) struct Counts {
    pub prepare: usize,
    pub physical: usize,
    pub execute: usize,
    pub replay: usize,
    pub expressions: usize,
    pub evaluations: usize,
    pub graph_inputs: usize,
}

thread_local! {
    static ACTIVE: Cell<Option<Counts>> = const { Cell::new(None) };
}

pub(crate) fn record(update: impl FnOnce(&mut Counts)) {
    if let Some(mut counts) = ACTIVE.get() {
        update(&mut counts);
        ACTIVE.set(Some(counts));
    }
}

/// Use a thread-local because graph tasks spawned by the run do not inherit
/// Tokio task locals. Keep the measurement on the test's current-thread runtime.
pub(crate) async fn measure_work<T>(work: impl Future<Output = T>) -> (T, Counts) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            ACTIVE.set(None);
        }
    }

    assert!(ACTIVE.get().is_none(), "overlapping graph measurements");
    ACTIVE.set(Some(Counts::default()));
    let _reset = Reset;
    let result = work.await;
    (result, ACTIVE.get().unwrap())
}
