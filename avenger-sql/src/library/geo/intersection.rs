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

/// A coordinate with `0.0` for `-0.0`, so that equal places compare and sort as equal.
fn plain(c: Coord) -> Coord {
    Coord {
        x: c.x + 0.0,
        y: c.y + 0.0,
    }
}

/// A line without the points that repeat the point before them.
fn path(line: &LineString) -> LineString {
    let mut coords: Vec<Coord> = line.0.iter().map(|c| plain(*c)).collect();
    coords.dedup();
    LineString(coords)
}

impl Side {
    fn add(&mut self, geometry: &Geometry) {
        match geometry {
            Geometry::Point(point) => self.points.push(plain(point.0)),
            Geometry::MultiPoint(points) => self.points.extend(points.iter().map(|p| plain(p.0))),
            Geometry::LineString(line) => self.line(line),
            Geometry::MultiLineString(lines) => lines.iter().for_each(|line| self.line(line)),
            Geometry::Polygon(polygon) => self.area(polygon),
            Geometry::MultiPolygon(polygons) => polygons.iter().for_each(|p| self.area(p)),
            Geometry::GeometryCollection(parts) => parts.iter().for_each(|part| self.add(part)),
            // Well-known binary has none of the other values.
            _ => {}
        }
    }

    fn line(&mut self, line: &LineString) {
        if !line.0.is_empty() {
            self.lines.push(path(line));
        }
    }

    fn area(&mut self, polygon: &Polygon) {
        if !polygon.exterior().0.is_empty() {
            let holes = polygon.interiors().iter().map(path).collect();
            self.areas
                .push(Polygon::new(path(polygon.exterior()), holes));
        }
    }

    /// The lines and the rings of the side, each with whether it is a ring.
    fn paths(&self) -> impl Iterator<Item = (&[Coord], bool)> {
        let rings = (self.areas.iter())
            .flat_map(|polygon| std::iter::once(polygon.exterior()).chain(polygon.interiors()));
        (self.lines.iter().map(|line| (line.0.as_slice(), false)))
            .chain(rings.map(|ring| (ring.0.as_slice(), true)))
    }
}

/// A segment of a path of a side.
struct Segment {
    side: usize,
    path: usize,
    at: usize,
    line: Line,
}

/// A path of a side: the index of the side, the points, and whether the path is a ring.
type Path<'a> = (usize, &'a [Coord], bool);

/// The paths of sides and their segments in the order of their least x, so that the segments
/// near another are a short run.
struct Segments<'a> {
    paths: Vec<Path<'a>>,
    sorted: Vec<(f64, Segment)>,
    widest: f64,
}

