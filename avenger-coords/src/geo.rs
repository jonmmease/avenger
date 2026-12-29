//! Geographic projections, whose positions are the places that a geo plot's projector draws: the
//! longitudes and latitudes of a spherical projector, or the planar coordinates of a planar one.

use std::f64::consts::{FRAC_PI_2, FRAC_PI_4, PI};
use std::sync::Arc;
use std::sync::OnceLock;

use arrow::array::Float32Array;
use arrow::buffer::{NullBuffer, ScalarBuffer};
use avenger_scales::scales::{
    geo::{LongitudeScale, MercatorLatScale, MillerLatScale, SinLatScale, MERCATOR_MAX_LAT},
    linear::LinearScale,
    ConfiguredScale,
};
use geo::{algorithm::bool_ops::FillRule, BooleanOps, InteriorPoint};
use geo_types::{Geometry, LineString, MultiPolygon, Point, Polygon};

use crate::coords::PlotCoords;
use crate::positions::Positions;
use crate::projection::{densified, short_way, PlotProjection};
use avenger_geo::projections::Equirectangular;
use avenger_geo::{
    polygon_contains, OrthogonalGeo, OrthogonalProjectionKind, OrthogonalSurface, Projection,
    Projector,
};

/// The largest step between the places of a path, in degrees, as a graticule densifies its
/// parallels, so that the projection follows a parallel and not a great circle.
const PATH_STEP: f64 = 2.5;

/// The latitude where paths and polygons stop short of a pole, where meridians meet.
const POLE: f64 = 90.0 - 1e-6;

/// The projection of a geo plot through the projector of its cartographic projection, from the
/// top-left corner of the plot. A geo plot has no scales: its positions are the places that the
/// projector draws.
///
/// Through a spherical projector, the positions are longitudes and latitudes in degrees, and
/// longitude wraps every 360 degrees. Paths run at a steady change of longitude and latitude, so
/// the edge of a box follows a parallel, routes follow great circles, and lines and polygons cut
/// at the antimeridian and at the clip, such as a globe's horizon.
///
/// Through a planar projector, avenger-geo's `Projection::planar`, the positions are the geo plot's
/// planar coordinates, such as projected meters, which the projector scales, moves, and can
/// reflect onto the plot. The projection is then affine, so its lines are straight, it has no
/// period, and its extent is what the plot shows.
#[derive(Debug)]
pub struct GeoProjection {
    surface: Surface,
}

/// The projection of a spherical or a planar projector.
#[derive(Debug)]
enum Surface {
    Spherical(Spherical),
    Planar(Planar),
}

impl GeoProjection {
    /// The projection through `projector` of a geo plot of `size`, whose extent a planar
    /// projector takes from the plot's corners.
    pub fn new(projector: Projector, size: [f32; 2]) -> Self {
        let surface = if projector.is_planar() {
            Surface::Planar(Planar::new(projector, size))
        } else {
            Surface::Spherical(Spherical::new(projector))
        };
        Self { surface }
    }

    /// The projector that the projection draws through.
    pub fn projector(&self) -> &Projector {
        match &self.surface {
            Surface::Spherical(spherical) => &spherical.projector,
            Surface::Planar(planar) => &planar.projector,
        }
    }

    /// The projection of the projector's surface.
    fn surface(&self) -> &dyn PlotProjection {
        match &self.surface {
            Surface::Spherical(spherical) => spherical,
            Surface::Planar(planar) => planar,
        }
    }
}

impl PlotProjection for GeoProjection {
    fn position(&self, pixel: [f32; 2]) -> Option<[f64; 2]> {
        self.surface().position(pixel)
    }

    fn pixel(&self, position: [f64; 2]) -> Option<[f32; 2]> {
        self.surface().pixel(position)
    }

