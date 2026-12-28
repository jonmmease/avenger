//! Evaluation tests for `RasterMark`: continuous/log/`zero_transparent`/`transpose`/rendering
//! defaults, categorical Oklab blending + point-style circle legend + suppressed opacity legend,
//! single-color density, value-by-alpha, mismatched dimensions, facets, and degenerate grids.

use std::sync::Arc;

use arrow::{
    array::{ArrayRef, Float64Array, Int64Array, ListArray, RecordBatch, StringArray, StructArray},
    buffer::OffsetBuffer,
    datatypes::{DataType, Field, Fields, Schema},
};
use avenger_chart::prelude::*;
use avenger_chart_eval::{ChartEvaluator, Registry};
use avenger_color::mix::OklabMixer;
use avenger_common::types::SymbolShape;
use avenger_format_number_d3::D3NumberFormatProvider;
use avenger_scenegraph::{
    marks::{
        group::SceneGroup,
        image::{SceneImageMark, SceneImageSource},
        mark::SceneMark,
        symbol::SceneSymbolMark,
    },
    scene_graph::SceneGraph,
};
use avenger_style::{Cascade, Env, HostInputs, ParseOptions, Sheet, SourceId, StyleTable};
use avenger_typst_label::LabelEngine;

fn engine() -> LabelEngine {
    avenger_typst_label::bundled_label_engine()
        .with_number_formatting(Arc::new(D3NumberFormatProvider::new()))
}

fn cascade() -> Arc<Cascade> {
    let mut no_files = |url: &str, _: Option<&str>| Err(format!("no file `{url}`"));
    let options = ParseOptions {
        allow_import: true,
        ..Default::default()
    };
    let (sheet, diagnostics) = Sheet::load(
        "@import 'std:base.css';",
        None,
        SourceId(1),
        options,
        &mut no_files,
    );
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    Arc::new(Cascade::new(
        &StyleTable::new().with_author(sheet, Env::new()),
    ))
}

fn list_f64_opt(rows: &[&[Option<f64>]]) -> ArrayRef {
    let field = Arc::new(Field::new_list_field(DataType::Float64, true));
    let offsets = OffsetBuffer::from_lengths(rows.iter().map(|r| r.len()));
    let flat: Vec<Option<f64>> = rows.iter().flat_map(|r| r.iter().copied()).collect();
    Arc::new(ListArray::new(
        field,
        offsets,
        Arc::new(Float64Array::from(flat)),
        None,
    ))
}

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

fn raster_scale_struct(scale_type: &str, rows: usize) -> ArrayRef {
    let fields = Fields::from(vec![
        Field::new("type", DataType::Utf8, true),
        Field::new("base", DataType::Float64, true),
        Field::new("exponent", DataType::Float64, true),
        Field::new("constant", DataType::Float64, true),
    ]);
    Arc::new(StructArray::new(
        fields,
        vec![
            Arc::new(StringArray::from(vec![scale_type; rows])),
            Arc::new(Float64Array::from(vec![None::<f64>; rows])),
            Arc::new(Float64Array::from(vec![None::<f64>; rows])),
            Arc::new(Float64Array::from(vec![None::<f64>; rows])),
        ],
        None,
    ))
}

fn raster_2d(
    widths: Vec<Option<i64>>,
    heights: Vec<Option<i64>>,
    x_domain: ArrayRef,
    y_domain: ArrayRef,
    values: ArrayRef,
    scale_type: &str,
) -> ArrayRef {
    let rows = values.len();
    let xs = raster_scale_struct(scale_type, rows);
    let ys = raster_scale_struct(scale_type, rows);
    let fields = Fields::from(vec![
        Field::new("width", DataType::Int64, true),
        Field::new("height", DataType::Int64, true),
        Field::new("x_domain", x_domain.data_type().clone(), true),
        Field::new("x_scale", xs.data_type().clone(), true),
        Field::new("y_domain", y_domain.data_type().clone(), true),
        Field::new("y_scale", ys.data_type().clone(), true),
        Field::new("values", values.data_type().clone(), true),
    ]);
    Arc::new(StructArray::new(
        fields,
        vec![
            Arc::new(Int64Array::from(widths)),
            Arc::new(Int64Array::from(heights)),
            x_domain,
            xs,
            y_domain,
            ys,
            values,
        ],
        None,
    ))
}

fn eval_chart(chart: &Chart) -> avenger_chart_eval::EvaluatedChart {
    ChartEvaluator::new(chart.clone(), cascade(), engine(), Registry::new())
        .unwrap()
        .evaluate(&HostInputs::sized(400.0, 300.0))
        .unwrap()
}

fn find_images(scene: &SceneGraph) -> Vec<&SceneImageMark> {
    let mut out = Vec::new();
    for mark in &scene.marks {
        collect_images(mark, &mut out);
    }
    out
}

fn collect_images<'a>(mark: &'a SceneMark, out: &mut Vec<&'a SceneImageMark>) {
    match mark {
        SceneMark::Image(img) => out.push(img),
        SceneMark::Group(group) => {
            for child in &group.marks {
                collect_images(child, out);
            }
        }
        _ => {}
    }
}

