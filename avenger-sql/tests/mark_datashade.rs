//! End-to-end tests for `mark_datashade(...)` in `avenger.raster`.

mod pass;

use std::sync::Arc;

use arrow::array::{
    AsArray, Date32Array, Float64Array, Int64Array, RecordBatch, StringArray,
    TimestampMicrosecondArray,
};
use arrow::datatypes::{DataType, Field, Float64Type, Int64Type, Schema, TimeUnit};
use avenger_chart::{
    charts_from_arrow,
    events::{types as event_types, Event, ViewportSubscription},
    proto::{
        scale::{Domain, Range, Type as ScaleType},
        Channel,
    },
    Decode,
};
use avenger_chart_eval::{ChartEvaluator, Registry};
use avenger_format_datetime_googlesql::GoogleSqlDateTimeFormatProvider;
use avenger_format_number_googlesql::GoogleSqlNumberFormatProvider;
use avenger_scenegraph::marks::{
    image::{SceneImageMark, SceneImageSource},
    mark::SceneMark,
    symbol::SceneSymbolMark,
};
use avenger_sql::analysis::{replace_held, Held, StatementPlan};
use avenger_style::{Cascade, Env, HostInputs, ParseOptions, Sheet, SourceId, StyleTable};
use avenger_typst_label::LabelEngine;
use datafusion::datasource::MemTable;
use pass::{analysis_in, run_in, session};

fn engine() -> LabelEngine {
    avenger_typst_label::bundled_label_engine()
        .with_number_formatting(Arc::new(GoogleSqlNumberFormatProvider::new()))
        .with_datetime_formatting(Arc::new(GoogleSqlDateTimeFormatProvider::new()))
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

fn points_batch() -> RecordBatch {
    RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("x", DataType::Float64, true),
            Field::new("y", DataType::Float64, true),
            Field::new("xi", DataType::Int64, true),
            Field::new("yi", DataType::Int64, true),
            Field::new("temp", DataType::Float64, true),
            Field::new("weight", DataType::Float64, true),
            Field::new("grp", DataType::Utf8, true),
            Field::new("label", DataType::Utf8, true),
            Field::new(
                "ts",
                DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into())),
                true,
            ),
            Field::new("day", DataType::Date32, true),
        ])),
        vec![
            Arc::new(Float64Array::from(vec![1.0, 2.0, 10.0, 100.0])),
            Arc::new(Float64Array::from(vec![1.0, 2.0, 3.0, 4.0])),
            Arc::new(Int64Array::from(vec![1, 2, 10, 100])),
            Arc::new(Int64Array::from(vec![1, 2, 3, 4])),
            Arc::new(Float64Array::from(vec![10.0, -5.0, 20.0, 30.0])),
            Arc::new(Float64Array::from(vec![1.0, 2.0, 3.0, 4.0])),
            Arc::new(StringArray::from(vec!["a", "a", "b", "b"])),
            Arc::new(StringArray::from(vec!["p1", "p2", "q1", "q2"])),
            Arc::new(
                TimestampMicrosecondArray::from(vec![1_000_000, 2_000_000, 3_000_000, 4_000_000])
                    .with_timezone("UTC"),
            ),
            Arc::new(Date32Array::from(vec![19_000, 19_001, 19_002, 19_003])),
        ],
    )
    .unwrap()
}

fn empty_points_batch() -> RecordBatch {
    RecordBatch::new_empty(points_batch().schema())
}

fn catalog_with(name: &str, batch: RecordBatch) -> avenger_sql::catalog::MemoryCatalog {
    let table = Arc::new(MemTable::try_new(batch.schema(), vec![vec![batch]]).unwrap());
    pass::catalog().with_table(&[name], table)
}

fn first_chart(batch: &RecordBatch, col: &str) -> avenger_chart::Chart {
    let arr = batch.column_by_name(col).expect("chart column");
    let charts = charts_from_arrow(arr, Decode::Auto).unwrap();
    charts[0].as_ref().expect("chart").clone()
}

fn find_images<'a>(
    scene: &'a avenger_scenegraph::scene_graph::SceneGraph,
) -> Vec<&'a SceneImageMark> {
    let mut out = Vec::new();
    fn walk<'a>(mark: &'a SceneMark, out: &mut Vec<&'a SceneImageMark>) {
        match mark {
            SceneMark::Image(img) => out.push(img),
            SceneMark::Group(group) => {
                for child in &group.marks {
                    walk(child, out);
                }
            }
            _ => {}
        }
    }
    for mark in &scene.marks {
        walk(mark, &mut out);
    }
    out
}

fn find_symbols<'a>(
    scene: &'a avenger_scenegraph::scene_graph::SceneGraph,
) -> Vec<&'a SceneSymbolMark> {
    let mut out = Vec::new();
    fn walk<'a>(mark: &'a SceneMark, out: &mut Vec<&'a SceneSymbolMark>) {
        match mark {
            SceneMark::Symbol(sym) => out.push(sym),
            SceneMark::Group(group) => {
                for child in &group.marks {
                    walk(child, out);
                }
            }
            _ => {}
        }
    }
    for mark in &scene.marks {
        walk(mark, &mut out);
    }
    out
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

fn colorbar_count(eval: &avenger_chart_eval::EvaluatedChart) -> usize {
    let plot_names: std::collections::HashSet<&str> =
        eval.plots.iter().map(|p| p.name.as_str()).collect();
    eval.scene
        .marks
        .iter()
        .filter(|mark| match mark {
            SceneMark::Group(group) if !plot_names.contains(group.name.as_str()) => {
                has_gradient_rect(&group.marks)
            }
            _ => false,
        })
        .count()
}

