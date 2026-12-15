//! Check JavaScript function definitions without loading or evaluating modules.

mod checker;
mod libraries;
pub use checker::{check, entry, factory, Problem};
