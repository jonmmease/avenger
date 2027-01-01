//! End-to-end tests for `mark_geo_datashade(...)` in `avenger.geo_raster`.

use super::mark_datashade::{
    cascade, catalog_with, engine, eval_chart, find_images, find_symbols, first_chart,
    run_with_viewport_for,
};
use crate::pass;

use std::sync::Arc;

use arrow::array::{Array, AsArray, Float64Array, RecordBatch, StringArray};
use arrow::datatypes::{DataType, Field, Float64Type, Int64Type, Schema};
use avenger_chart::proto::{scale::Type as ScaleType, Channel};
use avenger_chart_eval::{ChartEvaluator, Registry};
use avenger_scenegraph::marks::{image::SceneImageSource, symbol::SceneSymbolMark};
use avenger_style::{HostInputs, ParseOptions, Sheet, SourceId};
use pass::{analysis_in, run_in, session};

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
    run_with_viewport_for(
        catalog,
        sql,
        "mark_geo_datashade_1.raster",
        plot_size,
        1.0,
        lon_domain,
        lat_domain,
    )
    .await
}

#[tokio::test]
async fn minimal_mark_geo_datashade_defaults_and_pole_filtering() {
    let catalog = catalog_with("pts", geo_points_batch());
    let sql = "
IMPORT MODULE avenger.geo_raster.mark_geo_datashade;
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
    for (proj, expected_crs) in [("equirectangular", Some("OGC:CRS84")), ("identity", None)] {
        let extra_opts = if proj == "identity" {
            ""
        } else {
            "graticule => TRUE, sphere => TRUE,"
        };
        let sql = format!(
            "
IMPORT MODULE avenger.geo_raster.mark_geo_datashade;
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
IMPORT MODULE avenger.geo_raster.mark_geo_datashade;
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

    // Omitted `attribution` stays `None` so layering with an attributed sibling succeeds (Bug #1).
    let layered_sql = "
IMPORT MODULE avenger.geo_raster.mark_geo_datashade;
FROM (
  FROM pts |> AGGREGATE mark_geo_datashade(lon, lat, scatter_threshold => 0) AS ds
) CROSS JOIN (
  FROM pts |> AGGREGATE mark_geo_symbol(
    longitude => lon,
    latitude => lat,
    coord => geo(projection => 'mercator'),
    attribution => attribution(credits => ['Natural Earth'])
  ) AS pts_layer
)
|> SELECT layer(ds, pts_layer) AS chart;
";
    let layered = analysis_in(&catalog, layered_sql);
    assert!(layered.diagnostics.is_empty(), "{:?}", layered.diagnostics);
    let layered_chart = first_chart(&layered.run(&session()).await.unwrap()[0], "chart");
    let resolved = layered_chart.resolve();
    assert_eq!(
        resolved.tree.plots[0]
            .plot
            .attribution
            .as_ref()
            .map(|a| a.credits.clone()),
        Some(vec!["Natural Earth".to_string()])
    );
    assert_eq!(find_images(&eval_chart(layered_chart).scene).len(), 1);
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
IMPORT MODULE avenger.geo_raster.mark_geo_datashade;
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
        "IMPORT MODULE avenger.geo_raster.mark_geo_datashade;
         FROM pts |> AGGREGATE mark_geo_datashade(longitude => lon, latitude => lat, fill => COUNT(*), color => grp) AS chart;",
    );
    assert!(!analysis.diagnostics.is_empty());
}

#[tokio::test]
async fn viewport_snapping_antimeridian_and_full_sphere_clamp() {
    let catalog = catalog_with("pts", geo_points_batch());
    let sql = "
IMPORT MODULE avenger.geo_raster.mark_geo_datashade;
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
IMPORT MODULE avenger.geo_raster.mark_geo_datashade;
IMPORT MODULE avenger.geo_raster.DatashadeScatter;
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

    // Point sitting right on the snapped left longitude boundary is preserved (Bug #2).
    let edge_batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("lon", DataType::Float64, true),
            Field::new("lat", DataType::Float64, true),
        ])),
        vec![
            Arc::new(Float64Array::from(vec![140.0, 150.0, 175.0, -170.0])),
            Arc::new(Float64Array::from(vec![10.0, 10.0, -10.0, 15.0])),
        ],
    )
    .unwrap();
    let edge_catalog = catalog_with("pts", edge_batch);
    let edge_sql = "
