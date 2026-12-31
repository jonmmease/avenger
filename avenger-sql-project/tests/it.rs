//! Consolidated integration tests.

#[path = "it/add.rs"]
mod add;

#[path = "it/chart_queries.rs"]
mod chart_queries;

#[path = "it/chart_tables.rs"]
mod chart_tables;

#[path = "it/charts.rs"]
mod charts;

#[path = "it/events_census.rs"]
mod events_census;

#[path = "it/information_schema.rs"]
mod information_schema;

#[path = "it/javascript.rs"]
mod javascript;

#[path = "it/live.rs"]
mod live;

#[path = "it/loading.rs"]
mod loading;

#[path = "it/module_reads.rs"]
mod module_reads;

#[path = "it/project.rs"]
mod project;

#[path = "it/qmd.rs"]
mod qmd;

#[path = "it/streams_reactive_dag.rs"]
mod streams_reactive_dag;

#[cfg(not(target_arch = "wasm32"))]
#[path = "it/wasm.rs"]
mod wasm;

#[cfg(not(target_arch = "wasm32"))]
#[path = "it/watch.rs"]
mod watch;