    fn pixels(&self, positions: [Positions<'_>; 2]) -> [Float32Array; 2] {
        self.surface().pixels(positions)
    }

    fn extent(&self) -> [[f64; 2]; 2] {
        self.surface().extent()
    }

    fn region(&self) -> Vec<[f64; 2]> {
        self.surface().region()
    }

    fn clamp(&self, position: [f64; 2]) -> [f64; 2] {
        self.surface().clamp(position)
    }

    fn shows(&self, position: [f64; 2]) -> bool {
        self.surface().shows(position)
    }

    fn outline(&self) -> Vec<Vec<[f32; 2]>> {
        self.surface().outline()
    }

    fn bounds(&self) -> Option<[[f32; 2]; 2]> {
        self.surface().bounds()
    }

    fn tangents(&self, position: [f64; 2]) -> Option<[[f32; 2]; 2]> {
        self.surface().tangents(position)
    }

    fn period(&self, dimension: usize) -> Option<f64> {
        self.surface().period(dimension)
    }

    fn is_linear(&self) -> bool {
        self.surface().is_linear()
    }

    fn path(&self, from: [f64; 2], to: [f64; 2]) -> Vec<Vec<[f32; 2]>> {
        self.surface().path(from, to)
    }

    fn route(&self, from: [f64; 2], to: [f64; 2]) -> Vec<Vec<[f32; 2]>> {
        self.surface().route(from, to)
    }

    fn iso_line(&self, dimension: usize, value: f64, span: Option<[f64; 2]>) -> Vec<Vec<[f32; 2]>> {
        self.surface().iso_line(dimension, value, span)
    }

    fn polygon(&self, ring: &[[f64; 2]]) -> Vec<Vec<[f32; 2]>> {
        self.surface().polygon(ring)
    }

    fn enclosed(&self, path: &[[f32; 2]]) -> Vec<Vec<[f64; 2]>> {
        self.surface().enclosed(path)
    }
}

/// The projection of a spherical projector, whose positions are longitudes and latitudes.
struct Spherical {
    projector: Projector,
    /// The region where the projector draws the sphere, in pixels, which the projection computes
    /// when a lasso first asks for it.
    region: OnceLock<MultiPolygon<f64>>,
}

impl Spherical {
    fn new(projector: Projector) -> Self {
        Self {
            projector,
            region: OnceLock::new(),
        }
    }

    /// The pieces in pixels of `line`, in longitudes and latitudes, as the projector draws it.
    fn lines(&self, line: &LineString<f64>) -> Vec<Vec<[f32; 2]>> {
        let coords = |line: &LineString<f64>| -> Vec<[f32; 2]> {
            line.coords().map(|c| [c.x as f32, c.y as f32]).collect()
        };
        match self.projector.project(line) {
            Geometry::MultiLineString(lines) => lines.0.iter().map(coords).collect(),
            Geometry::LineString(line) => vec![coords(&line)],
            _ => Vec::new(),
        }
    }

    /// The ring in degrees of `piece`, a polygon in pixels where the map draws, wound with the
    /// piece on its left, or `None` for a piece too small to make one.
    fn ring(&self, piece: &Polygon<f64>) -> Option<Vec<[f64; 2]>> {
        let exterior: Vec<[f32; 2]> = (piece.exterior().coords())
            .map(|c| [c.x as f32, c.y as f32])
            .collect();
        // The exterior closes on its first vertex, which the ring leaves to its last side.
        let open = &exterior[..exterior.len().saturating_sub(1)];
        let mut ring: Vec<[f64; 2]> = (densified(open))
            .filter_map(|pixel| self.position(pixel))
            .collect();
        if ring.len() < 3 {
            return None;
        }
        let inside = piece.interior_point();
        let inside = inside.and_then(|at| self.position([at.x() as f32, at.y() as f32]));
        if inside.is_some_and(|inside| !polygon_contains(std::slice::from_ref(&ring), inside)) {
            ring.reverse();
        }
        Some(ring)
    }
}

impl std::fmt::Debug for Spherical {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Spherical").finish_non_exhaustive()
    }
}

impl PlotProjection for Spherical {
    /// The longitude and the latitude under `pixel`, or `None` where the map is not: where the
    /// pixel does not invert, or inverts to a place that the projection draws elsewhere, as past
    /// the edge of a flat map, where longitudes wrap.
    fn position(&self, pixel: [f32; 2]) -> Option<[f64; 2]> {
        let (lon, lat) = (self.projector).invert(f64::from(pixel[0]), f64::from(pixel[1]))?;
        let drawn = self.pixel([lon, lat])?;
        ((drawn[0] - pixel[0]).hypot(drawn[1] - pixel[1]) <= 1.0).then_some([lon, lat])
    }

    /// The pixel of the place `[longitude, latitude]`, or `None` where the projection clips it.
    fn pixel(&self, [lon, lat]: [f64; 2]) -> Option<[f32; 2]> {
        match self.projector.project(&Point::new(lon, lat)) {
            Geometry::Point(point) if point.x().is_finite() && point.y().is_finite() => {
                Some([point.x() as f32, point.y() as f32])
            }
            _ => None,
        }
    }