fn inline_pixel(img: &SceneImageMark, row_idx: usize, x: u32, y: u32) -> [u8; 4] {
    let SceneImageSource::Inline(rgba) = img.image.as_vec(img.len as usize, None)[row_idx].clone()
    else {
        panic!("expected inline RGBA image");
    };
    let off = ((y * rgba.width + x) * 4) as usize;
    [
        rgba.data[off],
        rgba.data[off + 1],
        rgba.data[off + 2],
        rgba.data[off + 3],
    ]
}

fn inline_size(img: &SceneImageMark, row_idx: usize) -> (u32, u32) {
    let SceneImageSource::Inline(rgba) = img.image.as_vec(img.len as usize, None)[row_idx].clone()
    else {
        panic!("expected inline RGBA image");
    };
    (rgba.width, rgba.height)
}

fn guide_groups<'a>(eval: &'a avenger_chart_eval::EvaluatedChart) -> Vec<&'a SceneGroup> {
    let plot_names: std::collections::HashSet<&str> =
        eval.plots.iter().map(|p| p.name.as_str()).collect();
    eval.scene
        .marks
        .iter()
        .filter_map(|mark| match mark {
            SceneMark::Group(group) if !plot_names.contains(group.name.as_str()) => Some(group),
            _ => None,
        })
        .collect()
}

fn has_gradient_rect(marks: &[SceneMark]) -> bool {
    marks.iter().any(|mark| match mark {
        SceneMark::Rect(rect) => !rect.gradients.is_empty(),
        SceneMark::Group(group) => has_gradient_rect(&group.marks),
        _ => false,
    })
}

fn has_symbol(marks: &[SceneMark]) -> bool {
    marks.iter().any(|mark| match mark {
        SceneMark::Symbol(_) => true,
        SceneMark::Group(group) => has_symbol(&group.marks),
        _ => false,
    })
}

fn colorbar_groups<'a>(eval: &'a avenger_chart_eval::EvaluatedChart) -> Vec<&'a SceneGroup> {
    guide_groups(eval)
        .into_iter()
        .filter(|g| has_gradient_rect(&g.marks))
        .collect()
}

fn symbol_legend_groups<'a>(eval: &'a avenger_chart_eval::EvaluatedChart) -> Vec<&'a SceneGroup> {
    guide_groups(eval)
        .into_iter()
        .filter(|g| has_symbol(&g.marks))
        .collect()
}

fn legend_count(eval: &avenger_chart_eval::EvaluatedChart) -> usize {
    colorbar_groups(eval).len() + symbol_legend_groups(eval).len()
}

fn find_symbols<'a>(mark: &'a SceneMark, out: &mut Vec<&'a SceneSymbolMark>) {
    match mark {
        SceneMark::Symbol(sym) => out.push(sym),
        SceneMark::Group(group) => {
            for child in &group.marks {
                find_symbols(child, out);
            }
        }
        _ => {}
    }
}

