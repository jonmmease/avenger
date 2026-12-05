//! Ordinal, band, and point scales with 64-bit numeric and temporal domains.

use arrow::array::{
    ArrayRef, Date32Array, Date64Array, Float32Array, Float64Array, Int64Array,
    TimestampMillisecondArray, TimestampNanosecondArray,
};
use avenger_scales::scales::{
    band::BandScale, ordinal::OrdinalScale, point::PointScale, ConfiguredScale,
};
use std::sync::Arc;

/// Three-value domains of each type, with values of the same type: the third domain value, the
/// first, and a value outside the domain.
fn domains() -> Vec<(ArrayRef, ArrayRef)> {
    // Midnight UTC on Jan 1, 2024, plus whole days.
    let days = |offsets: [i64; 3]| offsets.map(|day| 1_704_067_200_000 + day * 86_400_000);
    let nanos = |offsets| days(offsets).map(|millis| millis * 1_000_000);
    vec![
        (
            Arc::new(Int64Array::from(vec![10, 20, 30])),
            Arc::new(Int64Array::from(vec![30, 10, 40])),
        ),
        (
            Arc::new(Float64Array::from(vec![0.5, 1.5, 2.5])),
            Arc::new(Float64Array::from(vec![2.5, 0.5, 3.5])),
        ),
        (
            Arc::new(Date32Array::from(vec![19723, 19724, 19725])),
            Arc::new(Date32Array::from(vec![19725, 19723, 19726])),
        ),
        (
            Arc::new(Date64Array::from(days([0, 1, 2]).to_vec())),
            Arc::new(Date64Array::from(days([2, 0, 3]).to_vec())),
        ),
        (
            Arc::new(TimestampMillisecondArray::from(days([0, 1, 2]).to_vec())),
            Arc::new(TimestampMillisecondArray::from(days([2, 0, 3]).to_vec())),
        ),
        (
            Arc::new(
                TimestampNanosecondArray::from(nanos([0, 1, 2]).to_vec())
                    .with_timezone("America/New_York"),
            ),
            Arc::new(
                TimestampNanosecondArray::from(nanos([2, 0, 3]).to_vec())
                    .with_timezone("America/New_York"),
            ),
        ),
    ]
}

fn assert_positions(scale: ConfiguredScale, values: &ArrayRef, expected: [f32; 2]) {
    let positions = scale
        .scale_to_numeric(values)
        .unwrap()
        .as_vec(values.len(), None);
    assert_eq!(positions[..2], expected, "{}", values.data_type());
    assert!(positions[2].is_nan(), "{}", values.data_type());
}

#[test]
fn ordinal_scales_map_64_bit_and_temporal_domains() {
    for (domain, values) in domains() {
        let range = Arc::new(Float32Array::from(vec![1.0, 2.0, 3.0])) as ArrayRef;
        let scale = OrdinalScale::configured(domain).with_range(range);
        assert_positions(scale, &values, [3.0, 1.0]);
    }
}

#[test]
fn band_scales_map_64_bit_and_temporal_domains() {
    for (domain, values) in domains() {
        let scale = BandScale::configured(domain, (0.0, 300.0));
        assert_positions(scale, &values, [200.0, 0.0]);
    }
}

#[test]
fn point_scales_map_64_bit_and_temporal_domains() {
    for (domain, values) in domains() {
        let scale = PointScale::configured(domain, (0.0, 200.0));
        assert_positions(scale, &values, [200.0, 0.0]);
    }
}

/// The category at `position` of `scale`, as a string, or `None` for no category.
fn category(scale: &ConfiguredScale, position: f64) -> Option<String> {
    use arrow::array::AsArray;
    let found = scale.invert_category(position).unwrap()?;
    assert_eq!(found.len(), 1);
    Some(found.as_string::<i32>().value(0).to_string())
}

/// Bands of the categories `a`, `b`, and `c` over `range`, at 10 to 90, 110 to 190, and 210 to
/// 290 of a range from 0 to 300.
fn bands(range: (f64, f64)) -> ConfiguredScale {
    let domain = Arc::new(arrow::array::StringArray::from(vec!["a", "b", "c"]));
    BandScale::configured(domain, range)
        .with_option("padding_inner", 0.2)
        .with_option("padding_outer", 0.1)
}

#[test]
fn a_band_scale_gives_the_category_whose_band_holds_a_position() {
    let scale = bands((0.0, 300.0));
    assert_eq!(category(&scale, 10.0).as_deref(), Some("a"));
    assert_eq!(category(&scale, 50.0).as_deref(), Some("a"));
    assert_eq!(category(&scale, 150.0).as_deref(), Some("b"));
    assert_eq!(category(&scale, 290.0).as_deref(), Some("c"));
    // The padding between two bands, before the first band, and after the last.
    assert_eq!(category(&scale, 100.0), None);
    assert_eq!(category(&scale, 5.0), None);
    assert_eq!(category(&scale, 295.0), None);
    assert_eq!(category(&scale, -40.0), None);
    assert_eq!(category(&scale, 340.0), None);
    assert_eq!(category(&scale, f64::NAN), None);
}

#[test]
fn a_band_scale_of_a_reversed_range_gives_the_categories_from_its_far_end() {
    let scale = bands((300.0, 0.0));
    assert_eq!(category(&scale, 250.0).as_deref(), Some("a"));
    assert_eq!(category(&scale, 150.0).as_deref(), Some("b"));
    assert_eq!(category(&scale, 50.0).as_deref(), Some("c"));
    assert_eq!(category(&scale, 200.0), None);
}

/// A scale that places its marks at the middle of each band, or at an offset, has the bands of
/// the scale that places them at the start.
#[test]
fn the_place_of_a_mark_in_its_band_moves_no_band() {
    for scale in [
        bands((0.0, 300.0)).with_option("band", 0.5),
        bands((0.0, 300.0)).with_option("range_offset", 30.0),
    ] {
        assert_eq!(category(&scale, 12.0).as_deref(), Some("a"));
        assert_eq!(category(&scale, 88.0).as_deref(), Some("a"));
        assert_eq!(category(&scale, 100.0), None);
        assert_eq!(category(&scale, 112.0).as_deref(), Some("b"));
    }
}

#[test]
fn a_point_scale_gives_the_category_of_the_nearest_point_inside_its_range() {
    let domain = Arc::new(arrow::array::StringArray::from(vec!["a", "b", "c"]));
    // Points at 0, 150, and 300.
    let scale = PointScale::configured(domain.clone(), (0.0, 300.0));
    assert_eq!(category(&scale, 0.0).as_deref(), Some("a"));
    assert_eq!(category(&scale, 70.0).as_deref(), Some("a"));
    assert_eq!(category(&scale, 80.0).as_deref(), Some("b"));
    assert_eq!(category(&scale, 300.0).as_deref(), Some("c"));
    assert_eq!(category(&scale, -1.0), None);
    assert_eq!(category(&scale, 301.0), None);
    let reversed = PointScale::configured(domain, (300.0, 0.0));
    assert_eq!(category(&reversed, 290.0).as_deref(), Some("a"));
    assert_eq!(category(&reversed, 10.0).as_deref(), Some("c"));
}

/// A scale whose range does not place categories along positions has no category at a position.
#[test]
fn another_scale_has_no_category_at_a_position() {
    let linear = avenger_scales::scales::linear::LinearScale::configured((0.0, 1.0), (0.0, 300.0));
    assert!(linear.invert_category(150.0).unwrap().is_none());
}
