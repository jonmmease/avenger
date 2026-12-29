//! The pixel grids of the ranges and the lassos that brushes write: the scale of a plot's
//! dimension at a gesture, the cells of its range that a range holds whole, and the cells of two
//! dimensions that a lasso covers. The renderer and a query that filters by the selection compute
//! the cells alike, through this module.

use arrow::array::{Array, ArrayRef, AsArray, BooleanArray, BooleanBufferBuilder, Int64Array};
use arrow::buffer::{BooleanBuffer, NullBuffer};
use arrow::compute::cast;
use arrow::datatypes::{DataType, Float32Type, Float64Type};
use avenger_scales::scales::ConfiguredScale;

use crate::{Result, SelectionError};

/// The cells of one dimension of a plot at a gesture: the dimension's scale, and cells `cell` wide
/// in the units of the scale's range, which are logical pixels for the scales of a plot's
/// positions, counted from `origin`, the smaller end of the range. A plot's two dimensions have a
/// grid each.
#[derive(Clone, Debug)]
pub struct PixelGrid {
    /// The scale of the dimension at the gesture, with the domain of a navigated view.
    pub scale: ConfiguredScale,
    pub origin: f64,
    pub cell: f64,
}

impl PixelGrid {
    /// The grid of `scale` with cells `cell` wide, or an error for a scale whose range is not
    /// numeric, or a cell that is not positive and finite.
    pub fn new(scale: ConfiguredScale, cell: f64) -> Result<Self> {
        if !(cell.is_finite() && cell > 0.0) {
            return Err(SelectionError::Grid(format!(
                "a cell is positive and finite, not {cell}"
            )));
        }
        let (a, b) = (scale.numeric_interval_range()).map_err(|error| {
            SelectionError::Grid(format!("a grid needs a numeric range: {error}"))
        })?;
        Ok(Self {
            scale,
            origin: a.min(b),
            cell,
        })
    }

    /// The cell of each of `values`: `floor((s(v) − origin) / cell)` of the value's position
    /// `s(v)` through the scale, or null for a null value, a position that is null or not finite,
    /// and a cell outside `i64`.
    pub fn cells(&self, values: &ArrayRef) -> Result<Int64Array> {
        let positions = self.positions(values)?;
        let (cells, valid) = match positions.data_type() {
            DataType::Float32 => {
                self.cells_of(positions.as_primitive::<Float32Type>().values().as_ref())
            }
            _ => self.cells_of(positions.as_primitive::<Float64Type>().values().as_ref()),
        };
        let valid = valid_where(valid, positions.nulls());
        Ok(Int64Array::new(cells.into(), Some(NullBuffer::new(valid))))
    }

    /// The positions of `values` through the scale, as 32- or 64-bit floats.
    fn positions(&self, values: &ArrayRef) -> Result<ArrayRef> {
        let positions = (self.scale.scale(values)).map_err(|error| {
            SelectionError::Grid(format!("a grid cannot scale values: {error}"))
        })?;
        Ok(match positions.data_type() {
            DataType::Float32 | DataType::Float64 => positions,
            _ => cast(&positions, &DataType::Float64)?,
        })
    }

    /// The cells of `positions`, and whether each has one, as [`cell_of`](Self::cell_of) gives
    /// it, in one pass.
    fn cells_of<T: Floats + ?Sized>(&self, positions: &T) -> (Vec<i64>, BooleanBuffer) {
        let mut valid = BooleanBufferBuilder::new(positions.len());
        let cells = (0..positions.len())
            .map(|index| {
                let (cell, has) = self.cell(positions.at(index));
                valid.append(has);
                cell
            })
            .collect();
        (cells, valid.finish())
    }

    /// The cell of `position`, `floor((position − origin) / cell)`, and whether the cell is a
    /// finite cell within `i64`.
    #[inline]
    fn cell(&self, position: f64) -> (i64, bool) {
        let cell = ((position - self.origin) / self.cell).floor();
        let valid = cell.is_finite() && cell >= i64::MIN as f64 && cell < i64::MAX as f64;
        (cell as i64, valid)
    }