#[test]
fn continuous_heatmap_linear_log_zero_transparent_transpose_and_rendering() {
    let r = raster_2d(
        vec![Some(3)],
        vec![Some(2)],
        list_f64(&[&[0.0, 3.0]]),
        list_f64(&[&[0.0, 2.0]]),
        list_f64_opt(&[&[
            Some(0.0),
            Some(1.0),
            Some(2.0),
            Some(f64::NAN),
            None,
            Some(0.0),
        ]]),
        "linear",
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

    // Default rendering is pixelated (`smooth: false`), `zero_transparent: true` makes 0, NaN,
    // and NULL all transparent while [1.0, 2.0] maps across `["#000000", "#ff0000"]`.
    let layer = CartesianLayer::raster(
        batch.clone(),
        RasterMark::builder()
            .raster("r")
            .zero_transparent(true)
            .fill(
                Encoding::scaled_field("r")
                    .scale(Scale::builder().values(vec!["#000000", "#ff0000"])),
            ),
    );
    let chart = Chart::builder(Plot::cartesian([layer])).build().unwrap();
    let eval = eval_chart(&chart);
    let imgs = find_images(&eval.scene);
    assert_eq!(imgs.len(), 1);
    assert!(
        !imgs[0].smooth,
        "default raster rendering must be pixelated"
    );
    assert!(!imgs[0].aspect);
    assert_eq!(inline_size(imgs[0], 0), (3, 2));
    assert_eq!(inline_pixel(imgs[0], 0, 0, 0), [0, 0, 0, 0]); // 0 -> transparent
    assert_eq!(inline_pixel(imgs[0], 0, 1, 0), [0, 0, 0, 255]); // 1 -> bottom of scale
    assert_eq!(inline_pixel(imgs[0], 0, 2, 0), [255, 0, 0, 255]); // 2 -> top of scale
    assert_eq!(inline_pixel(imgs[0], 0, 0, 1), [0, 0, 0, 0]); // NaN -> transparent
    assert_eq!(inline_pixel(imgs[0], 0, 1, 1), [0, 0, 0, 0]); // NULL -> transparent
    assert_eq!(inline_pixel(imgs[0], 0, 2, 1), [0, 0, 0, 0]); // 0 -> transparent
    assert_eq!(
        colorbar_groups(&eval).len(),
        1,
        "continuous fill should draw a colorbar legend"
    );
    assert!(
        symbol_legend_groups(&eval).is_empty(),
        "continuous fill should not draw a symbol legend"
    );

    // Smooth rendering override + log scale (0.0 must be masked cleanly without error).
    let layer_log = CartesianLayer::raster(
        batch,
        RasterMark::builder()
            .raster("r")
            .image_rendering(ImageRendering::Smooth)
            .fill(
                Encoding::scaled_field("r")
                    .scale(Scale::log(LogScale::default()).values(vec!["#0000ff", "#ff0000"])),
            ),
    );
    let eval_log = eval_chart(
        &Chart::builder(Plot::cartesian([layer_log]))
            .build()
            .unwrap(),
    );
    let imgs_log = find_images(&eval_log.scene);
    assert!(imgs_log[0].smooth);
    assert_eq!(inline_pixel(imgs_log[0], 0, 0, 0), [0, 0, 0, 0]); // 0 excluded on log scale
    assert_eq!(inline_pixel(imgs_log[0], 0, 1, 0), [0, 0, 255, 255]); // 1.0 -> bottom of scale
    assert_eq!(inline_pixel(imgs_log[0], 0, 2, 0), [255, 0, 0, 255]); // 2.0 -> top of scale

    // Transpose swaps (width, height) and maps (row, col) -> (col, row).
    let r_rect = raster_2d(
        vec![Some(3)],
        vec![Some(1)],
        list_f64(&[&[0.0, 3.0]]),
        list_f64(&[&[0.0, 1.0]]),
        list_f64(&[&[0.0, 0.5, 1.0]]),
        "linear",
    );
    let batch_rect = RecordBatch::try_new(
        Arc::new(Schema::new(vec![Field::new(
            "r",
            r_rect.data_type().clone(),
            true,
        )])),
        vec![r_rect],
    )
    .unwrap();
    let layer_t = CartesianLayer::raster(
        batch_rect,
        RasterMark::builder().raster("r").transpose(true).fill(
            Encoding::scaled_field("r").scale(Scale::builder().values(vec!["#000000", "#00ff00"])),
        ),
    );
    let eval_t = eval_chart(&Chart::builder(Plot::cartesian([layer_t])).build().unwrap());
    let imgs_t = find_images(&eval_t.scene);
    assert_eq!(inline_size(imgs_t[0], 0), (1, 3));
    assert_eq!(inline_pixel(imgs_t[0], 0, 0, 0), [0, 0, 0, 255]);
    assert_eq!(inline_pixel(imgs_t[0], 0, 0, 2), [0, 255, 0, 255]);
}

#[test]
fn categorical_oklab_blending_circle_legend_and_suppressed_opacity_legend() {
    let r = raster_2d(
        vec![Some(3), Some(3)],
        vec![Some(1), Some(1)],
        list_f64(&[&[0.0, 3.0], &[0.0, 3.0]]),
        list_f64(&[&[0.0, 1.0], &[0.0, 1.0]]),
        list_f64(&[&[1.0, 2.0, 0.0], &[1.0, 2.0, 0.0]]), // px 0: total 2, px 1: total 4, px 2: empty
        "linear",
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

    let layer = CartesianLayer::raster(
        batch.clone(),
        RasterMark::builder().raster("r").fill(
            Encoding::scaled_field("cat")
                .scale(Scale::builder().values(vec!["#ff0000", "#0000ff"])),
        ),
    );
    let eval = eval_chart(&Chart::builder(Plot::cartesian([layer])).build().unwrap());
    let imgs = find_images(&eval.scene);
    assert_eq!(imgs.len(), 1);
    assert_eq!(imgs[0].len, 1);

    let expected_rgb = OklabMixer::new(&[[1.0, 0.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0]])
        .mix(&[1.0, 1.0])
        .unwrap();
    let px0 = inline_pixel(imgs[0], 0, 0, 0);
    let px1 = inline_pixel(imgs[0], 0, 1, 0);
    for (actual, exp) in px0[..3].iter().zip(expected_rgb) {
        let exp_u8 = (exp * 255.0).round() as i32;
        assert!(
            (*actual as i32 - exp_u8).abs() <= 1,
            "px0 expected Oklab mix ~{exp_u8}, got {actual}"
        );
    }
    for (actual, exp) in px1[..3].iter().zip(expected_rgb) {
        let exp_u8 = (exp * 255.0).round() as i32;
        assert!(
            (*actual as i32 - exp_u8).abs() <= 1,
            "px1 expected Oklab mix ~{exp_u8}, got {actual}"
        );
    }
    assert_eq!(px0[3], (0.157_f32 * 255.0).round() as u8); // domain min maps to 0.157
    assert_eq!(px1[3], 255); // domain max maps to 1.0
    assert_eq!(inline_pixel(imgs[0], 0, 2, 0), [0, 0, 0, 0]);

    // Exactly ONE legend (categorical symbol legend, NO opacity legend by default).
    let legends = symbol_legend_groups(&eval);
    assert_eq!(
        legends.len(),
        1,
        "expected only 1 symbol legend, got {}",
        legends.len()
    );
    assert!(
        colorbar_groups(&eval).is_empty(),
        "categorical fill with suppressed opacity legend should have no colorbar"
    );
    let mut syms = Vec::new();
    let legend_mark = SceneMark::Group(legends[0].clone());
    find_symbols(&legend_mark, &mut syms);
    assert!(
        !syms.is_empty(),
        "categorical legend must have symbol swatches"
    );
    for sym in syms {
        for shape in sym.shapes.iter() {
            assert_eq!(*shape, SymbolShape::Circle);
        }
    }

    // Explicit `opacity` legend brings back a second legend.
    let layer_with_op_legend = CartesianLayer::raster(
        batch,
        RasterMark::builder()
            .raster("r")
            .fill(
                Encoding::scaled_field("cat")
                    .scale(Scale::builder().values(vec!["#ff0000", "#0000ff"])),
            )
            .weight(Encoding::scaled_field("r").legend(Legend::builder().title("Density"))),
    );
    let eval_op = eval_chart(
        &Chart::builder(Plot::cartesian([layer_with_op_legend]))
            .build()
            .unwrap(),
    );
    assert_eq!(legend_count(&eval_op), 2);
}

#[test]
fn single_color_density_and_value_by_alpha_and_dimension_mismatch() {
    let mean_temp = raster_2d(
        vec![Some(2)],
        vec![Some(1)],
        list_f64(&[&[0.0, 2.0]]),
        list_f64(&[&[0.0, 1.0]]),
        list_f64(&[&[0.0, 10.0]]),
        "linear",
    );
    let counts = raster_2d(
        vec![Some(2)],
        vec![Some(1)],
        list_f64(&[&[0.0, 2.0]]),
        list_f64(&[&[0.0, 1.0]]),
        list_f64(&[&[1.0, 10.0]]),
        "linear",
    );
    let batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("temp", mean_temp.data_type().clone(), true),
            Field::new("n", counts.data_type().clone(), true),
        ])),
        vec![mean_temp, counts],
    )
    .unwrap();

    // Single-color density: constant steelblue fill, weight from `n`.
    let density = CartesianLayer::raster(
        batch.clone(),
        RasterMark::builder()
            .raster("n")
            .fill(Encoding::direct_value("#4682b4"))
            .weight(Encoding::scaled_field("n")),
    );
    let eval_d = eval_chart(&Chart::builder(Plot::cartesian([density])).build().unwrap());
    let imgs_d = find_images(&eval_d.scene);
    let p_low = inline_pixel(imgs_d[0], 0, 0, 0);
    let p_high = inline_pixel(imgs_d[0], 0, 1, 0);
    assert_eq!(p_low[3], (0.157_f32 * 255.0).round() as u8);
    assert_eq!(p_high[3], 255);

    // Value-by-alpha: color from `temp`, alpha from `n`.
    let vba = CartesianLayer::raster(
        batch,
        RasterMark::builder()
            .fill(
                Encoding::scaled_field("temp")
                    .scale(Scale::builder().values(vec!["#0000ff", "#ff0000"])),
            )
            .weight(Encoding::scaled_field("n")),
    );
    let eval_vba = eval_chart(&Chart::builder(Plot::cartesian([vba])).build().unwrap());
    let imgs_vba = find_images(&eval_vba.scene);
    let low = inline_pixel(imgs_vba[0], 0, 0, 0);
    let high = inline_pixel(imgs_vba[0], 0, 1, 0);
    assert_eq!(&low[..3], &[0, 0, 255]);
    assert_eq!(low[3], (0.157_f32 * 255.0).round() as u8);
    assert_eq!(&high[..3], &[255, 0, 0]);
    assert_eq!(high[3], 255);

    // Mismatched Raster2D dimensions (2x4 vs 4x2) must fail clearly.
    let r24 = raster_2d(
        vec![Some(2)],
        vec![Some(4)],
        list_f64(&[&[0.0, 2.0]]),
        list_f64(&[&[0.0, 4.0]]),
        list_f64(&[&[1.0; 8]]),
        "linear",
    );
    let r42 = raster_2d(
        vec![Some(4)],
        vec![Some(2)],
        list_f64(&[&[0.0, 4.0]]),
        list_f64(&[&[0.0, 2.0]]),
        list_f64(&[&[1.0; 8]]),
        "linear",
    );
    let bad = RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("a", r24.data_type().clone(), true),
            Field::new("b", r42.data_type().clone(), true),
        ])),
        vec![r24, r42],
    )
    .unwrap();
    let bad_layer = CartesianLayer::raster(bad, RasterMark::builder().fill("a").weight("b"));
    let chart = Chart::builder(Plot::cartesian([bad_layer]))
        .build()
        .unwrap();
    let err = match ChartEvaluator::new(chart, cascade(), engine(), Registry::new())
        .unwrap()
        .evaluate(&HostInputs::sized(400.0, 300.0))
    {
        Ok(_) => panic!("expected mismatched dimension error"),
        Err(err) => err,
    };
    assert!(
        err.to_string().contains("2x4") && err.to_string().contains("4x2"),
        "{err}"
    );
}

