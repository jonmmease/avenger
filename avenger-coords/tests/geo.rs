//! The geographic projection of a map: places through the projector, longitudes that wrap, paths
//! along parallels, the region of a globe, and planar geo plots.

use std::f64::consts::PI;

use avenger_coords::{GeoProjection, PlotProjection};
use avenger_geo::{projections::Equirectangular, projections::Orthographic, Projection};

/// A flat map of the whole sphere, 360 by 180 pixels, one pixel to a degree.
fn flat() -> GeoProjection {
    let projection = Projection::new(Equirectangular).with_view(180.0 / PI, [180.0, 90.0]);
    GeoProjection::new(projection.build().unwrap(), SIZE)
}

/// A globe of radius 80 pixels about the point 180, 90.
fn globe() -> GeoProjection {
    let projection = Projection::new(Orthographic).with_view(80.0, [180.0, 90.0]);
    GeoProjection::new(projection.build().unwrap(), SIZE)
}

/// The size of the plots of the spherical geo plots, which the projection of a sphere does not
/// read.
const SIZE: [f32; 2] = [360.0, 180.0];

fn close(a: [f64; 2], b: [f64; 2]) -> bool {
    (a[0] - b[0]).abs() < 1e-6 && (a[1] - b[1]).abs() < 1e-6
}

#[test]
fn positions_are_places_through_the_projector() {
    let map = flat();
    assert!(close(map.position([180.0, 90.0]).unwrap(), [0.0, 0.0]));
    assert!(close(map.position([270.0, 45.0]).unwrap(), [90.0, 45.0]));
    let pixel = map.pixel([90.0, 45.0]).unwrap();
    assert!((pixel[0] - 270.0).abs() < 1e-4 && (pixel[1] - 45.0).abs() < 1e-4);
    assert_eq!(map.extent(), [[-180.0, 180.0], [-90.0, 90.0]]);
    assert_eq!(map.period(0), Some(360.0));
    assert_eq!(map.period(1), None);
}

#[test]
fn a_globe_shows_no_place_outside_it_or_behind_it() {
    let map = globe();
    assert!(map.position([180.0, 90.0]).is_some());
    assert_eq!(map.position([5.0, 5.0]), None);
    assert_eq!(map.pixel([180.0, 0.0]), None);
    assert!(
        map.enclosed(&[[100.0, 10.0], [260.0, 10.0], [260.0, 170.0], [100.0, 170.0]])
            .len()
            == 1
    );
}

#[test]
fn paths_follow_parallels_and_break_at_the_antimeridian() {
    let map = flat();
    // A parallel on a flat map is a horizontal line at its latitude.
    let parallel = map.path([-90.0, 45.0], [90.0, 45.0]);
    assert_eq!(parallel.len(), 1);
    assert!(parallel[0].iter().all(|[_, y]| (y - 45.0).abs() < 1e-3));
    // A path across the antimeridian breaks into a piece on each edge of the map.
    let across = map.path([170.0, 0.0], [190.0, 0.0]);
    assert_eq!(across.len(), 2);
}

#[test]
fn polygons_cut_at_the_antimeridian() {
    let map = flat();
    let ring = [[170.0, -10.0], [190.0, -10.0], [190.0, 10.0], [170.0, 10.0]];
    let rings = map.polygon(&ring);
    assert_eq!(rings.len(), 2);
    let inside = [[-10.0, -10.0], [10.0, -10.0], [10.0, 10.0], [-10.0, 10.0]];
    assert_eq!(map.polygon(&inside).len(), 1);
    // A ring in wrapped longitudes, as a lasso's, runs the short way across the antimeridian.
    let wrapped = [
        [170.0, -10.0],
        [-170.0, -10.0],
        [-170.0, 10.0],
        [170.0, 10.0],
    ];
    let rings = map.polygon(&wrapped);
    assert_eq!(rings.len(), 2);
    let width: f32 = (rings.iter())
        .map(|ring| {
            let xs = ring.iter().map(|[x, _]| *x);
            xs.clone().fold(f32::MIN, f32::max) - xs.fold(f32::MAX, f32::min)
        })
        .sum();
    assert!((width - 20.0).abs() < 1e-3, "{width}");
}

#[test]
fn polygons_stop_short_of_the_poles() {
    let map = flat();
    let band = [
        [-180.0, 60.0],
        [-90.0, 60.0],
        [0.0, 60.0],
        [90.0, 60.0],
        [180.0, 60.0],
        [180.0, 90.0],
        [90.0, 90.0],
        [0.0, 90.0],
        [-90.0, 90.0],
        [-180.0, 90.0],
    ];
    let rings = map.polygon(&band);
    assert_eq!(rings.len(), 1);
    let top = rings[0].iter().map(|[_, y]| *y).fold(f32::MAX, f32::min);
    assert!(top.abs() < 1e-3, "{top}");
}

