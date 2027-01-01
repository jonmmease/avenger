//! End-to-end tests for `mark_datashade(...)` in `avenger.raster`.

use crate::pass;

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

pub(crate) fn engine() -> LabelEngine {
    avenger_typst_label::bundled_label_engine()
        .with_number_formatting(Arc::new(GoogleSqlNumberFormatProvider::new()))
        .with_datetime_formatting(Arc::new(GoogleSqlDateTimeFormatProvider::new()))
}

pub(crate) fn cascade() -> Arc<Cascade> {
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

pub(crate) fn catalog_with(name: &str, batch: RecordBatch) -> avenger_sql::catalog::MemoryCatalog {
    let table = Arc::new(MemTable::try_new(batch.schema(), vec![vec![batch]]).unwrap());
    pass::catalog().with_table(&[name], table)
}

pub(crate) fn first_chart(batch: &RecordBatch, col: &str) -> avenger_chart::Chart {
    let arr = batch.column_by_name(col).expect("chart column");
    let charts = charts_from_arrow(arr, Decode::Auto).unwrap();
    charts[0].as_ref().expect("chart").clone()
}

pub(crate) fn find_images(
    scene: &avenger_scenegraph::scene_graph::SceneGraph,
) -> Vec<&SceneImageMark> {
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

pub(crate) fn find_symbols(
    scene: &avenger_scenegraph::scene_graph::SceneGraph,
) -> Vec<&SceneSymbolMark> {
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

pub(crate) fn eval_chart(chart: avenger_chart::Chart) -> avenger_chart_eval::EvaluatedChart {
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
        "color => grp, weight => SUM(weight)",
    ] {
        let sql = format!(
            "IMPORT MODULE avenger.raster.mark_datashade;
             FROM pts |> AGGREGATE mark_datashade(x => x, y => y, {extra}, scatter_threshold => 0) AS chart;"
        );
        let batches = run_in(&session(), &catalog, &sql).await.unwrap();
        let chart = first_chart(&batches[0], "chart");
        assert_eq!(find_images(&eval_chart(chart).scene).len(), 1, "{extra}");
    }

    // Value-by-alpha: fill => AVG(temp), weight => COUNT(*).
    let sql = "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE mark_datashade(
    x => x,
    y => y,
    fill => AVG(temp),
    weight => COUNT(*)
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

pub(crate) async fn run_with_viewport_for(
    catalog: &avenger_sql::catalog::MemoryCatalog,
    sql: &str,
    mark_id: &str,
    plot_size: (f64, f64),
    pixel_ratio: f64,
    x_domain: (&str, &str),
    y_domain: (&str, &str),
) -> avenger_chart::Chart {
    let mut updated = analysis_in(catalog, sql);
    assert!(updated.diagnostics.is_empty(), "{:?}", updated.diagnostics);
    let event = Event {
        ty: event_types::VIEWPORT.into(),
        mark_id: Some(mark_id.into()),
        size_marks: vec![Some(mark_id.into())],
        size_widths: vec![Some(plot_size.0 + 40.0)],
        size_heights: vec![Some(plot_size.1 + 40.0)],
        plot_widths: vec![Some(plot_size.0)],
        plot_heights: vec![Some(plot_size.1)],
        pixel_ratio: Some(pixel_ratio),
        settled: true,
        domain_marks: vec![Some(mark_id.into())],
        domain_texts: vec![
            Some(vec![Some(x_domain.0.into()), Some(x_domain.1.into())]),
            Some(vec![Some(y_domain.0.into()), Some(y_domain.1.into())]),
        ],
        ..Default::default()
    };
    let input = pass::event_batch(std::slice::from_ref(&event));
    let input_with_origin = pass::event_batch_with_origin(std::slice::from_ref(&event));
    type StreamTables = (
        Arc<dyn datafusion::catalog::TableProvider>,
        Arc<dyn datafusion::catalog::TableProvider>,
        bool,
    );
    let mut stream_tables: std::collections::HashMap<String, StreamTables> =
        std::collections::HashMap::new();
    if !updated.streams.is_empty() {
        let mut producers = avenger_streaming::producer::Producers::default();
        let mut order = Vec::new();
        for spec in &updated.streams {
            let p = producers.resolve(spec).unwrap();
            p.register(&mut order);
        }
        for p in &order {
            p.log.subscribe();
        }
        let raw_queue =
            avenger_streaming::EventQueue::new(avenger_chart::events::schema()).unwrap();
        let numbered = raw_queue
            .append_numbered(avenger_chart::events::frame(&[event]))
            .unwrap();
        let faulted = avenger_streaming::producer::deliver(&order, &[numbered])
            .await
            .unwrap();
        assert!(!faulted, "derived stream faulted during viewport delivery");
        let to_table =
            |schema, batches: Vec<RecordBatch>| -> Arc<dyn datafusion::catalog::TableProvider> {
                if batches.is_empty() {
                    Arc::new(datafusion::datasource::empty::EmptyTable::new(schema))
                } else {
                    Arc::new(MemTable::try_new(schema, vec![batches]).unwrap())
                }
            };
        for p in &order {
            let pos = p.log.position();
            let plain = p.log.unread(0, pos).unwrap();
            let has_rows = !plain.is_empty();
            let with_origin = p.log.unread_with_origin(0, pos).unwrap();
            stream_tables.insert(
                p.spec.name.clone(),
                (
                    to_table(p.log.schema(), plain),
                    to_table(p.log.origin_schema(), with_origin),
                    has_rows,
                ),
            );
        }
    }
    for stmt in &mut updated.statements {
        let (plan, skip_initial_if_empty) = match &mut stmt.plan {
            StatementPlan::Variable {
                plan,
                skip_initial_if_empty,
                ..
            } => (plan, Some(skip_initial_if_empty)),
            StatementPlan::Insert { plan, .. } => (plan, None),
            _ => continue,
        };
        let mut injected = false;
        *plan = replace_held(plan, |provider| match provider {
            Held::NewEvents(ne) if ne.stream.is_none() => {
                injected = true;
                Some(if ne.with_origin {
                    input_with_origin.clone()
                } else {
                    input.clone()
                })
            }
            Held::NewEvents(ne) => {
                let name = &ne.stream.as_ref()?.name;
                let (plain, origin, has_rows) = stream_tables.get(name)?;
                if *has_rows {
                    injected = true;
                }
                Some(if ne.with_origin {
                    origin.clone()
                } else {
                    plain.clone()
                })
            }
            _ => None,
        })
        .unwrap();
        if injected {
            if let Some(skip) = skip_initial_if_empty {
                *skip = false;
            }
        }
    }
    let batches = updated.run(&session()).await.unwrap();
    first_chart(&batches[0], "chart")
}

async fn run_with_viewport(
    catalog: &avenger_sql::catalog::MemoryCatalog,
    sql: &str,
    plot_size: (f64, f64),
    pixel_ratio: f64,
    x_domain: (&str, &str),
    y_domain: (&str, &str),
) -> avenger_chart::Chart {
    run_with_viewport_for(
        catalog,
        sql,
        "mark_datashade_1.raster",
        plot_size,
        pixel_ratio,
        x_domain,
        y_domain,
    )
    .await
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
    let chart = run_with_viewport(
        &catalog,
        sql,
        (500.0, 300.0),
        1.0,
        ("2.0", "20.0"),
        ("1.0", "3.0"),
    )
    .await;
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
IMPORT MODULE avenger.tools.navigate;
FROM pts |> AGGREGATE layer(mark_datashade(x, y, id => 'a', scatter_threshold => 0, tools => [navigate()]), mark_datashade(x, y, id => 'b', scatter_threshold => 0, tools => [navigate()])) AS chart
";
    let batches = run_in(&session(), &catalog, sql).await.unwrap();
    let chart = first_chart(&batches[0], "chart");
    let resolved = chart.resolve();
    let nav_count = resolved.tree.plots[0]
        .plot
        .tools
        .iter()
        .filter(|t| matches!(t.kind, Some(avenger_chart::proto::tool::Kind::Navigate(_))))
        .count();
    assert_eq!(
        nav_count, 1,
        "expected deduplicated navigate(), got {nav_count}"
    );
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

    // Initial frame + resize (800x500 @ 2x DPR) and zoom using CSS-pixel resolution (0.5).
    let res_sql = "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE mark_datashade(x, y, resolution => 0.5, scatter_threshold => 0) AS chart
";
    let init = analysis_in(&catalog, res_sql);
    assert!(init.diagnostics.is_empty(), "{:?}", init.diagnostics);
    assert_eq!(
        init.viewport_subscription,
        ViewportSubscription::Ids(["mark_datashade_1.raster".into()].into())
    );
    let init_batches = init.run(&session()).await.unwrap();
    assert_eq!(
        raster_info(&first_chart(&init_batches[0], "chart")),
        (300, 200, vec![1.0, 100.0], vec![1.0, 4.0])
    );

    let resized = run_with_viewport(
        &catalog,
        res_sql,
        (800.0, 500.0),
        2.0,
        ("10.0", "50.0"),
        ("1.5", "3.5"),
    )
    .await;
    let (w, h, xdom, ydom) = raster_info(&resized);
    let dx = (xdom[1] - xdom[0]) / w as f64;
    let dy = (ydom[1] - ydom[0]) / h as f64;
    assert!((dx - 0.1).abs() < 1e-9, "expected dx=0.1, got {dx}");
    assert!((dy - 0.008).abs() < 1e-9, "expected dy=0.008, got {dy}");
    assert!(
        (dx / (40.0 / 800.0) - dy / (2.0 / 500.0)).abs() < 1e-9,
        "expected square screen cells"
    );
    assert!(
        (xdom[0] - 4.0).abs() < 1e-9 && (xdom[1] - 56.0).abs() < 1e-9 && w == 520,
        "expected 15% overscan x domain [4.0, 56.0] with w=520, got {xdom:?} (w={w})"
    );
    assert!(
        (ydom[0] - 1.2).abs() < 1e-9 && (ydom[1] - 3.8).abs() < 1e-9 && h == 325,
        "expected 15% overscan y domain [1.2, 3.8] with h=325, got {ydom:?} (h={h})"
    );
    let (x_idx, y_idx) = (xdom[0] / dx, ydom[0] / dy);
    assert!(
        (x_idx - x_idx.round()).abs() < 1e-9 && (y_idx - y_idx.round()).abs() < 1e-9,
        "expected snapped domain on cell lattice, got {xdom:?}, {ydom:?}"
    );

    // Interactive mode (`tools => [navigate()]`) keeps square cells across subsequent pan/zoom.
    let nav_sql = "
IMPORT MODULE avenger.raster.mark_datashade;
IMPORT MODULE avenger.tools.navigate;
FROM pts |> AGGREGATE mark_datashade(x, y, resolution => 0.25, scatter_threshold => 0, tools => [navigate()]) AS chart
";
    let (zw2, zh2, zxdom2, zydom2) = raster_info(
        &run_with_viewport(
            &catalog,
            nav_sql,
            (400.0, 300.0),
            1.0,
            ("10.17", "55.17"),
            ("1.5", "3.75"),
        )
        .await,
    );
    let zdx2 = (zxdom2[1] - zxdom2[0]) / zw2 as f64;
    let zdy2 = (zydom2[1] - zydom2[0]) / zh2 as f64;
    assert!(
        (zdx2 / (45.0 / 400.0) - zdy2 / (2.25 / 300.0)).abs() < 1e-9,
        "expected square screen cells after pan/zoom"
    );

    // Default static mode (no `navigate()`): no navigate tool attached and zero overscan on
    // the unzoomed full domain.
    let static_sql = "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE mark_datashade(x, y, resolution => 0.25, scatter_threshold => 0) AS chart
";
    let static_chart = run_with_viewport(
        &catalog,
        static_sql,
        (400.0, 300.0),
        1.0,
        ("1.0", "100.0"),
        ("1.0", "4.0"),
    )
    .await;
    assert!(
        !static_chart.resolve().tree.plots[0]
            .plot
            .tools
            .iter()
            .any(|t| matches!(t.kind, Some(avenger_chart::proto::tool::Kind::Navigate(_)))),
        "default mark_datashade must not attach navigate()"
    );
    let (sw, sh, sxdom, sydom) = raster_info(&static_chart);
    let sdx = (sxdom[1] - sxdom[0]) / sw as f64;
    let sdy = (sydom[1] - sydom[0]) / sh as f64;
    assert!(sdx > 0.0 && sdy > 0.0);
    assert!(
        sxdom[0] >= 1.0 - 1e-9 && sxdom[1] <= 100.0 + 1e-9,
        "expected no overscan on unzoomed static domain, got {sxdom:?}"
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
    let scatter_chart = run_with_viewport(
        &catalog,
        density_sql,
        (400.0, 300.0),
        1.0,
        ("0.5", "2.5"),
        ("0.5", "2.5"),
    )
    .await;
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

    let raster_chart = run_with_viewport(
        &catalog,
        density_sql,
        (400.0, 300.0),
        1.0,
        ("0.0", "120.0"),
        ("0.0", "5.0"),
    )
    .await;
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
    let cat_chart = run_with_viewport(
        &catalog,
        cat_sql,
        (400.0, 300.0),
        1.0,
        ("9.0", "12.0"),
        ("2.0", "4.0"),
    )
    .await;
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

#[tokio::test]
async fn mark_datashade_detail_forwards_to_scatter_and_prunes_from_raster() {
    let catalog = catalog_with("pts", points_batch());
    let sql_cat = "
IMPORT MODULE avenger.raster.mark_datashade;
CREATE TABLE titled_pts (
  x FLOAT64,
  y FLOAT64,
  grp STRING,
  label STRING OPTIONS (title = 'Point Label')
) AS (FROM pts |> SELECT x, y, grp, label);
FROM titled_pts |> AGGREGATE mark_datashade(
    x => x,
    y => y,
    color => grp,
    detail => [label, grp],
    scatter_threshold => 2
) AS chart
";
    let chart_cat = run_with_viewport(
        &catalog,
        sql_cat,
        (400.0, 300.0),
        1.0,
        ("9.0", "12.0"),
        ("2.0", "4.0"),
    )
    .await;
    let resolved = chart_cat.resolve();
    let pts_layer = resolved
        .tree
        .layers
        .iter()
        .find(|l| !l.layer.detail().is_empty())
        .expect("scatter layer with detail");
    let detail_fields: Vec<_> = pts_layer
        .layer
        .detail()
        .iter()
        .map(|d| (d.column.as_str(), d.field.as_str(), d.title.as_deref()))
        .collect();
    assert!(
        detail_fields.iter().any(|(col, field, title)| {
            (*col == "label" || *field == "label") && *title == Some("Point Label")
        }),
        "expected label DetailField with title, got {detail_fields:?}"
    );
    assert!(
        detail_fields
            .iter()
            .any(|(col, field, _)| *col == "grp" || *field == "grp"),
        "expected grp DetailField, got {detail_fields:?}"
    );

    // Continuous scatter mode also forwards detail.
    let sql_cont = "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE mark_datashade(
    x => x,
    y => y,
    detail => [label],
    scatter_threshold => 2
) AS chart
";
    let cont_scatter = run_with_viewport(
        &catalog,
        sql_cont,
        (400.0, 300.0),
        1.0,
        ("0.5", "2.5"),
        ("0.5", "2.5"),
    )
    .await;
    let cont_resolved = cont_scatter.resolve();
    assert!(
        cont_resolved.tree.layers.iter().any(|l| {
            l.layer
                .detail()
                .iter()
                .any(|d| d.column == "label" || d.field == "label")
        }),
        "expected label detail on continuous scatter layer"
    );

    // Raster-only mode (`scatter_threshold => 0`): resolve every `IfNode` and verify DataFusion
    // projection pushdown drops `label` from `full_x`, `full_y`, both `probe_count` branches, and
    // the raster view branch.
    let raster_only_sql = "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE mark_datashade(
    x => x,
    y => y,
    detail => [label],
    scatter_threshold => 0
) AS chart
";
    let analysis = analysis_in(&catalog, raster_only_sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let ctx = session();
    let resolve_ifs =
        |mut plan: datafusion::logical_expr::LogicalPlan,
         pick: &dyn Fn(&avenger_datafusion_if::IfNode) -> usize| {
            loop {
                let nodes = avenger_datafusion_if::outermost(&plan).unwrap();
                if nodes.is_empty() {
                    return plan;
                }
                let chosen: std::collections::HashMap<String, usize> = nodes
                    .into_iter()
                    .map(|n| (n.name.clone(), pick(&n)))
                    .collect();
                plan = avenger_datafusion_if::choose(plan, &chosen).unwrap();
            }
        };
    let mut checked = 0;
    for stmt in &analysis.statements {
        match &stmt.plan {
            StatementPlan::Variable { name, plan, .. }
                if name.ends_with(".full_x") || name.ends_with(".full_y") =>
            {
                let opt = ctx.state().optimize(plan).unwrap();
                let text = format!("{opt}");
                assert!(
                    !text.contains("label"),
                    "{name} must not scan unused detail column `label`: {text}"
                );
                checked += 1;
            }
            StatementPlan::Variable { name, plan, .. } if name.ends_with(".probe_count") => {
                for branch in [0usize, 1usize] {
                    let chosen = resolve_ifs(plan.clone(), &|n| branch.min(n.branches.len() - 1));
                    let opt = ctx.state().optimize(&chosen).unwrap();
                    let text = format!("{opt}");
                    assert!(
                        !text.contains("label"),
                        "{name} branch {branch} must not scan unused detail column `label`: {text}"
                    );
                }
                checked += 1;
            }
            StatementPlan::Query(plan) => {
                let chosen = resolve_ifs(plan.clone(), &|n| n.branches.len() - 1);
                let opt = ctx.state().optimize(&chosen).unwrap();
                let text = format!("{opt}");
                assert!(
                    !text.contains("label"),
                    "raster view branch must not scan unused detail column `label`: {text}"
                );
                checked += 1;
            }
            _ => {}
        }
    }
    assert!(
        checked >= 4,
        "expected full_x, full_y, probe_count, and raster query to be checked, got {checked}"
    );

    // Explicit tooltip fields using caller aliases (`xi` -> `x`, `label` -> `label`) validate
    // through Chart::from_parts when attached to mark_datashade in scatter mode.
    let tooltip_sql = "
IMPORT MODULE avenger.raster.mark_datashade;
IMPORT MODULE avenger.tools.tooltip;
FROM pts |> AGGREGATE layer(
    mark_datashade(
        x => xi,
        y => yi,
        detail => [label],
        scatter_threshold => 10
    ),
    tools => [tooltip(title => 'label', fields => [field(column => 'xi'), field(column => 'label')])]
) AS chart
";
    let tooltip_chart = run_with_viewport(
        &catalog,
        tooltip_sql,
        (400.0, 300.0),
        1.0,
        ("0.5", "2.5"),
        ("0.5", "2.5"),
    )
    .await;
    assert!(
        !tooltip_chart.resolve().tree.plots.is_empty(),
        "expected valid chart with aliased tooltip fields"
    );
}

#[tokio::test]
async fn mark_datashade_tools_forwarding_field_and_content_tooltips() {
    let catalog = catalog_with("pts", points_batch());

    // 1. Custom field tooltip + navigate() directly on mark_datashade succeeds in BOTH raster
    // mode (navigate on plot, no tooltip on raster layer) and scatter mode (aliased fields).
    let field_sql = "
IMPORT MODULE avenger.raster.mark_datashade;
IMPORT MODULE avenger.tools.*;
FROM pts |> AGGREGATE mark_datashade(
    x => xi,
    y => yi,
    detail => [label],
    scatter_threshold => 2,
    tools => [navigate(), tooltip(title => 'label', fields => [field(column => 'xi'), field(column => 'label')])]
) AS chart
";
    let raster_chart = run_with_viewport(
        &catalog,
        field_sql,
        (400.0, 300.0),
        1.0,
        ("0.0", "120.0"),
        ("0.0", "5.0"),
    )
    .await;
    let r_resolved = raster_chart.resolve();
    let r_nav = r_resolved.tree.plots[0]
        .plot
        .tools
        .iter()
        .filter(|t| matches!(t.kind, Some(avenger_chart::proto::tool::Kind::Navigate(_))))
        .count();
    assert_eq!(r_nav, 1, "expected navigate() on raster plot");
    assert!(
        r_resolved
            .tree
            .layers
            .iter()
            .all(|l| l.layer.tools().iter().all(|t| !matches!(
                t.kind,
                Some(avenger_chart::proto::layer_tool::Kind::Tooltip(_))
            ))),
        "raster layers must not carry scatter-only tooltip"
    );

    let scatter_chart = run_with_viewport(
        &catalog,
        field_sql,
        (400.0, 300.0),
        1.0,
        ("0.5", "2.5"),
        ("0.5", "2.5"),
    )
    .await;
    let s_resolved = scatter_chart.resolve();
    let s_nav = s_resolved.tree.plots[0]
        .plot
        .tools
        .iter()
        .filter(|t| matches!(t.kind, Some(avenger_chart::proto::tool::Kind::Navigate(_))))
        .count();
    assert_eq!(s_nav, 1, "expected single navigate() on scatter plot");
    let has_scatter_tip = s_resolved.tree.layers.iter().any(|l| {
        l.layer.tools().iter().any(|t| {
            matches!(
                t.kind,
                Some(avenger_chart::proto::layer_tool::Kind::Tooltip(_))
            )
        })
    });
    assert!(
        has_scatter_tip,
        "expected tooltip attached to scatter layer"
    );

    // 2. Deferred component tooltip (`tooltip(content => hit -> card(...))`) compiles once in
    // caller scope, executes with bound `$__tooltip_*` params, and validates in both modes.
    let content_sql = "
IMPORT MODULE avenger.raster.mark_datashade;
IMPORT MODULE avenger.tools.*;
CREATE COMPONENT card(id_num FLOAT64 NOT AGGREGATE, text_label STRING NOT AGGREGATE) BEGIN
    FROM one_row |> SELECT text_box(CONCAT(CAST(id_num AS STRING), ':', text_label)) AS chart;
END;
FROM pts |> AGGREGATE mark_datashade(
    x => xi,
    y => yi,
    detail => [label],
    scatter_threshold => 2,
    tools => [navigate(), tooltip(content => hit -> card(hit.data.xi, hit.data.label))]
) AS chart
";
    let analysis = analysis_in(&catalog, content_sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    assert_eq!(
        analysis.tooltips.len(),
        1,
        "expected a single compiled PlannedTooltip per call site"
    );
    let tip = &analysis.tooltips[0];
    let ctx = session();
    let mut param_map = std::collections::HashMap::new();
    for (col, param, _) in &tip.captures {
        let key = param.trim_start_matches('$').to_string();
        let val = match col.as_str() {
            "xi" => datafusion::common::ScalarValue::Float64(Some(7.0)),
            "label" => datafusion::common::ScalarValue::Utf8View(Some("alpha".into())),
            other => panic!("unexpected capture {other}"),
        };
        param_map.insert(key, val.into());
    }
    let bound_plan = tip
        .plan
        .clone()
        .with_param_values(datafusion::common::ParamValues::Map(param_map))
        .unwrap();
    let batches = ctx
        .execute_logical_plan(bound_plan)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let card_chart = first_chart(&batches[0], "chart");
    assert!(card_chart.message().root.is_some());

    let content_scatter = run_with_viewport(
        &catalog,
        content_sql,
        (400.0, 300.0),
        1.0,
        ("0.5", "2.5"),
        ("0.5", "2.5"),
    )
    .await;
    assert!(content_scatter.resolve().tree.layers.iter().any(|l| {
        l.layer.tools().iter().any(|t| {
            matches!(
                &t.kind,
                Some(avenger_chart::proto::layer_tool::Kind::Tooltip(tip)) if tip.content.is_some()
            )
        })
    }));
    let content_raster = run_with_viewport(
        &catalog,
        content_sql,
        (400.0, 300.0),
        1.0,
        ("0.0", "120.0"),
        ("0.0", "5.0"),
    )
    .await;
    assert_eq!(
        content_raster.resolve().tree.plots[0]
            .plot
            .tools
            .iter()
            .filter(|t| matches!(t.kind, Some(avenger_chart::proto::tool::Kind::Navigate(_))))
            .count(),
        1
    );

    // 3. Whole-struct `hit.data` with an open-struct component bound (`xi` is coerced to `X: FLOAT64`).
    let struct_sql = "
IMPORT MODULE avenger.raster.mark_datashade;
IMPORT MODULE avenger.tools.*;
CREATE COMPONENT card(d STRUCT<xi FLOAT64, label STRING, ...> NOT AGGREGATE) BEGIN
    FROM one_row |> SELECT text_box(CONCAT(CAST(d.xi AS STRING), ':', d.label)) AS chart;
END;
FROM pts |> AGGREGATE mark_datashade(
    x => xi,
    y => yi,
    detail => [label],
    scatter_threshold => 10,
    tools => [tooltip(content => hit -> card(hit.data))]
) AS chart
";
    let struct_analysis = analysis_in(&catalog, struct_sql);
    assert!(
        struct_analysis.diagnostics.is_empty(),
        "{:?}",
        struct_analysis.diagnostics
    );

    // 4. Missing unpassed table column gives a hint pointing to `detail => [...]`.
    let missing_sql = "
IMPORT MODULE avenger.raster.mark_datashade;
IMPORT MODULE avenger.tools.*;
CREATE COMPONENT card(g STRING NOT AGGREGATE) BEGIN
    FROM one_row |> SELECT text_box(g) AS chart;
END;
FROM pts |> AGGREGATE mark_datashade(
    x => xi,
    y => yi,
    scatter_threshold => 10,
    tools => [tooltip(content => hit -> card(hit.data.grp))]
) AS chart
";
    let missing = analysis_in(&catalog, missing_sql);
    assert!(
        missing.diagnostics.iter().any(|d| {
            d.message.contains("grp")
                && d.help
                    .as_deref()
                    .is_some_and(|h| h.contains("detail => [...]"))
        }),
        "expected missing-column hint pointing to detail, got {:?}",
        missing.diagnostics
    );

    // 5. Scalar SQL CREATE TOOL (`crosshair()`) attaches once in both modes without duplication.
    let crosshair_sql = "
IMPORT MODULE avenger.raster.mark_datashade;
IMPORT MODULE avenger.tools.*;
FROM pts |> AGGREGATE mark_datashade(
    x => x,
    y => y,
    detail => [label],
    scatter_threshold => 2,
    tools => [navigate(), crosshair(), tooltip()]
) AS chart
";
    let ch_analysis = analysis_in(&catalog, crosshair_sql);
    assert!(
        ch_analysis.diagnostics.is_empty(),
        "{:?}",
        ch_analysis.diagnostics
    );
    for (xd, yd) in [
        (("0.0", "120.0"), ("0.0", "5.0")),
        (("0.5", "2.5"), ("0.5", "2.5")),
    ] {
        let chart = run_with_viewport(&catalog, crosshair_sql, (400.0, 300.0), 1.0, xd, yd).await;
        let resolved = chart.resolve();
        let ch_ids: std::collections::HashSet<&str> = resolved
            .tree
            .layers
            .iter()
            .flat_map(|l| l.layer.scopes())
            .filter(|s| s.type_name == "crosshair")
            .map(|s| s.id.as_str())
            .collect();
        assert_eq!(
            ch_ids.len(),
            1,
            "expected single crosshair scope id, got {ch_ids:?}"
        );
    }

    // 6. Script-local nested CREATE MARK -> CREATE MARK `tools => tools` forwarding.
    let nested_sql = "
IMPORT MODULE avenger.tools.*;
CREATE COMPONENT card(lbl STRING NOT AGGREGATE) BEGIN
    FROM one_row |> SELECT text_box(lbl) AS chart;
END;
CREATE MARK inner_pts(x FLOAT64, y FLOAT64, detail COLUMNS DEFAULT [], tools TOOLS DEFAULT []) BEGIN
    FROM GROUP ROWS
    |> AGGREGATE mark_symbol(x => x, y => y, detail => detail, tools => tools) AS chart;
END;
CREATE MARK outer_pts(x FLOAT64, y FLOAT64, detail COLUMNS DEFAULT [], tools TOOLS DEFAULT []) BEGIN
    FROM GROUP ROWS
    |> AGGREGATE inner_pts(x => x, y => y, detail => detail, tools => tools) AS chart;
END;
FROM pts |> AGGREGATE outer_pts(
    x => x,
    y => y,
    detail => [label],
    tools => [tooltip(content => hit -> card(hit.data.label))]
) AS chart
";
    let nested = analysis_in(&catalog, nested_sql);
    assert!(nested.diagnostics.is_empty(), "{:?}", nested.diagnostics);
    assert_eq!(nested.tooltips.len(), 1);

    // 7. Diagnostics: row-reading CREATE TOOL forwarding and non-forwarding uses of tools param.
    let row_tool_sql = "
IMPORT MODULE avenger.raster.mark_datashade;
CREATE TOOL bad_tool(x FLOAT64) BEGIN
    FROM GROUP ROWS |> AGGREGATE mark_symbol(x => x, y => x) AS chart;
END;
FROM pts |> AGGREGATE mark_datashade(x => x, y => y, tools => [bad_tool(x)]) AS chart
";
    let row_tool = analysis_in(&catalog, row_tool_sql);
    assert!(
        row_tool
            .diagnostics
            .iter()
            .any(|d| d.message.contains("Row-reading tool")),
        "expected row-reading tool error, got {:?}",
        row_tool.diagnostics
    );

    let bad_use_sql = "
IMPORT MODULE avenger.tools.*;
CREATE MARK m(x FLOAT64, tools TOOLS DEFAULT []) BEGIN
    FROM GROUP ROWS |> AGGREGATE mark_symbol(x => x, y => x), tools AS bad;
END;
FROM pts |> AGGREGATE m(x => x) AS chart
";
    let bad_use = analysis_in(&catalog, bad_use_sql);
    assert!(
        bad_use
            .diagnostics
            .iter()
            .any(|d| d.message.contains("only be forwarded")),
        "expected non-forwarding diagnostic, got {:?}",
        bad_use.diagnostics
    );

    let bad_helper_sql = "
IMPORT MODULE avenger.tools.*;
CREATE MARK m(x FLOAT64, tools TOOLS DEFAULT []) BEGIN
    FROM GROUP ROWS |> SELECT plot_tools(tools) AS bad;
END;
FROM pts |> AGGREGATE m(x => x) AS chart
";
    let bad_helper = analysis_in(&catalog, bad_helper_sql);
    assert!(
        bad_helper
            .diagnostics
            .iter()
            .any(|d| d.message.contains("plot_tools")),
        "expected plot_tools outside tools error, got {:?}",
        bad_helper.diagnostics
    );
}

#[tokio::test]
async fn mark_datashade_fill_captures_selected_on_unplotted_column() {
    use avenger_selection::{Clause, Condition, Resolution, SelectionState};
    use avenger_sql::analysis::Overrides;

    let catalog = catalog_with("pts", points_batch());
    let sql = "
DECLARE brush SELECTION;
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE mark_datashade(
    x => x,
    y => y,
    fill => COUNT(* WHERE selected(brush)),
    scatter_threshold => 0
) AS chart;
";
    let sess = session();
    let analysis = analysis_in(&catalog, sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );

    // Selection filters on `grp`, which is not plotted or passed to `mark_datashade`.
    let brush = SelectionState::new(
        Resolution::Global,
        vec![Clause::new("other").condition(Condition::values(
            "grp",
            None,
            Arc::new(StringArray::from(vec!["a"])),
        ))],
    );
    let mut query = analysis
        .planned_query(&Default::default(), &sess, &Overrides::new())
        .await
        .unwrap();
    query.selections.insert("brush".to_string(), brush);
    let batches = query
        .dataframe(&sess)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let chart = first_chart(&batches[0], "chart");
    let resolved = chart.resolve();
    let r = resolved.tree.layers[1].table.column_by_name("r").unwrap();
    let values = r
        .as_struct()
        .column_by_name("values")
        .unwrap()
        .as_list::<i32>()
        .value(0);
    let sum: i64 = values.as_primitive::<Int64Type>().iter().flatten().sum();
    assert_eq!(
        sum, 2,
        "expected only the 2 rows with grp = 'a', got sum {sum}"
    );
}

#[tokio::test]
async fn mark_datashade_box_selection_and_self_overlay() {
    use avenger_chart::proto::{select, tool};
    use avenger_selection::{Clause, Condition, Resolution, SelectionState};
    use avenger_sql::analysis::Overrides;

    let catalog = catalog_with("pts", points_batch());

    // 1. Box select forwarded into mark_datashade attaches at plot level in BOTH raster and scatter
    //    modes with a non-empty plot id and resolves selection_column to caller's `xi` / `yi`.
    let mut plot_ids = Vec::new();
    for threshold in [0, 100] {
        let sql = format!(
            "
DECLARE brush SELECTION;
IMPORT MODULE avenger.raster.mark_datashade;
IMPORT MODULE avenger.tools.select;
FROM pts |> AGGREGATE mark_datashade(
    x => xi,
    y => yi,
    scatter_threshold => {threshold},
    tools => [select(&brush, type => interval())]
) AS chart;
"
        );
        let analysis = analysis_in(&catalog, &sql);
        assert!(
            analysis.diagnostics.is_empty(),
            "threshold {threshold}: {:?}",
            analysis.diagnostics
        );
        let batches = analysis.run(&session()).await.unwrap();
        let chart = first_chart(&batches[0], "chart");
        let resolved = chart.resolve();
        let plot = &resolved.tree.plots[0].plot;
        assert!(!plot.id.is_empty(), "threshold {threshold}: plot needs id");
        assert!(
            plot.tools
                .iter()
                .any(|t| matches!(t.kind, Some(tool::Kind::Select(_)))),
            "threshold {threshold}: expected plot-level Select(Interval), got {:?}",
            plot.tools
        );
        plot_ids.push(plot.id.clone());

        let eval = ChartEvaluator::new(chart, cascade(), engine(), Registry::default()).unwrap();
        assert_eq!(
            eval.selection_column(0, None, Channel::X).as_deref(),
            Some("xi"),
            "threshold {threshold}"
        );
        assert_eq!(
            eval.selection_column(0, None, Channel::Y).as_deref(),
            Some("yi"),
            "threshold {threshold}"
        );
    }
    assert_eq!(
        plot_ids[0], plot_ids[1],
        "plot id must remain stable across raster/scatter switch"
    );

    // 2. Self-overlay: layer(bg, fg_filtered, tools => [select(&brush, type => interval())])
    //    has zero diagnostics (no self-filter warning, no anchor conflict) and evaluates cleanly
    //    with an active 2D range clause on `brush`.
    let overlay_sql = "
DECLARE brush SELECTION;
IMPORT MODULE avenger.raster.mark_datashade;
IMPORT MODULE avenger.tools.*;
FROM pts |> AGGREGATE layer(
    mark_datashade(
        x => x,
        y => y,
        fill => fill(COUNT(*), scale => scale(range => ['#e2e8f0', '#64748b']), legend => FALSE),
        scatter_threshold => 0,
        id => 'bg'
    ),
    mark_datashade(
        x => x,
        y => y,
        fill => fill(COUNT(* WHERE selected(brush)), scale => scale(range => 'viridis')),
        scatter_threshold => 0,
        id => 'fg'
    ),
    resolve => resolve(fill => 'independent'),
    tools => [select(&brush, type => interval())]
) AS chart;
";
    let sess = session();
    let analysis = analysis_in(&catalog, overlay_sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "expected 0 diagnostics, got {:?}",
        analysis.diagnostics
    );
    let brush = SelectionState::new(
        Resolution::Global,
        vec![Clause::new("overlay").condition(Condition::Range {
            column: "x".to_string(),
            channel: Some("x".to_string()),
            ends: Arc::new(Float64Array::from(vec![0.0, 5.0])),
            exclude_start: false,
            exclude_end: false,
            cells: None,
        })],
    );
    let mut query = analysis
        .planned_query(&Default::default(), &sess, &Overrides::new())
        .await
        .unwrap();
    query.selections.insert("brush".to_string(), brush);
    let batches = query
        .dataframe(&sess)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let chart = first_chart(&batches[0], "chart");
    let resolved = chart.resolve();
    let plot = &resolved.tree.plots[0].plot;
    assert!(!plot.id.is_empty());
    assert!(plot.tools.iter().any(|t| {
        matches!(
            &t.kind,
            Some(tool::Kind::Select(s)) if matches!(s.r#type, Some(select::Type::Interval(_)))
        )
    }));
    let fg_layer = resolved
        .tree
        .layers
        .iter()
        .rev()
        .find(|l| l.table.column_by_name("r").is_some())
        .expect("fg raster layer");
    let fg_vals = fg_layer
        .table
        .column_by_name("r")
        .unwrap()
        .as_struct()
        .column_by_name("values")
        .unwrap()
        .as_list::<i32>()
        .value(0);
    let fg_sum: i64 = fg_vals.as_primitive::<Int64Type>().iter().flatten().sum();
    assert_eq!(fg_sum, 2, "expected only the 2 rows with x in [0, 5]");

    // 3. Instance-based point() select still routes to layer_tools (not the outer raster plot).
    let point_sql = "
DECLARE picks SELECTION;
IMPORT MODULE avenger.raster.mark_datashade;
IMPORT MODULE avenger.tools.select;
FROM pts |> AGGREGATE mark_datashade(
    x => x,
    y => y,
    scatter_threshold => 0,
    tools => [select(&picks, type => point(channels => ['x']))]
) AS chart;
";
    let point_batches = run_in(&session(), &catalog, point_sql).await.unwrap();
    let point_chart = first_chart(&point_batches[0], "chart");
    let point_resolved = point_chart.resolve();
    assert!(
        point_resolved.tree.plots[0]
            .plot
            .tools
            .iter()
            .all(|t| !matches!(t.kind, Some(tool::Kind::Select(_)))),
        "point() select must not attach at plot level in raster mode"
    );
}

#[tokio::test]
async fn mark_datashade_selection_opacity_restyle_zero_sql() {
    use std::collections::BTreeMap;

    use avenger_chart::{proto::Encoding, MarkType};
    use avenger_selection::{Clause, Condition, Resolution, SelectionState};
    use avenger_sql::analysis::Overrides;

    let batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("xi", DataType::Float64, true),
            Field::new("yi", DataType::Float64, true),
            Field::new("grp", DataType::Utf8, true),
            Field::new("label", DataType::Utf8, true),
        ])),
        vec![
            Arc::new(Float64Array::from(vec![0.0, 0.0, 1.0, 2.0, 2.0, 3.0])),
            Arc::new(Float64Array::from(vec![0.0, 0.0, 1.0, 2.0, 2.0, 3.0])),
            Arc::new(StringArray::from(vec!["a", "a", "a", "b", "b", "b"])),
            Arc::new(StringArray::from(vec!["l0", "l0", "l1", "l2", "l2", "l3"])),
        ],
    )
    .unwrap();
    let catalog = catalog_with("pts", batch);

    let first_pixel_alpha = |img: &SceneImageMark| -> Vec<u8> {
        let SceneImageSource::Inline(rgba) = img.image.as_vec(img.len as usize, None)[0].clone()
        else {
            panic!("expected inline raster image");
        };
        rgba.data.chunks_exact(4).map(|px| px[3]).collect()
    };

    // 1. Continuous density with renamed axes `xi`/`yi` and selection CASE opacity restyle:
    //    zero diagnostics, zero SQL selection reads, RasterMark.opacity.conditional populated,
    //    in-memory ChartEvaluator::set_selections dims pixels outside box.
    for (threshold, expect_raster) in [(0, true), (100, false)] {
        let sql = format!(
            "DECLARE brush SELECTION;
IMPORT MODULE avenger.raster.mark_datashade;
IMPORT MODULE avenger.tools.*;
FROM pts |> AGGREGATE mark_datashade(
    x => xi,
    y => yi,
    opacity => CASE WHEN brush THEN value(1.0) ELSE value(0.2) END,
    scatter_threshold => {threshold},
    tools => [select(&brush, type => interval())]
) AS chart;"
        );
        let analysis = analysis_in(&catalog, &sql);
        assert!(
            analysis.diagnostics.is_empty(),
            "threshold {threshold}: {:?}",
            analysis.diagnostics
        );
        let query = analysis
            .planned_query(&Default::default(), &session(), &Overrides::new())
            .await
            .unwrap();
        assert!(
            query.reads().is_empty() || !format!("{:?}", query.reads()).contains("brush"),
            "threshold {threshold}: expected no SQL selection reads for restyle, got {:?}",
            query.reads()
        );
        let batches = query
            .dataframe(&session())
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        let chart = first_chart(&batches[0], "chart");
        let resolved = chart.resolve();
        let want_type = if expect_raster {
            MarkType::Raster
        } else {
            MarkType::Symbol
        };
        let opacity_enc: &Encoding = resolved
            .tree
            .layers
            .iter()
            .find_map(|l| {
                let m = l.layer.mark()?;
                (m.mark_type() == want_type)
                    .then(|| m.encoding(Channel::Opacity))
                    .flatten()
            })
            .unwrap_or_else(|| panic!("{want_type:?} opacity encoding"));
        assert_eq!(
            opacity_enc.conditional.len(),
            1,
            "threshold {threshold}: expected 1 conditional opacity arm, got {opacity_enc:?}"
        );
        if expect_raster {
            let mut eval =
                ChartEvaluator::new(chart, cascade(), engine(), Registry::new()).unwrap();
            let host = HostInputs::sized(400.0, 300.0);
            let before = eval.evaluate(&host).unwrap();
            let max_before = first_pixel_alpha(find_images(&before.scene)[0])
                .into_iter()
                .max()
                .unwrap_or(0);
            assert!(max_before > 200, "expected opaque pixel before brush");

            let brush = SelectionState::new(
                Resolution::Global,
                vec![Clause::new("plot")
                    .condition(Condition::Range {
                        column: "xi".into(),
                        channel: Some("x".into()),
                        ends: Arc::new(Float64Array::from(vec![0.0, 1.5])),
                        exclude_start: false,
                        exclude_end: false,
                        cells: None,
                    })
                    .condition(Condition::Range {
                        column: "yi".into(),
                        channel: Some("y".into()),
                        ends: Arc::new(Float64Array::from(vec![0.0, 1.5])),
                        exclude_start: false,
                        exclude_end: false,
                        cells: None,
                    })],
            );
            eval.set_selections(BTreeMap::from([("brush".into(), brush)]));
            let after = eval.evaluate(&host).unwrap();
            let alphas = first_pixel_alpha(find_images(&after.scene)[0]);
            let opaque_count = alphas.iter().filter(|&&a| a > 200).count();
            let dimmed_count = alphas.iter().filter(|&&a| a > 0 && a <= 80).count();
            assert!(
                opaque_count > 0 && dimmed_count > 0,
                "expected both opaque inside-box and dimmed outside-box pixels: opaque={opaque_count}, dimmed={dimmed_count}"
            );
        }
    }

    // 2. Categorical mode with category selection opacity restyle (zero SQL re-query).
    let cat_sql = "
DECLARE cat_sel SELECTION;
IMPORT MODULE avenger.raster.mark_datashade;
IMPORT MODULE avenger.tools.*;
FROM (
    FROM pts |> AGGREGATE mark_datashade(
        x => xi,
        y => yi,
        color => grp,
        opacity => CASE WHEN cat_sel THEN value(1.0) ELSE value(0.2) END,
        scatter_threshold => 0
    ) AS top
) CROSS JOIN (
    FROM pts |> AGGREGATE mark_bar(
        x => grp,
        y => COUNT(*),
        tools => [select(&cat_sel, type => point(channels => ['x']))]
    ) AS bars
) |> SELECT vconcat(top, bars) AS chart;
";
    let cat_analysis = analysis_in(&catalog, cat_sql);
    assert!(
        cat_analysis.diagnostics.is_empty(),
        "categorical restyle diagnostics: {:?}",
        cat_analysis.diagnostics
    );
    let cat_batches = cat_analysis.run(&session()).await.unwrap();
    let cat_chart = first_chart(&cat_batches[0], "chart");
    let mut cat_eval =
        ChartEvaluator::new(cat_chart, cascade(), engine(), Registry::new()).unwrap();
    cat_eval.set_selections(BTreeMap::from([(
        "cat_sel".into(),
        SelectionState::new(
            Resolution::Global,
            vec![Clause::new("bars").condition(Condition::values(
                "grp",
                None,
                Arc::new(StringArray::from(vec!["a"])),
            ))],
        ),
    )]));
    let cat_out = cat_eval.evaluate(&HostInputs::sized(400.0, 300.0)).unwrap();
    let cat_alphas = first_pixel_alpha(find_images(&cat_out.scene)[0]);
    let nonzero: Vec<u8> = cat_alphas.iter().copied().filter(|&a| a > 0).collect();
    assert!(
        cat_alphas.iter().any(|&a| a > 200) && cat_alphas.iter().any(|&a| a > 0 && a <= 80),
        "expected both selected opaque and dimmed category pixels, nonzero={nonzero:?}, warnings={:?}",
        cat_out.warnings
    );

    // 3. Static opacity => value(0.22) and opacity => 0.22 both multiply raster alpha.
    for expr in ["value(0.22)", "0.22"] {
        let sql = format!(
            "IMPORT MODULE avenger.raster.mark_datashade;
             FROM pts |> AGGREGATE mark_datashade(
                 x => xi, y => yi, opacity => {expr}, scatter_threshold => 0
             ) AS chart;"
        );
        let batches = run_in(&session(), &catalog, &sql).await.unwrap();
        let out = eval_chart(first_chart(&batches[0], "chart"));
        let max_a = first_pixel_alpha(find_images(&out.scene)[0])
            .into_iter()
            .max()
            .unwrap_or(0);
        assert!(
            (50..=62).contains(&max_a),
            "opacity => {expr}: expected max alpha ~56 (0.22 * 255), got {max_a}"
        );
    }

    // 4. Unplotted-column selection error is rejected by selection_checks.
    let bad_col_sql = "
DECLARE bad_sel SELECTION;
IMPORT MODULE avenger.raster.mark_datashade;
IMPORT MODULE avenger.tools.*;
FROM (
    FROM pts |> AGGREGATE mark_datashade(
        x => xi,
        y => yi,
        opacity => CASE WHEN bad_sel THEN value(1.0) ELSE value(0.2) END,
        scatter_threshold => 0
    ) AS top
) CROSS JOIN (
    FROM pts |> AGGREGATE mark_bar(
        x => label,
        y => COUNT(*),
        tools => [select(&bad_sel, type => point(channels => ['x']))]
    ) AS bars
) |> SELECT vconcat(top, bars) AS chart;
";
    let bad_col = analysis_in(&catalog, bad_col_sql);
    assert!(
        bad_col
            .diagnostics
            .iter()
            .any(|d| d.message.contains("label")),
        "expected error mentioning unplotted column `label`, got {:?}",
        bad_col.diagnostics
    );

    // 5. Non-forwarding misuse of a restyle param inside a component body is rejected.
    let misuse_sql = "
DECLARE brush SELECTION;
CREATE COMPONENT bad_wrap(
    x FLOAT64,
    y FLOAT64,
    opacity FLOAT64 DEFAULT NULL NOT AGGREGATE,
)
BEGIN
    DECLARE z FLOAT64;
    SET z = opacity + 1.0;
    FROM GROUP ROWS
    |> AGGREGATE mark_symbol(x => x, y => y) AS chart;
END;
FROM pts |> AGGREGATE bad_wrap(xi, yi, opacity => CASE WHEN brush THEN value(1.0) ELSE value(0.2) END) AS chart;
";
    let misuse = analysis_in(&catalog, misuse_sql);
    assert!(
        misuse
            .diagnostics
            .iter()
            .any(|d| d.message.contains("Selection-restyle parameter")),
        "expected restyle parameter misuse diagnostic, got {:?}",
        misuse.diagnostics
    );
}

#[tokio::test]
async fn mark_datashade_scatter_config_and_css_defaults() {
    use avenger_color::ColorOrGradient;
    use avenger_style::{chart_cascade, Stylesheet, StylesheetScope};

    let eval_with_css = |chart: avenger_chart::Chart,
                         analysis: &avenger_sql::analysis::Analysis,
                         author_css: Option<&str>| {
        let component_sheets: Vec<Sheet> = analysis
            .component_stylesheets
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let module_name = entry.module.as_deref().expect("standard module stylesheet");
                let names: Vec<String> = module_name.split('.').map(str::to_string).collect();
                let css = avenger_sql::library::standard::stylesheet(&names, &entry.path)
                    .unwrap_or_else(|| {
                        panic!(
                            "missing embedded stylesheet {} in {module_name}",
                            entry.path
                        )
                    });
                let scope = match &entry.component {
                    None => StylesheetScope::Module {
                        module: module_name.to_string(),
                    },
                    Some(type_name) => StylesheetScope::Component {
                        is_tool: entry.is_tool,
                        module: entry.module.clone(),
                        type_name: type_name.clone(),
                    },
                };
                let (sheet, diagnostics) = Stylesheet::parse(
                    css,
                    SourceId(100 + index as u32),
                    ParseOptions {
                        allow_import: true,
                        scope: Some(scope),
                        ..Default::default()
                    },
                );
                assert!(diagnostics.is_empty(), "{diagnostics:#?}");
                Sheet::from(sheet)
            })
            .collect();
        let author_sheets: Vec<Sheet> = author_css
            .into_iter()
            .map(|css| {
                let (sheet, diagnostics) =
                    Stylesheet::parse(css, SourceId(1), ParseOptions::default());
                assert!(diagnostics.is_empty(), "{diagnostics:#?}");
                Sheet::from(sheet)
            })
            .collect();
        let cascade = chart_cascade("white", false, &component_sheets, &author_sheets);
        ChartEvaluator::new(chart, cascade, engine(), Registry::new())
            .unwrap()
            .evaluate(&HostInputs::sized(400.0, 300.0))
            .unwrap()
    };
    let fill_alpha = |sym: &SceneSymbolMark| -> f32 {
        match &sym.fill.as_vec(sym.len as usize, None)[0] {
            ColorOrGradient::Color(rgba) => rgba[3],
            other => panic!("expected color fill, got {other:?}"),
        }
    };
    let stroke_rgb = |sym: &SceneSymbolMark| -> [f32; 4] {
        match &sym.stroke.as_vec(sym.len as usize, None)[0] {
            ColorOrGradient::Color(rgba) => *rgba,
            other => panic!("expected color stroke, got {other:?}"),
        }
    };
    let catalog = catalog_with("pts", points_batch());

    // 1. Default scatter mode inherits size 20 and opacity 0.75 from mark_datashade.css (Origin::Component).
    let default_sql = "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE mark_datashade(x => x, y => y, scatter_threshold => 10) AS chart;
";
    let default_analysis = analysis_in(&catalog, default_sql);
    assert!(
        default_analysis.diagnostics.is_empty(),
        "{:?}",
        default_analysis.diagnostics
    );
    assert!(
        default_analysis.component_stylesheets.iter().any(|s| {
            s.module.as_deref() == Some("avenger.raster")
                && s.component.as_deref() == Some("mark_datashade")
                && s.is_tool
                && s.path == "./raster/mark_datashade.css"
        }),
        "expected mark_datashade.css in component_stylesheets, got {:?}",
        default_analysis.component_stylesheets
    );
    let default_chart = first_chart(&default_analysis.run(&session()).await.unwrap()[0], "chart");
    let default_eval = eval_with_css(default_chart.clone(), &default_analysis, None);
    let default_syms = find_symbols(&default_eval.scene);
    assert_eq!(default_syms.len(), 1);
    assert!((default_syms[0].size.as_vec(1, None)[0] - 20.0).abs() < 1e-4);
    assert!((fill_alpha(default_syms[0]) - 0.75).abs() < 1e-2);
    assert_eq!(format!("{:?}", default_syms[0].shapes[0]), "Circle");

    // 2. Author CSS overrides Origin::Component defaults at both high and lower selector specificity.
    for (css, expected_size, expected_opacity) in [
        (
            "mark[roles~=datashade][role=scatter] { size: 36; opacity: 0.9; }",
            36.0,
            0.9,
        ),
        (
            "mark[role=scatter] { size: 32; opacity: 0.85; }",
            32.0,
            0.85,
        ),
    ] {
        let css_eval = eval_with_css(default_chart.clone(), &default_analysis, Some(css));
        let css_syms = find_symbols(&css_eval.scene);
        assert_eq!(css_syms.len(), 1, "{css}");
        assert!(
            (css_syms[0].size.as_vec(1, None)[0] - expected_size).abs() < 1e-4,
            "{css}"
        );
        assert!(
            (fill_alpha(css_syms[0]) - expected_opacity).abs() < 1e-2,
            "{css}"
        );
    }

    // 3. Full DatashadeScatter override in both continuous and categorical scatter modes.
    for extra in ["", "color => grp,"] {
        let full_sql = format!(
            "
IMPORT MODULE avenger.raster.mark_datashade;
IMPORT MODULE avenger.raster.DatashadeScatter;
FROM pts |> AGGREGATE mark_datashade(
    x => x,
    y => y,
    {extra}
    scatter_threshold => 10,
    scatter => NEW DatashadeScatter {{
        size: 64,
        shape: 'square',
        stroke: '#ffffff',
        stroke_width: 1.5,
        filled: TRUE,
        opacity: 0.5
    }}
) AS chart;
"
        );
        let analysis = analysis_in(&catalog, &full_sql);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}",
            analysis.diagnostics
        );
        let chart = first_chart(&analysis.run(&session()).await.unwrap()[0], "chart");
        let eval = eval_chart(chart);
        let plot_names: std::collections::HashSet<&str> =
            eval.plots.iter().map(|p| p.name.as_str()).collect();
        let mut syms = Vec::new();
        for mark in &eval.scene.marks {
            if let SceneMark::Group(group) = mark {
                if plot_names.contains(group.name.as_str()) {
                    for child in &group.marks {
                        if let SceneMark::Symbol(sym) = child {
                            syms.push(sym);
                        } else if let SceneMark::Group(inner) = child {
                            for leaf in &inner.marks {
                                if let SceneMark::Symbol(sym) = leaf {
                                    syms.push(sym);
                                }
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(syms.len(), 1, "extra={extra}");
        let sym = syms[0];
        assert!((sym.size.as_vec(1, None)[0] - 64.0).abs() < 1e-4);
        assert!(
            format!("{:?}", sym.shapes[0]).starts_with("Path("),
            "expected square path shape, got {:?}",
            sym.shapes[0]
        );
        assert!((sym.stroke_width.as_vec(1, None)[0] - 1.5).abs() < 1e-4);
        let s = stroke_rgb(sym);
        assert!(s[0] > 0.99 && s[1] > 0.99 && s[2] > 0.99, "stroke={s:?}");
        assert!((fill_alpha(sym) - 0.5).abs() < 1e-2);
    }

    // 4. Partial bare override sets size while omitted fields default to NULL and fall back to mark_datashade.css.
    let partial_sql = "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE mark_datashade(
    x => x,
    y => y,
    scatter_threshold => 10,
    scatter => { size: 48 }
) AS chart;
";
    let partial_analysis = analysis_in(&catalog, partial_sql);
    assert!(
        partial_analysis.diagnostics.is_empty(),
        "{:?}",
        partial_analysis.diagnostics
    );
    let partial_chart = first_chart(&partial_analysis.run(&session()).await.unwrap()[0], "chart");
    let partial_eval = eval_with_css(partial_chart, &partial_analysis, None);
    let partial_syms = find_symbols(&partial_eval.scene);
    assert_eq!(partial_syms.len(), 1);
    assert!((partial_syms[0].size.as_vec(1, None)[0] - 48.0).abs() < 1e-4);
    assert!((fill_alpha(partial_syms[0]) - 0.75).abs() < 1e-2);

    // 5. Top-level opacity and selection CASE restyle still take precedence over scatter.opacity.
    let top_opacity_sql = "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE mark_datashade(
    x => x,
    y => y,
    opacity => 0.3,
    scatter_threshold => 10,
    scatter => { size: 40, opacity: 0.9 }
) AS chart;
";
    let top_analysis = analysis_in(&catalog, top_opacity_sql);
    assert!(
        top_analysis.diagnostics.is_empty(),
        "{:?}",
        top_analysis.diagnostics
    );
    let top_chart = first_chart(&top_analysis.run(&session()).await.unwrap()[0], "chart");
    let top_eval = eval_chart(top_chart);
    let top_syms = find_symbols(&top_eval.scene);
    assert_eq!(top_syms.len(), 1);
    assert!((top_syms[0].size.as_vec(1, None)[0] - 40.0).abs() < 1e-4);
    assert!((fill_alpha(top_syms[0]) - 0.3).abs() < 1e-2);

    let restyle_sql = "
DECLARE brush SELECTION;
IMPORT MODULE avenger.raster.mark_datashade;
IMPORT MODULE avenger.tools.*;
FROM pts |> AGGREGATE mark_datashade(
    x => xi,
    y => yi,
    opacity => CASE WHEN brush THEN value(1.0) ELSE value(0.2) END,
    scatter_threshold => 10,
    scatter => { size: 40, opacity: 0.8 },
    tools => [select(&brush, type => interval(channels => ['x']))]
) AS chart;
";
    let restyle_analysis = analysis_in(&catalog, restyle_sql);
    assert!(
        restyle_analysis.diagnostics.is_empty(),
        "{:?}",
        restyle_analysis.diagnostics
    );

    // 6. Bare valid overrides (`{ shape: 'square' }`, `{}`) succeed; invalid shape is rejected statically by SymbolShape.
    for valid_scatter in ["{ shape: 'square' }", "{}"] {
        let valid_sql = format!(
            "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE mark_datashade(
    x => x,
    y => y,
    scatter_threshold => 10,
    scatter => {valid_scatter}
) AS chart;
"
        );
        let valid = analysis_in(&catalog, &valid_sql);
        assert!(
            valid.diagnostics.is_empty(),
            "expected {valid_scatter} to succeed, got: {:?}",
            valid.diagnostics
        );
    }

    let bad_shape_sql = "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE mark_datashade(
    x => x,
    y => y,
    scatter_threshold => 10,
    scatter => { shape: 'not_a_shape' }
) AS chart;
";
    let bad_shape = analysis_in(&catalog, bad_shape_sql);
    assert!(
        bad_shape.diagnostics.iter().any(|d| {
            let msg = d.message.to_ascii_lowercase();
            msg.contains("shape") && (msg.contains("circle") || msg.contains("not_a_shape"))
        }),
        "expected SymbolShape error for invalid scatter shape, got: {:?}",
        bad_shape.diagnostics
    );
}