    /// The cell of the position `position`, in the units of the range.
    fn cell_of(&self, position: f64) -> Option<i64> {
        let (cell, valid) = self.cell(position);
        valid.then_some(cell)
    }

    /// The cells of a box from its near edge `low` to its far edge `high`, in the units of the
    /// range: the cell of `low`, and the last cell that the box reaches into,
    /// `ceil((high − origin) / cell) − 1`, so a far edge on a cell boundary adds no cell. A box
    /// narrower than a cell holds the cell of `low`.
    pub fn span(self, low: f64, high: f64) -> Result<CellSpan> {
        let (Some(first), Some(last)) = (
            self.cell_of(low),
            self.cell_of(high).map(|cell| {
                let on_edge = (high - self.origin) / self.cell == cell as f64;
                if on_edge {
                    cell - 1
                } else {
                    cell
                }
            }),
        ) else {
            return Err(SelectionError::Grid(format!(
                "a box from {low} to {high} has no cells"
            )));
        };
        Ok(CellSpan {
            first,
            last: last.max(first),
            grid: self,
        })
    }

    /// The cells of a range of the values `ends`, its two ends, when each end is on an edge of a
    /// cell, within a thousandth of a cell: the cells from the edge of the lesser end to the edge
    /// of the greater, as [`span`](Self::span) gives them. A box that selects whole cells writes
    /// such ends, and the positions of its ends through the scale can miss their edges by a
    /// rounding. `None` for an end that is null, has no position, or is not on an edge.
    pub fn span_of(&self, ends: &ArrayRef) -> Result<Option<CellSpan>> {
        if ends.len() != 2 {
            return Ok(None);
        }
        let positions = cast(&self.positions(ends)?, &DataType::Float64)?;
        let positions = positions.as_primitive::<Float64Type>();
        if positions.null_count() > 0 {
            return Ok(None);
        }
        let on_edge = |position: &f64| {
            let cells = (position - self.origin) / self.cell;
            cells.is_finite() && (cells - cells.round()).abs() <= 1e-3
        };
        if !positions.values().iter().all(on_edge) {
            return Ok(None);
        }
        Ok(self
            .span_between(positions.value(0), positions.value(1))
            .ok())
    }

    /// The cells of a box of whole cells whose edges are at the positions `a` and `b`, in the
    /// units of the range, in either order: each edge is on an edge of a cell, which a position
    /// that came through the values of the scale can miss by a rounding, so each takes the
    /// nearest edge.
    pub fn span_between(&self, a: f64, b: f64) -> Result<CellSpan> {
        let edge = |position: f64| {
            self.origin + ((position - self.origin) / self.cell).round() * self.cell
        };
        let (a, b) = (edge(a), edge(b));
        self.clone().span(a.min(b), a.max(b))
    }

    /// The pixel interval(s) along a cyclic dimension for the forward arc from `start` to `end`
    /// with period `period`, split at the grid's wrap cut when the arc crosses it.
    fn cyclic_pixel_bounds(
        &self,
        start: f64,
        end: f64,
        period: f64,
    ) -> Result<(Vec<[f64; 2]>, bool, [f64; 2])> {
        if !(period.is_finite() && period > 0.0) {
            return Err(SelectionError::Grid(format!(
                "a cyclic period is positive and finite, not {period}"
            )));
        }
        let (dom0, dom1) = self
            .scale
            .numeric_interval_domain()
            .map_err(|error| SelectionError::Grid(format!("a grid needs a numeric domain: {error}")))?;
        let (r0, r1) = self
            .scale
            .numeric_interval_range()
            .map_err(|error| SelectionError::Grid(format!("a grid needs a numeric range: {error}")))?;
        if dom0 == dom1 || !dom0.is_finite() || !dom1.is_finite() {
            return Err(SelectionError::Grid(
                "a cyclic grid needs a non-degenerate finite domain".to_string(),
            ));
        }
        let wrap_center = if self.scale.config.options.contains_key("wrap_center") {
            let c = self.scale.config.option_f64("wrap_center", 0.0);
            if c.is_finite() {
                c
            } else {
                0.5 * (dom0 + dom1)
            }
        } else {
            0.5 * (dom0 + dom1)
        };
        let half = 0.5 * period;
        let slope = (r1 - r0) / (dom1 - dom0);
        let origin = r0 + self.scale.config.option_f64("range_offset", 0.0);
        let px_at = |offset_from_cut_lo: f64| origin + slope * ((wrap_center - half + offset_from_cut_lo) - dom0);

        let full_period = (end - start).abs() >= period - 1e-9;
        if full_period {
            let lo = px_at(0.0);
            let hi = px_at(period);
            return Ok((vec![[lo, hi]], true, [lo, hi]));
        }
        let arc_start = (start - (wrap_center - half)).rem_euclid(period);
        if start == end {
            let p = px_at(arc_start);
            return Ok((vec![[p, p]], false, [p, p]));
        }
        let arc_width = (end - start).rem_euclid(period);
        let edge_start = px_at(arc_start);
        let edge_end = px_at((arc_start + arc_width).rem_euclid(period));
        let bounds = if arc_start + arc_width <= period + 1e-9 {
            vec![[edge_start, px_at(arc_start + arc_width)]]
        } else {
            vec![
                [edge_start, px_at(period)],
                [px_at(0.0), px_at(arc_start + arc_width - period)],
            ]
        };
        Ok((bounds, false, [edge_start, edge_end]))
    }

