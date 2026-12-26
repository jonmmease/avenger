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
FROM pts |> AGGREGATE mark_datashade(x, y) AS chart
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
    fill => fill(AVG(temp), scale => scale(type => 'linear', range => 'viridis'), legend => title('Mean Temp'))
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
             FROM pts |> AGGREGATE mark_datashade(x => x, y => y, {extra}) AS chart;"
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
    navigate => FALSE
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
             FROM pts |> AGGREGATE mark_datashade(x => {x_col}, y => {y_col}) AS chart;"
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
FROM pts |> AGGREGATE hconcat(mark_datashade(x, y), mark_symbol(x => x, y => y)) AS chart;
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
FROM pts |> AGGREGATE mark_datashade(x, y) AS chart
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
FROM pts |> AGGREGATE mark_datashade(x, y, resolution => 0.5) AS chart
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
    assert_eq!(
        raster_info(&chart),
        (400, 250, vec![10.0, 50.0], vec![1.5, 3.5])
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
}

#[tokio::test]
async fn mark_datashade_layers_with_marks_and_updates_from_shared_viewport() {
    let catalog = catalog_with("pts", points_batch());
    let sql = "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE layer(mark_datashade(x, y), mark_symbol(x => x, y => y)) AS chart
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
    assert_eq!(
        raster_info(&chart),
        (500, 300, vec![2.0, 20.0], vec![1.0, 3.0])
    );

    // Outer navigate() does not conflict with mark_datashade's own navigate().
    let sql = "
IMPORT MODULE avenger.raster.mark_datashade;
IMPORT MODULE avenger.tools.navigate;
FROM pts |> AGGREGATE layer(mark_datashade(x, y), mark_symbol(x => x, y => y), tools => [navigate()]) AS chart
";
    let batches = run_in(&session(), &catalog, sql).await.unwrap();
    let chart = first_chart(&batches[0], "chart");
    assert_eq!(find_images(&eval_chart(chart).scene).len(), 1);

    // Two layered mark_datashade instances keep isolated IDs and deduplicate navigate().
    let sql = "
IMPORT MODULE avenger.raster.mark_datashade;
FROM pts |> AGGREGATE layer(mark_datashade(x, y, id => 'a'), mark_datashade(x, y, id => 'b')) AS chart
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
