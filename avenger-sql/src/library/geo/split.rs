//! `ST_Split`: the pieces of a line or of a polygon that another geometry cuts.

use std::sync::Arc;

use datafusion::{
    arrow::array::{ArrayRef, BinaryViewBuilder},
    common::Result,
};
use geo::{
    line_intersection::{line_intersection, LineIntersection},
    Intersects,
};
use geo_types::{Coord, Line, LineString, Polygon};
use i_overlay::{core::fill_rule::FillRule, float::slice::FloatSlice};

use super::{
    kernel::{bytes, non_finite},
    shape::{Body, Shape},
    wkb::{COLLECTION, LINE, MULTIPOINT, MULTIPOLYGON, POINT, POLYGON},
};
use crate::library::error::value_err;

/// What cuts: the points of a point blade, or the lines of a line blade and the rings of a
/// polygon blade.
#[derive(Default)]
struct Blade {
    points: Vec<Coord>,
    lines: Vec<Vec<Coord>>,
    /// Whether the blade is a point or a multipoint, also an empty one.
    of_points: bool,
    /// Whether the blade is a polygon or a multipolygon, also an empty one.
    areas: bool,
}

fn coords(numbers: &[f64], dims: usize) -> Result<Vec<Coord>> {
    if (numbers.chunks(dims)).any(|c| !(c[0].is_finite() && c[1].is_finite())) {
        return non_finite();
    }
    Ok((numbers.chunks(dims))
        .map(|c| Coord { x: c[0], y: c[1] })
        .collect())
}

impl Blade {
    fn read(&mut self, shape: &Shape) -> Result<()> {
        self.of_points |= [POINT, MULTIPOINT].contains(&shape.kind);
        self.areas |= [POLYGON, MULTIPOLYGON].contains(&shape.kind);
        match &shape.body {
            _ if shape.kind == COLLECTION => {
                return value_err!("ST_Split takes no collection as the geometry that cuts");
            }
            Body::Coords(numbers) if shape.kind == POINT => {
                self.points.extend(coords(numbers, shape.dims())?);
            }
            Body::Coords(numbers) => self.lines.push(coords(numbers, shape.dims())?),
            Body::Rings(rings) => {
                for ring in rings {
                    self.lines.push(coords(ring, shape.dims())?);
                }
            }
            Body::Parts(parts) => parts.iter().try_for_each(|part| self.read(part))?,
        }
        Ok(())
    }
}

/// The place of `p` on the segment as a fraction of it, when `p` is on the segment: the area
/// between `p` and the segment is zero in the numbers of the computer, so a point that is off
/// the segment by less than rounding is on it.
fn on(p: Coord, from: Coord, to: Coord) -> Option<f64> {
    if p == from {
        return Some(0.0);
    }
    if p == to {
        return Some(1.0);
    }
    let along = to - from;
    let scale = along.x.abs().max(along.y.abs());
    if !(scale > 0.0 && scale.is_finite()) {
        return None;
    }
    // Scale down only for huge segments so normal coordinates stay exact while large ones
    // avoid squared-norm overflow.
    let s = if scale > 1e150 { scale } else { 1.0 };
    let (ax, ay) = (along.x / s, along.y / s);
    let (px, py) = ((p.x - from.x) / s, (p.y - from.y) / s);
    let length = ax * ax + ay * ay;
    let t = (px * ax + py * ay) / length;
    let area = -py * ax + px * ay;
    ((0.0..=1.0).contains(&t) && area == 0.0).then_some(t)
}

