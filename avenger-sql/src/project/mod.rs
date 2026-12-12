//! Catalog and scoped table references for scripts and modules.
mod catalog;
mod graph;
pub use catalog::ProjectCatalog;
pub(crate) use graph::pipe_with_scopes;
pub use graph::{table_paths, table_reads};