#[test]
fn an_enclosed_path_cuts_to_the_globe_and_winds_around_its_inside() {
    let map = globe();
    // A box over the globe's center that runs past its right edge.
    let path = [[170.0, 80.0], [300.0, 80.0], [300.0, 100.0], [170.0, 100.0]];
    let polygons = map.enclosed(&path);
    assert_eq!(polygons.len(), 1);
    // The place under the box's middle on the globe lies inside, and the place at the center of
    // the far side does not.
    let inside = map.position([200.0, 90.0]).unwrap();
    assert!(avenger_geo::polygon_contains(&polygons, inside));
    assert!(!avenger_geo::polygon_contains(&polygons, [180.0, 0.0]));
}

/// Whether the polygon `ring` holds `point` on the plane, by the even-odd rule.
fn holds(ring: &[[f64; 2]], [x, y]: [f64; 2]) -> bool {
    let mut inside = false;
    for (index, &[xi, yi]) in ring.iter().enumerate() {
        let [xj, yj] = ring[(index + ring.len() - 1) % ring.len()];
        if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
            inside = !inside;
        }
    }
    inside
}

#[test]
fn a_lasso_across_the_antimeridian_splits_there_on_the_plane() {
    let projection = Projection::new(Equirectangular)
        .with_view(180.0 / PI, [180.0, 90.0])
        .with_rotate([180.0, 0.0, 0.0]);
    let map = GeoProjection::new(projection.build().unwrap(), SIZE);
    // A square over the antimeridian, at the middle of the map, from 170 east to 170 west.
    let path = [[170.0, 80.0], [190.0, 80.0], [190.0, 100.0], [170.0, 100.0]];
    let polygons = map.enclosed(&path);
    assert_eq!(polygons.len(), 2);
    let held = |place: [f64; 2]| polygons.iter().any(|ring| holds(ring, place));
    assert!(held([175.0, 0.0]) && held([-175.0, 0.0]));
    assert!(!held([0.0, 0.0]));
    for place in [[175.0, 0.0], [-175.0, 0.0]] {
        assert!(
            avenger_geo::polygon_contains(&polygons[..1], place)
                || avenger_geo::polygon_contains(&polygons[1..], place)
        );
    }
}

#[test]
fn a_lasso_around_a_pole_closes_through_it_on_the_plane() {
    let projection = Projection::new(Orthographic)
        .with_view(80.0, [180.0, 90.0])
        .with_rotate([0.0, -60.0, 0.0]);
    let projector = projection.build().unwrap();
    let (x, y) = projector.project_point(0.0, 90.0).unwrap();
    let map = GeoProjection::new(projector, SIZE);
    let [x, y] = [x as f32, y as f32];
    let path = [
        [x - 25.0, y - 25.0],
        [x + 25.0, y - 25.0],
        [x + 25.0, y + 25.0],
        [x - 25.0, y + 25.0],
    ];
    for path in [path.to_vec(), path.iter().rev().copied().collect()] {
        let polygons = map.enclosed(&path);
        let held = |place: [f64; 2]| polygons.iter().any(|ring| holds(ring, place));
        // Every longitude holds the places near the pole, and none at the equator.
        for lon in [-170.0, -90.0, 0.0, 90.0, 170.0] {
            assert!(held([lon, 88.0]), "{lon}");
            assert!(!held([lon, 0.0]), "{lon}");
            let spherical = polygons
                .iter()
                .any(|ring| avenger_geo::polygon_contains(std::slice::from_ref(ring), [lon, 88.0]));
            assert!(spherical, "{lon}");
        }
    }
}

/// A route between two places on one parallel follows the great circle, which bows toward the
/// pole, while the path follows the parallel.
#[test]
fn a_route_follows_the_great_circle() {
    let map = flat();
    let middle = |pieces: Vec<Vec<[f32; 2]>>| {
        let points = pieces.concat();
        points.iter().map(|[_, y]| *y).fold(f32::INFINITY, f32::min)
    };
    let route = middle(map.route([-60.0, 45.0], [60.0, 45.0]));
    let path = middle(map.path([-60.0, 45.0], [60.0, 45.0]));
    assert!(route < path - 5.0, "route {route}, path {path}");
}

