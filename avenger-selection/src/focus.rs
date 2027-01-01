//! The selection that is about to move, which a host of charts tells the runner of their queries,
//! so the runner can prepare the rows that the moves will read.

use crate::{Clause, Condition, PixelGrid, PolygonCells, Resolution, SelectionState};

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
/// cells for a box or lasso that selects whole cells, or `None` for an exact range or a set over
/// the observed values.
#[derive(Clone, Debug, PartialEq)]
pub struct FocusDimension {
    pub column: String,
    pub grid: Option<PixelGrid>,
}

/// Whether the focused keys can answer `state` as `owner` moves. Columns must be unique and
/// the selection must resolve by intersection, even before the first move. The owner's clauses
/// must be unpartitioned. Exact ranges and sets use value keys. Inclusive cell ranges and
/// polygons use the grids of their focused columns.
pub fn focus_serves(owner: &str, dimensions: &[FocusDimension], state: &SelectionState) -> bool {
    if dimensions
        .iter()
        .enumerate()
        .any(|(i, d)| dimensions[..i].iter().any(|other| other.column == d.column))
    {
        return false;
    }
    let moving = state.clauses.iter().filter(|clause| clause.owner == owner);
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
            Condition::CyclicRange {
                column,
                cells: Some(span),
                ..
            } => gridded(column, &span.grid),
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

    /// `clauses` of the focused selection, where each range or polygon of the focused owner that
    /// holds no cells has the cells of its ends or vertices in the grids of its columns, as
    /// [`PixelGrid::span_of`] and [`PolygonCells::cover_values`] give them. A box or lasso that
    /// selects whole cells keeps its ends or paths, so a clause that lost its cells (such as one
    /// that crossed the chart format) gets them again and selects the same rows. A range whose
    /// ends are not on the edges of the grid keeps no cells, and so do conditions of an owner with
    /// partition values.
    pub fn with_cells(&self, clauses: &[Clause]) -> Vec<Clause> {
        let mut clauses = clauses.to_vec();
        let grid_for = |column: &str| {
            (self.dimensions.iter())
                .find(|dimension| dimension.column == column)
                .and_then(|dimension| dimension.grid.as_ref())
        };
        for clause in &mut clauses {
            if clause.owner != self.owner || !clause.partition.is_empty() {
                continue;
            }
            for condition in &mut clause.conditions {
                match condition {
                    Condition::Range {
                        exclude_start: false,
                        exclude_end: false,
                        column,
                        ends,
                        cells: cells @ None,
                        ..
                    } => {
                        if let Some(grid) = grid_for(column) {
                            *cells = grid.span_of(ends).ok().flatten();
                        }
                    }
                    Condition::Polygon {
                        x_column,
                        y_column,
                        polygons,
                        cells: cells @ None,
                    } => {
                        if let (Some(gx), Some(gy)) = (grid_for(x_column), grid_for(y_column)) {
                            *cells =
                                PolygonCells::cover_values([gx.clone(), gy.clone()], polygons).ok();
                        }
                    }
                    Condition::CyclicRange {
                        column,
                        start,
                        end,
                        period,
                        cells: cells @ None,
                        ..
                    } => {
                        if let Some(grid) = grid_for(column) {
                            *cells = grid.cyclic_span_of(*start, *end, *period).ok().flatten();
                        }
                    }
                    _ => {}
                }
            }
        }
        clauses
    }
}
