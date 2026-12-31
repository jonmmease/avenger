//! Consolidated integration tests.

#[path = "common/mod.rs"]
mod common;

#[path = "it/chart_data.rs"]
mod chart_data;

#[path = "it/chart_project.rs"]
mod chart_project;

#[path = "it/completion.rs"]
mod completion;

#[path = "it/completion_eval.rs"]
mod completion_eval;

#[path = "it/data_script.rs"]
mod data_script;

#[path = "it/document.rs"]
mod document;

#[path = "it/hover.rs"]
mod hover;

#[path = "it/markup.rs"]
mod markup;

#[path = "it/members.rs"]
mod members;

#[path = "it/navigation.rs"]
mod navigation;

#[path = "it/on_type.rs"]
mod on_type;

#[path = "it/project.rs"]
mod project;

#[path = "it/signature.rs"]
mod signature;

#[path = "it/typing.rs"]
mod typing;

#[path = "it/unions.rs"]
mod unions;
