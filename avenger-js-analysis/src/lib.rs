//! Check JavaScript function definitions without loading or evaluating modules.

mod checker;
pub use checker::{check, factory, Problem};