fn symbol_legend_count(eval: &avenger_chart_eval::EvaluatedChart) -> usize {
    let plot_names: std::collections::HashSet<&str> =
        eval.plots.iter().map(|p| p.name.as_str()).collect();
    eval.scene
        .marks
        .iter()
        .filter(|mark| match mark {
            SceneMark::Group(group) if !plot_names.contains(group.name.as_str()) => {
                has_symbol(&group.marks)
            }
            _ => false,
        })
        .count()
}

fn eval_chart(chart: avenger_chart::Chart) -> avenger_chart_eval::EvaluatedChart {
    ChartEvaluator::new(chart, cascade(), engine(), Registry::new())
        .unwrap()
        .evaluate(&HostInputs::sized(400.0, 300.0))
        .unwrap()
}

fn raster_info(chart: &avenger_chart::Chart) -> (i64, i64, Vec<f64>, Vec<f64>) {
    let resolved = chart.resolve();
    let raster_layer = resolved
        .tree
        .layers
        .iter()
        .find(|l| l.table.column_by_name("r").is_some())
        .expect("raster layer");
    let r = raster_layer.table.column_by_name("r").unwrap().as_struct();
    let w = r
        .column_by_name("width")
        .unwrap()
        .as_primitive::<Int64Type>()
        .value(0);
    let h = r
        .column_by_name("height")
        .unwrap()
        .as_primitive::<Int64Type>()
        .value(0);
    let x_dom = r
        .column_by_name("x_domain")
        .unwrap()
        .as_list::<i32>()
        .value(0);
    let y_dom = r
        .column_by_name("y_domain")
        .unwrap()
        .as_list::<i32>()
        .value(0);
    (
        w,
        h,
        x_dom.as_primitive::<Float64Type>().values().to_vec(),
        y_dom.as_primitive::<Float64Type>().values().to_vec(),
    )
}