#[tokio::test]
async fn mark_tools_splat_in_arrays() {
    let catalog = catalog_with("pts", points_batch());

    // 1. Splat `plot_tools(tools)` and `layer_tools(tools)` inside `[...]` alongside component-own
    //    built-in tools, scalar SQL `CREATE TOOL`, and selection write tracking.
    let sql = "
DECLARE brush SELECTION;
IMPORT MODULE avenger.tools.*;
CREATE TOOL note() BEGIN
    FROM one_row |> AGGREGATE mark_text(text => 'ok') AS chart;
END;
CREATE MARK wrapped_pts(x FLOAT64, y FLOAT64, tools TOOLS DEFAULT []) BEGIN
    FROM GROUP ROWS
    |> AGGREGATE mark_symbol(
         x => x,
         y => y,
         tools => [tooltip(), layer_tools(tools)]
       ) AS pts
    |> SELECT layer(pts, tools => [navigate(), plot_tools(tools)]) AS chart;
END;
FROM pts |> AGGREGATE wrapped_pts(
    x => x,
    y => y,
    tools => [select(&brush, type => interval(channels => ['x'])), note()]
) AS chart;
";
    let analysis = analysis_in(&catalog, sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let chart = first_chart(&analysis.run(&session()).await.unwrap()[0], "chart");
    let resolved = chart.resolve();
    let plot_tool_count = resolved.tree.plots[0].plot.tools.len();
    assert!(
        plot_tool_count >= 2,
        "expected navigate + interval select on plot, got {plot_tool_count}"
    );
    let has_overlay = resolved.tree.layers.iter().any(|l| {
        l.layer
            .mark()
            .is_some_and(|m| m.mark_type() == avenger_chart::layer::MarkType::Text)
    });
    assert!(
        has_overlay,
        "expected splatted SQL CREATE TOOL overlay layer"
    );
    let has_layer_tooltip = resolved
        .tree
        .layers
        .iter()
        .any(|l| !l.layer.tools().is_empty());
    assert!(
        has_layer_tooltip,
        "expected tooltip tool on inner symbol layer"
    );

    // 2. Nested `CREATE MARK` forwarding `tools => [navigate(), tools]` and `[plot_tools(tools)]`
    //    with empty `[]` and SQL-tool-only inputs.
    let nested_sql = "
IMPORT MODULE avenger.tools.*;
CREATE TOOL badge() BEGIN
    FROM one_row |> AGGREGATE mark_text(text => 'b') AS chart;
END;
CREATE MARK inner_mark(x FLOAT64, y FLOAT64, tools TOOLS DEFAULT []) BEGIN
    FROM GROUP ROWS
    |> AGGREGATE mark_symbol(x => x, y => y) AS pts
    |> SELECT layer(pts, tools => [plot_tools(tools)]) AS chart;
END;
CREATE MARK outer_mark(x FLOAT64, y FLOAT64, tools TOOLS DEFAULT []) BEGIN
    FROM GROUP ROWS
    |> AGGREGATE inner_mark(x => x, y => y, tools => [navigate(), tools]) AS chart;
END;
FROM pts |> AGGREGATE outer_mark(x => x, y => y, tools => [badge()]) AS chart;
";
    let nested = analysis_in(&catalog, nested_sql);
    assert!(nested.diagnostics.is_empty(), "{:?}", nested.diagnostics);
    let nested_chart = first_chart(&nested.run(&session()).await.unwrap()[0], "chart");
    let nested_resolved = nested_chart.resolve();
    assert!(
        !nested_resolved.tree.plots[0].plot.tools.is_empty(),
        "expected splatted navigate() on nested plot"
    );
    assert!(
        nested_resolved.tree.layers.iter().any(|l| {
            l.layer
                .mark()
                .is_some_and(|m| m.mark_type() == avenger_chart::layer::MarkType::Text)
        }),
        "expected splatted SQL badge() overlay on nested plot"
    );
}

#[tokio::test]
async fn mark_datashade_navigate_selection_composes_in_raster_scatter_and_layer() {
    use avenger_chart::proto::tool;

    let catalog = catalog_with("pts", points_batch());
    let mut plot_ids = Vec::new();
    for threshold in [0, 100] {
        let sql = format!(
            "
DECLARE vp SELECTION;
IMPORT MODULE avenger.raster.mark_datashade;
IMPORT MODULE avenger.tools.navigate;
FROM pts |> AGGREGATE mark_datashade(
    x => xi,
    y => yi,
    scatter_threshold => {threshold},
    tools => [navigate(selection => &vp)]
) AS chart;
"
        );
        let analysis = analysis_in(&catalog, &sql);
        assert!(
            analysis.diagnostics.is_empty(),
            "threshold {threshold}: {:?}",
            analysis.diagnostics
        );
        assert!(
            analysis.warnings.is_empty(),
            "threshold {threshold}: {:?}",
            analysis.warnings
        );
        let sess = session();
        let query = analysis
            .planned_query(
                &Default::default(),
                &sess,
                &avenger_sql::analysis::Overrides::new(),
            )
            .await
            .unwrap();
        assert!(query.written_selections.contains("vp"));
        let batches = query
            .dataframe(&sess)
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        let chart = first_chart(&batches[0], "chart");
        let resolved = chart.resolve();
        let plot = &resolved.tree.plots[0].plot;
        assert!(!plot.id.is_empty(), "threshold {threshold}: plot needs id");
        assert!(plot.tools.iter().any(|t| matches!(
            &t.kind,
            Some(tool::Kind::Navigate(n)) if n.selection == "vp"
        )));
        assert!(resolved.tree.layers.iter().any(|l| l
            .identity
            .given_id()
            .is_some_and(|id| id.ends_with(".raster"))));
        plot_ids.push(plot.id.clone());

        let eval = ChartEvaluator::new(chart, cascade(), engine(), Registry::default()).unwrap();
        assert_eq!(
            eval.selection_column(0, None, Channel::X).as_deref(),
            Some("xi")
        );
        assert_eq!(
            eval.selection_column(0, None, Channel::Y).as_deref(),
            Some("yi")
        );
    }
    assert_eq!(plot_ids[0], plot_ids[1]);

    // Linked hconcat with WHERE vp histogram + coexisting select(&brush) + outer layer().
    let linked_sql = "
DECLARE vp SELECTION;
DECLARE brush SELECTION;
IMPORT MODULE avenger.raster.mark_datashade;
IMPORT MODULE avenger.tools.*;
FROM (
  FROM pts
  |> AGGREGATE mark_datashade(
       x => xi,
       y => yi,
       scatter_threshold => 0,
       tools => [navigate(selection => &vp), select(&brush, type => interval())]
     ) AS ds
) CROSS JOIN (
  FROM pts
  |> WHERE vp
  |> AGGREGATE mark_bar(x => grp, y => COUNT(*)) AS hist
)
|> SELECT hconcat(ds, hist) AS chart;
";
    let linked = analysis_in(&catalog, linked_sql);
    assert!(linked.diagnostics.is_empty(), "{:?}", linked.diagnostics);
    assert!(linked.warnings.is_empty(), "{:?}", linked.warnings);
    let linked_query = linked
        .planned_query(
            &Default::default(),
            &session(),
            &avenger_sql::analysis::Overrides::new(),
        )
        .await
        .unwrap();
    assert!(linked_query.written_selections.contains("vp"));
    assert!(linked_query.written_selections.contains("brush"));

    let outer_sql = "
DECLARE vp SELECTION;
IMPORT MODULE avenger.raster.mark_datashade;
IMPORT MODULE avenger.tools.navigate;
FROM pts |> AGGREGATE layer(
    mark_datashade(x => xi, y => yi, scatter_threshold => 0),
    tools => [navigate(selection => &vp)]
) AS chart;
";
    let outer = analysis_in(&catalog, outer_sql);
    assert!(outer.diagnostics.is_empty(), "{:?}", outer.diagnostics);
    let chart = first_chart(&outer.run(&session()).await.unwrap()[0], "chart");
    let resolved = chart.resolve();
    assert!(!resolved.tree.plots[0].plot.id.is_empty());
    assert!(resolved.tree.plots[0].plot.tools.iter().any(|t| matches!(
        &t.kind,
        Some(tool::Kind::Navigate(n)) if n.selection == "vp"
    )));
}