impl<'a> Segments<'a> {
    fn of(sides: &[&'a Side]) -> Self {
        let paths: Vec<Path> = (sides.iter().enumerate())
            .flat_map(|(side, s)| s.paths().map(move |(coords, ring)| (side, coords, ring)))
            .collect();
        let mut sorted: Vec<(f64, Segment)> = (paths.iter().enumerate())
            .flat_map(|(path, (side, coords, _))| {
                (coords.windows(2).enumerate()).map(move |(at, pair)| {
                    let line = Line::new(pair[0], pair[1]);
                    let side = *side;
                    let segment = Segment {
                        side,
                        path,
                        at,
                        line,
                    };
                    (pair[0].x.min(pair[1].x), segment)
                })
            })
            .collect();
        sorted.sort_by(|a, b| a.0.total_cmp(&b.0));
        let width = |segment: &Segment| (segment.line.end.x - segment.line.start.x).abs();
        let widest = sorted.iter().map(|s| width(&s.1)).fold(0.0, f64::max);
        Self {
            paths,
            sorted,
            widest,
        }
    }

    /// The segments whose boxes meet the box of `line`.
    fn near<'s>(&'s self, line: &'s Line) -> impl Iterator<Item = &'s Segment> {
        let (least, greatest) = (line.start.x.min(line.end.x), line.start.x.max(line.end.x));
        // The bound is below the least x of each segment that reaches `least`, also after the
        // rounding of the width and of the difference.
        let slack = 4.0 * f64::EPSILON * (least.abs() + self.widest);
        let bound = least - self.widest - slack;
        let from = (self.sorted).partition_point(|s| s.0 < bound);
        (self.sorted[from..].iter())
            .take_while(move |s| s.0 <= greatest)
            .map(|s| &s.1)
            .filter(move |segment| near(line, &segment.line))
    }
}

/// Whether the boxes of two segments meet.
fn near(a: &Line, b: &Line) -> bool {
    let apart =
        |a0: f64, a1: f64, b0: f64, b1: f64| a0.max(a1) < b0.min(b1) || b0.max(b1) < a0.min(a1);
    !apart(a.start.x, a.end.x, b.start.x, b.end.x) && !apart(a.start.y, a.end.y, b.start.y, b.end.y)
}

/// The place of `point` along `segment`: its coordinate in the direction in which the segment
/// is longer, with the sign that makes the place grow from the start of the segment to its
/// end. The coordinate is exact, where a part of the length of a long segment is not.
fn along(segment: &Line, point: Coord) -> f64 {
    let d = segment.delta();
    let place = |c: Coord| match d.x.abs() >= d.y.abs() {
        true => c.x * d.x.signum(),
        false => c.y * d.y.signum(),
    };
    place(point).clamp(place(segment.start), place(segment.end))
}

/// Adds to `pieces` the pieces of path `id` that the other side shares: the pieces along the
/// segments of the other side, and those of a line inside the polygons `inside` of the other
/// side. A piece ends where another segment meets the path, and not at the other points of
/// the path. `nodes` collects the points where a segment of the other side meets the path, and
/// `ring_nodes` collects only crossings between polygon rings of the two sides.
fn shared(
    segments: &Segments,
    id: usize,
    inside: &MultiPolygon,
    nodes: &mut Vec<Coord>,
    ring_nodes: &mut Vec<Coord>,
    pieces: &mut Vec<Vec<Coord>>,
) {
    let (side, path, ring) = segments.paths[id];
    let last = path.len().saturating_sub(2);
    let mut current: Vec<Coord> = Vec::new();
    for (index, pair) in path.windows(2).enumerate() {
        let segment = Line::new(pair[0], pair[1]);
        let mut cuts: Vec<(f64, Coord)> = Vec::new();
        let mut overlaps: Vec<(f64, f64)> = Vec::new();
        for other in segments.near(&segment) {
            let own = other.path == id;
            if own && other.at == index {
                continue;
            }
            // A segment before or after this one in the path meets it at their shared point,
            // which is no cut. It cuts where the path turns back along itself.
            let next = own
                && (other.at.abs_diff(index) == 1
                    || (ring && other.at.min(index) == 0 && other.at.max(index) == last));
            let ends = match line_intersection(segment, other.line) {
                Some(LineIntersection::SinglePoint { intersection, .. }) if !next => {
                    vec![intersection]
                }
                Some(LineIntersection::Collinear { intersection })
                    if !next || intersection.start != intersection.end =>
                {
                    let places = [intersection.start, intersection.end].map(|c| along(&segment, c));
                    if other.side != side {
                        overlaps.push((places[0].min(places[1]), places[0].max(places[1])));
                    }
                    vec![intersection.start, intersection.end]
                }
                _ => continue,
            };
            if other.side != side {
                nodes.extend(&ends);
                if ring && segments.paths[other.path].2 {
                    ring_nodes.extend(&ends);
                }
            }
            cuts.extend(ends.into_iter().map(|c| (along(&segment, c), c)));
        }
        cuts.sort_by(|a, b| a.0.total_cmp(&b.0));
        cuts.dedup_by(|a, b| a.1 == b.1);
        // The stops of the segment: its ends and its cuts, each with whether it is a node.
        let mut stops = vec![(along(&segment, segment.start), segment.start, false)];
        for (t, at) in cuts {
            match stops.last_mut() {
                Some(last) if last.1 == at => last.2 = true,
                _ => stops.push((t, at, true)),
            }
        }
        match stops.last_mut() {
            Some(last) if last.1 == segment.end => {}
            _ => stops.push((along(&segment, segment.end), segment.end, false)),
        }
        for pair in stops.windows(2) {
            let (from, to) = (pair[0], pair[1]);
            // A node ends the piece before it.
            if from.2 && !current.is_empty() {
                pieces.push(std::mem::take(&mut current));
            }
            let middle = from.0 / 2.0 + to.0 / 2.0;
            let along = overlaps
                .iter()
                .any(|(t0, t1)| *t0 <= middle && middle <= *t1);
            let within = || inside.intersects(&Point(from.1 / 2.0 + to.1 / 2.0));
            if along || (!ring && within()) {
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
    // A piece of a ring ends before here: its last point is a node, where a segment of the
    // other side that lies along the ring ends.
    if !current.is_empty() {
        pieces.push(current);
    }
}

fn order(a: &Coord, b: &Coord) -> std::cmp::Ordering {
    a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y))
}

/// Turns each line to start at the lesser of its ends, puts the lines in order, and leaves out
/// a line that repeats another. A line that two paths share comes from each, in its own
/// direction.
fn tidy(lines: &mut Vec<Vec<Coord>>) {
    for line in lines.iter_mut() {
        if order(&line[0], &line[line.len() - 1]).is_gt() {
            line.reverse();
        }
    }
    lines.sort_by(|a, b| {
        (a.iter().zip(b.iter()).map(|(a, b)| order(a, b)))
            .find(|order| order.is_ne())
            .unwrap_or(a.len().cmp(&b.len()))
    });
    lines.dedup();
}

/// The part that `a` and `b` share.
pub(super) fn intersection(a: &Geometry, b: &Geometry) -> Parts {
    let (mut side_a, mut side_b) = (Side::default(), Side::default());
    side_a.add(a);
    side_b.add(b);
    let areas_a = MultiPolygon(side_a.areas.clone());
    let areas_b = MultiPolygon(side_b.areas.clone());
    let segments = Segments::of(&[&side_a, &side_b]);
    let (mut nodes, mut ring_nodes, mut lines) = (Vec::new(), Vec::new(), Vec::new());
    for (id, (side, _, _)) in segments.paths.iter().enumerate() {
        let other = [&areas_b, &areas_a][*side];
        shared(
            &segments,
            id,
            other,
            &mut nodes,
            &mut ring_nodes,
            &mut lines,
        );
    }
    let mut areas = match side_a.areas.is_empty() || side_b.areas.is_empty() {
        true => MultiPolygon(Vec::new()),
        // PostGIS turns the outside of a polygon clockwise.
        false => areas_a.intersection(&areas_b).orient(Direction::Reversed),
    };
    exact(&mut areas, &side_a, &side_b, &ring_nodes);
    tidy(&mut lines);

    // A piece is covered within the local rounding tolerance of its own coordinate magnitude.
    let slack = |c: Coord| c.x.abs().max(c.y.abs()).max(1.0) * 1e-13;
    let in_areas =
        |c: Coord| !areas.0.is_empty() && Euclidean.distance(&Point(c), &areas) <= slack(c);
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
        let limit = slack(c);
        lines.iter().any(|line| {
            line.windows(2)
                .any(|pair| Euclidean.distance(&Point(c), &Line::new(pair[0], pair[1])) <= limit)
        })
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
/// is a point of one of them or a point where their edges meet, which `ring_nodes` holds: each
/// point moves to the nearest of those within `1e-8` of the polygons' extent, unless snapping
/// would collapse two distinct vertices of a ring onto the same point.
fn exact(areas: &mut MultiPolygon, a: &Side, b: &Side, ring_nodes: &[Coord]) {
    if areas.0.is_empty() {
        return;
    }
    let rings = (a.paths().chain(b.paths())).filter(|path| path.1);
    let mut places: Vec<Coord> = rings.flat_map(|(ring, _)| ring.iter().copied()).collect();
    let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
    for c in &places {
        min_x = min_x.min(c.x);
        max_x = max_x.max(c.x);
        min_y = min_y.min(c.y);
        max_y = max_y.max(c.y);
    }
    places.extend(ring_nodes);
    places.sort_by(order);
    places.dedup();
    let reach = (max_x - min_x).max(max_y - min_y) * 1e-8;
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
        let n = ring.0.len();
        if n < 4 {
            return ring.clone();
        }
        let open = &ring.0[..n - 1];
        let mut snapped: Vec<Coord> = open.iter().map(|c| nearest(*c)).collect();
        let mut counts = std::collections::HashMap::with_capacity(snapped.len());
        for c in &snapped {
            *counts
                .entry(((c.x + 0.0).to_bits(), (c.y + 0.0).to_bits()))
                .or_insert(0usize) += 1;
        }
        for (dst, &orig) in snapped.iter_mut().zip(open) {
            let key = ((dst.x + 0.0).to_bits(), (dst.y + 0.0).to_bits());
            if counts[&key] > 1 {
                *dst = orig;
            }
        }
        snapped.push(snapped[0]);
        LineString(snapped)
    };
    for polygon in &mut areas.0 {
        let holes = polygon.interiors().iter().map(moved).collect();
        *polygon = Polygon::new(moved(polygon.exterior()), holes);
    }
}

fn pairs(coords: &[Coord]) -> impl ExactSizeIterator<Item = (f64, f64)> + '_ {
    coords.iter().map(|c| (c.x, c.y))
}

impl Parts {
    pub(super) fn is_empty(&self) -> bool {
        self.polygons.is_empty() && self.lines.is_empty() && self.points.is_empty()
    }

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_places_along_a_long_segment_keep_their_order() {
        let segment = Line::new(Coord { x: -1e16, y: 0.0 }, Coord { x: 1.0, y: 0.0 });
        let places = [0.5, 0.8, 1.0, 7.0].map(|x| along(&segment, Coord { x, y: 0.0 }));
        assert_eq!(places, [0.5, 0.8, 1.0, 1.0]);
        let back = Line::new(Coord { x: 0.0, y: 3.0 }, Coord { x: 1.0, y: -1e16 });
        let places = [2.0, 1.0, 4.0].map(|y| along(&back, Coord { x: 0.0, y }));
        assert_eq!(places, [-2.0, -1.0, -3.0]);
    }

