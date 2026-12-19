//! `ST_Split`: the pieces of a line or of a polygon that another geometry cuts.

use std::sync::Arc;

use datafusion::{
    arrow::array::{ArrayRef, BinaryViewBuilder},
    common::Result,
};
use geo::line_intersection::{line_intersection, LineIntersection};
use geo_types::{Coord, Line};
use i_overlay::{core::fill_rule::FillRule, float::slice::FloatSlice};

use super::{
    kernel::bytes,
    shape::{Body, Shape},
    wkb::{COLLECTION, LINE, MULTIPOINT, POINT, POLYGON},
};
use crate::library::error::value_err;

/// What cuts: the points of a point blade, or the lines of a line blade and the rings of a
/// polygon blade.
#[derive(Default)]
struct Blade {
    points: Vec<Coord>,
    lines: Vec<Vec<Coord>>,
    /// Whether the blade is of polygons.
    areas: bool,
}

fn coords(numbers: &[f64], dims: usize) -> Result<Vec<Coord>> {
    if (numbers.chunks(dims)).any(|c| !(c[0].is_finite() && c[1].is_finite())) {
        return value_err!("the geometry has a coordinate that is NaN or infinite");
    }
    Ok((numbers.chunks(dims))
        .map(|c| Coord { x: c[0], y: c[1] })
        .collect())
}

impl Blade {
    fn read(&mut self, shape: &Shape) -> Result<()> {
        match &shape.body {
            _ if shape.kind == COLLECTION => {
                return value_err!("ST_Split takes no collection as the geometry that cuts");
            }
            Body::Coords(numbers) if shape.kind == POINT => {
                self.points.extend(coords(numbers, shape.dims())?);
            }
            Body::Coords(numbers) => self.lines.push(coords(numbers, shape.dims())?),
            Body::Rings(rings) => {
                self.areas = true;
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
    let along = to - from;
    let length = along.x * along.x + along.y * along.y;
    if length == 0.0 {
        return None;
    }
    let t = ((p.x - from.x) * along.x + (p.y - from.y) * along.y) / length;
    let area = (from.y - p.y) * along.x - (from.x - p.x) * along.y;
    match p {
        p if p == from => Some(0.0),
        p if p == to => Some(1.0),
        _ => ((0.0..=1.0).contains(&t) && area == 0.0).then_some(t),
    }
}

/// The pieces of a line of `dims` numbers for a point, which the blade cuts at the points
/// where it meets the line.
fn cut_line(numbers: &[f64], dims: usize, blade: &Blade) -> Result<Vec<Vec<f64>>> {
    let line = coords(numbers, dims)?;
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
        if pair[0] == pair[1] {
            continue;
        }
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
            let along = pair[1] - pair[0];
            let t = match along.x.abs() >= along.y.abs() {
                true => (met.x - pair[0].x) / along.x,
                false => (met.y - pair[0].y) / along.y,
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
    cuts.sort_by(|a, b| (a.0, a.1).partial_cmp(&(b.0, b.1)).expect("numbers"));
    cuts.dedup_by(|a, b| (a.0, a.1) == (b.0, b.1));

    let point = |i: usize| &numbers[i * dims..(i + 1) * dims];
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

/// The part of the segment inside the box, or `None` when the segment is outside.
fn clipped(from: Coord, to: Coord, [x0, y0, x1, y1]: [f64; 4]) -> Option<[Coord; 2]> {
    let along = to - from;
    let (mut enter, mut leave) = (0.0_f64, 1.0_f64);
    let sides = [
        (-along.x, from.x - x0),
        (along.x, x1 - from.x),
        (-along.y, from.y - y0),
        (along.y, y1 - from.y),
    ];
    for (rate, room) in sides {
        if rate == 0.0 {
            if room < 0.0 {
                return None;
            }
        } else if rate < 0.0 {
            enter = enter.max(room / rate);
        } else {
            leave = leave.min(room / rate);
        }
    }
    let at = |t: f64| match t {
        t if t <= 0.0 => from,
        t if t >= 1.0 => to,
        t => from + along * t,
    };
    (enter <= leave).then(|| [at(enter), at(leave)])
}

/// The polygons that the lines of the blade cut a polygon into, as the rings of each, or
/// `None` when the lines do not cut the polygon.
fn cut_polygon(rings: &[Vec<Coord>], blade: &Blade) -> Option<Vec<Vec<Vec<Coord>>>> {
    let outer = rings.first().filter(|outer| outer.len() > 3)?;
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
        .collect();
    if lines.is_empty() {
        return None;
    }
    let open = |ring: &Vec<Coord>| -> Vec<[f64; 2]> {
        let ring = match ring.first() == ring.last() {
            true => &ring[..ring.len() - 1],
            false => &ring[..],
        };
        ring.iter().map(|c| [c.x, c.y]).collect()
    };
    let shape: Vec<Vec<[f64; 2]>> = rings.iter().map(open).collect();
    let paths: Vec<Vec<[f64; 2]>> = (lines.iter())
        .map(|(_, part)| part.iter().map(|c| [c.x, c.y]).collect())
        .collect();
    let pieces = shape.slice_by(&paths, FillRule::EvenOdd);
    if pieces.len() < 2 {
        return None;
    }

    // The slicer gives points on its grid. A point of a piece is a point of the polygon, a
    // point of a line, or a point where two of their segments meet: each point moves to the
    // nearest of those, when one is within a few steps of the grid.
    let mut places: Vec<Coord> = rings.iter().flatten().copied().collect();
    places.extend(lines.iter().flat_map(|(whole, _)| whole));
    let sides: Vec<[Coord; 2]> = (rings.iter())
        .flat_map(|ring| ring.windows(2).map(|pair| [pair[0], pair[1]]))
        .filter(|side| side[0] != side[1])
        .collect();
    let wholes: Vec<[Coord; 2]> = lines.iter().map(|(whole, _)| *whole).collect();
    for (i, line) in wholes.iter().enumerate() {
        for other in sides.iter().chain(&wholes[i + 1..]) {
            let (a, b) = (Line::new(line[0], line[1]), Line::new(other[0], other[1]));
            if let Some(LineIntersection::SinglePoint { intersection, .. }) =
                line_intersection(a, b)
            {
                places.push(intersection);
            }
        }
    }
    places.sort_by(|a, b| a.x.total_cmp(&b.x));
    let reach = extent * 1e-8;
    let exact = |[x, y]: [f64; 2]| {
        let from = places.partition_point(|place| place.x < x - reach);
        (places[from..].iter())
            .take_while(|place| place.x <= x + reach)
            .map(|place| ((place.x - x).hypot(place.y - y), *place))
            .filter(|(distance, _)| *distance <= reach)
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map_or(Coord { x, y }, |(_, place)| place)
    };
    let ring = |path: Vec<[f64; 2]>| {
        let mut ring: Vec<Coord> = path.into_iter().map(exact).collect();
        ring.dedup();
        ring.extend(ring.first().copied());
        ring
    };
    let polygon = |paths: Vec<Vec<[f64; 2]>>| -> Vec<Vec<Coord>> {
        let rings = paths.into_iter().map(ring);
        rings.filter(|ring| ring.len() > 3).collect()
    };
    let polygons = pieces.into_iter().map(polygon);
    Some(polygons.filter(|rings| !rings.is_empty()).collect())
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
            if !blade.points.is_empty() || blade.areas {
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