#[test]
fn per_pixel_categorical_and_degenerate_rasters() {
    let r_str = raster_2d(
        vec![Some(2)],
        vec![Some(1)],
        list_f64(&[&[0.0, 2.0]]),
        list_f64(&[&[0.0, 1.0]]),
        list_str(&[&["land", "water"]]),
        "linear",
    );
    let batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![Field::new(
            "r",
            r_str.data_type().clone(),
            true,
        )])),
        vec![r_str],
    )
    .unwrap();
    let layer = CartesianLayer::raster(
        batch,
        RasterMark::builder().raster("r").fill(
            Encoding::scaled_field("r").scale(Scale::builder().values(vec!["#228b22", "#1e90ff"])),
        ),
    );
    let eval = eval_chart(&Chart::builder(Plot::cartesian([layer])).build().unwrap());
    let imgs = find_images(&eval.scene);
    assert_eq!(inline_pixel(imgs[0], 0, 0, 0), [0x22, 0x8b, 0x22, 255]);
    assert_eq!(inline_pixel(imgs[0], 0, 1, 0), [0x1e, 0x90, 0xff, 255]);
    assert_eq!(symbol_legend_groups(&eval).len(), 1);

    // Degenerate 0x0 and NULL dimensions draw cleanly with zero images and no panic.
    let r_deg = raster_2d(
        vec![Some(0), None],
        vec![Some(0), Some(2)],
        list_f64(&[&[0.0, 1.0], &[0.0, 1.0]]),
        list_f64(&[&[0.0, 1.0], &[0.0, 1.0]]),
        list_f64(&[&[], &[]]),
        "linear",
    );
    let deg_batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![Field::new(
            "r",
            r_deg.data_type().clone(),
            true,
        )])),
        vec![r_deg],
    )
    .unwrap();
    let deg_layer = CartesianLayer::raster(deg_batch, RasterMark::builder().raster("r"));
    let eval_deg = eval_chart(
        &Chart::builder(Plot::cartesian([deg_layer]))
            .build()
            .unwrap(),
    );
    assert!(find_images(&eval_deg.scene).is_empty());
}