    fn extent(&self) -> [[f64; 2]; 2] {
        [[-180.0, 180.0], [-90.0, 90.0]]
    }

    fn period(&self, dimension: usize) -> Option<f64> {
        (dimension == 0).then_some(360.0)
    }

    /// The pieces of the path at a steady change of longitude and latitude, such as a parallel,
    /// that the projection draws, cut at the antimeridian and at the clip.
    fn path(&self, from: [f64; 2], to: [f64; 2]) -> Vec<Vec<[f32; 2]>> {
        self.lines(&steps(from, to).collect())
    }

    /// The pieces of the great circle between the two places, as the projector resamples a line
    /// between them, cut at the antimeridian and at the clip.
    fn route(&self, from: [f64; 2], to: [f64; 2]) -> Vec<Vec<[f32; 2]>> {
        self.lines(&LineString::from(vec![(from[0], from[1]), (to[0], to[1])]))
    }

    /// The sphere as the projector draws it, such as a globe's disk or a flat map's rectangle.
    fn outline(&self) -> Vec<Vec<[f32; 2]>> {
        let region = self.region.get_or_init(|| self.projector.project_sphere());
        (region.iter())
            .flat_map(|polygon| std::iter::once(polygon.exterior()).chain(polygon.interiors()))
            .map(|ring| ring.coords().map(|c| [c.x as f32, c.y as f32]).collect())
            .collect()
    }

    /// The rings of the polygon whose sides run at a steady change of longitude and latitude,
    /// the short way around in longitude, as the projection draws it: cut at the antimeridian
    /// and at the clip, with exterior rings and holes.
    fn polygon(&self, ring: &[[f64; 2]]) -> Vec<Vec<[f32; 2]>> {
        if ring.len() < 3 {
            return Vec::new();
        }
        let mut places: Vec<(f64, f64)> = Vec::new();
        for (index, from) in ring.iter().enumerate() {
            let to = short_way(self, *from, ring[(index + 1) % ring.len()]);
            places.extend(
                steps(*from, to)
                    .skip(usize::from(index > 0))
                    .map(|[x, y]| (x, y)),
            );
        }
        let polygon = Polygon::new(places.into_iter().collect(), Vec::new());
        let rings = |polygon: &Polygon<f64>| -> Vec<Vec<[f32; 2]>> {
            std::iter::once(polygon.exterior())
                .chain(polygon.interiors())
                .map(|ring| ring.coords().map(|c| [c.x as f32, c.y as f32]).collect())
                .collect()
        };
        match self.projector.project(&polygon) {
            Geometry::MultiPolygon(polygons) => polygons.0.iter().flat_map(rings).collect(),
            Geometry::Polygon(polygon) => rings(&polygon),
            _ => Vec::new(),
        }
    }

    /// The polygons in degrees inside `path`, cut to the part of it that the map draws, which
    /// can leave several, and laid on the plane of longitude and latitude as an equirectangular
    /// map draws them: cut at the antimeridian, and closed through a pole that they hold. Each
    /// polygon winds with its region on its left, as RFC 7946 winds GeoJSON, so a planar test
    /// and `avenger_geo::polygon_contains` both test a place against it.
    fn enclosed(&self, path: &[[f32; 2]]) -> Vec<Vec<[f64; 2]>> {
        let region = self.region.get_or_init(|| self.projector.project_sphere());
        let drawn: LineString<f64> = (path.iter())
            .map(|[x, y]| (f64::from(*x), f64::from(*y)))
            .collect();
        let drawn = Polygon::new(drawn, Vec::new());
        let pieces = drawn.intersection_with_fill_rule(region, FillRule::NonZero);
        (pieces.iter())
            .filter_map(|piece| self.ring(piece))
            .flat_map(|ring| planar(&ring))
            .collect()
    }
}

