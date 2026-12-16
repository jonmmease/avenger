#![doc = include_str!("../README.md")]

// Test-only counters. The arguments are never evaluated in production.
macro_rules! count_work {
    ($field:ident) => {
        #[cfg(test)]
        $crate::instrumentation::record(|counts| counts.$field += 1);
    };
    ($field:ident, if $condition:expr) => {
        #[cfg(test)]
        if $condition {
            count_work!($field);
        }
    };
}

#[cfg(test)]
mod brush_trace;
pub mod chart_graph;
mod cut;
mod dot;
mod graph;
mod guest;
#[cfg(test)]
mod instrumentation;
pub mod javascript;
mod key;
mod prepared;
pub mod wasm;
pub mod proto {
    //! The prost messages of package `avenger.graph.v1`, the messages of the file of a baked
    //! graph, generated from `proto/avenger/graph/v1/graph.proto`, whose comments are their
    //! documentation.
    include!(concat!(env!("OUT_DIR"), "/avenger.graph.v1.rs"));
}
mod reads;
mod replay;
mod reuse;
mod run;
mod scheduled;
mod sources;
mod split;
mod store;
mod task;

pub use graph::{QueryGraph, QueryNode};
pub use replay::ReplayClock;
pub use run::{Inputs, Outcome, Output, Run, RunKey};
pub use store::{ResultStore, SourceOptions, StoreConfig};