#[test]
fn faceted_rasters_share_colorbar_and_categorical_legend() {
    let r = raster_2d(
        vec![Some(2), Some(2)],
        vec![Some(1), Some(1)],
        list_f64(&[&[0.0, 2.0], &[0.0, 2.0]]),
        list_f64(&[&[0.0, 1.0], &[0.0, 1.0]]),
        list_f64(&[&[0.0, 5.0], &[5.0, 10.0]]),
        "linear",
    );
    let facet: ArrayRef = Arc::new(StringArray::from(vec!["p1", "p2"]));
    let batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("r", r.data_type().clone(), true),
            Field::new("f", DataType::Utf8, true),
        ])),
        vec![r, facet],
    )
    .unwrap();
    let panels = Node::partitions(&batch, "f", PartitionOrder::Ascending, |rows| {
        let layer = CartesianLayer::raster(
            rows,
            RasterMark::builder().raster("r").fill(
                Encoding::scaled_field("r")
                    .scale(Scale::builder().values(vec!["#000000", "#ff0000"])),
            ),
        );
        Ok(Plot::cartesian([layer]))
    })
    .unwrap();
    let wrapped = Chart::builder(Wrap::builder().facet("f").children(panels))
        .build()
        .unwrap();
    let eval = eval_chart(&wrapped);
    let imgs = find_images(&eval.scene);
    assert_eq!(imgs.len(), 2);
    // Shared domain [0, 10]: cell value 5.0 in BOTH facets gets the exact same midpoint color!
    assert_eq!(
        inline_pixel(imgs[0], 0, 1, 0),
        inline_pixel(imgs[1], 0, 0, 0)
    );
    assert_eq!(colorbar_groups(&eval).len(), 1);
}

