//! Tests for `RasterMark`: structural `Raster2D` recognition, scale/channel inference, transpose
//! swapping, domain-pair synthesis, and validation diagnostics.

use std::sync::Arc;

use arrow::{
    array::{
        ArrayRef, Float64Array, Int64Array, ListArray, RecordBatch, StringArray, StructArray,
        TimestampMicrosecondArray,
    },
    buffer::OffsetBuffer,
    datatypes::{DataType, Field, Fields, Schema, TimeUnit},
};
use avenger_chart::{prelude::*, proto::scale, raster};

fn list_f64(rows: &[&[f64]]) -> ArrayRef {
    let field = Arc::new(Field::new_list_field(DataType::Float64, true));
    let offsets = OffsetBuffer::from_lengths(rows.iter().map(|r| r.len()));
    let flat: Vec<f64> = rows.iter().flat_map(|r| r.iter().copied()).collect();
    Arc::new(ListArray::new(
        field,
        offsets,
        Arc::new(Float64Array::from(flat)),
        None,
    ))
}

fn list_str(rows: &[&[&str]]) -> ArrayRef {
    let field = Arc::new(Field::new_list_field(DataType::Utf8, true));
    let offsets = OffsetBuffer::from_lengths(rows.iter().map(|r| r.len()));
    let flat: Vec<&str> = rows.iter().flat_map(|r| r.iter().copied()).collect();
    Arc::new(ListArray::new(
        field,
        offsets,
        Arc::new(StringArray::from(flat)),
        None,
    ))
}

fn list_ts(rows: &[&[i64]]) -> ArrayRef {
    let ts_ty = DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into()));
    let field = Arc::new(Field::new_list_field(ts_ty, true));
    let offsets = OffsetBuffer::from_lengths(rows.iter().map(|r| r.len()));
    let flat: Vec<i64> = rows.iter().flat_map(|r| r.iter().copied()).collect();
    let arr = TimestampMicrosecondArray::from(flat).with_timezone("UTC");
    Arc::new(ListArray::new(field, offsets, Arc::new(arr), None))
}

fn raster_scale_struct(
    scale_type: &str,
    base: Option<f64>,
    exponent: Option<f64>,
    constant: Option<f64>,
    rows: usize,
) -> ArrayRef {
    let fields = Fields::from(vec![
        Field::new("type", DataType::Utf8, true),
        Field::new("base", DataType::Float64, true),
        Field::new("exponent", DataType::Float64, true),
        Field::new("constant", DataType::Float64, true),
    ]);
    let cols: Vec<ArrayRef> = vec![
        Arc::new(StringArray::from(vec![scale_type; rows])),
        Arc::new(Float64Array::from(vec![base; rows])),
        Arc::new(Float64Array::from(vec![exponent; rows])),
        Arc::new(Float64Array::from(vec![constant; rows])),
    ];
    Arc::new(StructArray::new(fields, cols, None))
}

fn raster_2d_col(
    width: i64,
    height: i64,
    x_domain: ArrayRef,
    x_scale: ArrayRef,
    y_domain: ArrayRef,
    y_scale: ArrayRef,
    values: ArrayRef,
) -> ArrayRef {
    let rows = values.len();
    let fields = Fields::from(vec![
        Field::new("width", DataType::Int64, true),
        Field::new("height", DataType::Int64, true),
        Field::new("x_domain", x_domain.data_type().clone(), true),
        Field::new("x_scale", x_scale.data_type().clone(), true),
        Field::new("y_domain", y_domain.data_type().clone(), true),
        Field::new("y_scale", y_scale.data_type().clone(), true),
        Field::new("values", values.data_type().clone(), true),
    ]);
    let cols: Vec<ArrayRef> = vec![
        Arc::new(Int64Array::from(vec![width; rows])),
        Arc::new(Int64Array::from(vec![height; rows])),
        x_domain,
        x_scale,
        y_domain,
        y_scale,
        values,
    ];
    Arc::new(StructArray::new(fields, cols, None))
}

fn raster_mark_of(chart: &Chart) -> &RasterMark {
    let avenger_chart::proto::node::Node::Plot(plot) = chart
        .message()
        .root
        .as_ref()
        .unwrap()
        .node
        .as_ref()
        .unwrap()
    else {
        panic!("expected plot");
    };
    let avenger_chart::proto::plot::Coord::Cartesian(cart) = plot.coord.as_ref().unwrap() else {
        panic!("expected cartesian plot");
    };
    let avenger_chart::proto::cartesian_layer::Mark::Raster(spec) =
        cart.layers[0].mark.as_ref().unwrap()
    else {
        panic!("expected raster mark");
    };
    spec
}