/// The pieces of a line of `dims` numbers for a point, which the blade cuts at the points
/// where it meets the line. The pieces have no point that repeats the point before it. A line
/// that a blade of points or an empty blade does not cut stays as it is.
fn cut_line(numbers: &[f64], dims: usize, blade: &Blade) -> Result<Vec<Vec<f64>>> {
    let all = coords(numbers, dims)?;
    let kept: Vec<usize> = (0..all.len())
        .filter(|i| *i == 0 || all[*i] != all[*i - 1])
        .collect();
    let line: Vec<Coord> = kept.iter().map(|i| all[*i]).collect();
    // Each cut: the segment, the fraction of it, and the x and the y of the cut.
    let mut cuts: Vec<(usize, f64, Coord)> = Vec::new();
    // A point cuts the first segment that it is on.
    for p in &blade.points {
        let places = line.windows(2).enumerate();
        cuts.extend(
            places
                .filter_map(|(i, pair)| on(*p, pair[0], pair[1]).map(|t| (i, t, *p)))
                .next(),
        );
    }
    for (i, pair) in line.windows(2).enumerate() {
        let (from, along) = (pair[0], pair[1] - pair[0]);
        let segment = Line::new(pair[0], pair[1]);
        for edge in blade.lines.iter().flat_map(|line| line.windows(2)) {
            if edge[0] == edge[1] {
                continue;
            }
            let met = match line_intersection(segment, Line::new(edge[0], edge[1])) {
                Some(LineIntersection::SinglePoint { intersection, .. }) => intersection,
                Some(LineIntersection::Collinear { intersection })
                    if intersection.start == intersection.end =>
                {
                    intersection.start
                }
                Some(LineIntersection::Collinear { .. }) => {
                    return value_err!(
                        "ST_Split takes a geometry that cuts and shares no length with the line"
                    );
                }
                None => continue,
            };
            let t = match along.x.abs() >= along.y.abs() {
                true => (met.x - from.x) / along.x,
                false => (met.y - from.y) / along.y,
            };
            let t = match met {
                met if met == pair[0] => 0.0,
                met if met == pair[1] => 1.0,
                _ => t.clamp(0.0, 1.0),
            };
            cuts.push((i, t, met));
        }
    }
    // A cut at the end of a segment is a cut at the start of the next.
    let last = line.len().saturating_sub(2);
    for cut in &mut cuts {
        if cut.1 == 1.0 && cut.0 < last {
            *cut = (cut.0 + 1, 0.0, cut.2);
        }
    }
    cuts.retain(|cut| !(cut.0 == 0 && cut.1 == 0.0 || cut.0 == last && cut.1 == 1.0));
    cuts.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    cuts.dedup_by(|a, b| (a.0, a.1) == (b.0, b.1));
    let meets = blade.lines.iter().any(|line| !line.is_empty());
    if cuts.is_empty() && !meets {
        return Ok(vec![numbers.to_vec()]);
    }
    if line.len() < 2 {
        return Ok(vec![Vec::new()]);
    }

    let point = |i: usize| &numbers[kept[i] * dims..(kept[i] + 1) * dims];
    let mut pieces = Vec::new();
    let mut piece: Vec<f64> = Vec::new();
    let mut cuts = cuts.into_iter().peekable();
    for i in 0..line.len() {
        // A cut at a point of the line ends a piece at the point.
        let at_point = cuts.next_if(|cut| cut.0 == i && cut.1 == 0.0).is_some();
        piece.extend(point(i));
        if at_point {
            pieces.push(std::mem::replace(&mut piece, point(i).to_vec()));
        }
        while let Some((_, t, met)) = cuts.next_if(|cut| cut.0 == i) {
            let (from, to) = (point(i), point(i + 1));
            let rest = (2..dims).map(|n| from[n] + (to[n] - from[n]) * t);
            let cut: Vec<f64> = [met.x, met.y].into_iter().chain(rest).collect();
            piece.extend(&cut);
            pieces.push(std::mem::replace(&mut piece, cut));
        }
    }
    pieces.push(piece);
    Ok(pieces)
}

