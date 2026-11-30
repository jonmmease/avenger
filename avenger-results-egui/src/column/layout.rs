//! The geometry of a column: the rows that stand one under the other, the place of the column
//! that stays on the screen while the rows above it change their heights, and the rows that are
//! near the visible part.

/// The rows of a column, each with its top and its height, in logical pixels.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Layout {
    tops: Vec<f32>,
    heights: Vec<f32>,
}

/// A place of a column: a row, and the distance below the top of the row. A column that keeps
/// the place at the top of its visible part does not move on the screen when a row above the
/// place changes its height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Anchor {
    pub row: usize,
    pub below: f32,
}

impl Layout {
    /// The layout of rows of the heights `heights`, in order.
    pub(crate) fn new(heights: impl IntoIterator<Item = f32>) -> Self {
        let heights: Vec<f32> = heights.into_iter().collect();
        let mut top = 0.0;
        let tops = (heights.iter())
            .map(|height| {
                let above = top;
                top += height;
                above
            })
            .collect();
        Self { tops, heights }
    }

    /// The height of all the rows.
    pub(crate) fn total(&self) -> f32 {
        self.heights.iter().sum()
    }

    /// The top of the row `row`.
    pub(crate) fn top(&self, row: usize) -> f32 {
        self.tops[row]
    }

    /// The height of the row `row`.
    pub(crate) fn height(&self, row: usize) -> f32 {
        self.heights[row]
    }

    /// The place at the scroll offset `offset`: the first row that reaches below the offset,
    /// and the distance of the offset below its top. `None` for an offset below every row.
    pub(crate) fn anchor(&self, offset: f32) -> Option<Anchor> {
        let row = (self.tops.iter().zip(&self.heights))
            .position(|(top, height)| top + height > offset)?;
        Some(Anchor {
            row,
            below: (offset - self.tops[row]).max(0.0),
        })
    }

    /// The scroll offset that puts `anchor` at the top of the visible part: the top of its row,
    /// and its distance below it, or the height of the row when the row is now shorter. `None`
    /// for a row that the layout does not have.
    pub(crate) fn offset(&self, anchor: Anchor) -> Option<f32> {
        let top = self.tops.get(anchor.row)?;
        Some(top + anchor.below.min(self.heights[anchor.row]))
    }

    /// Whether the row `row` is within `margin` heights of the visible part, which starts at
    /// the scroll offset `offset` and is `view` high: in it, or above or below it by at most
    /// that much.
    pub(crate) fn within(&self, row: usize, offset: f32, view: f32, margin: f32) -> bool {
        let (top, bottom) = (self.tops[row], self.tops[row] + self.heights[row]);
        bottom > offset - margin * view && top < offset + view + margin * view
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rows_stand_one_under_the_other() {
        let layout = Layout::new([100.0, 300.0, 200.0]);
        assert_eq!(layout.total(), 600.0);
        assert_eq!(
            [layout.top(0), layout.top(1), layout.top(2)],
            [0.0, 100.0, 400.0]
        );
        assert_eq!(layout.height(1), 300.0);
        assert_eq!(Layout::new([]).total(), 0.0);
    }

    #[test]
    fn a_place_stays_at_the_top_while_the_rows_above_it_change() {
        let before = Layout::new([100.0, 300.0, 200.0]);
        let anchor = before.anchor(450.0).unwrap();
        assert_eq!(
            anchor,
            Anchor {
                row: 2,
                below: 50.0
            }
        );
        // A row above the place grows, as a chart that draws at its height, and shrinks.
        assert_eq!(
            Layout::new([100.0, 450.0, 200.0]).offset(anchor),
            Some(600.0)
        );
        assert_eq!(
            Layout::new([40.0, 300.0, 200.0]).offset(anchor),
            Some(390.0)
        );
        // A row below the place changes nothing.
        assert_eq!(
            Layout::new([100.0, 300.0, 900.0]).offset(anchor),
            Some(450.0)
        );
        // The top of a row is the place of an offset at it, and of an offset above every row.
        assert_eq!(before.anchor(100.0), Some(Anchor { row: 1, below: 0.0 }));
        assert_eq!(before.anchor(-5.0), Some(Anchor { row: 0, below: 0.0 }));
        assert_eq!(before.anchor(600.0), None);
    }

    #[test]
    fn a_place_in_a_row_that_shrinks_stays_in_the_row() {
        let anchor = Layout::new([100.0, 300.0]).anchor(250.0).unwrap();
        assert_eq!(
            anchor,
            Anchor {
                row: 1,
                below: 150.0
            }
        );
        assert_eq!(Layout::new([100.0, 30.0]).offset(anchor), Some(130.0));
        assert_eq!(Layout::new([100.0]).offset(anchor), None);
    }

    #[test]
    fn a_row_is_near_within_its_margin_of_the_visible_part() {
        // Rows of 400, and a visible part of 600 from 1000: the rows 2 and 3 are in it.
        let layout = Layout::new([400.0; 10]);
        let near = |margin: f32| -> Vec<usize> {
            (0..10)
                .filter(|row| layout.within(*row, 1000.0, 600.0, margin))
                .collect()
        };
        assert_eq!(near(0.0), [2, 3]);
        assert_eq!(near(1.0), [1, 2, 3, 4, 5]);
        assert_eq!(near(1.5), [0, 1, 2, 3, 4, 5, 6]);
    }
}
