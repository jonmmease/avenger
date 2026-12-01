//! The selection that is about to move, which a host of charts tells the runner of their queries,
//! so the runner can prepare the rows that the moves will read.

use crate::{Clause, Condition, PixelGrid};

/// A selection that is about to move, such as the selection of the plot under the pointer: its
/// name, the owner whose clause moves, and each dimension that the owner's clauses check. A
/// runner of queries can aggregate the rows that it filters by the cells of the dimensions once,
/// and answer each move from the cells.
#[derive(Clone, Debug, PartialEq)]
pub struct Focus {
    /// The name of the selection.
    pub selection: String,
    /// The id of the owner whose clause moves.
    pub owner: String,
    pub dimensions: Vec<FocusDimension>,
}

/// A dimension of a focused selection: a column that its conditions check, and the grid of its
/// cells for a box that selects whole cells, or `None` for a column of a set, such as a key of a
/// point selection.
#[derive(Clone, Debug, PartialEq)]
pub struct FocusDimension {
    pub column: String,
    pub grid: Option<PixelGrid>,
}

impl Focus {
    /// `clauses` of the focused selection, where each range of the focused owner that holds no
    /// cells has the cells of its ends in the grid of its column, as [`PixelGrid::span_of`] gives
    /// them. A box that selects whole cells writes its ends on the edges of its cells, so a
    /// clause that lost its cells, as one that crossed the chart format, has them again, and
    /// selects the rows that the box selected. A range whose ends are not on the edges of the
    /// grid keeps no cells, and so does a range of an owner with partition values.
    pub fn with_cells(&self, clauses: &[Clause]) -> Vec<Clause> {
        let mut clauses = clauses.to_vec();
        for clause in &mut clauses {
            if clause.owner != self.owner || !clause.partition.is_empty() {
                continue;
            }
            for condition in &mut clause.conditions {
                let Condition::Range {
                    column,
                    ends,
                    cells: cells @ None,
                    ..
                } = condition
                else {
                    continue;
                };
                let grid = (self.dimensions.iter())
                    .find(|dimension| dimension.column == *column)
                    .and_then(|dimension| dimension.grid.as_ref());
                if let Some(grid) = grid {
                    *cells = grid.span_of(ends).ok().flatten();
                }
            }
        }
        clauses
    }
}