/// The part of the segment inside the box, or `None` when the segment is outside. An end of
/// the part that is not an end of the segment is on a side of the box.
fn clipped(from: Coord, to: Coord, [x0, y0, x1, y1]: [f64; 4]) -> Option<[Coord; 2]> {
    let along = to - from;
    // The fraction of the segment at which it enters and leaves, and the side there.
    let (mut enter, mut leave) = ((0.0_f64, None), (1.0_f64, None));
    let sides = [
        (-along.x, from.x - x0, (true, x0)),
        (along.x, x1 - from.x, (true, x1)),
        (-along.y, from.y - y0, (false, y0)),
        (along.y, y1 - from.y, (false, y1)),
    ];
    for (rate, room, side) in sides {
        if rate == 0.0 {
            if room < 0.0 {
                return None;
            }
        } else if rate < 0.0 {
            if room / rate > enter.0 {
                enter = (room / rate, Some(side));
            }
        } else if room / rate < leave.0 {
            leave = (room / rate, Some(side));
        }
    }
    let at = |end: Coord, side: Option<(bool, f64)>| match side {
        None => end,
        Some((true, x)) => Coord {
            x,
            y: (from.y + (x - from.x) * (along.y / along.x)).clamp(y0, y1),
        },
        Some((false, y)) => Coord {
            x: (from.x + (y - from.y) * (along.x / along.y)).clamp(x0, x1),
            y,
        },
    };
    (enter.0 <= leave.0).then(|| [at(from, enter.1), at(to, leave.1)])
}