/// The pieces of the spherical polygon `ring`, wound as RFC 7946 winds GeoJSON, on the plane of
/// longitude and latitude, through an equirectangular projection of one pixel to a degree, which
/// cuts them at the antimeridian and closes them through a pole that they hold. Each piece winds
/// with its region on its left.
fn planar(ring: &[[f64; 2]]) -> Vec<Vec<[f64; 2]>> {
    static PLANE: OnceLock<Option<Projector>> = OnceLock::new();
    let plane = PLANE.get_or_init(|| {
        let projection = Projection::new(Equirectangular).with_view(180.0 / PI, [0.0, 0.0]);
        projection.build().ok()
    });
    let Some(plane) = plane else {
        return Vec::new();
    };
    let polygon = Polygon::new(ring.iter().map(|[x, y]| (*x, *y)).collect(), Vec::new());
    let pieces = match plane.project(&polygon) {
        Geometry::Polygon(polygon) => vec![polygon],
        Geometry::MultiPolygon(polygons) => polygons.0,
        _ => Vec::new(),
    };
    (pieces.iter())
        .filter_map(|piece| {
            // The projection draws latitude downward.
            let mut ring: Vec<[f64; 2]> =
                (piece.exterior().coords()).map(|c| [c.x, -c.y]).collect();
            ring.pop();
            if ring.len() < 3 {
                return None;
            }
            let area: f64 = (0..ring.len())
                .map(|index| {
                    let ([x0, y0], [x1, y1]) = (ring[index], ring[(index + 1) % ring.len()]);
                    x0 * y1 - x1 * y0
                })
                .sum();
            if area < 0.0 {
                ring.reverse();
            }
            Some(ring)
        })
        .collect()
}

/// The places from `from` to `to`, at most 2.5 degrees apart in each coordinate, with both ends,
/// short of the poles.
fn steps(from: [f64; 2], to: [f64; 2]) -> impl Iterator<Item = [f64; 2]> {
    let span = (to[0] - from[0]).abs().max((to[1] - from[1]).abs());
    let count = (span / PATH_STEP).ceil().max(1.0) as usize;
    (0..=count).map(move |step| {
        let along = step as f64 / count as f64;
        let [lon, lat] = [0, 1].map(|axis| from[axis] + (to[axis] - from[axis]) * along);
        [lon, lat.clamp(-POLE, POLE)]
    })
}

/// The projection of a planar projector, whose positions are a planar geo plot's coordinates.
struct Planar {
    projector: Projector,
    extent: [[f64; 2]; 2],
}

impl Planar {
    /// The projection through `projector` fitted to a plot of `size`, whose extent holds the
    /// positions at the plot's corners.
    fn new(projector: Projector, size: [f32; 2]) -> Self {
        let [width, height] = size.map(f64::from);
        let mut extent = [[f64::INFINITY, f64::NEG_INFINITY]; 2];
        for (x, y) in [(0.0, 0.0), (width, 0.0), (0.0, height), (width, height)] {
            if let Some(corner) = projector.invert(x, y) {
                for (axis, value) in [corner.0, corner.1].into_iter().enumerate() {
                    extent[axis] = [extent[axis][0].min(value), extent[axis][1].max(value)];
                }
            }
        }
        if !extent.as_flattened().iter().all(|value| value.is_finite()) {
            extent = [[0.0, 0.0]; 2];
        }
        Self { projector, extent }
    }
}

impl std::fmt::Debug for Planar {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Planar")
            .field("extent", &self.extent)
            .finish_non_exhaustive()
    }
}

impl PlotProjection for Planar {
    fn position(&self, pixel: [f32; 2]) -> Option<[f64; 2]> {
        let (x, y) = (self.projector).invert(f64::from(pixel[0]), f64::from(pixel[1]))?;
        Some([x, y])
    }

    fn pixel(&self, [x, y]: [f64; 2]) -> Option<[f32; 2]> {
        let (x, y) = self.projector.project_point(x, y)?;
        (x.is_finite() && y.is_finite()).then_some([x as f32, y as f32])
    }

    fn extent(&self) -> [[f64; 2]; 2] {
        self.extent
    }

    fn is_linear(&self) -> bool {
        true
    }
}

/// Parameters for converting between projected-y values and degrees for a separable cylindrical
/// projection family.
fn spherical_y_params(kind: OrthogonalProjectionKind) -> (f64, f64, f64) {
    match kind {
        OrthogonalProjectionKind::Equirectangular => (FRAC_PI_2, 1.0, 90.0),
        OrthogonalProjectionKind::Mercator => (PI, 1.0, MERCATOR_MAX_LAT),
        OrthogonalProjectionKind::Miller => {
            let max_y = 1.25 * (FRAC_PI_4 + 0.4 * FRAC_PI_2).tan().ln();
            (max_y, 1.0, 90.0)
        }
        OrthogonalProjectionKind::CylindricalEqualArea { cos_phi0 } => {
            (1.0 / cos_phi0, cos_phi0, 90.0)
        }
    }
}