/// A globe outlines its disk, a flat map its rectangle, and a planar geo plot is an affine
/// projection of its coordinates without a period.
#[test]
fn outlines_and_planar_maps() {
    let [[x0, y0], [x1, y1]] = globe().bounds().unwrap();
    assert!((x0 - 100.0).abs() < 1.0 && (y0 - 10.0).abs() < 1.0);
    assert!((x1 - 260.0).abs() < 1.0 && (y1 - 170.0).abs() < 1.0);
    let [[x0, y0], [x1, y1]] = flat().bounds().unwrap();
    assert!(
        x0.abs() < 1.0 && y0.abs() < 1.0 && (x1 - 360.0).abs() < 1.0 && (y1 - 180.0).abs() < 1.0
    );
    let projector = Projection::planar(false, false)
        .with_view(2.0, [10.0, 20.0])
        .build()
        .unwrap();
    let planar = GeoProjection::new(projector, [200.0, 100.0]);
    let pixel = planar.pixel([5.0, 5.0]).unwrap();
    let back = planar.position(pixel).unwrap();
    assert!(close(back, [5.0, 5.0]));
    assert_eq!(planar.period(0), None);
    assert!(planar.is_linear());
    let [[a, b], [c, d]] = planar.extent();
    assert!(a < b && c < d);
    assert_eq!(planar.path([0.0, 0.0], [5.0, 5.0]).concat().len(), 2);
}