#[test]
fn pan_zoom_reuses_cached_raster_arc_and_updates_bounds() {
    let image_arc_and_rect =
        |eval: &avenger_chart_eval::EvaluatedChart| -> (Arc<avenger_image::RgbaImage>, [f32; 4]) {
            let imgs = find_images(&eval.scene);
            assert_eq!(imgs.len(), 1);
            let SceneImageSource::Inline(rgba) = imgs[0].image.as_vec(1, None)[0].clone() else {
                panic!("expected inline RGBA image");
            };
            let rect = [
                imgs[0].x.as_vec(1, None)[0],
                imgs[0].y.as_vec(1, None)[0],
                imgs[0].width.as_vec(1, None)[0],
                imgs[0].height.as_vec(1, None)[0],
            ];
            (rgba, rect)
        };

    // Continuous symlog raster: pan/zoom must reuse exact Arc<RgbaImage> and move screen bounds.
    let r = raster_2d(
        vec![Some(4)],
        vec![Some(2)],
        list_f64(&[&[0.0, 4.0]]),
        list_f64(&[&[0.0, 2.0]]),
        list_f64(&[&[0.0, 1.0, 5.0, 20.0, 2.0, 0.0, 10.0, 50.0]]),
        "linear",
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
    let layer = CartesianLayer::raster(
        batch,
        RasterMark::builder()
            .raster("r")
            .zero_transparent(true)
            .fill(Encoding::scaled_field("r").scale(
                Scale::symlog(SymlogScale::default()).values(vec!["#000000", "#00ff00", "#ff0000"]),
            )),
    );
    let chart = Chart::builder(Plot::cartesian([layer])).build().unwrap();
    let mut eval = ChartEvaluator::new(chart, cascade(), engine(), Registry::new()).unwrap();
    let host = HostInputs::sized(400.0, 300.0);
    let first = eval.evaluate(&host).unwrap();
    let (img1, rect1) = image_arc_and_rect(&first);

    {
        let x_view = eval.scale_view_mut(0, Channel::X).expect("x view");
        *x_view = x_view.clone().pan(25.0).unwrap().zoom(1.0, 2.0).unwrap();
    }
    {
        let y_view = eval.scale_view_mut(0, Channel::Y).expect("y view");
        *y_view = y_view.clone().pan(-15.0).unwrap();
    }
    let second = eval.evaluate(&host).unwrap();
    let (img2, rect2) = image_arc_and_rect(&second);
    assert!(
        Arc::ptr_eq(&img1, &img2),
        "pan/zoom must reuse cached Arc<RgbaImage>"
    );
    assert_ne!(rect1, rect2, "pan/zoom must update raster screen rect");

    // Clearing/updating selections invalidates the cache and preserves identical pixels.
    eval.set_selections(Default::default());
    let third = eval.evaluate(&host).unwrap();
    let (img3, rect3) = image_arc_and_rect(&third);
    assert_eq!(rect3, rect2);
    assert_eq!(img3.data, img1.data);

    // Categorical Oklab raster: pan/zoom must also reuse exact Arc<RgbaImage> and move bounds.
    let rc = raster_2d(
        vec![Some(3), Some(3)],
        vec![Some(1), Some(1)],
        list_f64(&[&[0.0, 3.0], &[0.0, 3.0]]),
        list_f64(&[&[0.0, 1.0], &[0.0, 1.0]]),
        list_f64(&[&[1.0, 2.0, 0.0], &[1.0, 2.0, 0.0]]),
        "linear",
    );
    let cat: ArrayRef = Arc::new(StringArray::from(vec!["a", "b"]));
    let cat_batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("r", rc.data_type().clone(), true),
            Field::new("cat", DataType::Utf8, true),
        ])),
        vec![rc, cat],
    )
    .unwrap();
    let cat_layer = CartesianLayer::raster(
        cat_batch,
        RasterMark::builder().raster("r").fill(
            Encoding::scaled_field("cat")
                .scale(Scale::builder().values(vec!["#ff0000", "#0000ff"])),
        ),
    );
    let cat_chart = Chart::builder(Plot::cartesian([cat_layer]))
        .build()
        .unwrap();
    let mut cat_eval =
        ChartEvaluator::new(cat_chart, cascade(), engine(), Registry::new()).unwrap();
    let cat_first = cat_eval.evaluate(&host).unwrap();
    let (cat1, cat_rect1) = image_arc_and_rect(&cat_first);
    {
        let x_view = cat_eval.scale_view_mut(0, Channel::X).expect("x view");
        *x_view = x_view.clone().pan(20.0).unwrap();
    }
    let cat_second = cat_eval.evaluate(&host).unwrap();
    let (cat2, cat_rect2) = image_arc_and_rect(&cat_second);
    assert!(
        Arc::ptr_eq(&cat1, &cat2),
        "categorical pan/zoom must reuse cached Arc<RgbaImage>"
    );
    assert_ne!(
        cat_rect1, cat_rect2,
        "categorical pan/zoom must update raster screen rect"
    );
}

fn image_arc_and_rect(
    eval: &avenger_chart_eval::EvaluatedChart,
) -> (Arc<avenger_image::RgbaImage>, [f32; 4]) {
    let imgs = find_images(&eval.scene);
    assert_eq!(imgs.len(), 1);
    let SceneImageSource::Inline(rgba) = imgs[0].image.as_vec(1, None)[0].clone() else {
        panic!("expected inline RGBA image");
    };
    let rect = [
        imgs[0].x.as_vec(1, None)[0],
        imgs[0].y.as_vec(1, None)[0],
        imgs[0].width.as_vec(1, None)[0],
        imgs[0].height.as_vec(1, None)[0],
    ];
    (rgba, rect)
}

