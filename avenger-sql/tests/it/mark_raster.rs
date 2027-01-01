//! End-to-end SQL tests for `mark_raster(...)` evaluated via `avenger-chart-eval`, covering both
//! `rasterize(...)` output and synthetic `Raster2D` / explicit low-level grid arrays.

use crate::common::mounted;

use std::sync::Arc;

use arrow::{
    array::{ArrayRef, Float64Array, Int64Array, ListArray, RecordBatch, StringArray, StructArray},
    buffer::OffsetBuffer,
    datatypes::{DataType, Field, Fields, Schema},
};
use avenger_chart::{charts_from_arrow, Decode};
use avenger_chart_eval::{ChartEvaluator, Registry};
use avenger_format_datetime_googlesql::GoogleSqlDateTimeFormatProvider;
use avenger_format_number_googlesql::GoogleSqlNumberFormatProvider;
use avenger_scenegraph::{
    marks::{
        image::{SceneImageMark, SceneImageSource},
        mark::SceneMark,
    },
    scene_graph::SceneGraph,
};
use avenger_style::{Cascade, Env, HostInputs, ParseOptions, Sheet, SourceId, StyleTable};
use avenger_typst_label::LabelEngine;
use datafusion::{datasource::MemTable, prelude::SessionContext};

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

fn raster_scale(scale_type: &str, rows: usize) -> ArrayRef {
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

fn raster_2d(w: i64, h: i64, x_dom: &[&[f64]], y_dom: &[&[f64]], vals: &[&[f64]]) -> ArrayRef {
    let rows = vals.len();
    let x_domain = list_f64(x_dom);
    let y_domain = list_f64(y_dom);
    let values = list_f64(vals);
    let xs = raster_scale("linear", rows);
    let ys = raster_scale("linear", rows);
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
            Arc::new(Int64Array::from(vec![w; rows])),
            Arc::new(Int64Array::from(vec![h; rows])),
            x_domain,
            xs,
            y_domain,
            ys,
            values,
        ],
        None,
    ))
}

fn session_with(batch: RecordBatch) -> SessionContext {
    let ctx = SessionContext::new();
    avenger_sql::register(&ctx).unwrap();
    let table = MemTable::try_new(batch.schema(), vec![vec![batch]]).unwrap();
    ctx.register_table("t", Arc::new(table)).unwrap();
    ctx
}

async fn eval_sql(batch: RecordBatch, sql: &str) -> avenger_chart_eval::EvaluatedChart {
    let ctx = session_with(batch);
    let batches = mounted::sql(&ctx, sql)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let col = batches[0].column_by_name("chart").expect("chart column");
    let charts = charts_from_arrow(col, Decode::Auto).unwrap();
    assert_eq!(charts.len(), 1);
    let chart = charts[0].as_ref().expect("a chart").clone();
    ChartEvaluator::new(chart, cascade(), engine(), Registry::new())
        .unwrap()
        .evaluate(&HostInputs::sized(400.0, 300.0))
        .unwrap()
}