    #[test]
    fn the_segments_near_a_line_include_a_very_wide_segment() {
        let mut side = Side::default();
        let wide = vec![(-9007199254740992.0, 0.0), (0.9, 0.0)];
        side.add(&Geometry::LineString(LineString::from(wide)));
        side.add(&Geometry::LineString(LineString::from(vec![
            (0.6, 0.0),
            (0.8, 0.0),
        ])));
        let segments = Segments::of(&[&side]);
        let short = Line::new(Coord { x: 0.6, y: 0.0 }, Coord { x: 0.8, y: 0.0 });
        assert_eq!(segments.near(&short).count(), 2);
    }

    #[test]
    fn the_segments_near_a_line_are_those_whose_boxes_meet_it() {
        let mut side = Side::default();
        for i in 0..40 {
            let (x, y) = (f64::from(i * 7 % 23), f64::from(i * 5 % 17));
            let width = f64::from(i % 9);
            side.add(&Geometry::LineString(LineString::from(vec![
                (x, y),
                (x + width, y + 2.0),
                (x - 1.0, y + 3.0),
            ])));
        }
        let segments = Segments::of(&[&side]);
        for (_, probe) in &segments.sorted {
            let found = segments.near(&probe.line).count();
            let all = (segments.sorted.iter()).filter(|s| near(&probe.line, &s.1.line));
            assert_eq!(found, all.count());
        }
    }
}