#[test]
fn raster_selection_opacity_box_lasso_category_and_static_multiplier() {
    use avenger_selection::{Clause, Condition, Resolution, SelectionState};
    use std::collections::BTreeMap;

    let host = HostInputs::sized(400.0, 300.0);

    // 1. Continuous 4x2 raster with x in [0, 4], y in [0, 2], zero cell at (0, 0).
    let r = raster_2d(
        vec![Some(4)],
        vec![Some(2)],
        list_f64(&[&[0.0, 4.0]]),
        list_f64(&[&[0.0, 2.0]]),
        list_f64(&[&[0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0]]),
        "linear",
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
    let op_cond = Encoding::direct_value(0.2).conditional([ConditionalValue::direct_value(
        Predicate::selected("brush"),
        1.0,
    )]);
    let layer = CartesianLayer::raster(
        batch,
        RasterMark::builder()
            .raster("r")
            .x(Encoding::scaled_field("r").selection_field("x"))
            .y(Encoding::scaled_field("r").selection_field("y"))
            .zero_transparent(true)
            .opacity(op_cond),
    );
    let chart = Chart::builder(Plot::cartesian([layer]).id("plot"))
        .selections([Selection::new("brush", SelectionResolution::Global)])
        .build()
        .unwrap();
    let mut eval = ChartEvaluator::new(chart, cascade(), engine(), Registry::new()).unwrap();

    // Empty selection: all non-zero pixels stay at alpha 255 (reuses base image Arc).
    let initial = eval.evaluate(&host).unwrap();
    let (img0, _) = image_arc_and_rect(&initial);
    assert_eq!(inline_pixel(find_images(&initial.scene)[0], 0, 0, 0)[3], 0);
    assert_eq!(
        inline_pixel(find_images(&initial.scene)[0], 0, 1, 0)[3],
        255
    );

    // Box covering x in [1.0, 3.0], y in [1.0, 2.0] (top row, cols 1..3).
    let brush = SelectionState::new(
        Resolution::Global,
        vec![Clause::new("plot")
            .condition(Condition::Range {
                column: "x".into(),
                channel: Some("x".into()),
                ends: Arc::new(Float64Array::from(vec![1.0, 3.0])),
                exclude_start: false,
                exclude_end: false,
                cells: None,
            })
            .condition(Condition::Range {
                column: "y".into(),
                channel: Some("y".into()),
                ends: Arc::new(Float64Array::from(vec![1.0, 2.0])),
                exclude_start: false,
                exclude_end: false,
                cells: None,
            })],
    );
    eval.set_selections(BTreeMap::from([("brush".into(), brush)]));
    let boxed = eval.evaluate(&host).unwrap();
    let bimg = find_images(&boxed.scene)[0];
    assert_eq!(
        inline_pixel(bimg, 0, 0, 0)[3],
        0,
        "empty cell stays transparent"
    );
    assert_eq!(
        inline_pixel(bimg, 0, 1, 0)[3],
        255,
        "inside box stays opaque"
    );
    assert_eq!(
        inline_pixel(bimg, 0, 3, 0)[3],
        51,
        "outside box dims to 20%"
    );
    assert_eq!(inline_pixel(bimg, 0, 1, 1)[3], 51, "bottom row dims to 20%");

    // Clearing selection restores the exact cached base Arc<RgbaImage> pointer.
    eval.set_selections(BTreeMap::new());
    let cleared = eval.evaluate(&host).unwrap();
    let (img2, _) = image_arc_and_rect(&cleared);
    assert!(Arc::ptr_eq(&img0, &img2));

    // 2. Lasso polygon covering left half (x in [0, 2], y in [0, 2]).
    let lasso = SelectionState::new(
        Resolution::Global,
        vec![Clause::new("plot").condition(Condition::Polygon {
            x_column: "x".into(),
            y_column: "y".into(),
            polygons: vec![(
                Arc::new(Float64Array::from(vec![0.0, 2.0, 2.0, 0.0])),
                Arc::new(Float64Array::from(vec![0.0, 0.0, 2.0, 2.0])),
            )],
            cells: None,
        })],
    );
    eval.set_selections(BTreeMap::from([("brush".into(), lasso)]));
    let lassoed = eval.evaluate(&host).unwrap();
    let limg = find_images(&lassoed.scene)[0];
    assert_eq!(inline_pixel(limg, 0, 1, 0)[3], 255);
    assert_eq!(inline_pixel(limg, 0, 3, 0)[3], 51);

    // 3. Categorical raster: static multiplicative opacity + row-level category selection.
    // Use three cells with distinct totals (10, 10, 1) so the weight scale is non-degenerate and
    // maps weight 10 to alpha 1.0 (255).
    let cr = raster_2d(
        vec![Some(3), Some(3)],
        vec![Some(1), Some(1)],
        list_f64(&[&[0.0, 3.0], &[0.0, 3.0]]),
        list_f64(&[&[0.0, 1.0], &[0.0, 1.0]]),
        list_f64(&[&[0.0, 10.0, 1.0], &[10.0, 0.0, 0.0]]),
        "linear",
    );
    let cat_batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("r", cr.data_type().clone(), true),
            Field::new("cat", DataType::Utf8, true),
        ])),
        vec![cr, Arc::new(StringArray::from(vec!["a", "b"]))],
    )
    .unwrap();
    let static_layer = CartesianLayer::raster(
        cat_batch.clone(),
        RasterMark::builder()
            .raster("r")
            .fill(
                Encoding::scaled_field("cat")
                    .scale(Scale::builder().values(vec!["#ff0000", "#0000ff"])),
            )
            .opacity(Encoding::direct_value(0.25)),
    );
    let static_eval = eval_chart(
        &Chart::builder(Plot::cartesian([static_layer]))
            .build()
            .unwrap(),
    );
    let simg = find_images(&static_eval.scene)[0];
    assert_eq!(inline_pixel(simg, 0, 0, 0)[3], 64, "25% of 255 = 64");

    let cat_sel_layer =
        CartesianLayer::raster(
            cat_batch,
            RasterMark::builder()
                .raster("r")
                .fill(
                    Encoding::scaled_field("cat")
                        .scale(Scale::builder().values(vec!["#ff0000", "#0000ff"])),
                )
                .opacity(Encoding::direct_value(0.2).conditional([
                    ConditionalValue::direct_value(Predicate::selected("cat_sel"), 1.0),
                ])),
        );
    let cat_chart = Chart::builder(Plot::cartesian([cat_sel_layer]).id("cat_plot"))
        .selections([Selection::new("cat_sel", SelectionResolution::Global)])
        .build()
        .unwrap();
    let mut cat_eval =
        ChartEvaluator::new(cat_chart, cascade(), engine(), Registry::new()).unwrap();
    cat_eval.set_selections(BTreeMap::from([(
        "cat_sel".into(),
        SelectionState::new(
            Resolution::Global,
            vec![Clause::new("bars").condition(Condition::values(
                "cat",
                None,
                Arc::new(StringArray::from(vec!["a"])),
            ))],
        ),
    )]));
    let cat_out = cat_eval.evaluate(&host).unwrap();
    let cimg = find_images(&cat_out.scene)[0];
    assert_eq!(inline_pixel(cimg, 0, 1, 0)[3], 255, "selected category 'a'");
    assert_eq!(inline_pixel(cimg, 0, 0, 0)[3], 51, "dimmed category 'b'");
}