    /// The cells of a cyclic interval from `start` forward to `end` modulo `period`, returning
    /// 1 sorted cell range normally or 2 disjoint ranges when crossing the grid's wrap cut.
    pub fn cyclic_span_between(&self, start: f64, end: f64, period: f64) -> Result<CyclicCellSpan> {
        let (bounds, _, _) = self.cyclic_pixel_bounds(start, end, period)?;
        let mut ranges: Vec<[i64; 2]> = Vec::with_capacity(bounds.len());
        for [a, b] in bounds {
            let span = self.span_between(a, b)?;
            ranges.push([span.first, span.last]);
        }
        ranges.sort_by_key(|r| r[0]);
        let mut merged: Vec<[i64; 2]> = Vec::with_capacity(ranges.len());
        for range in ranges {
            if let Some(prev) = merged.last_mut() {
                if range[0] <= prev[1].saturating_add(1) {
                    prev[1] = prev[1].max(range[1]);
                    continue;
                }
            }
            merged.push(range);
        }
        Ok(CyclicCellSpan {
            grid: self.clone(),
            ranges: merged,
        })
    }

    /// The cells of a cyclic range from `start` forward to `end` modulo `period` when both
    /// endpoints lie on cell edges (within a thousandth of a cell), or for a full-period range.
    pub fn cyclic_span_of(
        &self,
        start: f64,
        end: f64,
        period: f64,
    ) -> Result<Option<CyclicCellSpan>> {
        let (_, full_period, [edge_start, edge_end]) =
            self.cyclic_pixel_bounds(start, end, period)?;
        if !full_period {
            let on_edge = |position: f64| {
                let cells = (position - self.origin) / self.cell;
                cells.is_finite() && (cells - cells.round()).abs() <= 1e-3
            };
            if !on_edge(edge_start) || !on_edge(edge_end) {
                return Ok(None);
            }
        }
        Ok(self.cyclic_span_between(start, end, period).ok())
    }
}

/// Grids are equal when they have the same type of scale, domain, range, and options, the same
/// origin, and the same cell.
impl PartialEq for PixelGrid {
    fn eq(&self, other: &Self) -> bool {
        let (scale, theirs) = (&self.scale, &other.scale);
        scale.scale_impl.scale_type() == theirs.scale_impl.scale_type()
            && scale.domain() == theirs.domain()
            && scale.range() == theirs.range()
            && scale.config.options == theirs.config.options
            && self.origin == other.origin
            && self.cell == other.cell
    }
}

/// A span of a grid's cells, from `first` through `last`, such as the cells that a box covers.
#[derive(Clone, Debug)]
pub struct CellSpan {
    pub grid: PixelGrid,
    pub first: i64,
    pub last: i64,
}

