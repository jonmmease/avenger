//! The part that two geometries share, each piece in its own dimension: the areas of their
//! polygons, the lines along which a line of one lies in the other, and the points where they
//! only touch. A piece that a piece of a higher dimension covers is left out.

use geo::{
    line_intersection::{line_intersection, LineIntersection},
    orient::{Direction, Orient},
    BooleanOps, Distance, Euclidean, Intersects,
};
use geo_types::{Coord, Geometry, Line, LineString, MultiPolygon, Point, Polygon};

use super::wkb::{self, COLLECTION, LINE, POINT, POLYGON};

/// The pieces of a result: polygons, lines and points.
#[derive(Default)]
pub(super) struct Parts {
    polygons: Vec<Polygon>,
    lines: Vec<Vec<Coord>>,
    points: Vec<Coord>,
}

/// The parts of one geometry by dimension, with its collections and multi geometries taken
/// apart.
#[derive(Default)]
struct Side {
    points: Vec<Coord>,
    lines: Vec<LineString>,
    areas: Vec<Polygon>,
}

impl Side {
    fn add(&mut self, geometry: &Geometry) {
        match geometry {
            Geometry::Point(point) => self.points.push(point.0),
            Geometry::MultiPoint(points) => self.points.extend(points.iter().map(|p| p.0)),
            Geometry::LineString(line) => self.lines.push(line.clone()),
            Geometry::MultiLineString(lines) => self.lines.extend(lines.iter().cloned()),
            Geometry::Polygon(polygon) => self.areas.push(polygon.clone()),
            Geometry::MultiPolygon(polygons) => self.areas.extend(polygons.iter().cloned()),
            Geometry::GeometryCollection(parts) => parts.iter().for_each(|part| self.add(part)),
            // Well-known binary has none of the other values.
            _ => {}
        }
    }

    /// The lines and the rings of the side, each with whether it is a ring.
    fn paths(&self) -> impl Iterator<Item = (&[Coord], bool)> {
        let rings = (self.areas.iter())
            .flat_map(|polygon| std::iter::once(polygon.exterior()).chain(polygon.interiors()));
        (self.lines.iter().map(|line| (line.0.as_slice(), false)))
            .chain(rings.map(|ring| (ring.0.as_slice(), true)))
    }

    /// The segments of the paths, each with the index of its path and its place in the path.
    fn segments(&self) -> Vec<(usize, usize, Line)> {
        (self.paths().enumerate())
            .flat_map(|(path, (coords, _))| {
                (coords.windows(2).enumerate())
                    .map(move |(at, pair)| (path, at, Line::new(pair[0], pair[1])))
            })
            .filter(|segment| segment.2.start != segment.2.end)
            .collect()
    }
}

/// Whether the boxes of two segments meet.
fn near(a: &Line, b: &Line) -> bool {
    let apart =
        |a0: f64, a1: f64, b0: f64, b1: f64| a0.max(a1) < b0.min(b1) || b0.max(b1) < a0.min(a1);
    !apart(a.start.x, a.end.x, b.start.x, b.end.x) && !apart(a.start.y, a.end.y, b.start.y, b.end.y)
}

/// The place of `point` along `segment`, from 0 at its start to 1 at its end.
fn along(segment: &Line, point: Coord) -> f64 {
    if point == segment.start {
        return 0.0;
    }
    if point == segment.end {
        return 1.0;
    }
    let (d, p) = (segment.delta(), point - segment.start);
    (p.x * d.x + p.y * d.y) / (d.x * d.x + d.y * d.y)
}