#[test]
fn raster_cache_survives_install_when_sibling_changes() {
    use avenger_chart_eval::{PreparedChart, UpdateOptions};

    let r = raster_2d(
        vec![Some(4)],
        vec![Some(2)],
        list_f64(&[&[0.0, 4.0]]),
        list_f64(&[&[0.0, 2.0]]),
        list_f64(&[&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]]),
        "linear",
    );
    let r_batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![Field::new(
            "r",
            r.data_type().clone(),
            true,
        )])),
        vec![r],
    )
    .unwrap();
    let make_chart = |counts: Vec<f64>| {
        let bars_batch = RecordBatch::try_new(
            Arc::new(Schema::new(vec![
                Field::new("cat", DataType::Utf8, true),
                Field::new("n", DataType::Float64, true),
            ])),
            vec![
                Arc::new(StringArray::from(vec!["a", "b"])),
                Arc::new(Float64Array::from(counts)),
            ],
        )
        .unwrap();
        let top = Plot::cartesian([CartesianLayer::raster(
            r_batch.clone(),
            RasterMark::builder().raster("r"),
        )]);
        let bottom = Plot::cartesian([CartesianLayer::bar(
            bars_batch,
            BarMark::builder().x("cat").y("n"),
        )]);
        Chart::builder(
            Concat::new(Direction::Column)
                .children([NodeBuilder::from(top), NodeBuilder::from(bottom)]),
        )
            .build()
            .unwrap()
    };

    let host = HostInputs::sized(400.0, 300.0);
    let mut eval = ChartEvaluator::new(
        make_chart(vec![10.0, 20.0]),
        cascade(),
        engine(),
        Registry::new(),
    )
    .unwrap();
    let before = eval.evaluate(&host).unwrap();
    let (img0, _) = image_arc_and_rect(&before);

    let updated =
        PreparedChart::new(make_chart(vec![30.0, 5.0]), &engine(), &Registry::new()).unwrap();
    eval.install(updated, &UpdateOptions::new()).unwrap();
    let after = eval.evaluate(&host).unwrap();
    let (img1, _) = image_arc_and_rect(&after);
    assert!(
        Arc::ptr_eq(&img0, &img1),
        "unchanged raster layer must reuse cached Arc<RgbaImage> across install()"
    );
}