fn find_images(scene: &SceneGraph) -> Vec<&SceneImageMark> {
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

#[tokio::test]
async fn sql_mark_raster_all_idioms() {
    let n = raster_2d(
        2,
        1,
        &[&[0.0, 2.0], &[0.0, 2.0]],
        &[&[0.0, 1.0], &[0.0, 1.0]],
        &[&[0.0, 4.0], &[2.0, 0.0]],
    );
    let mean_temp = raster_2d(
        2,
        1,
        &[&[0.0, 2.0], &[0.0, 2.0]],
        &[&[0.0, 1.0], &[0.0, 1.0]],
        &[&[10.0, 30.0], &[20.0, 40.0]],
    );
    let cat: ArrayRef = Arc::new(StringArray::from(vec!["a", "b"]));
    let batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("n", n.data_type().clone(), true),
            Field::new("mean_temp", mean_temp.data_type().clone(), true),
            Field::new("category", DataType::Utf8, true),
        ])),
        vec![n, mean_temp, cat],
    )
    .unwrap();

    // 1. Minimal continuous `mark_raster(n)`
    let eval = eval_sql(
        batch.clone(),
        "FROM t |> LIMIT 1 |> AGGREGATE mark_raster(n) AS chart",
    )
    .await;
    let imgs = find_images(&eval.scene);
    assert_eq!(imgs.len(), 1);
    let SceneImageSource::Inline(rgba) = imgs[0].image.as_vec(1, None)[0].clone() else {
        panic!("expected inline image");
    };
    assert_eq!((rgba.width, rgba.height), (2, 1));

    // 2. Continuous with log scale + scheme viridis + zero_transparent
    let eval = eval_sql(
        batch.clone(),
        "FROM t |> LIMIT 1 |> AGGREGATE mark_raster(fill => fill(n, scale => scale(type => log(), \
         range => 'viridis')), zero_transparent => TRUE) AS chart",
    )
    .await;
    assert_eq!(find_images(&eval.scene).len(), 1);

    // 3. Categorical Datashader via `fill => category` and `color => category`
    for ch in ["fill", "color"] {
        let eval = eval_sql(
            batch.clone(),
            &format!("FROM t |> AGGREGATE mark_raster(n, {ch} => category) AS chart"),
        )
        .await;
        let imgs = find_images(&eval.scene);
        assert_eq!(imgs.len(), 1);
        assert_eq!(imgs[0].len, 1);
    }

    // 4. Value-by-alpha across two aligned Raster2D columns
    let eval = eval_sql(
        batch.clone(),
        "FROM t |> LIMIT 1 |> AGGREGATE mark_raster(fill => mean_temp, weight => n) AS chart",
    )
    .await;
    assert_eq!(find_images(&eval.scene).len(), 1);

    // 5. Custom axis title using `n.x_domain`
    let eval = eval_sql(
        batch,
        "FROM t |> LIMIT 1 |> AGGREGATE mark_raster(n, x => x(n.x_domain, axis => \
         title('Longitude'))) AS chart",
    )
    .await;
    assert_eq!(find_images(&eval.scene).len(), 1);
}

#[tokio::test]
async fn sql_mark_raster_explicit_low_level_channels() {
    let vals = list_f64(&[&[1.0, 2.0, 3.0, 4.0]]);
    let batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("x0", DataType::Float64, true),
            Field::new("x1", DataType::Float64, true),
            Field::new("y0", DataType::Float64, true),
            Field::new("y1", DataType::Float64, true),
            Field::new("w", DataType::Int64, true),
            Field::new("h", DataType::Int64, true),
            Field::new("vals", vals.data_type().clone(), true),
        ])),
        vec![
            Arc::new(Float64Array::from(vec![0.0])),
            Arc::new(Float64Array::from(vec![10.0])),
            Arc::new(Float64Array::from(vec![0.0])),
            Arc::new(Float64Array::from(vec![5.0])),
            Arc::new(Int64Array::from(vec![2])),
            Arc::new(Int64Array::from(vec![2])),
            vals,
        ],
    )
    .unwrap();
    let eval = eval_sql(
        batch,
        "FROM t |> AGGREGATE mark_raster(x => x0, x2 => x1, y => y0, y2 => y1, width => w, \
         height => h, fill => vals) AS chart",
    )
    .await;
    let imgs = find_images(&eval.scene);
    assert_eq!(imgs.len(), 1);
    let SceneImageSource::Inline(rgba) = imgs[0].image.as_vec(1, None)[0].clone() else {
        panic!("expected inline image");
    };
    assert_eq!((rgba.width, rgba.height), (2, 2));
}

#[tokio::test]
async fn sql_rasterize_into_mark_raster() {
    let batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("x", DataType::Float64, true),
            Field::new("y", DataType::Float64, true),
        ])),
        vec![
            Arc::new(Float64Array::from(vec![0.2, 0.8, 1.5, 1.8])),
            Arc::new(Float64Array::from(vec![0.2, 1.8, 0.5, 1.2])),
        ],
    )
    .unwrap();
    let eval = eval_sql(
        batch,
        "FROM t \
         |> AGGREGATE rasterize(COUNT(*), x => x, width => 2, y => y, height => 2) AS r \
         |> AGGREGATE mark_raster(r) AS chart",
    )
    .await;
    let imgs = find_images(&eval.scene);
    assert_eq!(imgs.len(), 1);
    let SceneImageSource::Inline(rgba) = imgs[0].image.as_vec(1, None)[0].clone() else {
        panic!("expected inline image");
    };
    assert_eq!((rgba.width, rgba.height), (2, 2));
}

