#![doc = include_str!("../README.md")]

// The library of avenger-chart-web, whose exports the module holds too.
pub use avenger_chart_web::*;

#[cfg(target_arch = "wasm32")]
mod browser;
#[cfg(target_arch = "wasm32")]
mod graph;
mod session;
#[cfg(target_arch = "wasm32")]
mod wasm;

pub use session::{GraphSession, PageRun, RunError, RunInputs};