/// Adds to `pieces` the parts of path `id` of a side that lie in the other side: along its
/// lines and the edges of its polygons, and for a line inside its polygons. A piece ends where
/// a segment of the other side meets the path, which `nodes` collects, and where another
/// segment of its own side does, and not at the other points of the path.
fn shared(
    (id, path, ring): (usize, &[Coord], bool),
    own: &[(usize, usize, Line)],
    other: &[(usize, usize, Line)],
    inside: &MultiPolygon,
    nodes: &mut Vec<Coord>,
    pieces: &mut Vec<Vec<Coord>>,
) {
    let last = path.len().saturating_sub(2);
    let first = pieces.len();
    let mut current: Vec<Coord> = Vec::new();
    let mut starts_plain = false;
    for (index, pair) in path.windows(2).enumerate() {
        let segment = Line::new(pair[0], pair[1]);
        if segment.start == segment.end {
            continue;
        }
        let mut cuts: Vec<(f64, Coord)> = Vec::new();
        let mut overlaps: Vec<(f64, f64)> = Vec::new();
        for (_, _, line) in other.iter().filter(|line| near(&segment, &line.2)) {
            match line_intersection(segment, *line) {
                Some(LineIntersection::SinglePoint { intersection, .. }) => {
                    cuts.push((along(&segment, intersection), intersection));
                }
                Some(LineIntersection::Collinear { intersection }) => {
                    let ends =
                        [intersection.start, intersection.end].map(|c| (along(&segment, c), c));
                    overlaps.push((ends[0].0.min(ends[1].0), ends[0].0.max(ends[1].0)));
                    cuts.extend(ends);
                }
                None => {}
            }
        }
        nodes.extend(cuts.iter().map(|cut| cut.1));
        // A segment before or after this one in the path meets it at their shared point, which
        // is no node.
        let apart = |path: usize, at: usize| {
            let next =
                at.abs_diff(index) == 1 || (ring && at.min(index) == 0 && at.max(index) == last);
            path != id || !(at == index || next)
        };
        for (_, _, line) in
            (own.iter()).filter(|line| apart(line.0, line.1) && near(&segment, &line.2))
        {
            match line_intersection(segment, *line) {
                Some(LineIntersection::SinglePoint { intersection, .. }) => {
                    cuts.push((along(&segment, intersection), intersection));
                }
                Some(LineIntersection::Collinear { intersection }) => {
                    cuts.extend(
                        [intersection.start, intersection.end].map(|c| (along(&segment, c), c)),
                    );
                }
                None => {}
            }
        }
        cuts.sort_by(|a, b| a.0.total_cmp(&b.0));
        cuts.dedup_by(|a, b| a.1 == b.1);
        // The stops of the segment: its ends and its cuts, each with whether it is a node.
        let mut stops = vec![(0.0, segment.start, false)];
        for (t, at) in cuts {
            match stops.last_mut() {
                Some(last) if last.1 == at => last.2 = true,
                _ => stops.push((t, at, true)),
            }
        }
        match stops.last_mut() {
            Some(last) if last.1 == segment.end => {}
            _ => stops.push((1.0, segment.end, false)),
        }
        if index == 0 {
            starts_plain = !stops[0].2;
        }
        for pair in stops.windows(2) {
            let (from, to) = (pair[0], pair[1]);
            // A node ends the piece before it.
            if from.2 && !current.is_empty() {
                pieces.push(std::mem::take(&mut current));
            }
            let middle = (from.0 + to.0) / 2.0;
            let included = overlaps
                .iter()
                .any(|(t0, t1)| *t0 <= middle && middle <= *t1)
                || (!ring && inside.intersects(&Point((from.1 + to.1) / 2.0)));
            if included {
                if current.is_empty() {
                    current.push(from.1);
                }
                current.push(to.1);
            } else if !current.is_empty() {
                pieces.push(std::mem::take(&mut current));
            }
        }
        if stops.last().is_some_and(|stop| stop.2) && !current.is_empty() {
            pieces.push(std::mem::take(&mut current));
        }
    }
    if current.is_empty() {
        return;
    }
    // The piece at the end of a ring goes on at its start, unless a node is there.
    let joins = ring
        && starts_plain
        && pieces
            .get(first)
            .is_some_and(|piece| piece.first() == current.last());
    if joins {
        current.extend(pieces[first].iter().skip(1));
        pieces[first] = current;
    } else {
        pieces.push(current);
    }
}

fn order(a: &Coord, b: &Coord) -> std::cmp::Ordering {
    a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y))
}

/// The part that `a` and `b` share.
pub(super) fn intersection(a: &Geometry, b: &Geometry) -> Parts {
    let (mut side_a, mut side_b) = (Side::default(), Side::default());
    side_a.add(a);
    side_b.add(b);
    let areas_a = MultiPolygon(side_a.areas.clone());
    let areas_b = MultiPolygon(side_b.areas.clone());
    let (segments_a, segments_b) = (side_a.segments(), side_b.segments());
    let (mut nodes, mut lines) = (Vec::new(), Vec::new());
    for (id, (path, ring)) in side_a.paths().enumerate() {
        let path = (id, path, ring);
        shared(
            path,
            &segments_a,
            &segments_b,
            &areas_b,
            &mut nodes,
            &mut lines,
        );
    }
    for (id, (path, ring)) in side_b.paths().enumerate() {
        let path = (id, path, ring);
        shared(
            path,
            &segments_b,
            &segments_a,
            &areas_a,
            &mut nodes,
            &mut lines,
        );
    }
    let mut areas = match side_a.areas.is_empty() || side_b.areas.is_empty() {
        true => MultiPolygon(Vec::new()),
        // PostGIS turns the outside of a polygon clockwise.
        false => areas_a.intersection(&areas_b).orient(Direction::Reversed),
    };
    exact(&mut areas, &side_a, &side_b, &nodes);
    // A line that both sides share comes from each, in its own direction.
    for line in &mut lines {
        if order(&line[0], &line[line.len() - 1]).is_gt() {
            line.reverse();
        }
    }
    let same = |a: &Vec<Coord>, b: &Vec<Coord>| a == b;
    lines.sort_by(|a, b| {
        (a.iter().zip(b.iter()).map(|(a, b)| order(a, b)))
            .find(|order| order.is_ne())
            .unwrap_or(a.len().cmp(&b.len()))
    });
    lines.dedup_by(|a, b| same(a, b));

    // A piece is covered within a distance that is small beside the coordinates.
    let size = (nodes
        .iter()
        .chain(side_a.points.iter())
        .chain(side_b.points.iter()))
    .chain(lines.iter().flatten())
    .fold(0.0f64, |size, c| size.max(c.x.abs()).max(c.y.abs()));
    let slack = size.max(1.0) * 1e-9;
    let in_areas = |c: Coord| !areas.0.is_empty() && Euclidean.distance(&Point(c), &areas) <= slack;
    lines.retain(|line| {
        let covered = line.iter().all(|c| in_areas(*c))
            && line
                .windows(2)
                .all(|pair| in_areas((pair[0] + pair[1]) / 2.0));
        !covered
    });

    nodes.extend(side_a.points.iter().filter(|c| b.intersects(&Point(**c))));
    nodes.extend(side_b.points.iter().filter(|c| a.intersects(&Point(**c))));
    nodes.sort_by(order);
    nodes.dedup();
    let on_lines = |c: Coord| {
        (lines.iter()).any(|line| Euclidean.distance(&Point(c), &LineString(line.clone())) <= slack)
    };
    nodes.retain(|c| !in_areas(*c) && !on_lines(*c));

    Parts {
        polygons: areas.0,
        lines,
        points: nodes,
    }
}