fn forward_proj_y(kind: OrthogonalProjectionKind, lat_deg: f64) -> f64 {
    match kind {
        OrthogonalProjectionKind::Equirectangular => lat_deg.to_radians(),
        OrthogonalProjectionKind::Mercator => (FRAC_PI_4 + 0.5 * lat_deg.to_radians()).tan().ln(),
        OrthogonalProjectionKind::Miller => {
            1.25 * (FRAC_PI_4 + 0.4 * lat_deg.to_radians()).tan().ln()
        }
        OrthogonalProjectionKind::CylindricalEqualArea { cos_phi0 } => {
            lat_deg.to_radians().sin() / cos_phi0
        }
    }
}

fn inverse_proj_y(kind: OrthogonalProjectionKind, proj_y: f64) -> f64 {
    match kind {
        OrthogonalProjectionKind::Equirectangular => proj_y.to_degrees(),
        OrthogonalProjectionKind::Mercator => (2.0 * proj_y.exp().atan() - FRAC_PI_2).to_degrees(),
        OrthogonalProjectionKind::Miller => {
            (2.5 * (0.8 * proj_y).exp().atan() - 0.625 * PI).to_degrees()
        }
        OrthogonalProjectionKind::CylindricalEqualArea { cos_phi0 } => {
            (proj_y * cos_phi0).clamp(-1.0, 1.0).asin().to_degrees()
        }
    }
}

fn make_lat_scale(
    kind: OrthogonalProjectionKind,
    domain: (f64, f64),
    range: (f64, f64),
) -> ConfiguredScale {
    match kind {
        OrthogonalProjectionKind::Equirectangular => LinearScale::configured(domain, range),
        OrthogonalProjectionKind::Mercator => MercatorLatScale::configured(domain, range),
        OrthogonalProjectionKind::Miller => MillerLatScale::configured(domain, range),
        OrthogonalProjectionKind::CylindricalEqualArea { .. } => {
            SinLatScale::configured(domain, range)
        }
    }
}

/// Build the separable `[x_scale, y_scale]` mapping data coordinates directly to plot pixels
/// for an orthogonal geo projection at `size`.
pub fn orthogonal_geo_scales(ortho: &OrthogonalGeo, size: [f32; 2]) -> [ConfiguredScale; 2] {
    let [raw_w, raw_h] = size.map(f64::from);
    let w = if raw_w > 0.0 { raw_w } else { 1.0 };
    let h = if raw_h > 0.0 { raw_h } else { 1.0 };
    let k = ortho.scale;
    match ortho.surface {
        OrthogonalSurface::Planar {
            reflect_x,
            reflect_y,
        } => {
            let sx = if reflect_x { -k } else { k };
            let sy = if reflect_y { -k } else { k };
            let u0 = (0.0 - ortho.dx) / sx;
            let u1 = (w - ortho.dx) / sx;
            let v0 = (0.0 - ortho.dy) / sy;
            let v1 = (h - ortho.dy) / sy;
            [
                LinearScale::configured((u0, u1), (0.0, w)),
                LinearScale::configured((v0, v1), (0.0, h)),
            ]
        }
        OrthogonalSurface::Spherical {
            kind,
            rotate_lon_deg,
        } => {
            let (_, cx, max_lat) = spherical_y_params(kind);
            let px_per_deg_x = k * cx * PI / 180.0;
            let wrap_center = -rotate_lon_deg;
            let lon_left = wrap_center + (0.0 - ortho.dx) / px_per_deg_x;
            let lon_right = wrap_center + (w - ortho.dx) / px_per_deg_x;
            let x_scale =
                LongitudeScale::configured_wrapped((lon_left, lon_right), (0.0, w), wrap_center);

            let (max_proj_y, _, _) = spherical_y_params(kind);
            let y_top_proj = (ortho.dy - 0.0) / k;
            let y_bot_proj = (ortho.dy - h) / k;
            let c_top = y_top_proj.clamp(-max_proj_y, max_proj_y);
            let c_bot = y_bot_proj.clamp(-max_proj_y, max_proj_y);
            let y_scale = if (c_top - c_bot).abs() > 1e-12 {
                let lat_top = inverse_proj_y(kind, c_top);
                let lat_bot = inverse_proj_y(kind, c_bot);
                let r_top = ortho.dy - k * c_top;
                let r_bot = ortho.dy - k * c_bot;
                make_lat_scale(kind, (lat_top, lat_bot), (r_top, r_bot))
            } else {
                let r_top = ortho.dy - k * max_proj_y;
                let r_bot = ortho.dy + k * max_proj_y;
                make_lat_scale(kind, (max_lat, -max_lat), (r_top, r_bot))
            };
            [x_scale, y_scale]
        }
    }
}