#[test]
fn structural_recognition_and_default_fill_inference() {
    let r = raster_2d_col(
        2,
        2,
        list_f64(&[&[1.0, 100.0]]),
        raster_scale_struct("log", Some(2.0), None, None, 1),
        list_f64(&[&[0.0, 16.0]]),
        raster_scale_struct("pow", None, Some(0.5), None, 1),
        list_f64(&[&[1.0, 2.0, 3.0, 4.0]]),
    );
    assert!(raster::is_raster_2d(r.data_type()));
    assert!(!raster::is_raster_2d(&DataType::Float64));

    let batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![Field::new(
            "r",
            r.data_type().clone(),
            true,
        )])),
        vec![r],
    )
    .unwrap();
    let layer = CartesianLayer::raster(batch, RasterMark::builder().raster("r"));
    let chart = Chart::builder(Plot::cartesian([layer])).build().unwrap();
    let spec = raster_mark_of(&chart);

    assert!(spec.x.is_some() && spec.x2.is_some());
    assert!(spec.y.is_some() && spec.y2.is_some());
    assert!(spec.fill.is_some());
    assert!(spec.weight.is_none());
    assert!(spec.opacity.is_none());

    match spec
        .x
        .as_ref()
        .unwrap()
        .scale
        .as_ref()
        .unwrap()
        .r#type
        .as_ref()
        .unwrap()
    {
        scale::Type::Log(log) => assert_eq!(log.base, Some(2.0)),
        other => panic!("expected log scale on x, got {other:?}"),
    }
    match spec
        .y
        .as_ref()
        .unwrap()
        .scale
        .as_ref()
        .unwrap()
        .r#type
        .as_ref()
        .unwrap()
    {
        scale::Type::Pow(pow) => assert_eq!(pow.exponent, Some(0.5)),
        other => panic!("expected pow scale on y, got {other:?}"),
    }
    assert!(matches!(
        spec.fill
            .as_ref()
            .unwrap()
            .scale
            .as_ref()
            .unwrap()
            .r#type
            .as_ref()
            .unwrap(),
        scale::Type::Linear(_)
    ));
}

#[test]
fn symlog_time_and_transpose_inference() {
    let r = raster_2d_col(
        2,
        2,
        list_ts(&[&[0, 1_000_000]]),
        raster_scale_struct("time", None, None, None, 1),
        list_f64(&[&[-10.0, 10.0]]),
        raster_scale_struct("symlog", None, None, Some(0.5), 1),
        list_str(&[&["a", "b", "c", "a"]]),
    );
    let batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![Field::new(
            "r",
            r.data_type().clone(),
            true,
        )])),
        vec![r],
    )
    .unwrap();

    // Transposed: x gets y_scale (symlog constant=0.5), y gets x_scale (time),
    // and ARRAY<STRING> fill infers Ordinal.
    let layer = CartesianLayer::raster(batch, RasterMark::builder().raster("r").transpose(true));
    let chart = Chart::builder(Plot::cartesian([layer])).build().unwrap();
    let spec = raster_mark_of(&chart);

    match spec
        .x
        .as_ref()
        .unwrap()
        .scale
        .as_ref()
        .unwrap()
        .r#type
        .as_ref()
        .unwrap()
    {
        scale::Type::Symlog(s) => assert_eq!(s.constant, Some(0.5)),
        other => panic!("expected symlog scale on transposed x, got {other:?}"),
    }
    assert!(matches!(
        spec.y
            .as_ref()
            .unwrap()
            .scale
            .as_ref()
            .unwrap()
            .r#type
            .as_ref()
            .unwrap(),
        scale::Type::Time(_)
    ));
    assert!(matches!(
        spec.fill
            .as_ref()
            .unwrap()
            .scale
            .as_ref()
            .unwrap()
            .r#type
            .as_ref()
            .unwrap(),
        scale::Type::Ordinal(_)
    ));
}

#[test]
fn categorical_mode_defaults_opacity_for_fill_and_color() {
    let r = raster_2d_col(
        2,
        1,
        list_f64(&[&[0.0, 2.0], &[0.0, 2.0]]),
        raster_scale_struct("linear", None, None, None, 2),
        list_f64(&[&[0.0, 1.0], &[0.0, 1.0]]),
        raster_scale_struct("linear", None, None, None, 2),
        list_f64(&[&[1.0, 2.0], &[3.0, 4.0]]),
    );
    let cat: ArrayRef = Arc::new(StringArray::from(vec!["a", "b"]));
    let batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("r", r.data_type().clone(), true),
            Field::new("cat", DataType::Utf8, true),
        ])),
        vec![r, cat],
    )
    .unwrap();

    for use_color in [false, true] {
        let mut mark = RasterMark::builder().raster("r");
        mark = if use_color {
            mark.color("cat")
        } else {
            mark.fill("cat")
        };
        let layer = CartesianLayer::raster(batch.clone(), mark);
        let chart = Chart::builder(Plot::cartesian([layer])).build().unwrap();
        let spec = raster_mark_of(&chart);
        assert!(spec.weight.is_some());
        assert!(spec.opacity.is_none());
        let color_enc = if use_color {
            spec.color.as_ref().unwrap()
        } else {
            spec.fill.as_ref().unwrap()
        };
        assert!(matches!(
            color_enc.scale.as_ref().unwrap().r#type.as_ref().unwrap(),
            scale::Type::Ordinal(_)
        ));
        assert!(matches!(
            spec.weight
                .as_ref()
                .unwrap()
                .scale
                .as_ref()
                .unwrap()
                .r#type
                .as_ref()
                .unwrap(),
            scale::Type::Linear(_)
        ));
    }
}