#[test]
fn geo_coords_exposes_orthogonal_scales_matching_projector_pixels() {
    use std::sync::Arc;

    use arrow::array::{Array, ArrayRef, Float64Array};
    use avenger_coords::{geo_coords, PlotCoords};
    use avenger_geo::projections::{CylindricalEqualArea, Mercator, Miller};
    use avenger_geo::SphericalClip;

    let lons: ArrayRef = Arc::new(Float64Array::from(vec![
        -179.0, -122.4, -74.0, -0.1, 37.6, 139.7, 179.0,
    ]));
    let lats: ArrayRef = Arc::new(Float64Array::from(vec![
        -75.0, -33.9, 0.0, 35.7, 40.7, 51.5, 72.0,
    ]));

    let projections = [
        Projection::new(Mercator).with_view(120.0, [400.0, 300.0]),
        Projection::new(Mercator)
            .with_view(60.0, [400.0, 300.0])
            .with_rotate([100.0, 0.0, 0.0]),
        Projection::new(Mercator)
            .with_view(200.0, [350.0, 250.0])
            .with_center(-74.0, 40.7),
        Projection::new(Equirectangular)
            .with_view(90.0, [400.0, 300.0])
            .with_rotate([180.0, 0.0, 0.0]),
        Projection::new(Miller).with_view(80.0, [400.0, 300.0]),
        Projection::new(CylindricalEqualArea::new(30.0)).with_view(100.0, [400.0, 300.0]),
    ];

    let size = [800.0_f32, 600.0_f32];
    for proj in projections {
        let mut proj = proj;
        proj.clip_extent = Some([[0.0, 0.0], [800.0, 600.0]]);
        let projector = proj.build().unwrap();
        let raw = Arc::new(GeoProjection::new(projector, size));
        let coords = geo_coords(raw.clone(), size);
        assert!(coords.scale(0).is_some() && coords.scale(1).is_some());
        assert_eq!(
            coords.scale(0).unwrap().scale_impl.scale_type(),
            "longitude"
        );
        assert_eq!(coords.dimension(0).data_period(), Some(360.0));
        assert!(coords.dimension(0).increasing());

        let [got_x, got_y] = coords.pixels([&lons, &lats]).unwrap();
        let [exp_x, exp_y] = PlotCoords::new(raw.clone(), [None, None])
            .pixels([&lons, &lats])
            .unwrap();
        let lon_vals = lons.as_any().downcast_ref::<Float64Array>().unwrap();
        let lat_vals = lats.as_any().downcast_ref::<Float64Array>().unwrap();
        for i in 0..lons.len() {
            let (gx, gy) = (got_x.value(i), got_y.value(i));
            if exp_x.is_valid(i) {
                let (ex, ey) = (exp_x.value(i), exp_y.value(i));
                assert!(
                    (gx - ex).abs() < 1e-2 && (gy - ey).abs() < 1e-2,
                    "row {i}: got ({gx}, {gy}) vs expected ({ex}, {ey})"
                );
            } else {
                // Clipped rows return null in GeoProjection::pixels; orthogonal scales still
                // match the unclipped Projector::project_point coordinates.
                let (px, py) = raw
                    .projector()
                    .project_point(lon_vals.value(i), lat_vals.value(i))
                    .unwrap();
                assert!(
                    (f64::from(gx) - px).abs() < 1e-2 && (f64::from(gy) - py).abs() < 1e-2,
                    "row {i} (clipped): got ({gx}, {gy}) vs project_point ({px}, {py})"
                );
            }
        }

        // Datum readout agrees at the plot center.
        let center_px = [400.0_f32, 300.0_f32];
        if let Some(pos) = coords.projection().position(center_px) {
            let exp_place = raw.position(center_px).unwrap();
            let got_lon = coords.value(0, pos[0]).unwrap();
            let got_lat = coords.value(1, pos[1]).unwrap();
            assert!((got_lon - exp_place[0]).abs() < 1e-3);
            assert!((got_lat - exp_place[1]).abs() < 1e-3);
        }
    }

    // Planar identity projection exposes two linear scales.
    for (rx, ry) in [(false, false), (true, true)] {
        let planar = Projection::planar(rx, ry)
            .with_view(2.5, [100.0, 120.0])
            .build()
            .unwrap();
        let raw = Arc::new(GeoProjection::new(planar, size));
        let coords = geo_coords(raw.clone(), size);
        assert_eq!(coords.scale(0).unwrap().scale_impl.scale_type(), "linear");
        assert_eq!(coords.scale(1).unwrap().scale_impl.scale_type(), "linear");
        assert_eq!(coords.dimension(0).period(), None);
        let [gx, gy] = coords.pixels([&lons, &lats]).unwrap();
        let [ex, ey] = PlotCoords::new(raw, [None, None])
            .pixels([&lons, &lats])
            .unwrap();
        for i in 0..lons.len() {
            assert!((gx.value(i) - ex.value(i)).abs() < 1e-2);
            assert!((gy.value(i) - ey.value(i)).abs() < 1e-2);
        }
    }

    // Enclosed lasso across the antimeridian matches GeoProjection.
    let antimeridian = Projection::new(Equirectangular)
        .with_view(180.0 / PI, [180.0, 90.0])
        .with_rotate([180.0, 0.0, 0.0])
        .build()
        .unwrap();
    let raw = Arc::new(GeoProjection::new(antimeridian, SIZE));
    let coords = geo_coords(raw.clone(), SIZE);
    let path = [[170.0, 80.0], [190.0, 80.0], [190.0, 100.0], [170.0, 100.0]];
    let polygons = coords.enclosed(&path);
    assert_eq!(polygons.len(), 2);
    assert!(polygons
        .iter()
        .any(|ring| avenger_geo::polygon_contains(std::slice::from_ref(ring), [175.0, 0.0])));
    assert!(polygons
        .iter()
        .any(|ring| avenger_geo::polygon_contains(std::slice::from_ref(ring), [-175.0, 0.0])));

    // Non-finite pixel positions return None on OrthogonalGeoProjection.
    assert_eq!(coords.projection().pixel([10.0, f64::NAN]), None);

    // Full-period values_of on a rotated LongitudeScale returns [-180, 180], not [x, x].
    let rotated = Projection::new(Mercator)
        .with_view(123.4, [317.3, 211.7])
        .with_rotate([100.0, 0.0, 0.0])
        .build()
        .unwrap();
    let rot_coords = geo_coords(Arc::new(GeoProjection::new(rotated, size)), size);
    let [whole_lo, whole_hi] = rot_coords.dimension(0).whole();
    assert_eq!(
        rot_coords
            .dimension(0)
            .values_of([whole_lo, whole_hi])
            .unwrap(),
        [-180.0, 180.0]
    );

    // Enclosed lasso across the antimeridian at non-unit scale and rotation bypasses
    // round-trip scale inversion so boundary vertices never flip 360° across the map.
    // With scale=123.4, dx=317.3, rotate=[100, 0, 0], lon=±180 projects to x ≈ 145.0.
    let rot_path = [
        [125.0, 195.0],
        [165.0, 195.0],
        [165.0, 225.0],
        [125.0, 225.0],
    ];
    let rot_polys = rot_coords.enclosed(&rot_path);
    assert_eq!(rot_polys.len(), 2);
    assert!(rot_polys
        .iter()
        .any(|ring| avenger_geo::polygon_contains(std::slice::from_ref(ring), [175.0, 0.0])));
    assert!(rot_polys
        .iter()
        .any(|ring| avenger_geo::polygon_contains(std::slice::from_ref(ring), [-175.0, 0.0])));
    for ring in &rot_polys {
        let min_lon = ring.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min);
        let max_lon = ring.iter().map(|p| p[0]).fold(f64::NEG_INFINITY, f64::max);
        assert!(
            max_lon - min_lon < 180.0,
            "ring vertex wrapped across antimeridian: [{min_lon}, {max_lon}]"
        );
    }

    // Non-orthogonal projections keep [None, None] scales.
    for proj in [
        Projection::new(Orthographic).with_view(80.0, [180.0, 90.0]),
        Projection::new(Mercator)
            .with_view(80.0, [180.0, 90.0])
            .with_rotate([0.0, 20.0, 0.0]),
        Projection::new(Mercator)
            .with_view(80.0, [180.0, 90.0])
            .with_clip(Some(SphericalClip::Circle { angle: 60.0 })),
    ] {
        let coords = geo_coords(
            Arc::new(GeoProjection::new(proj.build().unwrap(), SIZE)),
            SIZE,
        );
        assert!(coords.scale(0).is_none() && coords.scale(1).is_none());
    }
}