/// Plot projection for orthogonal geo coordinate systems (planar or unrotated cylindrical)
/// whose [`PlotCoords`] carry pixel-output `[x_scale, y_scale]`.
///
/// Positions are plot pixels, matching [`CartesianProjection`], while geometric methods
/// (`outline`, `bounds`, `path`, `route`, `iso_line`, `polygon`, `enclosed`) delegate to the
/// underlying [`GeoProjection`] in geographic/planar coordinates so great circles, antimeridian
/// cuts, and RFC 7946 lasso winding stay exact.
#[derive(Debug)]
pub struct OrthogonalGeoProjection {
    inner: Arc<GeoProjection>,
    ortho: OrthogonalGeo,
    extent: [[f64; 2]; 2],
    period_x: Option<f64>,
}

impl OrthogonalGeoProjection {
    pub fn new(inner: Arc<GeoProjection>, ortho: OrthogonalGeo, size: [f32; 2]) -> Self {
        let [w, h] = size.map(f64::from);
        let (extent, period_x) = match ortho.surface {
            OrthogonalSurface::Planar { .. } => ([[0.0, w], [0.0, h]], None),
            OrthogonalSurface::Spherical { kind, .. } => {
                let (max_proj_y, cx, _) = spherical_y_params(kind);
                let half_w = PI * ortho.scale * cx;
                let x_ext = [ortho.dx - half_w, ortho.dx + half_w];
                let y_ext = [
                    ortho.dy - ortho.scale * max_proj_y,
                    ortho.dy + ortho.scale * max_proj_y,
                ];
                ([x_ext, y_ext], Some(2.0 * half_w))
            }
        };
        Self {
            inner,
            ortho,
            extent,
            period_x,
        }
    }

    /// Underlying geographic projection.
    pub fn inner(&self) -> &Arc<GeoProjection> {
        &self.inner
    }

    /// Orthogonal parameters of the built projector.
    pub fn orthogonal(&self) -> &OrthogonalGeo {
        &self.ortho
    }

    /// Convert a pixel position to `(lon, lat)` degrees (or planar coordinates), without wrapping
    /// longitudes into `[-180, 180]`.
    fn pos_to_data(&self, [px, py]: [f64; 2]) -> [f64; 2] {
        let k = self.ortho.scale;
        match self.ortho.surface {
            OrthogonalSurface::Planar {
                reflect_x,
                reflect_y,
            } => [
                (px - self.ortho.dx) / if reflect_x { -k } else { k },
                (py - self.ortho.dy) / if reflect_y { -k } else { k },
            ],
            OrthogonalSurface::Spherical {
                kind,
                rotate_lon_deg,
            } => {
                let (_, cx, _) = spherical_y_params(kind);
                let lon = -rotate_lon_deg + (px - self.ortho.dx) / (k * cx * PI / 180.0);
                let proj_y = (self.ortho.dy - py) / k;
                let lat = inverse_proj_y(kind, proj_y);
                [lon, lat]
            }
        }
    }

    /// Convert `(lon, lat)` degrees (or planar coordinates) to unwrapped pixel position.
    fn data_to_pos(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let k = self.ortho.scale;
        match self.ortho.surface {
            OrthogonalSurface::Planar {
                reflect_x,
                reflect_y,
            } => [
                self.ortho.dx + if reflect_x { -k } else { k } * x,
                self.ortho.dy + if reflect_y { -k } else { k } * y,
            ],
            OrthogonalSurface::Spherical {
                kind,
                rotate_lon_deg,
            } => {
                let (_, cx, _) = spherical_y_params(kind);
                let px = self.ortho.dx + k * cx * (x + rotate_lon_deg) * PI / 180.0;
                let py = self.ortho.dy - k * forward_proj_y(kind, y);
                [px, py]
            }
        }
    }
}