/// The polygons that the lines of the blade cut a polygon into, as the rings of each, or
/// `None` when the lines do not cut the polygon.
fn cut_polygon(rings: &[Vec<Coord>], blade: &Blade) -> Option<Vec<Vec<Vec<Coord>>>> {
    let outer = rings.first().filter(|outer| outer.len() > 3)?;
    let rings: Vec<&Vec<Coord>> = rings.iter().filter(|ring| ring.len() > 3).collect();
    let line = |ring: &Vec<Coord>| LineString::new(ring.clone());
    let area = Polygon::new(
        line(outer),
        rings[1..].iter().map(|ring| line(ring)).collect(),
    );
    let ends = |f: fn(f64, f64) -> f64, start: f64, of: fn(&Coord) -> f64| {
        outer.iter().map(of).fold(start, f)
    };
    let (x0, x1) = (
        ends(f64::min, f64::INFINITY, |c| c.x),
        ends(f64::max, f64::NEG_INFINITY, |c| c.x),
    );
    let (y0, y1) = (
        ends(f64::min, f64::INFINITY, |c| c.y),
        ends(f64::max, f64::NEG_INFINITY, |c| c.y),
    );
    let extent = (x1 - x0).max(y1 - y0);
    if !(extent > 0.0 && extent.is_finite()) {
        return None;
    }
    // The slicer computes on a grid over the box of the polygon and the lines together, so the
    // lines keep only their parts near the polygon.
    let near = [
        x0 - extent / 8.0,
        y0 - extent / 8.0,
        x1 + extent / 8.0,
        y1 + extent / 8.0,
    ];
    // Each segment of the lines, and its part near the polygon.
    let edges = (blade.lines.iter()).flat_map(|line| line.windows(2));
    let lines: Vec<([Coord; 2], [Coord; 2])> = edges
        .filter_map(|edge| Some(([edge[0], edge[1]], clipped(edge[0], edge[1], near)?)))
        .filter(|(_, part)| part[0] != part[1])
        .filter(|(whole, _)| area.intersects(&Line::new(whole[0], whole[1])))
        .collect();
    if lines.is_empty() {
        return None;
    }
    let open = |ring: &&Vec<Coord>| -> Vec<[f64; 2]> {
        let ring = match ring.first() == ring.last() {
            true => &ring[..ring.len() - 1],
            false => &ring[..],
        };
        ring.iter().map(|c| [c.x, c.y]).collect()
    };
    let shape: Vec<Vec<[f64; 2]>> = rings.iter().map(open).collect();
    // A few steps of the grid of the slicer, capped below half the shortest polygon edge so
    // snapping cannot collapse distinct corners of thin features onto each other.
    let min_edge = rings
        .iter()
        .flat_map(|ring| ring.windows(2))
        .map(|pair| (pair[1].x - pair[0].x).hypot(pair[1].y - pair[0].y))
        .filter(|&d| d > 0.0)
        .fold(f64::INFINITY, f64::min);
    let reach = (extent * 1e-8).min(min_edge * 0.4);
    // A corner of the polygon that a segment of a line goes through is a point of the segment,
    // so that the slicer cuts the polygon at the corner.
    let through = |[from, to]: &[Coord; 2]| -> Vec<[f64; 2]> {
        let along = *to - *from;
        let length = along.x.hypot(along.y);
        if !(length > 0.0 && length.is_finite()) {
            return vec![[from.x, from.y], [to.x, to.y]];
        }
        let (ux, uy) = (along.x / length, along.y / length);
        let corners = rings.iter().flat_map(|ring| ring.iter());
        let mut corners: Vec<(f64, Coord)> = corners
            .filter_map(|corner| {
                let to_corner = *corner - *from;
                let t = (to_corner.x * ux + to_corner.y * uy) / length;
                let off = (to_corner.x * uy - to_corner.y * ux).abs();
                (t > 0.0 && t < 1.0 && off <= reach).then_some((t, *corner))
            })
            .collect();
        corners.sort_by(|a, b| a.0.total_cmp(&b.0));
        corners.dedup();
        let points = [*from].into_iter().chain(corners.into_iter().map(|c| c.1));
        points.chain([*to]).map(|c| [c.x, c.y]).collect()
    };
    let paths: Vec<Vec<[f64; 2]>> = lines.iter().map(|(_, part)| through(part)).collect();
    let pieces = shape.slice_by(&paths, FillRule::EvenOdd);

    // The slicer gives points on its grid. A point of a piece is a point of the polygon, a
    // point of a line, or a point where two of their segments meet: each point moves to the
    // nearest of those, when one is within a few steps of the grid.
    let mut places: Vec<Coord> = rings.iter().flat_map(|ring| ring.iter()).copied().collect();
    let ends = lines.iter().flat_map(|(whole, _)| whole);
    places.extend(ends.filter(|end| area.intersects(*end)));
    let sides: Vec<[Coord; 2]> = (rings.iter())
        .flat_map(|ring| ring.windows(2).map(|pair| [pair[0], pair[1]]))
        .filter(|side| side[0] != side[1])
        .collect();
    let wholes: Vec<[Coord; 2]> = lines.iter().map(|(whole, _)| *whole).collect();
    let boxes_apart = |a: &[Coord; 2], b: &[Coord; 2]| {
        a[0].x.max(a[1].x) < b[0].x.min(b[1].x)
            || b[0].x.max(b[1].x) < a[0].x.min(a[1].x)
            || a[0].y.max(a[1].y) < b[0].y.min(b[1].y)
            || b[0].y.max(b[1].y) < a[0].y.min(a[1].y)
    };
    for (i, line) in wholes.iter().enumerate() {
        for other in sides.iter().chain(&wholes[i + 1..]) {
            if boxes_apart(line, other) {
                continue;
            }
            let (a, b) = (Line::new(line[0], line[1]), Line::new(other[0], other[1]));
            if let Some(LineIntersection::SinglePoint { intersection, .. }) =
                line_intersection(a, b)
            {
                places.push(intersection);
            }
        }
    }
    places.sort_by(|a, b| a.x.total_cmp(&b.x));
    let exact = |[x, y]: [f64; 2]| {
        let from = places.partition_point(|place| place.x < x - reach);
        (places[from..].iter())
            .take_while(|place| place.x <= x + reach)
            .map(|place| ((place.x - x).hypot(place.y - y), *place))
            .filter(|(distance, _)| *distance <= reach)
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map_or(Coord { x, y }, |(_, place)| place)
    };
    let close_ring = |mut ring: Vec<Coord>| {
        ring.dedup();
        while ring.len() > 1 && ring.first() == ring.last() {
            ring.pop();
        }
        ring.extend(ring.first().copied());
        ring
    };
    let ring = |path: Vec<[f64; 2]>| {
        let snapped = close_ring(path.iter().copied().map(exact).collect());
        if snapped.len() > 3 {
            return snapped;
        }
        // If snapping collapsed a valid thin ring below 4 points, keep the unsnapped vertices.
        close_ring(path.into_iter().map(|[x, y]| Coord { x, y }).collect())
    };
    let polygon = |paths: Vec<Vec<[f64; 2]>>| -> Vec<Vec<Coord>> {
        let rings = paths.into_iter().map(ring);
        rings.filter(|ring| ring.len() > 3).collect()
    };
    let polygons = pieces.into_iter().map(polygon);
    let polygons: Vec<_> = polygons.filter(|rings| !rings.is_empty()).collect();
    (polygons.len() > 1).then_some(polygons)
}