#[test]
fn domain_pair_list_synthesizes_partner_channel() {
    let x_dom = list_f64(&[&[0.0, 10.0]]);
    let y_dom = list_f64(&[&[0.0, 5.0]]);
    let vals = list_f64(&[&[1.0, 2.0]]);
    let w: ArrayRef = Arc::new(Int64Array::from(vec![2]));
    let h: ArrayRef = Arc::new(Int64Array::from(vec![1]));

    // Low-level domain-pair lists without a Raster2D column synthesize x2/y2.
    let low_level_batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("x_dom", x_dom.data_type().clone(), true),
            Field::new("y_dom", y_dom.data_type().clone(), true),
            Field::new("vals", vals.data_type().clone(), true),
            Field::new("w", DataType::Int64, true),
            Field::new("h", DataType::Int64, true),
        ])),
        vec![x_dom.clone(), y_dom.clone(), vals.clone(), w, h],
    )
    .unwrap();
    let layer = CartesianLayer::raster(
        low_level_batch,
        RasterMark::builder()
            .x(Encoding::scaled_field("x_dom").axis(Axis::builder().title("Longitude")))
            .y("y_dom")
            .width("w")
            .height("h")
            .fill("vals"),
    );
    let chart = Chart::builder(Plot::cartesian([layer])).build().unwrap();
    let spec = raster_mark_of(&chart);
    assert!(spec.x2.is_some());
    assert!(spec.y2.is_some());

    // Raster2D column with explicit `x` override on a domain-pair list also synthesizes `x2`.
    let r = raster_2d_col(
        2,
        1,
        x_dom.clone(),
        raster_scale_struct("linear", None, None, None, 1),
        y_dom.clone(),
        raster_scale_struct("linear", None, None, None, 1),
        vals,
    );
    let r_batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("r", r.data_type().clone(), true),
            Field::new("x_dom", x_dom.data_type().clone(), true),
        ])),
        vec![r, x_dom],
    )
    .unwrap();
    let layer = CartesianLayer::raster(
        r_batch,
        RasterMark::builder()
            .raster("r")
            .x(Encoding::scaled_field("x_dom").axis(Axis::builder().title("Longitude"))),
    );
    let chart = Chart::builder(Plot::cartesian([layer])).build().unwrap();
    let spec = raster_mark_of(&chart);
    assert!(spec.x2.is_some());
    assert!(spec.y2.is_some());
}

#[test]
fn validation_rejects_invalid_raster_specs() {
    let vals = list_f64(&[&[1.0, 2.0]]);
    let cat: ArrayRef = Arc::new(StringArray::from(vec!["a"]));
    let batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("vals", vals.data_type().clone(), true),
            Field::new("cat", DataType::Utf8, true),
            Field::new("x", DataType::Float64, true),
            Field::new("x2", DataType::Float64, true),
            Field::new("y", DataType::Float64, true),
            Field::new("y2", DataType::Float64, true),
            Field::new("w", DataType::Int64, true),
            Field::new("h", DataType::Int64, true),
        ])),
        vec![
            vals,
            cat,
            Arc::new(Float64Array::from(vec![0.0])),
            Arc::new(Float64Array::from(vec![2.0])),
            Arc::new(Float64Array::from(vec![0.0])),
            Arc::new(Float64Array::from(vec![1.0])),
            Arc::new(Int64Array::from(vec![2])),
            Arc::new(Int64Array::from(vec![1])),
        ],
    )
    .unwrap();

    // Missing explicit geometry without a Raster2D column.
    let err = Chart::builder(Plot::cartesian([CartesianLayer::raster(
        batch.clone(),
        RasterMark::builder().fill("vals"),
    )]))
    .build()
    .unwrap_err();
    assert!(err.to_string().contains("requires `x`"), "{err}");

    // Scalar fill with no list/Raster2D opacity.
    let err = Chart::builder(Plot::cartesian([CartesianLayer::raster(
        batch.clone(),
        RasterMark::builder()
            .x("x")
            .x2("x2")
            .y("y")
            .y2("y2")
            .width("w")
            .height("h")
            .fill("cat"),
    )]))
    .build()
    .unwrap_err();
    assert!(err.to_string().contains("grid column"), "{err}");

    // Non-Raster2D column on `raster` channel.
    let err = Chart::builder(Plot::cartesian([CartesianLayer::raster(
        batch,
        RasterMark::builder().raster("cat"),
    )]))
    .build()
    .unwrap_err();
    assert!(err.to_string().contains("Raster2D"), "{err}");
}
