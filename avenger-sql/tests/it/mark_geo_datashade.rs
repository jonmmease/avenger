//! End-to-end tests for `mark_geo_datashade(...)` in `avenger.raster`.

use crate::pass;

use std::sync::Arc;

use arrow::array::{Array, AsArray, Float64Array, RecordBatch, StringArray};
use arrow::datatypes::{DataType, Field, Float64Type, Int64Type, Schema};
use avenger_chart::{
    charts_from_arrow,
    events::{types as event_types, Event},
    proto::{scale::Type as ScaleType, Channel},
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

fn eval_with_css(
    chart: avenger_chart::Chart,
    analysis: &avenger_sql::analysis::Analysis,
    author_css: Option<&str>,
) -> avenger_chart_eval::EvaluatedChart {
    use avenger_style::{chart_cascade, Stylesheet, StylesheetScope};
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
            let (sheet, diagnostics) = Stylesheet::parse(css, SourceId(1), ParseOptions::default());
            assert!(diagnostics.is_empty(), "{diagnostics:#?}");
            Sheet::from(sheet)
        })
        .collect();
    let cascade = chart_cascade("white", false, &component_sheets, &author_sheets);
    ChartEvaluator::new(chart, cascade, engine(), Registry::new())
        .unwrap()
        .evaluate(&HostInputs::sized(600.0, 400.0))
        .unwrap()
}

fn eval_chart(chart: avenger_chart::Chart) -> avenger_chart_eval::EvaluatedChart {
    ChartEvaluator::new(chart, cascade(), engine(), Registry::new())
        .unwrap()
        .evaluate(&HostInputs::sized(600.0, 400.0))
        .unwrap()
}

fn geo_points_batch() -> RecordBatch {
    RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("lon", DataType::Float64, true),
            Field::new("lat", DataType::Float64, true),
            Field::new("temp", DataType::Float64, true),
            Field::new("weight", DataType::Float64, true),
            Field::new("grp", DataType::Utf8, true),
            Field::new("label", DataType::Utf8, true),
        ])),
        vec![
            // Include points near ±180° (antimeridian) and exact poles ±90°.
            Arc::new(Float64Array::from(vec![
                -170.0, -120.0, 10.0, 150.0, 175.0, 0.0, 0.0,
            ])),
            Arc::new(Float64Array::from(vec![
                15.0, -20.0, 45.0, 10.0, -10.0, 90.0, -90.0,
            ])),
            Arc::new(Float64Array::from(vec![
                12.0, -5.0, 22.0, 30.0, 18.0, 0.0, 0.0,
            ])),
            Arc::new(Float64Array::from(vec![1.0, 2.0, 3.0, 4.0, 5.0, 1.0, 1.0])),
            Arc::new(StringArray::from(vec!["a", "a", "b", "b", "a", "b", "b"])),
            Arc::new(StringArray::from(vec![
                "w1", "w2", "e1", "p1", "p2", "np", "sp",
            ])),
        ],
    )
    .unwrap()
}

