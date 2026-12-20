//! Geometries of every kind together, one without another, and what is in one of two only. A
//! result has the areas of the polygons, the pieces of the lines that no area covers, and the
//! points that no area and no line covers. A line is cut where it meets a line or a ring of
//! the geometries, and a point does not cut a line. The results have an x and a y only.

use geo::{
    algorithm::bool_ops::unary_union,
    orient::{Direction, Orient},
    BooleanOps, Intersects,
};
use geo_types::{Coord, MultiLineString, MultiPolygon, Point, Polygon};

use super::intersection::{order, shared, tidy, Keep, Parts, Segment, Segments, Side};

/// A function of two geometries.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Overlay {
    Union,
    Difference,
    SymDifference,
}

/// The polygons and the lines of sides, which cover pieces of a lower dimension.
struct Cover {
    areas: MultiPolygon,
    lines: MultiLineString,
    /// The places of the lines of one point of each side.
    dots: Vec<Vec<Coord>>,
}

impl Cover {
    fn of(sides: &[&Side]) -> Self {
        let areas = sides.iter().flat_map(|side| side.areas.iter().cloned());
        let lines = sides.iter().flat_map(|side| side.lines.iter());
        let dots = |side: &&Side| {
            let single = side.lines.iter().filter(|line| line.0.len() == 1);
            single.map(|line| line.0[0]).collect()
        };
        Self {
            dots: sides.iter().map(dots).collect(),
            areas: MultiPolygon(areas.collect()),
            // A line of one point covers nothing.
            lines: MultiLineString(lines.filter(|line| line.0.len() > 1).cloned().collect()),
        }
    }

    fn has(&self, c: Coord) -> bool {
        let point = Point(c);
        self.areas.intersects(&point) || self.lines.intersects(&point)
    }
}

/// The polygons of a side as one area. The polygons of a collection can overlap, and the
/// operations of two areas take polygons that do not.
fn joined(side: &Side) -> MultiPolygon {
    match side.gathered && side.areas.len() > 1 {
        true => together(side.areas.clone()),
        false => MultiPolygon(side.areas.clone()),
    }
}

/// The area of polygons that can overlap. The union reads the direction of a ring: a hole
/// goes against its polygon.
fn together(polygons: Vec<Polygon>) -> MultiPolygon {
    let oriented: Vec<Polygon> = (polygons.iter())
        .map(|polygon| polygon.orient(Direction::Default))
        .collect();
    unary_union(&oriented)
}

/// Adds to `pieces` the pieces of the lines of side `from` that no polygon of the sides covers
/// and that do not lie along a segment that `covers` tells. A line of one point at a place of
/// `without` is left out.
fn free(
    segments: &Segments,
    cover: &Cover,
    from: usize,
    covers: &dyn Fn(&Segment) -> bool,
    without: &[Coord],
    pieces: &mut Vec<Vec<Coord>>,
) {
    let mut nodes = Vec::new();
    for (id, (side, path, ring)) in segments.paths.iter().enumerate() {
        if *side != from || *ring {
            continue;
        }
        match path {
            // A line of one point stays where no polygon and no line covers it.
            [point] if !cover.has(*point) && !without.contains(point) => {
                pieces.push(vec![*point, *point])
            }
            [_] => {}
            _ => shared(
                segments,
                id,
                covers,
                Keep::Free,
                &cover.areas,
                &mut nodes,
                pieces,
            ),
        }
    }
}

/// The points of a side that no polygon and no line of the sides covers, and that are
/// not points of `without`.
fn loose(side: &Side, cover: &Cover, without: &[Coord], points: &mut Vec<Coord>) {
    let kept = |c: &&Coord| !cover.has(**c) && !without.contains(*c);
    points.extend(side.points.iter().filter(kept));
}

fn sorted(mut points: Vec<Coord>) -> Vec<Coord> {
    points.sort_by(order);
    points.dedup();
    points
}

/// The sides together. `join` joins the polygons also when the sides have only one.
pub(super) fn union(sides: &[&Side], join: bool) -> Parts {
    let areas: Vec<Polygon> = (sides.iter())
        .flat_map(|side| side.areas.iter().cloned())
        .collect();
    let cover = Cover::of(sides);
    let segments = Segments::of(sides);
    let mut lines = Vec::new();
    // A line that two lines share comes from each, and occurs once.
    let covers = |segment: &Segment| segment.ring;
    for from in 0..sides.len() {
        free(&segments, &cover, from, &covers, &[], &mut lines);
    }
    tidy(&mut lines);
    // A line of one point covers a point at its place.
    let dots = cover.dots.concat();
    let mut points = Vec::new();
    for side in sides {
        loose(side, &cover, &dots, &mut points);
    }
    let polygons = match areas.len() > 1 || (join && !areas.is_empty()) {
        true => together(areas).0,
        false => areas,
    };
    Parts {
        polygons,
        lines,
        points: sorted(points),
    }
}

/// The part of `a` that is not in `b`, or with `both` the part of each that is not in the
/// other.
fn apart(a: &Side, b: &Side, both: bool) -> Parts {
    let sides = [a, b];
    let cover = Cover::of(&sides);
    let segments = Segments::of(&sides);
    let (mut lines, mut points) = (Vec::new(), Vec::new());
    for (from, side) in sides.iter().enumerate().take(1 + usize::from(both)) {
        let other = sides[1 - from];
        let covers = |segment: &Segment| segment.side != from || segment.ring;
        // The points and the lines of one point of the other side.
        let places = [&other.points[..], &cover.dots[1 - from][..]].concat();
        free(&segments, &cover, from, &covers, &places, &mut lines);
        let places = [&places[..], &cover.dots[from][..]].concat();
        loose(side, &cover, &places, &mut points);
    }
    tidy(&mut lines);
    let (areas_a, areas_b) = (joined(a), joined(b));
    let polygons = match (areas_a.0.is_empty(), areas_b.0.is_empty(), both) {
        (_, true, _) => areas_a,
        (true, false, true) => areas_b,
        (true, false, false) => areas_a,
        (false, false, true) => areas_a.xor(&areas_b),
        (false, false, false) => areas_a.difference(&areas_b),
    };
    Parts {
        polygons: polygons.0,
        lines,
        points: sorted(points),
    }
}

/// The result of `overlay` of two geometries with points.
pub(super) fn overlay(overlay: Overlay, a: &Side, b: &Side) -> Parts {
    match overlay {
        Overlay::Union => union(&[a, b], false),
        Overlay::Difference => apart(a, b, false),
        Overlay::SymDifference => apart(a, b, true),
    }
}
