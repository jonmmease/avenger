//! Sparse, row-major placement shared by chart layout consumers.

use crate::proto::{GridTemplate, GridTemplateBuilder, TrackBuilder};

impl From<Vec<TrackBuilder>> for GridTemplateBuilder {
    fn from(tracks: Vec<TrackBuilder>) -> Self {
        GridTemplate::builder().tracks(tracks)
    }
}

impl<const N: usize> From<[TrackBuilder; N]> for GridTemplateBuilder {
    fn from(tracks: [TrackBuilder; N]) -> Self {
        GridTemplate::builder().tracks(tracks)
    }
}

/// Bound both narrow grids and dense occupancy before expanding any rows.
pub const MAX_TRACKS: usize = 4096;
const MAX_CELLS: usize = 1 << 20;

/// One-based lines, with the index in the original child list.
#[derive(Clone, Copy, Debug)]
pub struct Item {
    pub index: usize,
    pub row: Option<usize>,
    pub column: Option<usize>,
    pub rows: usize,
    pub columns: usize,
}

/// A zero-based rectangle in source order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub index: usize,
    pub row: usize,
    pub column: usize,
    pub rows: usize,
    pub columns: usize,
}

/// Explicit rectangles take priority. Automatic items never revisit a gap
/// left behind by an earlier automatic item.
pub fn place(
    columns: usize,
    rows: Option<usize>,
    items: &[Item],
) -> Result<(Vec<Cell>, usize), String> {
    if !(1..=MAX_TRACKS).contains(&columns) {
        return Err(format!(
            "grid-template-columns requires 1 to {MAX_TRACKS} tracks"
        ));
    }
    let limit = MAX_TRACKS.min(MAX_CELLS / columns);
    if rows == Some(0) {
        return Err("grid-template-rows needs at least one track".into());
    }
    if rows.is_some_and(|n| n > limit) {
        return Err(format!(
            "grid-template-rows exceeds the grid budget ({limit} rows at {columns} columns)"
        ));
    }
    if items.len() > MAX_CELLS {
        return Err(format!("more grid items than the {MAX_CELLS} cell limit"));
    }
    let mut occupied = Vec::new();
    let mut result = vec![None; items.len()];
    let mut cursor = 0;
    for explicit in [true, false] {
        for (i, item) in items.iter().enumerate() {
            if item.row.is_some() != explicit {
                continue;
            }
            let Item {
                index,
                row,
                column,
                rows: height,
                columns: width,
            } = *item;
            let invalid = |reason: &str| {
                let line = |n: Option<usize>| n.map_or_else(|| "auto".into(), |n| n.to_string());
                let bound = rows.map_or_else(|| format!("up to {limit}"), |n| n.to_string());
                format!(
                    "item[{index}] grid-row {} / span {height}, grid-column {} / span {width} in {bound} rows × {columns} columns: {reason}",
                    line(row), line(column)
                )
            };
            let mut pos = match (row, column) {
                (None, None) => cursor,
                (Some(r), Some(c)) => {
                    if !(1..=columns).contains(&c) {
                        return Err(invalid("column start is outside the grid"));
                    }
                    if !(1..=rows.unwrap_or(limit)).contains(&r) {
                        return Err(invalid("row start is outside the grid"));
                    }
                    (r - 1) * columns + c - 1
                }
                _ => return Err(invalid("supply row and column together")),
            };
            if !(1..=columns).contains(&width) || height == 0 {
                return Err(invalid("invalid span"));
            }
            loop {
                let (r, c) = (pos / columns, pos % columns);
                let end = r
                    .checked_add(height)
                    .filter(|&n| n <= rows.unwrap_or(limit))
                    .ok_or_else(|| invalid("no room within the row limit"))?;
                if c + width > columns {
                    if explicit {
                        return Err(invalid("span crosses the last column"));
                    }
                    pos = (r + 1) * columns;
                    continue;
                }
                if end * columns > occupied.len() {
                    occupied.resize(end * columns, None);
                }
                let bands = (pos..end * columns).step_by(columns);
                // Any start up to and including this blocker would also overlap.
                if let Some((offset, owner)) = bands.clone().find_map(|a| {
                    occupied[a..a + width]
                        .iter()
                        .enumerate()
                        .rev()
                        .find_map(|(j, &v)| v.map(|k| (j, k)))
                }) {
                    if explicit {
                        return Err(invalid(&format!("overlaps item[{owner}]")));
                    }
                    pos += offset + 1;
                    continue;
                }
                for a in bands {
                    occupied[a..a + width].fill(Some(index));
                }
                result[i] = Some(Cell {
                    index,
                    row: r,
                    column: c,
                    rows: height,
                    columns: width,
                });
                if !explicit {
                    cursor = pos + width;
                }
                break;
            }
        }
    }
    let count = rows.unwrap_or(occupied.len() / columns);
    Ok((
        result
            .into_iter()
            .map(|v| v.expect("each item placed once"))
            .collect(),
        count,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn item(index: usize, columns: usize) -> Item {
        Item {
            index,
            row: None,
            column: None,
            rows: 1,
            columns,
        }
    }
    #[test]
    fn forward_scan_and_explicit_priority() {
        let origins = |items: &[Item]| {
            place(3, None, items)
                .unwrap()
                .0
                .into_iter()
                .map(|c| (c.index, c.row + 1, c.column + 1))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            origins(&[item(0, 2), item(1, 2), item(2, 1)]),
            [(0, 1, 1), (1, 2, 1), (2, 2, 3)]
        );
        let fixed = Item {
            row: Some(1),
            column: Some(2),
            rows: 2,
            ..item(4, 1)
        };
        assert_eq!(
            origins(&[item(0, 1), item(2, 1), fixed, item(6, 2)]),
            [(0, 1, 1), (2, 1, 3), (4, 1, 2), (6, 3, 1)]
        );
        let err = place(3, None, &[fixed, Item { index: 7, ..fixed }]).unwrap_err();
        assert!(err.contains("item[4]") && err.contains("item[7]"));
    }
    #[test]
    fn reject_out_of_bounds_before_allocating() {
        let a = item(0, 1);
        for bad in [
            Item { row: Some(2), ..a },
            Item {
                rows: usize::MAX,
                ..a
            },
            Item {
                column: Some(1),
                row: Some(usize::MAX),
                ..a
            },
            item(1, 4),
            item(1, 0),
        ] {
            assert!(place(3, None, &[bad]).is_err());
        }
        assert!(place(1, Some(1), &[a, a]).is_err());
        assert!(place(MAX_TRACKS, Some(MAX_TRACKS), &[]).is_err());
        assert!(place(usize::MAX, None, &[]).is_err());
        assert_eq!(place(3, None, &[]).unwrap(), (vec![], 0));
    }
}