/// Appends the pieces of `shape` to `pieces`.
fn split(shape: Shape, blade: &Blade, pieces: &mut Vec<Shape>) -> Result<()> {
    let (dims, z, m) = (shape.dims(), shape.z, shape.m);
    match shape.body {
        Body::Coords(_) if shape.kind == POINT => {
            return value_err!("ST_Split takes a line or a polygon to cut, and not a point");
        }
        Body::Parts(_) if shape.kind == MULTIPOINT => {
            return value_err!("ST_Split takes a line or a polygon to cut, and not a point");
        }
        Body::Coords(numbers) => {
            for piece in cut_line(&numbers, dims, blade)? {
                let body = Body::Coords(piece);
                pieces.push(Shape {
                    kind: LINE,
                    z,
                    m,
                    body,
                });
            }
        }
        Body::Rings(rings) => {
            if blade.of_points || blade.areas {
                return value_err!("ST_Split takes a line to cut a polygon");
            }
            let xy = rings.iter().map(|ring| coords(ring, dims));
            let xy = xy.collect::<Result<Vec<_>>>()?;
            match cut_polygon(&xy, blade) {
                Some(polygons) => pieces.extend(polygons.into_iter().map(|rings| {
                    let numbers = |ring: Vec<Coord>| ring.iter().flat_map(|c| [c.x, c.y]).collect();
                    let body = Body::Rings(rings.into_iter().map(numbers).collect());
                    Shape {
                        kind: POLYGON,
                        z: false,
                        m: false,
                        body,
                    }
                })),
                None if rings.iter().all(Vec::is_empty) => {}
                None => {
                    let body = Body::Rings(rings);
                    pieces.push(Shape {
                        kind: POLYGON,
                        z,
                        m,
                        body,
                    });
                }
            }
        }
        Body::Parts(parts) => {
            for part in parts {
                split(part, blade, pieces)?;
            }
        }
    }
    Ok(())
}

/// The pieces of the first geometry that the second cuts, as a collection.
pub(super) fn st_split(arrays: &[ArrayRef], rows: usize) -> Result<ArrayRef> {
    let mut out = BinaryViewBuilder::with_capacity(rows);
    let mut result = Vec::new();
    for i in 0..rows {
        let (Some(input), Some(by)) = (bytes(&arrays[0], i), bytes(&arrays[1], i)) else {
            out.append_null();
            continue;
        };
        let mut blade = Blade::default();
        blade.read(&Shape::of(by)?)?;
        let mut pieces = Vec::new();
        split(Shape::of(input)?, &blade, &mut pieces)?;
        // A polygon that the blade cuts has an x and a y only, and then so has each piece.
        let (z, m) = match pieces
            .iter()
            .all(|piece| (piece.z, piece.m) == (pieces[0].z, pieces[0].m))
        {
            true => pieces
                .first()
                .map_or((false, false), |piece| (piece.z, piece.m)),
            false => (false, false),
        };
        let pieces = pieces.into_iter().map(|piece| piece.with_form(z, m));
        let collection = Shape {
            kind: COLLECTION,
            z,
            m,
            body: Body::Parts(pieces.collect()),
        };
        result.clear();
        collection.write(&mut result);
        out.append_value(&result);
    }
    Ok(Arc::new(out.finish()))
}