/// Moves each point of `areas` to its exact place. The overlay computes on a grid, so its
/// points are near their places and not at them. A point of the area that two polygons share
/// is a point of one of them or a point where their edges meet, which `nodes` holds: each point
/// moves to the nearest of those, when one is within the step of the grid.
fn exact(areas: &mut MultiPolygon, a: &Side, b: &Side, nodes: &[Coord]) {
    if areas.0.is_empty() {
        return;
    }
    let rings = (a.paths().chain(b.paths())).filter(|path| path.1);
    let mut places: Vec<Coord> = rings.flat_map(|(ring, _)| ring.iter().copied()).collect();
    places.extend(nodes);
    places.sort_by(order);
    let (least, greatest) = (places[0].x, places[places.len() - 1].x);
    let height = (places.iter()).fold(
        (f64::INFINITY, f64::NEG_INFINITY),
        |(least, greatest), c| (least.min(c.y), greatest.max(c.y)),
    );
    let reach = (greatest - least).max(height.1 - height.0) * 1e-6;
    let nearest = |c: Coord| {
        let from = places.partition_point(|place| place.x < c.x - reach);
        (places[from..].iter())
            .take_while(|place| place.x <= c.x + reach)
            .map(|place| ((place.x - c.x).hypot(place.y - c.y), *place))
            .filter(|(distance, _)| *distance <= reach)
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map_or(c, |(_, place)| place)
    };
    let moved = |ring: &LineString| {
        let mut coords: Vec<Coord> = ring.0.iter().map(|c| nearest(*c)).collect();
        coords.dedup();
        LineString(coords)
    };
    for polygon in &mut areas.0 {
        let holes = polygon.interiors().iter().map(moved);
        *polygon = Polygon::new(
            moved(polygon.exterior()),
            holes.filter(|ring| ring.0.len() > 3).collect(),
        );
    }
    areas.0.retain(|polygon| polygon.exterior().0.len() > 3);
}

fn pairs(coords: &[Coord]) -> impl ExactSizeIterator<Item = (f64, f64)> + '_ {
    coords.iter().map(|c| (c.x, c.y))
}

impl Parts {
    fn polygon(out: &mut Vec<u8>, polygon: &Polygon) {
        wkb::put_header(out, POLYGON, false, false);
        wkb::put_count(out, 1 + polygon.interiors().len());
        for ring in std::iter::once(polygon.exterior()).chain(polygon.interiors()) {
            wkb::put_ring(out, pairs(&ring.0));
        }
    }

    /// Appends the result as PostGIS types it: one piece as itself, pieces of one dimension as
    /// a multi geometry, and pieces of several as a collection. A result without pieces is the
    /// empty geometry of the lesser of the dimensions of the two inputs.
    pub(super) fn write(&self, out: &mut Vec<u8>, a: Option<u8>, b: Option<u8>) {
        let counts = [self.points.len(), self.lines.len(), self.polygons.len()];
        let kinds = [POINT, LINE, POLYGON];
        let total: usize = counts.iter().sum();
        if total == 0 {
            let kind = match a.zip(b) {
                Some((a, b)) => kinds[usize::from(a.min(b))],
                None => COLLECTION,
            };
            return wkb::put_empty(out, kind);
        }
        if total > 1 {
            let kind = match counts.iter().position(|count| *count == total) {
                Some(dimension) => kinds[dimension] + 3,
                None => COLLECTION,
            };
            wkb::put_header(out, kind, false, false);
            wkb::put_count(out, total);
        }
        for polygon in &self.polygons {
            Self::polygon(out, polygon);
        }
        for line in &self.lines {
            wkb::put_line(out, pairs(line));
        }
        for point in &self.points {
            wkb::put_point(out, point.x, point.y);
        }
    }
}
