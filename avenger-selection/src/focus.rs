//! The selection that is about to move, which a host of charts tells the runner of their queries,
//! so the runner can prepare the rows that the moves will read.

use crate::{Clause, Condition, PixelGrid, Resolution, SelectionState};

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
/// cells for a box that selects whole cells, or `None` for an exact range or a set over the observed values.
#[derive(Clone, Debug, PartialEq)]
pub struct FocusDimension {
    pub column: String,
    pub grid: Option<PixelGrid>,
}

/// Whether cells of the rows by `dimensions` answer `state` for the moves of the clauses of
/// `owner`: the owner has no clause, or each of its conditions checks only the dimensions, an exact
/// range on value keys, a range with cells of the grid of its column, a polygon with cells of the grids of both of its
/// columns, and a set of columns without a grid, and the selection resolves by intersection.
pub fn focus_serves(owner: &str, dimensions: &[FocusDimension], state: &SelectionState) -> bool {
    if dimensions
        .iter()
        .enumerate()
        .any(|(i, d)| dimensions[..i].iter().any(|other| other.column == d.column))
    {
        return false;
    }
    let moving = state.clauses.iter().filter(|clause| clause.owner == owner);
    // A host can warm a native focus before the first contribution.
    if state.clauses.is_empty() && dimensions.iter().all(|d| d.grid.is_some()) {
        return true;
    }
    if state.resolution != Resolution::Intersect || moving.clone().any(|c| !c.partition.is_empty())
    {
        return false;
    }
    let dimension = |column: &str| dimensions.iter().find(|d| d.column == column);
    let gridded = |column: &str, grid: &PixelGrid| {
        dimension(column)
            .and_then(|dimension| dimension.grid.as_ref())
            .is_some_and(|focused| grid == focused)
    };
    moving
        .flat_map(|clause| clause.conditions.iter())
        .all(|condition| match condition {
            Condition::Range {
                column,
                cells: None,
                ends,
                ..
            } => ends.len() == 2 && dimension(column).is_some_and(|d| d.grid.is_none()),
            Condition::Range {
                exclude_start: false,
                exclude_end: false,
                column,
                cells: Some(cells),
                ..
            } => gridded(column, &cells.grid),
            Condition::Polygon {
                x_column,
                y_column,
                cells: Some(cells),
                ..
            } => gridded(x_column, &cells.grids[0]) && gridded(y_column, &cells.grids[1]),
            Condition::Set { columns, .. } => columns
                .iter()
                .all(|column| dimension(column).is_some_and(|dimension| dimension.grid.is_none())),
            _ => false,
        })
}

impl Focus {
    /// Whether the cells of the focus answer `state`, the state of its selection, as
    /// [`focus_serves`] tells for its owner and its dimensions.
    pub fn serves(&self, state: &SelectionState) -> bool {
        focus_serves(&self.owner, &self.dimensions, state)
    }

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
                    exclude_start: false,
                    exclude_end: false,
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