impl CellSpan {
    /// Whether each of `values` lies in a cell from `first` to `last`, as a mask without nulls. A
    /// value without a cell lies in none.
    pub(crate) fn contains(&self, values: &ArrayRef) -> Result<BooleanArray> {
        let positions = self.grid.positions(values)?;
        let within = match positions.data_type() {
            DataType::Float32 => {
                self.within(positions.as_primitive::<Float32Type>().values().as_ref())
            }
            _ => self.within(positions.as_primitive::<Float64Type>().values().as_ref()),
        };
        Ok(BooleanArray::new(
            valid_where(within, positions.nulls()),
            None,
        ))
    }

    /// Whether each of `positions` has a cell from `first` to `last`, in one pass.
    fn within<T: Floats + ?Sized>(&self, positions: &T) -> BooleanBuffer {
        BooleanBuffer::collect_bool(positions.len(), |index| {
            let (cell, valid) = self.grid.cell(positions.at(index));
            valid & (self.first <= cell) & (cell <= self.last)
        })
    }
}

/// One or two sorted, disjoint spans of a cyclic grid's cells (one normally, two when crossing
/// the grid's wrap cut).
#[derive(Clone, Debug)]
pub struct CyclicCellSpan {
    pub grid: PixelGrid,
    pub ranges: Vec<[i64; 2]>,
}

impl CyclicCellSpan {
    /// Whether each of `values` lies in one of `ranges`, as a mask without nulls. A value without
    /// a cell lies in none.
    pub(crate) fn contains(&self, values: &ArrayRef) -> Result<BooleanArray> {
        let positions = self.grid.positions(values)?;
        let within = match positions.data_type() {
            DataType::Float32 => {
                self.within(positions.as_primitive::<Float32Type>().values().as_ref())
            }
            _ => self.within(positions.as_primitive::<Float64Type>().values().as_ref()),
        };
        Ok(BooleanArray::new(
            valid_where(within, positions.nulls()),
            None,
        ))
    }

    fn within<T: Floats + ?Sized>(&self, positions: &T) -> BooleanBuffer {
        BooleanBuffer::collect_bool(positions.len(), |index| {
            let (cell, valid) = self.grid.cell(positions.at(index));
            valid
                && self
                    .ranges
                    .iter()
                    .any(|&[first, last]| (first <= cell) & (cell <= last))
        })
    }
}

/// The cells that a lasso covers, with a grid for each of a plot's two dimensions. Each row of
/// cells of the second dimension, from `first_row`, holds runs of cells of the first dimension.
/// The cells decide membership: a point matches when its cell in each grid is one of them, so
/// the renderer and a query that groups rows by their cells select the same rows.
#[derive(Clone, Debug)]
pub struct PolygonCells {
    pub grids: [PixelGrid; 2],
    pub first_row: i64,
    /// The runs of each row, from `first_row`: the first and the last cell of each run, in
    /// ascending order, apart from each other.
    pub rows: Vec<Vec<[i64; 2]>>,
}

impl PolygonCells {
    /// The cells whose centers are inside one of `polygons`, where each polygon holds its data
    /// coordinates `(x, y)` projected through `grids` into the units of their ranges.
    pub fn cover_values(grids: [PixelGrid; 2], polygons: &[(ArrayRef, ArrayRef)]) -> Result<Self> {
        let mut paths = Vec::with_capacity(polygons.len());
        for (x_arr, y_arr) in polygons {
            let px = cast(&grids[0].positions(x_arr)?, &DataType::Float64)?;
            let py = cast(&grids[1].positions(y_arr)?, &DataType::Float64)?;
            let px = px.as_primitive::<Float64Type>();
            let py = py.as_primitive::<Float64Type>();
            let len = px.len().min(py.len());
            let mut vertices = Vec::with_capacity(len);
            for i in 0..len {
                if px.is_valid(i) && py.is_valid(i) {
                    let x = px.value(i);
                    let y = py.value(i);
                    if x.is_finite() && y.is_finite() {
                        vertices.push([x, y]);
                    }
                }
            }
            paths.push(vertices);
        }
        Ok(Self::cover(grids, &paths))
    }