fn empty_geo_batch() -> RecordBatch {
    RecordBatch::new_empty(geo_points_batch().schema())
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

fn find_images(scene: &avenger_scenegraph::scene_graph::SceneGraph) -> Vec<&SceneImageMark> {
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

fn find_symbols(scene: &avenger_scenegraph::scene_graph::SceneGraph) -> Vec<&SceneSymbolMark> {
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

fn fill_alpha(sym: &SceneSymbolMark) -> f32 {
    match &sym.fill.as_vec(sym.len as usize, None)[0] {
        avenger_color::ColorOrGradient::Color(rgba) => rgba[3],
        other => panic!("expected color fill, got {other:?}"),
    }
}

#[derive(Debug, PartialEq)]
struct GeoRasterMeta {
    width: i64,
    height: i64,
    projection: String,
    crs: Option<String>,
    lon_domain: Vec<f64>,
    lat_domain: Vec<f64>,
}

fn geo_raster_meta(chart: &avenger_chart::Chart) -> GeoRasterMeta {
    let resolved = chart.resolve();
    let raster_layer = resolved
        .tree
        .layers
        .iter()
        .find(|l| l.table.column_by_name("r").is_some())
        .expect("geo raster layer");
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
    let coord = r.column_by_name("coord").unwrap().as_struct();
    let read_str = |col: &arrow::array::ArrayRef| -> Option<String> {
        let cast = arrow::compute::cast(col, &DataType::Utf8).expect("cast string");
        let arr = cast.as_string::<i32>();
        if arr.is_null(0) {
            None
        } else {
            Some(arr.value(0).to_string())
        }
    };
    let projection = read_str(coord.column_by_name("projection").unwrap()).expect("projection");
    let crs = read_str(coord.column_by_name("crs").unwrap());
    let lon_dom = r
        .column_by_name("longitude_domain")
        .unwrap()
        .as_list::<i32>()
        .value(0);
    let lat_dom = r
        .column_by_name("latitude_domain")
        .unwrap()
        .as_list::<i32>()
        .value(0);
    GeoRasterMeta {
        width: w,
        height: h,
        projection,
        crs,
        lon_domain: lon_dom.as_primitive::<Float64Type>().values().to_vec(),
        lat_domain: lat_dom.as_primitive::<Float64Type>().values().to_vec(),
    }
}

async fn run_with_geo_viewport(
    catalog: &avenger_sql::catalog::MemoryCatalog,
    sql: &str,
    plot_size: (f64, f64),
    lon_domain: (&str, &str),
    lat_domain: (&str, &str),
) -> avenger_chart::Chart {
    let mut updated = analysis_in(catalog, sql);
    assert!(updated.diagnostics.is_empty(), "{:?}", updated.diagnostics);
    let event = Event {
        ty: event_types::VIEWPORT.into(),
        mark_id: Some("mark_geo_datashade_1.raster".into()),
        size_marks: vec![Some("mark_geo_datashade_1.raster".into())],
        size_widths: vec![Some(plot_size.0 + 40.0)],
        size_heights: vec![Some(plot_size.1 + 40.0)],
        plot_widths: vec![Some(plot_size.0)],
        plot_heights: vec![Some(plot_size.1)],
        pixel_ratio: Some(1.0),
        settled: true,
        domain_marks: vec![Some("mark_geo_datashade_1.raster".into())],
        domain_texts: vec![
            Some(vec![Some(lon_domain.0.into()), Some(lon_domain.1.into())]),
            Some(vec![Some(lat_domain.0.into()), Some(lat_domain.1.into())]),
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

#[tokio::test]
async fn minimal_mark_geo_datashade_defaults_and_pole_filtering() {
    let catalog = catalog_with("pts", geo_points_batch());
    let sql = "
IMPORT MODULE avenger.raster.mark_geo_datashade;
FROM pts |> AGGREGATE mark_geo_datashade(lon, lat, scatter_threshold => 0) AS chart
";
    let analysis = analysis_in(&catalog, sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let batches = analysis.run(&session()).await.unwrap();
    let chart = first_chart(&batches[0], "chart");
    let meta = geo_raster_meta(&chart);
    assert_eq!(meta.projection, "mercator");
    assert_eq!(meta.crs.as_deref(), Some("EPSG:3857"));
    // Poles (±90°) must be excluded from Mercator auto-fit domains.
    assert_eq!(meta.lon_domain, vec![-170.0, 175.0]);
    assert_eq!(meta.lat_domain, vec![-20.0, 45.0]);

    let resolved = chart.resolve();
    let fill_group = resolved
        .scales
        .iter()
        .find(|s| s.channel == Channel::Fill)
        .expect("fill scale");
    assert!(matches!(fill_group.spec.r#type, Some(ScaleType::Symlog(_))));

    let eval = eval_chart(chart);
    let imgs = find_images(&eval.scene);
    assert_eq!(imgs.len(), 1);
    assert!(matches!(
        imgs[0].image.as_vec(1, None)[0],
        SceneImageSource::Inline(_)
    ));
}

#[tokio::test]
async fn alternate_projections_and_geo_options() {
    let catalog = catalog_with("pts", geo_points_batch());
    for (proj, expected_crs) in [
        ("equirectangular", Some("OGC:CRS84")),
        ("miller", None),
        ("cylindrical_equal_area", None),
        ("identity", None),
    ] {
        let extra_opts = if proj == "identity" {
            ""
        } else {
            "graticule => TRUE, sphere => TRUE,"
        };
        let sql = format!(
            "
IMPORT MODULE avenger.raster.mark_geo_datashade;
FROM pts |> AGGREGATE mark_geo_datashade(
    lon,
    lat,
    projection => '{proj}',
    {extra_opts}
    attribution => 'Test Attribution',
    scatter_threshold => 0
) AS chart
"
        );
        let analysis = analysis_in(&catalog, &sql);
        assert!(
            analysis.diagnostics.is_empty(),
            "{proj}: {:?}",
            analysis.diagnostics
        );
        let batches = analysis.run(&session()).await.unwrap();
        let chart = first_chart(&batches[0], "chart");
        let meta = geo_raster_meta(&chart);
        assert_eq!(meta.projection, proj);
        assert_eq!(meta.crs.as_deref(), expected_crs);
        assert_eq!(find_images(&eval_chart(chart).scene).len(), 1, "{proj}");
    }

    // `tiles`, `whole_sphere`, and explicit `fit` box forward cleanly.
    let sql = "
IMPORT MODULE avenger.raster.mark_geo_datashade;
FROM pts |> AGGREGATE mark_geo_datashade(
    lon,
    lat,
    tiles => 'https://tile.openstreetmap.org/{z}/{x}/{y}.png',
    whole_sphere => TRUE,
    attribution => '© OpenStreetMap contributors',
    scatter_threshold => 0
) AS chart
";
    let analysis = analysis_in(&catalog, sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let chart = first_chart(&analysis.run(&session()).await.unwrap()[0], "chart");
    assert_eq!(find_images(&eval_chart(chart).scene).len(), 1);
}

#[tokio::test]
async fn shading_modes_and_mutual_exclusion() {
    let catalog = catalog_with("pts", geo_points_batch());

    for extra in [
        "fill => fill(AVG(temp), scale => scale(type => 'linear', range => 'viridis'))",
        "color => grp",
        "color => grp, weight => SUM(weight)",
        "fill => AVG(temp), weight => COUNT(*)",
        "fill => ANY_VALUE(grp)",
    ] {
        let sql = format!(
            "
IMPORT MODULE avenger.raster.mark_geo_datashade;
FROM pts |> AGGREGATE mark_geo_datashade(
    longitude => lon,
    latitude => lat,
    {extra},
    scatter_threshold => 0
) AS chart
"
        );
        let analysis = analysis_in(&catalog, &sql);
        assert!(
            analysis.diagnostics.is_empty(),
            "{extra}: {:?}",
            analysis.diagnostics
        );
        let batches = analysis.run(&session()).await.unwrap();
        let chart = first_chart(&batches[0], "chart");
        assert_eq!(find_images(&eval_chart(chart).scene).len(), 1, "{extra}");
    }

    // Mutual exclusion of `fill` and `color`.
    let analysis = analysis_in(
        &catalog,
        "IMPORT MODULE avenger.raster.mark_geo_datashade;
         FROM pts |> AGGREGATE mark_geo_datashade(longitude => lon, latitude => lat, fill => COUNT(*), color => grp) AS chart;",
    );
    assert!(!analysis.diagnostics.is_empty());
}

#[tokio::test]
async fn viewport_snapping_antimeridian_and_full_sphere_clamp() {
    let catalog = catalog_with("pts", geo_points_batch());
    let sql = "
IMPORT MODULE avenger.raster.mark_geo_datashade;
FROM pts |> AGGREGATE mark_geo_datashade(lon, lat, scatter_threshold => 0) AS chart
";

    // Antimeridian-crossing viewport (note lat emitted top-to-bottom as [40, -20]).
    let chart = run_with_geo_viewport(
        &catalog,
        sql,
        (600.0, 400.0),
        ("140.0", "220.0"),
        ("40.0", "-20.0"),
    )
    .await;
    let meta = geo_raster_meta(&chart);
    assert!(
        meta.lon_domain[0] <= 140.0 && meta.lon_domain[1] >= 220.0,
        "expected unwrapped antimeridian domain covering [140, 220], got {:?}",
        meta.lon_domain
    );
    assert!(meta.lon_domain[1] - meta.lon_domain[0] < 360.0);
    assert!(meta.lat_domain[0] >= -85.051_129 && meta.lat_domain[1] <= 85.051_129);
    assert_eq!(find_images(&eval_chart(chart).scene).len(), 1);

    // Zoomed-out full-world viewport clamps cleanly to [-180, 180] and ±MERCATOR_MAX_LAT.
    let world_chart = run_with_geo_viewport(
        &catalog,
        sql,
        (600.0, 400.0),
        ("-240.0", "240.0"),
        ("89.0", "-89.0"),
    )
    .await;
    let world_meta = geo_raster_meta(&world_chart);
    assert_eq!(world_meta.lon_domain, vec![-180.0, 180.0]);
    assert!(
        world_meta.lat_domain[0] >= -85.051_129 && world_meta.lat_domain[1] <= 85.051_129,
        "lat domain exceeded Mercator limit: {:?}",
        world_meta.lat_domain
    );
    assert_eq!(find_images(&eval_chart(world_chart).scene).len(), 1);
}

#[tokio::test]
async fn scatter_handoff_antimeridian_filter_and_styling() {
    let catalog = catalog_with("pts", geo_points_batch());

    // Antimeridian viewport [140, 220] x [-20, 40] should capture lon=150, 175, -170 (wrapped 190).
    let sql = "
IMPORT MODULE avenger.raster.mark_geo_datashade;
IMPORT MODULE avenger.raster.DatashadeScatter;
IMPORT MODULE avenger.tools.*;
FROM pts |> AGGREGATE mark_geo_datashade(
    lon,
    lat,
    detail => [label],
    scatter_threshold => 10,
    scatter => NEW DatashadeScatter {
        size: 48,
        shape: 'square',
        stroke: '#ffffff',
        stroke_width: 1.5,
        filled: TRUE,
        opacity: 0.6
    },
    tools => [navigate(), tooltip()]
) AS chart
";
    let chart = run_with_geo_viewport(
        &catalog,
        sql,
        (600.0, 400.0),
        ("140.0", "220.0"),
        ("40.0", "-20.0"),
    )
    .await;
    let eval = eval_chart(chart);
    assert!(find_images(&eval.scene).is_empty(), "expected scatter mode");
    let syms = find_symbols(&eval.scene);
    let visible = syms
        .iter()
        .find(|s| s.len == 3)
        .expect("expected 3 antimeridian-filtered scatter points (150, 175, -170)");
    assert!((visible.size.as_vec(1, None)[0] - 48.0).abs() < 1e-4);
    assert!((fill_alpha(visible) - 0.6).abs() < 1e-2);
    let avenger_color::ColorOrGradient::Color([r, _g, b, _a]) =
        visible.fill.as_vec(visible.len as usize, None)[0]
    else {
        panic!("expected solid fill color");
    };
    assert!(
        r < 0.65 && b > 0.65,
        "expected mid-blue fill (not pale minimum), got [{r}, {_g}, {b}]"
    );

    // Component stylesheet default applies when scatter overrides are omitted.
    let default_sql = "
IMPORT MODULE avenger.raster.mark_geo_datashade;
FROM pts |> AGGREGATE mark_geo_datashade(lon, lat, scatter_threshold => 10) AS chart
";
    let default_analysis = analysis_in(&catalog, default_sql);
    assert!(
        default_analysis.diagnostics.is_empty(),
        "{:?}",
        default_analysis.diagnostics
    );
    let default_chart = first_chart(&default_analysis.run(&session()).await.unwrap()[0], "chart");
    let default_eval = eval_with_css(default_chart, &default_analysis, None);
    let default_visible = find_symbols(&default_eval.scene)
        .into_iter()
        .find(|s| s.len == 5)
        .expect("expected 5 non-polar scatter points");
    assert!((default_visible.size.as_vec(1, None)[0] - 20.0).abs() < 1e-4);
    assert!((fill_alpha(default_visible) - 0.75).abs() < 1e-2);
}

#[tokio::test]
async fn selection_restyle_and_empty_input() {
    let catalog = catalog_with("pts", geo_points_batch());
    let restyle_sql = "
DECLARE brush SELECTION;
IMPORT MODULE avenger.raster.mark_geo_datashade;
IMPORT MODULE avenger.tools.*;
FROM pts |> AGGREGATE mark_geo_datashade(
    lon,
    lat,
    opacity => CASE WHEN brush THEN value(1.0) ELSE value(0.2) END,
    scatter_threshold => 0,
    tools => [select(&brush, type => interval())]
) AS chart
";
    let restyle_analysis = analysis_in(&catalog, restyle_sql);
    assert!(
        restyle_analysis.diagnostics.is_empty(),
        "{:?}",
        restyle_analysis.diagnostics
    );

    // Empty input table produces zero errors and evaluates cleanly.
    let empty_cat = catalog_with("pts", empty_geo_batch());
    let sql = "
IMPORT MODULE avenger.raster.mark_geo_datashade;
FROM pts |> AGGREGATE mark_geo_datashade(lon, lat, scatter_threshold => 0) AS chart
";
    let batches = run_in(&session(), &empty_cat, sql).await.unwrap();
    let chart = first_chart(&batches[0], "chart");
    let _ = eval_chart(chart);
}

#[tokio::test]
async fn regional_viewport_settle_does_not_expand_domain() {
    let batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("lon", DataType::Float64, true),
            Field::new("lat", DataType::Float64, true),
        ])),
        vec![
            Arc::new(Float64Array::from(vec![-74.26, -74.0, -73.76])),
            Arc::new(Float64Array::from(vec![40.5, 40.7, 40.9])),
        ],
    )
    .unwrap();
    let catalog = catalog_with("nyc", batch);
    let sql = "
IMPORT MODULE avenger.raster.mark_geo_datashade;
FROM nyc |> AGGREGATE mark_geo_datashade(lon, lat, scatter_threshold => 0) AS chart
";

    // Unzoomed mount viewport and wider viewport both stay pinned to exact data extent.
    for (lon_vp, lat_vp) in [
        (("-74.26", "-73.76"), ("40.9", "40.5")),
        (("-74.4", "-73.6"), ("41.0", "40.4")),
    ] {
        let chart = run_with_geo_viewport(&catalog, sql, (600.0, 320.0), lon_vp, lat_vp).await;
        let meta = geo_raster_meta(&chart);
        assert_eq!(
            meta.lon_domain,
            vec![-74.26, -73.76],
            "{lon_vp:?} {lat_vp:?}"
        );
        assert_eq!(meta.lat_domain, vec![40.5, 40.9], "{lon_vp:?} {lat_vp:?}");
    }

    // Zoomed-in viewport near the edge never expands past the dataset's regional extent.
    let zoomed = run_with_geo_viewport(
        &catalog,
        sql,
        (600.0, 320.0),
        ("-73.9", "-73.7"),
        ("40.8", "40.6"),
    )
    .await;
    let zmeta = geo_raster_meta(&zoomed);
    assert!(
        zmeta.lon_domain[0] >= -74.26 - 1e-9 && zmeta.lon_domain[1] <= -73.76 + 1e-9,
        "regional lon domain expanded past data extent: {:?}",
        zmeta.lon_domain
    );
    assert!(
        zmeta.lat_domain[0] >= 40.5 - 1e-9 && zmeta.lat_domain[1] <= 40.9 + 1e-9,
        "regional lat domain expanded past data extent: {:?}",
        zmeta.lat_domain
    );
}

#[tokio::test]
async fn geo_datashade_selection_field_and_linked_histogram() {
    let catalog = catalog_with("pts", geo_points_batch());

    // 1. Direct geo channels (`longitude`, `latitude`) propagate caller column names (`lon`, `lat`)
    //    into `selection_field` in BOTH raster and scatter modes.
    for threshold in [0, 100] {
        let sql = format!(
            "
DECLARE brush SELECTION;
IMPORT MODULE avenger.raster.mark_geo_datashade;
IMPORT MODULE avenger.tools.select;
FROM pts |> AGGREGATE mark_geo_datashade(
    longitude => lon,
    latitude => lat,
    opacity => CASE WHEN brush THEN value(1.0) ELSE value(0.2) END,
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
        let eval = ChartEvaluator::new(chart, cascade(), engine(), Registry::default()).unwrap();
        assert_eq!(
            eval.selection_column(0, None, Channel::Longitude)
                .as_deref(),
            Some("lon"),
            "threshold {threshold}"
        );
        assert_eq!(
            eval.selection_column(0, None, Channel::Latitude).as_deref(),
            Some("lat"),
            "threshold {threshold}"
        );
    }

    // 2. Linked `hconcat` with a histogram filtered by `WHERE brush` analyzes cleanly.
    let linked_sql = "
DECLARE brush SELECTION;
IMPORT MODULE avenger.raster.mark_geo_datashade;
IMPORT MODULE avenger.tools.*;
FROM (
  FROM pts
  |> AGGREGATE mark_geo_datashade(
       longitude => lon,
       latitude => lat,
       opacity => CASE WHEN brush THEN value(1.0) ELSE value(0.25) END,
       scatter_threshold => 0,
       tools => [select(&brush, type => interval()), navigate()]
     ) AS map
) CROSS JOIN (
  FROM pts
  |> WHERE brush
  |> AGGREGATE mark_bar(x => grp, y => COUNT(*)) AS hist
)
|> SELECT hconcat(map, hist) AS chart;
";
    let linked = analysis_in(&catalog, linked_sql);
    assert!(linked.diagnostics.is_empty(), "{:?}", linked.diagnostics);
}