impl PlotProjection for OrthogonalGeoProjection {
    fn position(&self, pixel: [f32; 2]) -> Option<[f64; 2]> {
        self.inner.position(pixel)?;
        Some(pixel.map(f64::from))
    }

    fn pixel(&self, position: [f64; 2]) -> Option<[f32; 2]> {
        Some(position.map(|v| v as f32))
    }

    fn pixels(&self, positions: [Positions<'_>; 2]) -> [Float32Array; 2] {
        let [x, y] = positions;
        assert_eq!(
            x.len(),
            y.len(),
            "the dimensions of positions have one length"
        );
        let nulls = NullBuffer::union(x.nulls(), y.nulls());
        [x, y].map(|positions| {
            let values: ScalarBuffer<f32> = match positions {
                Positions::F32(array) => array.values().clone(),
                Positions::F64(array) => array.values().iter().map(|v| *v as f32).collect(),
            };
            Float32Array::new(values, nulls.clone())
        })
    }

    fn extent(&self) -> [[f64; 2]; 2] {
        self.extent
    }

    fn period(&self, dimension: usize) -> Option<f64> {
        (dimension == 0).then_some(self.period_x).flatten()
    }

    fn is_linear(&self) -> bool {
        true
    }

    fn outline(&self) -> Vec<Vec<[f32; 2]>> {
        self.inner.outline()
    }

    fn bounds(&self) -> Option<[[f32; 2]; 2]> {
        self.inner.bounds()
    }

    fn tangents(&self, _position: [f64; 2]) -> Option<[[f32; 2]; 2]> {
        Some([[1.0, 0.0], [0.0, 1.0]])
    }

    fn path(&self, from: [f64; 2], to: [f64; 2]) -> Vec<Vec<[f32; 2]>> {
        self.inner
            .path(self.pos_to_data(from), self.pos_to_data(to))
    }

    fn route(&self, from: [f64; 2], to: [f64; 2]) -> Vec<Vec<[f32; 2]>> {
        self.inner
            .route(self.pos_to_data(from), self.pos_to_data(to))
    }

    fn iso_line(&self, dimension: usize, value: f64, span: Option<[f64; 2]>) -> Vec<Vec<[f32; 2]>> {
        match dimension {
            0 => {
                let lon = self.pos_to_data([value, 0.0])[0];
                let lat_span = span
                    .map(|[a, b]| [self.pos_to_data([0.0, a])[1], self.pos_to_data([0.0, b])[1]]);
                self.inner.iso_line(0, lon, lat_span)
            }
            1 => {
                let lat = self.pos_to_data([0.0, value])[1];
                let lon_span = span
                    .map(|[a, b]| [self.pos_to_data([a, 0.0])[0], self.pos_to_data([b, 0.0])[0]]);
                self.inner.iso_line(1, lat, lon_span)
            }
            _ => Vec::new(),
        }
    }

    fn polygon(&self, ring: &[[f64; 2]]) -> Vec<Vec<[f32; 2]>> {
        let data_ring: Vec<[f64; 2]> = ring.iter().map(|&p| self.pos_to_data(p)).collect();
        self.inner.polygon(&data_ring)
    }

    fn enclosed(&self, path: &[[f32; 2]]) -> Vec<Vec<[f64; 2]>> {
        self.inner
            .enclosed(path)
            .into_iter()
            .map(|ring| ring.into_iter().map(|d| self.data_to_pos(d)).collect())
            .collect()
    }
}

/// Build [`PlotCoords`] for a geo projection at `size`.
///
/// Unrotated separable cylindrical projections (`Mercator`, `Equirectangular`, `Miller`,
/// `CylindricalEqualArea`) and `Planar` projections expose pixel-output scales paired with
/// [`OrthogonalGeoProjection`]. All other projections keep `[None, None]` scales on
/// [`GeoProjection`].
pub fn geo_coords(projection: Arc<GeoProjection>, size: [f32; 2]) -> PlotCoords {
    let Some(ortho) = projection.projector().orthogonal() else {
        return PlotCoords::new(projection, [None, None]);
    };
    let [x_scale, y_scale] = orthogonal_geo_scales(&ortho, size);
    PlotCoords::new(
        Arc::new(OrthogonalGeoProjection::new(projection, ortho, size)),
        [Some(x_scale), Some(y_scale)],
    )
}