IMPORT MODULE avenger.geo_raster.mark_geo_datashade;
FROM pts |> AGGREGATE mark_geo_datashade(lon, lat, scatter_threshold => 10) AS chart
";
    let edge_chart = run_with_geo_viewport(
        &edge_catalog,
        edge_sql,
        (600.0, 400.0),
        ("140.0", "220.0"),
        ("40.0", "-20.0"),
    )
    .await;
    let edge_eval = eval_chart(edge_chart);
    assert!(
        find_symbols(&edge_eval.scene).iter().any(|s| s.len == 4),
        "expected all 4 points including exact left-edge lon=140.0"
    );

    // Component stylesheet default applies when scatter overrides are omitted.
    let default_sql = "
IMPORT MODULE avenger.geo_raster.mark_geo_datashade;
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
IMPORT MODULE avenger.geo_raster.mark_geo_datashade;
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
IMPORT MODULE avenger.geo_raster.mark_geo_datashade;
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
IMPORT MODULE avenger.geo_raster.mark_geo_datashade;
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
IMPORT MODULE avenger.geo_raster.mark_geo_datashade;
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
IMPORT MODULE avenger.geo_raster.mark_geo_datashade;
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

#[tokio::test]
async fn geo_datashade_navigate_selection_composes_across_modes_identity_and_layer() {
    use avenger_chart::proto::tool;

    let catalog = catalog_with("pts", geo_points_batch());
    let mut plot_ids = Vec::new();
    for threshold in [0, 100] {
        let sql = format!(
            "
DECLARE vp SELECTION;
IMPORT MODULE avenger.geo_raster.mark_geo_datashade;
IMPORT MODULE avenger.tools.navigate;
FROM pts |> AGGREGATE mark_geo_datashade(
    longitude => lon,
    latitude => lat,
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
        assert!(!plot.id.is_empty());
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
            eval.selection_column(0, None, Channel::Longitude)
                .as_deref(),
            Some("lon")
        );
        assert_eq!(
            eval.selection_column(0, None, Channel::Latitude).as_deref(),
            Some("lat")
        );
    }
    assert_eq!(plot_ids[0], plot_ids[1]);

    // Linked hconcat with WHERE vp histogram + coexisting select(&brush) + identity projection.
    let linked_sql = "
DECLARE vp SELECTION;
DECLARE brush SELECTION;
IMPORT MODULE avenger.geo_raster.mark_geo_datashade;
IMPORT MODULE avenger.tools.*;
FROM (
  FROM pts
  |> AGGREGATE mark_geo_datashade(
       longitude => lon,
       latitude => lat,
       scatter_threshold => 0,
       tools => [navigate(selection => &vp), select(&brush, type => interval())]
     ) AS map
) CROSS JOIN (
  FROM pts
  |> WHERE vp
  |> AGGREGATE mark_bar(x => grp, y => COUNT(*)) AS hist
)
|> SELECT hconcat(map, hist) AS chart;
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

    let identity_sql = "
DECLARE vp SELECTION;
IMPORT MODULE avenger.geo_raster.mark_geo_datashade;
IMPORT MODULE avenger.tools.navigate;
FROM pts |> AGGREGATE mark_geo_datashade(
    longitude => lon,
    latitude => lat,
    projection => 'identity',
    scatter_threshold => 0,
    tools => [navigate(selection => &vp)]
) AS chart;
";
    let id_analysis = analysis_in(&catalog, identity_sql);
    assert!(
        id_analysis.diagnostics.is_empty(),
        "{:?}",
        id_analysis.diagnostics
    );
    let _ = first_chart(&id_analysis.run(&session()).await.unwrap()[0], "chart");

    // Outer layer() override attaches navigate(selection => &vp) cleanly.
    let outer_sql = "
DECLARE vp SELECTION;
IMPORT MODULE avenger.geo_raster.mark_geo_datashade;
IMPORT MODULE avenger.tools.navigate;
FROM pts |> AGGREGATE layer(
    mark_geo_datashade(longitude => lon, latitude => lat, scatter_threshold => 0),
    tools => [navigate(selection => &vp)]
) AS chart;
";
    let outer = analysis_in(&catalog, outer_sql);
    assert!(outer.diagnostics.is_empty(), "{:?}", outer.diagnostics);
    let chart = first_chart(&outer.run(&session()).await.unwrap()[0], "chart");
    assert!(chart.resolve().tree.plots[0]
        .plot
        .tools
        .iter()
        .any(|t| matches!(
            &t.kind,
            Some(tool::Kind::Navigate(n)) if n.selection == "vp"
        )));
}
