//! Consolidated integration tests.

#[path = "common/mod.rs"]
mod common;

#[path = "it/cli.rs"]
mod cli;

#[path = "it/dap.rs"]
mod dap;

#[path = "it/docs.rs"]
mod docs;

#[path = "it/interact.rs"]
mod interact;

#[cfg(feature = "npm")]
#[path = "it/jsdelivr.rs"]
mod jsdelivr;

#[path = "it/lsp.rs"]
mod lsp;

#[path = "it/quarto2_engine.rs"]
mod quarto2_engine;

#[path = "it/quarto2_init.rs"]
mod quarto2_init;

#[path = "it/query.rs"]
mod query;

#[path = "it/render.rs"]
mod render;

#[path = "it/view.rs"]
mod view;