    /// The cells whose centers are inside one of `polygons`, by the even-odd rule for each
    /// polygon. Each polygon is its vertices `[x, y]` in order around it, in the units of the
    /// grids' ranges, which are logical pixels for a plot's positions.
    pub fn cover(grids: [PixelGrid; 2], polygons: &[Vec<[f64; 2]>]) -> Self {
        let [columns, rows] = &grids;
        let center = |grid: &PixelGrid, cell: i64| grid.origin + (cell as f64 + 0.5) * grid.cell;
        // The first cell whose center is at or after `position`.
        let from = |grid: &PixelGrid, position: f64| {
            ((position - grid.origin) / grid.cell - 0.5).ceil() as i64
        };
        let mut covered: std::collections::BTreeMap<i64, Vec<[i64; 2]>> = Default::default();
        for vertices in polygons {
            let edges: Vec<[f64; 4]> = (0..vertices.len())
                .map(|index| {
                    let [xi, yi] = vertices[index];
                    let [xj, yj] = vertices[(index + vertices.len() - 1) % vertices.len()];
                    [xi, yi, xj, yj]
                })
                .filter(|[xi, yi, xj, yj]| {
                    yi != yj && [xi, yi, xj, yj].iter().all(|value| value.is_finite())
                })
                .collect();
            let (low, high) = (edges.iter()).fold((f64::INFINITY, f64::NEG_INFINITY), |b, e| {
                (b.0.min(e[1].min(e[3])), b.1.max(e[1].max(e[3])))
            });
            if edges.is_empty() {
                continue;
            }
            let mut crossings = Vec::new();
            for row in from(rows, low)..from(rows, high) {
                let y = center(rows, row);
                crossings.clear();
                crossings.extend(
                    (edges.iter())
                        .filter(|[_, yi, _, yj]| (*yi > y) != (*yj > y))
                        .map(|[xi, yi, xj, yj]| (xj - xi) * (y - yi) / (yj - yi) + xi),
                );
                crossings.sort_by(f64::total_cmp);
                let runs = covered.entry(row).or_default();
                // A center is inside from an odd crossing to before the next one.
                for pair in crossings.chunks_exact(2) {
                    let (first, last) = (from(columns, pair[0]), from(columns, pair[1]) - 1);
                    if first <= last {
                        runs.push([first, last]);
                    }
                }
            }
        }
        covered.retain(|_, runs| !runs.is_empty());
        let Some((&first_row, _)) = covered.first_key_value() else {
            return Self {
                grids,
                first_row: 0,
                rows: Vec::new(),
            };
        };
        let last_row = *covered.last_key_value().expect("a row").0;
        let rows = (first_row..=last_row)
            .map(|row| merge(covered.remove(&row).unwrap_or_default()))
            .collect();
        Self {
            grids,
            first_row,
            rows,
        }
    }
}

/// The cells of a [`PolygonCells`] as one bit for each cell of the runs' bounds, row by row, which
/// a prepared condition builds once.
pub(crate) struct Raster {
    grids: [PixelGrid; 2],
    first_row: i64,
    bits: BooleanBuffer,
    left: i64,
    width: u64,
    height: u64,
}

impl Raster {
    pub(crate) fn new(cells: &PolygonCells) -> Self {
        let runs = cells.rows.iter().flatten();
        let left = runs.clone().map(|run| run[0]).min().unwrap_or(0);
        let right = runs.map(|run| run[1]).max().unwrap_or(-1);
        let width = (right - left + 1) as u64;
        let mut bits = BooleanBufferBuilder::new(width as usize * cells.rows.len());
        for runs in &cells.rows {
            let mut next = left;
            for &[first, last] in runs {
                bits.append_n((first - next) as usize, false);
                bits.append_n((last - first + 1) as usize, true);
                next = last + 1;
            }
            bits.append_n((right + 1 - next) as usize, false);
        }
        // One unset bit for cells that hold no cell, so a lookup always reads a bit.
        let bits = if bits.is_empty() {
            BooleanBuffer::new_unset(1)
        } else {
            bits.finish()
        };
        Self {
            grids: cells.grids.clone(),
            first_row: cells.first_row,
            bits,
            left,
            width,
            height: cells.rows.len() as u64,
        }
    }