#[tokio::test]
async fn minimal_mark_datashade_defaults_and_evaluation() {
    let catalog = catalog_with("pts", points_batch());
    let sql = "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE mark_datashade(x, y, scatter_threshold => 0) AS chart
";
    let analysis = analysis_in(&catalog, sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let batches = analysis.run(&session()).await.unwrap();
    let chart = first_chart(&batches[0], "chart");
    assert_eq!(
        raster_info(&chart),
        (600, 400, vec![1.0, 100.0], vec![1.0, 4.0])
    );
    let resolved = chart.resolve();
    let fill_group = resolved
        .scales
        .iter()
        .find(|s| s.channel == Channel::Fill)
        .expect("fill scale");
    assert!(
        matches!(fill_group.spec.r#type, Some(ScaleType::Symlog(_))),
        "expected default symlog fill scale, got {:?}",
        fill_group.spec.r#type
    );
    let eval = eval_chart(chart);
    let imgs = find_images(&eval.scene);
    assert_eq!(imgs.len(), 1);
    assert!(matches!(
        imgs[0].image.as_vec(1, None)[0],
        SceneImageSource::Inline(_)
    ));
}

#[tokio::test]
async fn continuous_categorical_value_by_alpha_and_exclusion() {
    let catalog = catalog_with("pts", points_batch());

    // Custom continuous fill with linear scale + viridis + legend title.
    let sql = "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE mark_datashade(
    x => x,
    y => y,
    fill => fill(AVG(temp), scale => scale(type => 'linear', range => 'viridis'), legend => title('Mean Temp')),
    scatter_threshold => 0
) AS chart
";
    let analysis = analysis_in(&catalog, sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let batches = analysis.run(&session()).await.unwrap();
    let chart = first_chart(&batches[0], "chart");
    let resolved = chart.resolve();
    let fill_group = resolved
        .scales
        .iter()
        .find(|s| s.channel == Channel::Fill)
        .expect("fill scale");
    assert!(matches!(fill_group.spec.r#type, Some(ScaleType::Linear(_))));
    assert!(matches!(fill_group.spec.range, Some(Range::Scheme(ref s)) if s == "viridis"));
    assert_eq!(
        fill_group
            .legend
            .as_ref()
            .and_then(|l| l.title.as_ref())
            .map(|t| t.text.as_str()),
        Some("Mean Temp")
    );
    assert_eq!(find_images(&eval_chart(chart).scene).len(), 1);

    // Categorical Oklab blending + weighted categorical.
    for extra in [
        "color => color(grp, scale => scale(range => 'category10'), legend => title('Group'))",
        "color => grp, opacity => SUM(weight)",
    ] {
        let sql = format!(
            "IMPORT MODULE avenger.raster.mark_datashade;
             FROM pts |> AGGREGATE mark_datashade(x => x, y => y, {extra}, scatter_threshold => 0) AS chart;"
        );
        let batches = run_in(&session(), &catalog, &sql).await.unwrap();
        let chart = first_chart(&batches[0], "chart");
        assert_eq!(find_images(&eval_chart(chart).scene).len(), 1, "{extra}");
    }

    // Value-by-alpha: fill => AVG(temp), opacity => COUNT(*).
    let sql = "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE mark_datashade(
    x => x,
    y => y,
    fill => AVG(temp),
    opacity => COUNT(*)
) AS chart;
";
    let analysis = analysis_in(&catalog, sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let batches = analysis.run(&session()).await.unwrap();
    let chart = first_chart(&batches[0], "chart");
    assert_eq!(find_images(&eval_chart(chart).scene).len(), 1);

    // Mutual exclusion of `fill` and `color`.
    let analysis = analysis_in(
        &catalog,
        "IMPORT MODULE avenger.raster.mark_datashade;
         FROM pts |> AGGREGATE mark_datashade(x => x, y => y, fill => COUNT(*), color => grp) AS chart;",
    );
    assert!(!analysis.diagnostics.is_empty());
}

#[tokio::test]
async fn nonlinear_axis_scale_domain_int_temporal_hconcat_and_empty() {
    let catalog = catalog_with("pts", points_batch());

    // Log axis scale + explicit domain + axis title merges cleanly across anchor and raster.
    let sql = "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE mark_datashade(
    x => x(x, scale => scale(type => log(base => 2), domain => [1.0, 100.0]), axis => title('Log X')),
    y => y,
    navigate => FALSE,
    scatter_threshold => 0
) AS chart;
";
    let analysis = analysis_in(&catalog, sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let batches = analysis.run(&session()).await.unwrap();
    let chart = first_chart(&batches[0], "chart");
    let resolved = chart.resolve();
    let x_group = resolved
        .scales
        .iter()
        .find(|s| s.channel == Channel::X)
        .expect("x scale");
    assert!(matches!(x_group.spec.r#type, Some(ScaleType::Log(_))));
    assert!(matches!(x_group.spec.domain, Some(Domain::Explicit(_))));
    assert_eq!(
        x_group
            .axis
            .as_ref()
            .and_then(|a| a.title.as_ref())
            .map(|t| t.text.as_str()),
        Some("Log X")
    );
    assert_eq!(find_images(&eval_chart(chart).scene).len(), 1);

    // INT64, TIMESTAMP, and DATE axes all evaluate cleanly.
    for (x_col, y_col) in [("xi", "yi"), ("ts", "y"), ("day", "y")] {
        let sql = format!(
            "IMPORT MODULE avenger.raster.mark_datashade;
             FROM pts |> AGGREGATE mark_datashade(x => {x_col}, y => {y_col}, scatter_threshold => 0) AS chart;"
        );
        let batches = run_in(&session(), &catalog, &sql).await.unwrap();
        let chart = first_chart(&batches[0], "chart");
        assert_eq!(
            find_images(&eval_chart(chart).scene).len(),
            1,
            "{x_col}/{y_col}"
        );
    }

    // Multi-view composition with `mark_symbol` via `hconcat`.
    let sql = "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE hconcat(mark_datashade(x, y, scatter_threshold => 0), mark_symbol(x => x, y => y)) AS chart;
";
    let analysis = analysis_in(&catalog, sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let batches = analysis.run(&session()).await.unwrap();
    let chart = first_chart(&batches[0], "chart");
    assert_eq!(find_images(&eval_chart(chart).scene).len(), 1);

    // Empty input table produces zero errors and evaluates cleanly.
    let empty_cat = catalog_with("pts", empty_points_batch());
    let sql = "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE mark_datashade(x, y, scatter_threshold => 0) AS chart
";
    let batches = run_in(&session(), &empty_cat, sql).await.unwrap();
    let chart = first_chart(&batches[0], "chart");
    let _ = eval_chart(chart);
}

#[tokio::test]
async fn mark_datashade_per_pixel_categorical_fill() {
    let catalog = catalog_with("pts", points_batch());
    let sql = "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE mark_datashade(x => x, y => y, fill => MIN_BY(label, ts)) AS chart
";
    let analysis = analysis_in(&catalog, sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let batches = analysis.run(&session()).await.unwrap();
    let chart = first_chart(&batches[0], "chart");
    let resolved = chart.resolve();
    let fill_group = resolved
        .scales
        .iter()
        .find(|s| s.channel == Channel::Fill)
        .expect("fill scale");
    assert!(
        !matches!(fill_group.spec.r#type, Some(ScaleType::Symlog(_))),
        "categorical fill should not use symlog, got {:?}",
        fill_group.spec.r#type
    );
    assert_eq!(find_images(&eval_chart(chart).scene).len(), 1);
}

#[tokio::test]
async fn mark_datashade_zoom_and_resize_via_viewport_events() {
    let catalog = catalog_with("pts", points_batch());
    let sql = "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE mark_datashade(x, y, resolution => 0.5, scatter_threshold => 0) AS chart
";
    let analysis = analysis_in(&catalog, sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    assert_eq!(
        analysis.viewport_subscription,
        ViewportSubscription::Ids(["mark_datashade_1.raster".into()].into())
    );

    // Initial frame: default 600x400 * 0.5 = 300x200, full extent [1, 100] x [1, 4].
    let batches = analysis.run(&session()).await.unwrap();
    let chart = first_chart(&batches[0], "chart");
    assert_eq!(
        raster_info(&chart),
        (300, 200, vec![1.0, 100.0], vec![1.0, 4.0])
    );

    // Deliver a viewport event simulating resize (800x500 plot area @ 2x DPR) and zoom.
    let mut updated = analysis_in(&catalog, sql);
    assert!(updated.diagnostics.is_empty(), "{:?}", updated.diagnostics);
    let event = Event {
        ty: event_types::VIEWPORT.into(),
        mark_id: Some("mark_datashade_1.raster".into()),
        size_marks: vec![Some("mark_datashade_1.raster".into())],
        size_widths: vec![Some(840.0)],
        size_heights: vec![Some(540.0)],
        plot_widths: vec![Some(800.0)],
        plot_heights: vec![Some(500.0)],
        pixel_ratio: Some(2.0),
        domain_marks: vec![Some("mark_datashade_1.raster".into())],
        domain_texts: vec![
            Some(vec![Some("10.0".into()), Some("50.0".into())]),
            Some(vec![Some("1.5".into()), Some("3.5".into())]),
        ],
        ..Default::default()
    };
    let input = pass::event_batch(&[event.clone()]);
    let input_with_origin = pass::event_batch_with_origin(&[event]);
    for stmt in &mut updated.statements {
        let plan = match &mut stmt.plan {
            StatementPlan::Variable { plan, .. } | StatementPlan::Insert { plan, .. } => plan,
            _ => continue,
        };
        *plan = replace_held(plan, |provider| match provider {
            Held::NewEvents(ne) if ne.stream.is_none() => Some(if ne.with_origin {
                input_with_origin.clone()
            } else {
                input.clone()
            }),
            _ => None,
        })
        .unwrap();
    }
    let batches = updated.run(&session()).await.unwrap();
    let chart = first_chart(&batches[0], "chart");
    let (w, h, xdom, ydom) = raster_info(&chart);
    let dx = (xdom[1] - xdom[0]) / w as f64;
    let dy = (ydom[1] - ydom[0]) / h as f64;
    assert!((dx - 0.1).abs() < 1e-9, "expected dx=0.1, got {dx}");
    assert!((dy - 0.008).abs() < 1e-9, "expected dy=0.008, got {dy}");
    let cell_w_px = dx / (40.0 / 800.0);
    let cell_h_px = dy / (2.0 / 500.0);
    assert!(
        (cell_w_px - cell_h_px).abs() < 1e-9,
        "expected square screen cells, got {cell_w_px}x{cell_h_px}px"
    );
    assert!(
        (xdom[0] - 4.0).abs() < 1e-9 && (xdom[1] - 56.0).abs() < 1e-9 && w == 520,
        "expected 15% overscan x domain [4.0, 56.0] with w=520, got {xdom:?} (w={w})"
    );
    assert!(
        (ydom[0] - 1.2).abs() < 1e-9 && (ydom[1] - 3.8).abs() < 1e-9 && h == 325,
        "expected 15% overscan y domain [1.2, 3.8] with h=325, got {ydom:?} (h={h})"
    );
    let x_idx = xdom[0] / dx;
    let y_idx = ydom[0] / dy;
    assert!(
        (x_idx - x_idx.round()).abs() < 1e-9 && (y_idx - y_idx.round()).abs() < 1e-9,
        "expected snapped domain on cell lattice, got {xdom:?}, {ydom:?}"
    );
}

#[tokio::test]
async fn density_example_analyzes_without_diagnostics() {
    let path = format!(
        "{}/../examples/datashader/density.av.sql",
        env!("CARGO_MANIFEST_DIR")
    );
    let sql = std::fs::read_to_string(&path).expect("read density.av.sql");
    let analysis = pass::analysis(&sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let batches = analysis.run(&session()).await.unwrap();
    let chart = first_chart(&batches[0], "chart");
    let eval = eval_chart(chart);
    assert_eq!(find_images(&eval.scene).len(), 1);

    let cat_path = format!(
        "{}/../examples/datashader/categorical.av.sql",
        env!("CARGO_MANIFEST_DIR")
    );
    let cat_sql = std::fs::read_to_string(&cat_path).expect("read categorical.av.sql");
    let cat_analysis = pass::analysis(&cat_sql);
    assert!(
        cat_analysis.diagnostics.is_empty(),
        "{:?}",
        cat_analysis.diagnostics
    );
}

#[tokio::test]
async fn mark_datashade_layers_with_marks_and_updates_from_shared_viewport() {
    let catalog = catalog_with("pts", points_batch());
    let sql = "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE layer(mark_datashade(x, y, scatter_threshold => 0), mark_symbol(x => x, y => y)) AS chart
";
    let analysis = analysis_in(&catalog, sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    assert_eq!(
        analysis.viewport_subscription,
        ViewportSubscription::Ids(["mark_datashade_1.raster".into()].into())
    );
    let batches = analysis.run(&session()).await.unwrap();
    let chart = first_chart(&batches[0], "chart");
    let resolved = chart.resolve();
    assert_eq!(
        resolved.tree.plots.len(),
        1,
        "layered mark_datashade and mark_symbol should merge into one plot"
    );
    assert_eq!(
        raster_info(&chart),
        (600, 400, vec![1.0, 100.0], vec![1.0, 4.0])
    );
    assert_eq!(find_images(&eval_chart(chart).scene).len(), 1);

    // Viewport event on the layered plot updates the nested mark_datashade grid and domain.
    let mut updated = analysis_in(&catalog, sql);
    assert!(updated.diagnostics.is_empty(), "{:?}", updated.diagnostics);
    let event = Event {
        ty: event_types::VIEWPORT.into(),
        mark_id: Some("mark_datashade_1.raster".into()),
        size_marks: vec![Some("mark_datashade_1.raster".into())],
        size_widths: vec![Some(520.0)],
        size_heights: vec![Some(340.0)],
        plot_widths: vec![Some(500.0)],
        plot_heights: vec![Some(300.0)],
        pixel_ratio: Some(1.0),
        domain_marks: vec![Some("mark_datashade_1.raster".into())],
        domain_texts: vec![
            Some(vec![Some("2.0".into()), Some("20.0".into())]),
            Some(vec![Some("1.0".into()), Some("3.0".into())]),
        ],
        ..Default::default()
    };
    let input = pass::event_batch(&[event.clone()]);
    let input_with_origin = pass::event_batch_with_origin(&[event]);
    for stmt in &mut updated.statements {
        let plan = match &mut stmt.plan {
            StatementPlan::Variable { plan, .. } | StatementPlan::Insert { plan, .. } => plan,
            _ => continue,
        };
        *plan = replace_held(plan, |provider| match provider {
            Held::NewEvents(ne) if ne.stream.is_none() => Some(if ne.with_origin {
                input_with_origin.clone()
            } else {
                input.clone()
            }),
            _ => None,
        })
        .unwrap();
    }
    let batches = updated.run(&session()).await.unwrap();
    let chart = first_chart(&batches[0], "chart");
    let (w, h, xdom, ydom) = raster_info(&chart);
    let dx = (xdom[1] - xdom[0]) / w as f64;
    let dy = (ydom[1] - ydom[0]) / h as f64;
    assert!(
        (dx - 18.0 / 500.0).abs() < 1e-9 && (dy - 2.0 / 300.0).abs() < 1e-9,
        "expected cell steps (0.036, 0.00666...), got ({dx}, {dy})"
    );
    let cell_w_px = dx / (18.0 / 500.0);
    let cell_h_px = dy / (2.0 / 300.0);
    assert!(
        (cell_w_px - cell_h_px).abs() < 1e-9,
        "expected square screen cells, got {cell_w_px}x{cell_h_px}px"
    );
    assert!(
        xdom[0] <= 2.0 + 1e-9 && xdom[1] >= 20.0 - 1e-9,
        "expected x overscan coverage for [2, 20], got {xdom:?}"
    );
    assert!(
        ydom[0] <= 1.0 + 1e-9 && ydom[1] >= 3.0 - 1e-9,
        "expected y overscan coverage for [1, 3], got {ydom:?}"
    );
    let x_idx = xdom[0] / dx;
    let y_idx = ydom[0] / dy;
    assert!(
        (x_idx - x_idx.round()).abs() < 1e-9 && (y_idx - y_idx.round()).abs() < 1e-9,
        "expected snapped domain on cell lattice, got {xdom:?}, {ydom:?}"
    );

    // Outer navigate() does not conflict with mark_datashade's own navigate().
    let sql = "
IMPORT MODULE avenger.raster.mark_datashade;
IMPORT MODULE avenger.tools.navigate;
FROM pts |> AGGREGATE layer(mark_datashade(x, y, scatter_threshold => 0), mark_symbol(x => x, y => y), tools => [navigate()]) AS chart
";
    let batches = run_in(&session(), &catalog, sql).await.unwrap();
    let chart = first_chart(&batches[0], "chart");
    assert_eq!(find_images(&eval_chart(chart).scene).len(), 1);

    // Two layered mark_datashade instances keep isolated IDs and deduplicate navigate().
    let sql = "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE layer(mark_datashade(x, y, id => 'a', scatter_threshold => 0), mark_datashade(x, y, id => 'b', scatter_threshold => 0)) AS chart
";
    let batches = run_in(&session(), &catalog, sql).await.unwrap();
    let chart = first_chart(&batches[0], "chart");
    assert_eq!(find_images(&eval_chart(chart).scene).len(), 2);
}

#[tokio::test]
async fn create_mark_rejects_invalid_options_placements_and_bodies() {
    let catalog = catalog_with("pts", points_batch());

    for (sql, want) in [
        (
            "CREATE MARK m() OPTIONS (orient = 'left') BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;",
            "takes no `orient`",
        ),
        (
            "CREATE MARK m() OPTIONS (focusable = TRUE) BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;",
            "takes no `focusable`",
        ),
        (
            "CREATE MARK m() OPTIONS (inherit_scales = ['color']) BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;",
            "only a component can request `inherit_scales`",
        ),
        (
            "CREATE MARK m() BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;
             FROM one_row |> AGGREGATE m(orient => 'left') AS chart;",
            "takes no `orient`",
        ),
        (
            "CREATE MARK m() BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;
             FROM one_row |> AGGREGATE mark_text(text => 'a', tools => [m()]) AS chart;",
            "is a mark, not a tool",
        ),
        (
            "CREATE MARK m() BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;
             FROM one_row |> AGGREGATE mark_text(text => 'a', controls => [m()]) AS chart;",
            "is a mark, not a component",
        ),
    ] {
        let analysis = analysis_in(&catalog, sql);
        assert!(
            analysis.diagnostics.iter().any(|d| d.message.contains(want)),
            "expected `{want}` in {:?} for:\n{sql}",
            analysis.diagnostics
        );
    }

    // Runtime check: a mark must return a plot without controls.
    for (body, label) in [
        ("FROM one_row |> SELECT layout(text_box('hi')) AS chart;", "layout"),
        ("FROM one_row |> AGGREGATE mark_text(text => 'a', controls => [text_box('hi')]) AS chart;", "controls"),
    ] {
        let sql = format!("CREATE MARK m() BEGIN {body} END; FROM one_row |> SELECT m() AS chart;");
        let err = run_in(&session(), &catalog, &sql).await.unwrap_err().join(" ");
        assert!(
            err.contains("a mark must return a plot without controls"),
            "expected runtime error for {label}, got: {err}"
        );
    }
}

#[tokio::test]
async fn mark_datashade_snapped_square_grid_and_static_no_overscan() {
    let catalog = catalog_with("pts", points_batch());
    let run_viewport = |sql: &str, x0: &str, x1: &str, y0: &str, y1: &str| {
        let sql = sql.to_owned();
        let (x0, x1, y0, y1) = (x0.to_owned(), x1.to_owned(), y0.to_owned(), y1.to_owned());
        let catalog = catalog.clone();
        async move {
            let mut updated = analysis_in(&catalog, &sql);
            assert!(updated.diagnostics.is_empty(), "{:?}", updated.diagnostics);
            let event = Event {
                ty: event_types::VIEWPORT.into(),
                mark_id: Some("mark_datashade_1.raster".into()),
                size_marks: vec![Some("mark_datashade_1.raster".into())],
                size_widths: vec![Some(440.0)],
                size_heights: vec![Some(340.0)],
                plot_widths: vec![Some(400.0)],
                plot_heights: vec![Some(300.0)],
                pixel_ratio: Some(1.0),
                domain_marks: vec![Some("mark_datashade_1.raster".into())],
                domain_texts: vec![
                    Some(vec![Some(x0), Some(x1)]),
                    Some(vec![Some(y0), Some(y1)]),
                ],
                ..Default::default()
            };
            let input = pass::event_batch(&[event.clone()]);
            let input_with_origin = pass::event_batch_with_origin(&[event]);
            for stmt in &mut updated.statements {
                let plan = match &mut stmt.plan {
                    StatementPlan::Variable { plan, .. } | StatementPlan::Insert { plan, .. } => {
                        plan
                    }
                    _ => continue,
                };
                *plan = replace_held(plan, |provider| match provider {
                    Held::NewEvents(ne) if ne.stream.is_none() => Some(if ne.with_origin {
                        input_with_origin.clone()
                    } else {
                        input.clone()
                    }),
                    _ => None,
                })
                .unwrap();
            }
            let batches = updated.run(&session()).await.unwrap();
            raster_info(&first_chart(&batches[0], "chart"))
        }
    };

    // Interactive mode (default): anchors `(dx, dy)` to the plot aspect ratio so cells are 1:1
    // square on screen, snaps to the cell lattice, and adds 15% overscan while zoomed in.
    let nav_sql = "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE mark_datashade(x, y, resolution => 0.25, scatter_threshold => 0) AS chart
";
    let (zw1, zh1, zxdom1, zydom1) = run_viewport(nav_sql, "10.0", "50.0", "1.5", "3.5").await;
    let zdx1 = (zxdom1[1] - zxdom1[0]) / zw1 as f64;
    let zdy1 = (zydom1[1] - zydom1[0]) / zh1 as f64;
    let cell_w_px1 = zdx1 / (40.0 / 400.0);
    let cell_h_px1 = zdy1 / (2.0 / 300.0);
    assert!(
        (cell_w_px1 - cell_h_px1).abs() < 1e-9,
        "expected square screen cells, got {cell_w_px1}x{cell_h_px1}px"
    );
    assert!(
        zxdom1[0] <= 4.0 + 1e-9 && zxdom1[1] >= 56.0 - 1e-9,
        "expected 15% overscan around [10, 50], got {zxdom1:?}"
    );
    let zidx1 = zxdom1[0] / zdx1;
    assert!(
        (zidx1 - zidx1.round()).abs() < 1e-9,
        "expected snapped domain on cell lattice, got {zxdom1:?} (dx={zdx1})"
    );

    let (zw2, zh2, zxdom2, zydom2) = run_viewport(nav_sql, "10.17", "55.17", "1.5", "3.75").await;
    let zdx2 = (zxdom2[1] - zxdom2[0]) / zw2 as f64;
    let zdy2 = (zydom2[1] - zydom2[0]) / zh2 as f64;
    let cell_w_px2 = zdx2 / (45.0 / 400.0);
    let cell_h_px2 = zdy2 / (2.25 / 300.0);
    assert!(
        (cell_w_px2 - cell_h_px2).abs() < 1e-9,
        "expected square screen cells after pan/zoom, got {cell_w_px2}x{cell_h_px2}px"
    );

    // Static mode (`navigate => FALSE`): snaps cleanly to the lattice without 15% overscan.
    let static_sql = "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE mark_datashade(x, y, resolution => 0.25, navigate => FALSE, scatter_threshold => 0) AS chart
";
    let (sw, sh, sxdom, sydom) = run_viewport(static_sql, "10.0", "50.0", "1.5", "3.5").await;
    let sdx = (sxdom[1] - sxdom[0]) / sw as f64;
    let sdy = (sydom[1] - sydom[0]) / sh as f64;
    assert!(
        (sdx - 0.4).abs() < 1e-9 && (sdy - 2.0 / 75.0).abs() < 1e-9,
        "expected target steps (0.4, 2/75), got ({sdx}, {sdy})"
    );
    assert!(
        sxdom[0] <= 10.0 + 1e-9 && sxdom[0] > 10.0 - sdx - 1e-9,
        "expected no overscan on static lower x bound, got {sxdom:?} (dx={sdx})"
    );
    assert!(
        sxdom[1] >= 50.0 - 1e-9 && sxdom[1] < 50.0 + sdx + 1e-9,
        "expected no overscan on static upper x bound, got {sxdom:?} (dx={sdx})"
    );
}

#[tokio::test]
async fn mark_datashade_switches_to_scatter_under_threshold() {
    let catalog = catalog_with("pts", points_batch());

    // Continuous density (4 rows <= default 10000): switches to `mark_symbol` using the bottom
    // color of `viridis` (#440154) and hides the colorbar legend.
    let sql = "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE mark_datashade(
    x => x,
    y => y,
    fill => fill(COUNT(*), scale => scale(range => 'viridis'))
) AS chart
";
    let analysis = analysis_in(&catalog, sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let batches = analysis.run(&session()).await.unwrap();
    let eval = eval_chart(first_chart(&batches[0], "chart"));
    assert!(find_images(&eval.scene).is_empty(), "expected no raster");
    let syms = find_symbols(&eval.scene);
    assert_eq!(syms.len(), 1);
    assert_eq!(syms[0].len, 4);
    let fill = syms[0].fill.as_vec(4, None)[0].color_or_transparent();
    let expected = [
        0x44 as f32 / 255.0,
        0x01 as f32 / 255.0,
        0x54 as f32 / 255.0,
    ];
    for (c, e) in fill[..3].iter().zip(expected) {
        assert!(
            (*c - e).abs() <= 1.5 / 255.0,
            "expected viridis bottom color ~{expected:?}, got {fill:?}"
        );
    }
    assert_eq!(
        colorbar_count(&eval),
        0,
        "expected no colorbar in scatter mode"
    );

    // Categorical color (4 rows <= default 10000): switches to `mark_symbol` and keeps legend.
    let cat_sql = "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE mark_datashade(
    x => x,
    y => y,
    color => color(grp, scale => scale(range => 'category10'), legend => title('Group'))
) AS chart
";
    let cat_analysis = analysis_in(&catalog, cat_sql);
    assert!(
        cat_analysis.diagnostics.is_empty(),
        "{:?}",
        cat_analysis.diagnostics
    );
    let cat_batches = cat_analysis.run(&session()).await.unwrap();
    let cat_eval = eval_chart(first_chart(&cat_batches[0], "chart"));
    assert!(
        find_images(&cat_eval.scene).is_empty(),
        "expected no raster"
    );
    let cat_plot_syms: Vec<_> = find_symbols(&cat_eval.scene)
        .into_iter()
        .filter(|s| s.len == 4)
        .collect();
    assert_eq!(cat_plot_syms.len(), 1);
    assert_eq!(
        symbol_legend_count(&cat_eval),
        1,
        "expected categorical legend"
    );

    // Above threshold (4 rows > 2): stays in raster mode.
    let raster_sql = "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE mark_datashade(x, y, scatter_threshold => 2) AS chart
";
    let r_batches = run_in(&session(), &catalog, raster_sql).await.unwrap();
    let r_eval = eval_chart(first_chart(&r_batches[0], "chart"));
    assert_eq!(find_images(&r_eval.scene).len(), 1);
    assert!(find_symbols(&r_eval.scene).is_empty());

    // Tooltip wrapper around `mark_datashade` analyzes and evaluates cleanly.
    let tip_sql = "
IMPORT MODULE avenger.raster.mark_datashade;
IMPORT MODULE avenger.tools.tooltip;
FROM pts |> AGGREGATE layer(
    mark_datashade(x, y, color => grp),
    tools => [tooltip(nearest => TRUE, max_radius => 15)]
) AS chart
";
    let tip_analysis = analysis_in(&catalog, tip_sql);
    assert!(
        tip_analysis.diagnostics.is_empty(),
        "{:?}",
        tip_analysis.diagnostics
    );
    let tip_batches = tip_analysis.run(&session()).await.unwrap();
    let tip_eval = eval_chart(first_chart(&tip_batches[0], "chart"));
    assert!(find_images(&tip_eval.scene).is_empty());
}

#[tokio::test]
async fn mark_datashade_preserves_zoom_and_categories_across_scatter_switch() {
    use avenger_chart_eval::{PreparedChart, UpdateOptions};

    let catalog = catalog_with("pts", points_batch());
    let run_with_viewport = |sql: &str, x0: &str, x1: &str, y0: &str, y1: &str| {
        let sql = sql.to_owned();
        let (x0, x1, y0, y1) = (x0.to_owned(), x1.to_owned(), y0.to_owned(), y1.to_owned());
        let catalog = catalog.clone();
        async move {
            let mut updated = analysis_in(&catalog, &sql);
            assert!(updated.diagnostics.is_empty(), "{:?}", updated.diagnostics);
            let event = Event {
                ty: event_types::VIEWPORT.into(),
                mark_id: Some("mark_datashade_1.raster".into()),
                size_marks: vec![Some("mark_datashade_1.raster".into())],
                size_widths: vec![Some(440.0)],
                size_heights: vec![Some(340.0)],
                plot_widths: vec![Some(400.0)],
                plot_heights: vec![Some(300.0)],
                pixel_ratio: Some(1.0),
                domain_marks: vec![Some("mark_datashade_1.raster".into())],
                domain_texts: vec![
                    Some(vec![Some(x0), Some(x1)]),
                    Some(vec![Some(y0), Some(y1)]),
                ],
                ..Default::default()
            };
            let input = pass::event_batch(&[event.clone()]);
            let input_with_origin = pass::event_batch_with_origin(&[event]);
            for stmt in &mut updated.statements {
                let plan = match &mut stmt.plan {
                    StatementPlan::Variable { plan, .. } | StatementPlan::Insert { plan, .. } => {
                        plan
                    }
                    _ => continue,
                };
                *plan = replace_held(plan, |provider| match provider {
                    Held::NewEvents(ne) if ne.stream.is_none() => Some(if ne.with_origin {
                        input_with_origin.clone()
                    } else {
                        input.clone()
                    }),
                    _ => None,
                })
                .unwrap();
            }
            let batches = updated.run(&session()).await.unwrap();
            first_chart(&batches[0], "chart")
        }
    };

    // 1. Stateful ScaleView preservation across raster -> scatter -> raster (continuous density).
    let density_sql = "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE mark_datashade(
    x => x,
    y => y,
    fill => fill(COUNT(*), scale => scale(range => 'viridis')),
    scatter_threshold => 2
) AS chart
";
    let init_batches = run_in(&session(), &catalog, density_sql).await.unwrap();
    let init_chart = first_chart(&init_batches[0], "chart");
    let mut evaluator =
        ChartEvaluator::new(init_chart, cascade(), engine(), Registry::new()).unwrap();
    let init_eval = evaluator
        .evaluate(&HostInputs::sized(400.0, 300.0))
        .unwrap();
    assert_eq!(
        find_images(&init_eval.scene).len(),
        1,
        "starts in raster mode"
    );

    // Zoom X and Y to [0.5, 2.5] (contains 2 rows: (1,1) and (2,2)).
    let x_view = evaluator.scale_view_mut(0, Channel::X).unwrap();
    *x_view = x_view.clone().with_domain_interval((0.5, 2.5));
    let y_view = evaluator.scale_view_mut(0, Channel::Y).unwrap();
    *y_view = y_view.clone().with_domain_interval((0.5, 2.5));
    let _ = evaluator
        .evaluate(&HostInputs::sized(400.0, 300.0))
        .unwrap();

    // Raster -> Scatter: view must be preserved, no `_color_low` column in symbol table.
    let scatter_chart = run_with_viewport(density_sql, "0.5", "2.5", "0.5", "2.5").await;
    let scatter_resolved = scatter_chart.resolve();
    let sym_layer = scatter_resolved
        .tree
        .layers
        .iter()
        .find(|l| l.table.column_by_name("x").is_some())
        .expect("symbol layer");
    assert!(
        sym_layer.table.column_by_name("y").is_some(),
        "expected y column in scatter layer schema: {:?}",
        sym_layer.table.schema()
    );
    assert!(
        sym_layer.table.column_by_name("_color_low").is_none(),
        "did not expect _color_low column in scatter layer schema: {:?}",
        sym_layer.table.schema()
    );

    let prepared_scatter = PreparedChart::new(scatter_chart, &engine(), &Registry::new()).unwrap();
    evaluator
        .install(prepared_scatter, &UpdateOptions::new())
        .unwrap();
    let scatter_eval = evaluator
        .evaluate(&HostInputs::sized(400.0, 300.0))
        .unwrap();
    assert!(
        find_images(&scatter_eval.scene).is_empty(),
        "expected scatter mode"
    );
    let syms = find_symbols(&scatter_eval.scene);
    assert_eq!(syms.len(), 1);
    assert_eq!(syms[0].len, 2);

    let views_after_scatter = evaluator.scale_views();
    let check_domain = |views: &[(avenger_chart_eval::ScaleIdentity, arrow::array::ArrayRef)],
                        ch: Channel,
                        want: (f64, f64)| {
        let (_, arr) = views
            .iter()
            .find(|(id, _)| matches!(id, avenger_chart_eval::ScaleIdentity::Plot { channel, .. } if *channel == ch))
            .unwrap_or_else(|| panic!("missing ScaleView for {ch:?}: {views:?}"));
        let vals = arr.as_primitive::<Float64Type>().values();
        assert!(
            (vals[0] - want.0).abs() < 1e-9 && (vals[1] - want.1).abs() < 1e-9,
            "expected {ch:?} domain {want:?}, got {vals:?}"
        );
    };
    check_domain(&views_after_scatter, Channel::X, (0.5, 2.5));
    check_domain(&views_after_scatter, Channel::Y, (0.5, 2.5));

    // Scatter -> Raster: zoom back out and verify ScaleView is still preserved.
    let x_view = evaluator.scale_view_mut(0, Channel::X).unwrap();
    *x_view = x_view.clone().with_domain_interval((0.0, 120.0));
    let y_view = evaluator.scale_view_mut(0, Channel::Y).unwrap();
    *y_view = y_view.clone().with_domain_interval((0.0, 5.0));
    let _ = evaluator
        .evaluate(&HostInputs::sized(400.0, 300.0))
        .unwrap();

    let raster_chart = run_with_viewport(density_sql, "0.0", "120.0", "0.0", "5.0").await;
    let prepared_raster = PreparedChart::new(raster_chart, &engine(), &Registry::new()).unwrap();
    evaluator
        .install(prepared_raster, &UpdateOptions::new())
        .unwrap();
    let raster_eval = evaluator
        .evaluate(&HostInputs::sized(400.0, 300.0))
        .unwrap();
    assert_eq!(
        find_images(&raster_eval.scene).len(),
        1,
        "expected return to raster mode"
    );
    let views_after_raster = evaluator.scale_views();
    check_domain(&views_after_raster, Channel::X, (0.0, 120.0));
    check_domain(&views_after_raster, Channel::Y, (0.0, 5.0));

    // 2. Categorical color preservation under zoom: only "b" (10, 3) is inside the
    // overscanned [9, 12] x [2, 4] viewport, yet it must keep category10 index 1
    // (orange #ff7f0e) and a 2-entry legend.
    let cat_sql = "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE mark_datashade(
    x => x,
    y => y,
    color => color(grp, scale => scale(range => 'category10')),
    scatter_threshold => 2
) AS chart
";
    let cat_chart = run_with_viewport(cat_sql, "9.0", "12.0", "2.0", "4.0").await;
    let cat_eval = eval_chart(cat_chart);
    assert!(
        find_images(&cat_eval.scene).is_empty(),
        "expected scatter mode"
    );
    let plot_names: std::collections::HashSet<&str> =
        cat_eval.plots.iter().map(|p| p.name.as_str()).collect();
    let mut plot_syms = Vec::new();
    let mut legend_syms = Vec::new();
    fn split_symbols<'a>(
        mark: &'a SceneMark,
        in_plot: bool,
        plot_syms: &mut Vec<&'a SceneSymbolMark>,
        legend_syms: &mut Vec<&'a SceneSymbolMark>,
    ) {
        match mark {
            SceneMark::Symbol(sym) => {
                if in_plot {
                    plot_syms.push(sym);
                } else {
                    legend_syms.push(sym);
                }
            }
            SceneMark::Group(group) => {
                for child in &group.marks {
                    split_symbols(child, in_plot, plot_syms, legend_syms);
                }
            }
            _ => {}
        }
    }
    for mark in &cat_eval.scene.marks {
        let in_plot = matches!(mark, SceneMark::Group(g) if plot_names.contains(g.name.as_str()));
        split_symbols(mark, in_plot, &mut plot_syms, &mut legend_syms);
    }
    assert_eq!(plot_syms.len(), 1);
    assert_eq!(plot_syms[0].len, 1);
    let fill = plot_syms[0].fill.as_vec(1, None)[0].color_or_transparent();
    let orange = [
        0xff as f32 / 255.0,
        0x7f as f32 / 255.0,
        0x0e as f32 / 255.0,
    ];
    for (c, e) in fill[..3].iter().zip(orange) {
        assert!(
            (*c - e).abs() <= 1.5 / 255.0,
            "expected category10 orange for 'b' ~{orange:?}, got {fill:?}"
        );
    }
    assert_eq!(
        symbol_legend_count(&cat_eval),
        1,
        "expected a single categorical legend"
    );
    assert_eq!(
        legend_syms.len(),
        2,
        "expected both 'a' and 'b' entries in categorical legend"
    );
    assert!(
        legend_syms.iter().all(|s| s.len == 1),
        "expected one swatch symbol mark per legend entry"
    );
}
