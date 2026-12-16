#![doc = include_str!("../README.md")]

pub mod add;
pub mod charts;
pub mod information_schema;
mod javascript;
mod live;
pub use javascript::{JavaScriptPreparer, Preparation};
mod load;
mod manifest;
mod path;
mod project;
pub mod qmd;
mod query;
mod source;
mod style;
#[cfg(not(target_arch = "wasm32"))]
pub mod watch;

pub use live::{charts_to_run, Analysis, LoadState, Loader};
pub use load::{
    Change, ChartError, FileReaders, FilesReload, InspectVariables, LoadedProject, Part,
    TableChange,
};
pub use manifest::{
    DataSection, ImagesSection, Manifest, ManifestError, ModulesSection, NpmSection,
    ProjectSection, Role, StyleSection, WasmBuild, WasmSection, DOCUMENT_SUFFIX, FORMAT, MANIFEST,
    SCRIPT_SUFFIX,
};
#[cfg(not(target_arch = "wasm32"))]
pub use project::find_root;
pub use project::{ModuleConflict, ModuleFile, ProjectError, ProjectFiles};
pub use query::{connected_queries, ChartQuery, PagedQuery, SharedName, SharedNames};
pub use source::{FileSource, Listing, Skipped, SourceError};
pub use style::{CheckedStyles, ProjectStylesheet};
