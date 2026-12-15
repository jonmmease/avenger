#![doc = include_str!("../README.md")]

// The library of avenger-chart-web, whose exports the module holds too.
pub use avenger_chart_web::*;

#[cfg(all(target_arch = "wasm32", test))]
mod browser;
#[cfg(target_arch = "wasm32")]
mod graph;
mod session;

pub use session::{GraphSession, PageRun, RunError, RunInputs};

#[cfg(target_arch = "wasm32")]
pub use graph::ChartGraph;