#[tokio::test]
async fn geo_rasterize_to_mark_geo_raster_continuous_and_categorical() {
    let batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("grp", DataType::Utf8, false),
            Field::new("lon", DataType::Float64, false),
            Field::new("lat", DataType::Float64, false),
        ])),
        vec![
            Arc::new(StringArray::from(vec!["a", "a", "b", "b"])),
            Arc::new(Float64Array::from(vec![-120.0, -40.0, 40.0, 120.0])),
            Arc::new(Float64Array::from(vec![-30.0, 20.0, -10.0, 40.0])),
        ],
    )
    .unwrap();

    // 1. Continuous mode with symlog fill scale on Web Mercator.
    let eval = eval_sql(
        batch.clone(),
        "FROM t \
         |> AGGREGATE geo_rasterize(COUNT(*), longitude => lon, latitude => lat, width => 4, height => 2) AS r \
         |> AGGREGATE mark_geo_raster(r, fill => fill(r, scale => scale(type => 'symlog')), coord => geo(projection => 'mercator')) AS chart",
    )
    .await;
    let imgs = find_images(&eval.scene);
    assert_eq!(imgs.len(), 1);
    let SceneImageSource::Inline(rgba) = imgs[0].image.as_vec(1, None)[0].clone() else {
        panic!("expected inline image");
    };
    assert_eq!((rgba.width, rgba.height), (4, 2));

    // 2. Categorical mode (GROUP BY grp, color => grp, weight => r) blended into a single 4x2 image.
    let eval_cat = eval_sql(
        batch,
        "FROM t \
         |> AGGREGATE geo_rasterize(COUNT(*), longitude => lon, latitude => lat, width => 4, height => 2, longitude_domain => [-180.0, 180.0], latitude_domain => [-60.0, 60.0]) AS r GROUP BY grp \
         |> AGGREGATE mark_geo_raster(r, color => grp, weight => r, coord => geo(projection => 'mercator')) AS chart",
    )
    .await;
    let imgs = find_images(&eval_cat.scene);
    assert_eq!(imgs.len(), 1);
    let SceneImageSource::Inline(rgba) = imgs[0].image.as_vec(1, None)[0].clone() else {
        panic!("expected inline image");
    };
    assert_eq!((rgba.width, rgba.height), (4, 2));
}

#[tokio::test]
async fn direct_channel_selection_field_propagation_and_non_channel_safety() {
    let batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("orig_lon", DataType::Float64, false),
            Field::new("orig_lat", DataType::Float64, false),
        ])),
        vec![
            Arc::new(Float64Array::from(vec![-100.0, 20.0])),
            Arc::new(Float64Array::from(vec![10.0, 40.0])),
        ],
    )
    .unwrap();
    let sql = "DECLARE sel SELECTION;
IMPORT MODULE avenger.tools.*;
CREATE COMPONENT geo_pts(
    INOUT s SELECTION,
    my_lon FLOAT64,
    my_lat FLOAT64,
    is_filled BOOL DEFAULT FALSE NOT AGGREGATE
)
BEGIN
    FROM GROUP ROWS
    |> AGGREGATE mark_geo_symbol(
         longitude => my_lon,
         latitude => my_lat,
         filled => is_filled,
         coord => geo(projection => 'mercator'),
         tools => [select(&s, type => interval(channels => ['longitude', 'latitude']))],
         id => 'pts'
       ) AS chart;
END;
FROM t
|> AGGREGATE geo_pts(&sel, orig_lon, orig_lat, is_filled => FALSE) AS chart";

    let ctx = session_with(batch);
    let batches = mounted::sql(&ctx, sql)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let col = batches[0].column_by_name("chart").expect("chart column");
    let charts = charts_from_arrow(col, Decode::Auto).unwrap();
    let chart = charts[0].as_ref().expect("a chart").clone();
    let resolved = chart.resolve();
    let layer = resolved
        .tree
        .layers
        .iter()
        .find(|l| l.identity.name().ends_with("pts"))
        .expect("pts layer");
    let lon = layer
        .mark
        .encoding(avenger_chart::proto::Channel::Longitude)
        .expect("longitude encoding");
    let lat = layer
        .mark
        .encoding(avenger_chart::proto::Channel::Latitude)
        .expect("latitude encoding");
    assert_eq!(lon.selection_field, "orig_lon");
    assert_eq!(lat.selection_field, "orig_lat");
}
