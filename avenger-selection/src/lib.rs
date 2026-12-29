#![doc = include_str!("../README.md")]

mod clause;
mod condition;
mod error;
mod focus;
mod grid;
mod hash;
mod predicate;
mod selected;
mod set;
mod state;
mod writer;
pub use writer::{ClauseRecipe, ClauseTerm, ClauseTest};

pub use clause::{Clause, Partition};
pub use condition::{Condition, PreparedCondition};
pub use error::SelectionError;
pub use focus::{focus_serves, Focus, FocusDimension};
pub use grid::{CellSpan, CyclicCellSpan, PixelGrid, PolygonCells};
pub use hash::same_clauses;
pub use predicate::{Predicate, Resolution, Selected};
pub use selected::{owner_matches, PreparedPredicate, SelectedOptions};
pub use state::SelectionState;

/// The result of the crate's fallible functions.
pub type Result<T> = std::result::Result<T, SelectionError>;