    /// Whether the point of each of `x` and `y` lies in one of the cells, as a mask without
    /// nulls. A point without a cell in each grid lies in none.
    pub(crate) fn contains(&self, x: &ArrayRef, y: &ArrayRef) -> Result<BooleanArray> {
        let (x, y) = (self.grids[0].positions(x)?, self.grids[1].positions(y)?);
        let inside = match (x.data_type(), y.data_type()) {
            (DataType::Float32, DataType::Float32) => self.contain(
                x.as_primitive::<Float32Type>().values().as_ref(),
                y.as_primitive::<Float32Type>().values().as_ref(),
            ),
            (DataType::Float32, _) => self.contain(
                x.as_primitive::<Float32Type>().values().as_ref(),
                y.as_primitive::<Float64Type>().values().as_ref(),
            ),
            (_, DataType::Float32) => self.contain(
                x.as_primitive::<Float64Type>().values().as_ref(),
                y.as_primitive::<Float32Type>().values().as_ref(),
            ),
            _ => self.contain(
                x.as_primitive::<Float64Type>().values().as_ref(),
                y.as_primitive::<Float64Type>().values().as_ref(),
            ),
        };
        let inside = valid_where(valid_where(inside, x.nulls()), y.nulls());
        Ok(BooleanArray::new(inside, None))
    }

    /// Whether each pair of a cell of the first grid in `columns` and a cell of the second grid
    /// in `rows` is one of the cells, as a mask without nulls. A null cell is none of the cells.
    pub(crate) fn covers(&self, columns: &Int64Array, rows: &Int64Array) -> BooleanArray {
        let (column, row) = (columns.values(), rows.values());
        let covered = BooleanBuffer::collect_bool(columns.len(), |index| {
            self.holds(column[index], row[index])
        });
        let covered = valid_where(valid_where(covered, columns.nulls()), rows.nulls());
        BooleanArray::new(covered, None)
    }

    /// Whether the point of each of `xs` and `ys` has a cell in each grid that is one of the
    /// cells, in one pass over the positions.
    fn contain<X: Floats + ?Sized, Y: Floats + ?Sized>(&self, xs: &X, ys: &Y) -> BooleanBuffer {
        let [columns, rows] = &self.grids;
        BooleanBuffer::collect_bool(xs.len(), |index| {
            let (column, column_valid) = columns.cell(xs.at(index));
            let (row, row_valid) = rows.cell(ys.at(index));
            column_valid & row_valid & self.holds(column, row)
        })
    }

    /// Whether the cell `column` of the first grid and the cell `row` of the second grid are one
    /// of the cells.
    #[inline]
    fn holds(&self, column: i64, row: i64) -> bool {
        let column = column.wrapping_sub(self.left) as u64;
        let row = row.wrapping_sub(self.first_row) as u64;
        let within = (column < self.width) & (row < self.height);
        let bit = if within { row * self.width + column } else { 0 };
        within & self.bits.value(bit as usize)
    }
}

/// A slice of 32- or 64-bit floats, read as 64-bit floats.
trait Floats {
    fn len(&self) -> usize;
    fn at(&self, index: usize) -> f64;
}

impl Floats for [f32] {
    fn len(&self) -> usize {
        <[f32]>::len(self)
    }
    #[inline]
    fn at(&self, index: usize) -> f64 {
        self[index] as f64
    }
}

impl Floats for [f64] {
    fn len(&self) -> usize {
        <[f64]>::len(self)
    }
    #[inline]
    fn at(&self, index: usize) -> f64 {
        self[index]
    }
}

/// `mask` without the rows that `nulls` marks null.
fn valid_where(mask: BooleanBuffer, nulls: Option<&NullBuffer>) -> BooleanBuffer {
    match nulls {
        Some(nulls) => &mask & nulls.inner(),
        None => mask,
    }
}

/// `runs` in ascending order, with the runs that overlap or touch merged.
fn merge(mut runs: Vec<[i64; 2]>) -> Vec<[i64; 2]> {
    runs.sort_unstable();
    let mut merged: Vec<[i64; 2]> = Vec::with_capacity(runs.len());
    for run in runs {
        match merged.last_mut() {
            Some(last) if run[0] <= last[1] + 1 => last[1] = last[1].max(run[1]),
            _ => merged.push(run),
        }
    }
    merged
}
