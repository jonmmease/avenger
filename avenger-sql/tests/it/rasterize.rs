//! End-to-end tests for the `rasterize(...)` aggregate transform and `avenger.raster` standard
//! type aliases.

use crate::pass;

use std::sync::Arc;

use arrow::array::{
    Array, AsArray, Date32Array, Float64Array, ListArray, RecordBatch, StringArray,
    TimestampMicrosecondArray,
};
use arrow::buffer::OffsetBuffer;
use arrow::datatypes::{
    DataType, Field, Float64Type, Int64Type, Schema, TimeUnit, TimestampMicrosecondType,
};
use avenger_sql::analysis::Overrides;
use avenger_sql::catalog::MemoryCatalog;
use datafusion::common::ScalarValue;
use datafusion::datasource::MemTable;
use pass::{analysis_in, errors, run, run_in, session};

fn catalog_with(name: &str, batch: RecordBatch) -> MemoryCatalog {
    let table = Arc::new(MemTable::try_new(batch.schema(), vec![vec![batch]]).unwrap());
    pass::catalog().with_table(&[name], table)
}

fn f64_list_scalar(values: Vec<f64>) -> ScalarValue {
    let field = Arc::new(Field::new_list_field(DataType::Float64, true));
    let offsets = OffsetBuffer::from_lengths([values.len()]);
    let list = ListArray::new(field, offsets, Arc::new(Float64Array::from(values)), None);
    ScalarValue::List(Arc::new(list))
}

fn col_i64_list(batch: &RecordBatch, col: usize, row: usize) -> Option<Vec<Option<i64>>> {
    let lists = batch.column(col).as_list::<i32>();
    if lists.is_null(row) {
        return None;
    }
    let values = lists.value(row);
    Some(values.as_primitive::<Int64Type>().iter().collect())
}

fn col_f64_list(batch: &RecordBatch, col: usize, row: usize) -> Option<Vec<Option<f64>>> {
    let lists = batch.column(col).as_list::<i32>();
    if lists.is_null(row) {
        return None;
    }
    let values = lists.value(row);
    Some(values.as_primitive::<Float64Type>().iter().collect())
}

/// 2D single-aggregate Datashader count matches `Raster2D<INT64>` from `avenger.raster`, with row
/// 0 at the top of `y_domain`, out-of-domain / `NULL` / `NaN` rows excluded, and upper-edge rows
/// landing in the last cell.
#[tokio::test]
async fn two_d_datashader_count_matches_raster2d_type() {
    let batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("x", DataType::Float64, true),
            Field::new("y", DataType::Float64, true),
        ])),
        vec![
            Arc::new(Float64Array::from(vec![
                Some(0.5),
                Some(0.0),
                Some(4.0),
                Some(3.5),
                Some(3.5),
                Some(1.5),
                Some(-0.1),
                Some(4.1),
                Some(f64::NAN),
                None,
                Some(1.5),
            ])),
            Arc::new(Float64Array::from(vec![
                Some(0.5),
                Some(3.0),
                Some(0.0),
                Some(2.5),
                Some(2.5),
                Some(1.5),
                Some(1.0),
                Some(1.0),
                Some(1.0),
                Some(1.0),
                None,
            ])),
        ],
    )
    .unwrap();
    let catalog = catalog_with("pts", batch);

    let sql = "IMPORT MODULE avenger.raster.*;
CREATE FUNCTION accept_2d(r Raster2D<INT64>) RETURNS Raster2D<INT64> AS (r);
FROM pts
|> AGGREGATE rasterize(
    COUNT(*),
    x => x,
    width => 4,
    x_domain => [0.0, 4.0],
    y => y,
    height => 3,
    y_domain => [0.0, 3.0]
   ) AS r
|> SELECT
    accept_2d(r).width AS w,
    accept_2d(r).height AS h,
    accept_2d(r).x_domain AS x_dom,
    accept_2d(r).y_domain AS y_dom,
    accept_2d(r).x_scale.type AS xs,
    accept_2d(r).y_scale.type AS ys,
    accept_2d(r).values AS vals";

    let batches = run_in(&session(), &catalog, sql).await.unwrap();
    let b = &batches[0];
    assert_eq!(b.column(0).as_primitive::<Int64Type>().value(0), 4);
    assert_eq!(b.column(1).as_primitive::<Int64Type>().value(0), 3);
    assert_eq!(col_f64_list(b, 2, 0), Some(vec![Some(0.0), Some(4.0)]));
    assert_eq!(col_f64_list(b, 3, 0), Some(vec![Some(0.0), Some(3.0)]));
    assert_eq!(
        ScalarValue::try_from_array(b.column(4), 0)
            .unwrap()
            .try_as_str()
            .flatten(),
        Some("linear")
    );
    assert_eq!(
        ScalarValue::try_from_array(b.column(5), 0)
            .unwrap()
            .try_as_str()
            .flatten(),
        Some("linear")
    );
    // Row 0 is top (y in [2, 3]): (0.0, 3.0)->(0,0), (3.5, 2.5)x2->(3,0)
    // Row 1 (y in [1, 2)): (1.5, 1.5)->(1,1)
    // Row 2 (y in [0, 1)): (0.5, 0.5)->(0,2), (4.0, 0.0)->(3,2)
    assert_eq!(
        col_i64_list(b, 6, 0),
        Some(
            vec![
                1, 0, 0, 2, // row 0 (top)
                0, 1, 0, 0, // row 1
                1, 0, 0, 1, // row 2 (bottom)
            ]
            .into_iter()
            .map(Some)
            .collect()
        )
    );
}

/// 1D single-aggregate matches `Raster1D<INT64>`, and `TIMESTAMP` / `DATE` / `DATETIME` axes
/// auto-default to the `'time'` scale (both explicit and auto-fitted domains).
#[tokio::test]
async fn one_d_numeric_and_temporal_auto_time_scale() {
    let sql = "IMPORT MODULE avenger.raster.*;
CREATE FUNCTION check_1d(r Raster1D<INT64>) RETURNS INT64 AS (r.width);
FROM UNNEST([0.2, 0.8, 2.5, 4.0]) AS x
|> AGGREGATE rasterize(COUNT(*), x => x, width => 4, x_domain => [0.0, 4.0]) AS r
|> SELECT check_1d(r) AS w, r.x_scale.type AS st, r.values AS vals";
    let batches = run(sql).await.unwrap();
    let b = &batches[0];
    assert_eq!(b.column(0).as_primitive::<Int64Type>().value(0), 4);
    assert_eq!(
        ScalarValue::try_from_array(b.column(1), 0)
            .unwrap()
            .try_as_str()
            .flatten(),
        Some("linear")
    );
    assert_eq!(
        col_i64_list(b, 2, 0),
        Some(vec![Some(2), Some(0), Some(1), Some(1)])
    );

    // TIMESTAMP axis auto-defaults to 'time' and matches Raster1D<INT64, TIMESTAMP>.
    let ts_batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![Field::new(
            "t",
            DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into())),
            true,
        )])),
        vec![Arc::new(
            TimestampMicrosecondArray::from(vec![
                Some(0_i64),
                Some(500_000),
                Some(2_500_000),
                Some(4_000_000),
            ])
            .with_timezone("UTC"),
        )],
    )
    .unwrap();
    let ts_catalog = catalog_with("ts_pts", ts_batch);
    let ts_sql = "IMPORT MODULE avenger.raster.*;
CREATE FUNCTION accept_ts(r Raster1D<INT64, TIMESTAMP>) RETURNS Raster1D<INT64, TIMESTAMP> AS (r);
FROM ts_pts
|> AGGREGATE rasterize(COUNT(*), x => t, width => 4) AS r
|> SELECT accept_ts(r).x_scale.type AS st, accept_ts(r).x_domain AS dom, accept_ts(r).values AS vals";
    let ts_batches = run_in(&session(), &ts_catalog, ts_sql).await.unwrap();
    let tb = &ts_batches[0];
    assert_eq!(
        ScalarValue::try_from_array(tb.column(0), 0)
            .unwrap()
            .try_as_str()
            .flatten(),
        Some("time")
    );
    let dom = tb
        .column(1)
        .as_list::<i32>()
        .value(0)
        .as_primitive::<TimestampMicrosecondType>()
        .values()
        .to_vec();
    assert_eq!(dom, vec![0, 4_000_000]);
    assert_eq!(
        col_i64_list(tb, 2, 0),
        Some(vec![Some(2), Some(0), Some(1), Some(1)])
    );

    // DATE axis also auto-defaults to 'time' and matches Raster1D<INT64, DATE>.
    let date_batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![Field::new("d", DataType::Date32, true)])),
        vec![Arc::new(Date32Array::from(vec![Some(0), Some(1), Some(4)]))],
    )
    .unwrap();
    let date_catalog = catalog_with("date_pts", date_batch);
    let date_sql = "IMPORT MODULE avenger.raster.*;
CREATE FUNCTION accept_date(r Raster1D<INT64, DATE>) RETURNS STRING AS (r.x_scale.type);
FROM date_pts
|> AGGREGATE rasterize(COUNT(*), x => d, width => 2) AS r
|> SELECT accept_date(r) AS st, r.values AS vals";
    let date_batches = run_in(&session(), &date_catalog, date_sql).await.unwrap();
    assert_eq!(
        ScalarValue::try_from_array(date_batches[0].column(0), 0)
            .unwrap()
            .try_as_str()
            .flatten(),
        Some("time")
    );
    assert_eq!(
        col_i64_list(&date_batches[0], 1, 0),
        Some(vec![Some(2), Some(1)])
    );
}

/// Full 1D M4 end-to-end query using eight single-array `rasterize(...)` calls in one
/// `|> AGGREGATE` with `MIN`/`MAX`/`MIN_BY`/`MAX_BY`, `ANY_VALUE(... HAVING MIN/MAX ...)`,
/// `UNNEST ... WITH OFFSET`, `ARRAY_SORT`, and `ARRAY_DISTINCT`, matching `Raster1D`.
#[tokio::test]
async fn full_1d_m4_end_to_end_query() {
    // 3 pixels over t in [0.0, 3.0]:
    // px 0 [0, 1): (0.1, 5.0), (0.3, 1.0), (0.6, 9.0), (0.9, 4.0) -> 4 distinct points: first, min, max, last
    // px 1 [1, 2): empty (no rows -> skipped after UNNEST)
    // px 2 [2, 3]: (2.2, 7.0), (2.8, 3.0) -> 2 points (first==max, last==min -> deduped to 2!)
    let batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("t", DataType::Float64, true),
            Field::new("y", DataType::Float64, true),
        ])),
        vec![
            Arc::new(Float64Array::from(vec![
                Some(0.6),
                Some(0.1),
                Some(0.9),
                Some(0.3),
                Some(2.8),
                Some(2.2),
            ])),
            Arc::new(Float64Array::from(vec![
                Some(9.0),
                Some(5.0),
                Some(4.0),
                Some(1.0),
                Some(3.0),
                Some(7.0),
            ])),
        ],
    )
    .unwrap();
    let catalog = catalog_with("series", batch);

    let sql = "IMPORT MODULE avenger.raster.*;
CREATE FUNCTION check_m4(r Raster1D<FLOAT64>) RETURNS ARRAY<FLOAT64> AS (r.values);
FROM series
|> AGGREGATE
    rasterize(MIN(t), x => t, width => 3, x_domain => [0.0, 3.0]) AS t_first,
    rasterize(MIN_BY(y, t), x => t, width => 3, x_domain => [0.0, 3.0]) AS y_first,
    rasterize(ANY_VALUE(t HAVING MIN y), x => t, width => 3, x_domain => [0.0, 3.0]) AS t_min,
    rasterize(MIN(y), x => t, width => 3, x_domain => [0.0, 3.0]) AS y_min,
    rasterize(ANY_VALUE(t HAVING MAX y), x => t, width => 3, x_domain => [0.0, 3.0]) AS t_max,
    rasterize(MAX(y), x => t, width => 3, x_domain => [0.0, 3.0]) AS y_max,
    rasterize(MAX(t), x => t, width => 3, x_domain => [0.0, 3.0]) AS t_last,
    rasterize(MAX_BY(y, t), x => t, width => 3, x_domain => [0.0, 3.0]) AS y_last
|> SELECT
    check_m4(t_first) AS t_first,
    check_m4(y_first) AS y_first,
    check_m4(t_min)   AS t_min,
    check_m4(y_min)   AS y_min,
    check_m4(t_max)   AS t_max,
    check_m4(y_max)   AS y_max,
    check_m4(t_last)  AS t_last,
    check_m4(y_last)  AS y_last
|> JOIN UNNEST(t_first) AS tf WITH OFFSET AS px
|> WHERE tf IS NOT NULL
|> SELECT
    px,
    ARRAY_DISTINCT(
      ARRAY_SORT(
        [
          STRUCT(t_first[OFFSET(px)] AS t, y_first[OFFSET(px)] AS y),
          STRUCT(t_min[OFFSET(px)]   AS t, y_min[OFFSET(px)]   AS y),
          STRUCT(t_max[OFFSET(px)]   AS t, y_max[OFFSET(px)]   AS y),
          STRUCT(t_last[OFFSET(px)]  AS t, y_last[OFFSET(px)]  AS y)
        ] AS p
        ORDER BY p.t
      )
    ) AS pts
|> CROSS JOIN UNNEST(pts) AS pt
|> SELECT px, pt.t AS t, pt.y AS y
|> ORDER BY px, t, y";

    let batches = run_in(&session(), &catalog, sql).await.unwrap();
    let mut rows = Vec::new();
    for batch in &batches {
        let pxs = batch.column(0).as_primitive::<Int64Type>();
        let ts = batch.column(1).as_primitive::<Float64Type>();
        let ys = batch.column(2).as_primitive::<Float64Type>();
        for i in 0..batch.num_rows() {
            rows.push((pxs.value(i), ts.value(i), ys.value(i)));
        }
    }
    assert_eq!(
        rows,
        vec![
            (0, 0.1, 5.0),
            (0, 0.3, 1.0),
            (0, 0.6, 9.0),
            (0, 0.9, 4.0),
            (2, 2.2, 7.0),
            (2, 2.8, 3.0),
        ]
    );
}

/// Composes `rasterize(...)` with `GROUP BY` and scalar aggregates (`COUNT(*)`, `MIN(x)`) in a
/// single `|> AGGREGATE` scan.
#[tokio::test]
async fn composition_with_group_by_and_scalar_aggregates() {
    let batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("facet", DataType::Utf8, true),
            Field::new("x", DataType::Float64, true),
        ])),
        vec![
            Arc::new(StringArray::from(vec!["a", "a", "a", "b", "b"])),
            Arc::new(Float64Array::from(vec![0.5, 0.8, 2.5, 1.2, 3.5])),
        ],
    )
    .unwrap();
    let catalog = catalog_with("faceted", batch);

    let sql = "FROM faceted
|> AGGREGATE
    rasterize(COUNT(*), x => x, width => 4, x_domain => [0.0, 4.0]) AS r,
    COUNT(*) AS total,
    MIN(x) AS x0
   GROUP BY facet
|> SELECT facet, r.values AS vals, total, x0
|> ORDER BY facet";

    let batches = run_in(&session(), &catalog, sql).await.unwrap();
    let b = &batches[0];
    assert_eq!(b.num_rows(), 2);
    assert_eq!(
        ScalarValue::try_from_array(b.column(0), 0)
            .unwrap()
            .try_as_str()
            .flatten(),
        Some("a")
    );
    assert_eq!(
        col_i64_list(b, 1, 0),
        Some(vec![Some(2), Some(0), Some(1), Some(0)])
    );
    assert_eq!(b.column(2).as_primitive::<Int64Type>().value(0), 3);
    assert_eq!(b.column(3).as_primitive::<Float64Type>().value(0), 0.5);

    assert_eq!(
        ScalarValue::try_from_array(b.column(0), 1)
            .unwrap()
            .try_as_str()
            .flatten(),
        Some("b")
    );
    assert_eq!(
        col_i64_list(b, 1, 1),
        Some(vec![Some(0), Some(1), Some(0), Some(1)])
    );
    assert_eq!(b.column(2).as_primitive::<Int64Type>().value(1), 2);
    assert_eq!(b.column(3).as_primitive::<Float64Type>().value(1), 1.2);
}

/// Reactive `DECLARE` / `SET` variables rebind placeholders on a single planned `Analysis` for
/// resize + pan/zoom without re-analyzing.
#[tokio::test]
async fn reactive_declare_and_set_rebind_resize_and_pan_zoom() {
    let batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("x", DataType::Float64, true),
            Field::new("y", DataType::Float64, true),
        ])),
        vec![
            Arc::new(Float64Array::from(vec![0.5, 0.0, 4.0, 3.5, 3.5, 1.5, 2.5])),
            Arc::new(Float64Array::from(vec![0.5, 3.0, 0.0, 2.5, 2.5, 1.5, 0.5])),
        ],
    )
    .unwrap();
    let catalog = catalog_with("pts", batch);

    let sql = "DECLARE base_w INT64 DEFAULT 4;
DECLARE dpr INT64 DEFAULT 1;
DECLARE w INT64 DEFAULT 4;
DECLARE h INT64 DEFAULT 3;
DECLARE x_dom ARRAY<FLOAT64> DEFAULT [0.0, 4.0];
DECLARE y_dom ARRAY<FLOAT64> DEFAULT [0.0, 3.0];
SET w = base_w * dpr;
FROM pts
|> AGGREGATE rasterize(
    COUNT(*),
    x => x,
    width => w,
    x_domain => x_dom,
    y => y,
    height => h,
    y_domain => y_dom
   ) AS r
|> SELECT r.width, r.height, r.x_domain, r.y_domain, r.values";

    let analysis = analysis_in(&catalog, sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let ctx = session();

    // Run 1: default 4 × 3 over [0, 4] × [0, 3].
    let batches1 = analysis
        .dataframe_with(&ctx, &Overrides::new())
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    assert_eq!(
        batches1[0].column(0).as_primitive::<Int64Type>().value(0),
        4
    );
    assert_eq!(
        batches1[0].column(1).as_primitive::<Int64Type>().value(0),
        3
    );
    assert_eq!(
        col_i64_list(&batches1[0], 4, 0),
        Some(
            vec![
                1, 0, 0, 2, // y in [2, 3]
                0, 1, 0, 0, // y in [1, 2)
                1, 0, 1, 1, // y in [0, 1)
            ]
            .into_iter()
            .map(Some)
            .collect()
        )
    );

    // Run 2: same Analysis rebound to 2 × 2 zoomed to [2, 4] × [0, 2] via `base_w` (recomputed
    // through `SET w = base_w * dpr`), `h`, `x_dom`, and `y_dom`.
    let mut overrides = Overrides::new();
    overrides.insert("base_w".to_string(), ScalarValue::Int64(Some(2)));
    overrides.insert("h".to_string(), ScalarValue::Int64(Some(2)));
    overrides.insert("x_dom".to_string(), f64_list_scalar(vec![2.0, 4.0]));
    overrides.insert("y_dom".to_string(), f64_list_scalar(vec![0.0, 2.0]));
    let batches2 = analysis
        .dataframe_with(&ctx, &overrides)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    assert_eq!(
        batches2[0].column(0).as_primitive::<Int64Type>().value(0),
        2
    );
    assert_eq!(
        batches2[0].column(1).as_primitive::<Int64Type>().value(0),
        2
    );
    assert_eq!(
        col_f64_list(&batches2[0], 2, 0),
        Some(vec![Some(2.0), Some(4.0)])
    );
    assert_eq!(
        col_f64_list(&batches2[0], 3, 0),
        Some(vec![Some(0.0), Some(2.0)])
    );
    assert_eq!(
        col_i64_list(&batches2[0], 4, 0),
        Some(vec![Some(0), Some(0), Some(1), Some(1)])
    );

    // Run 3: resize to 0, then NULL.
    overrides.insert("dpr".to_string(), ScalarValue::Int64(Some(0)));
    let batches3 = analysis
        .dataframe_with(&ctx, &overrides)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    assert_eq!(col_i64_list(&batches3[0], 4, 0), Some(vec![]));

    overrides.insert("dpr".to_string(), ScalarValue::Int64(None));
    let batches4 = analysis
        .dataframe_with(&ctx, &overrides)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    assert_eq!(col_i64_list(&batches4[0], 4, 0), None);
}

/// Scale options: `'log'`, `'sqrt'` (normalized to `type = 'pow', exponent = 0.5`),
/// `STRUCT('log' AS type, 2.0 AS base)`, `STRUCT('pow' AS type, 2.0 AS exponent)`,
/// `STRUCT('symlog' AS type, 0.5 AS constant)`, and full `RasterScale` struct with `NULL` unused
/// fields.
#[tokio::test]
async fn scale_options_and_normalization() {
    // 'log' (default base 10): decades [1,10), [10,100), [100,1000), [1000,10000]
    let log_sql = "FROM UNNEST([5.0, 50.0, 500.0, 5000.0, 10000.0, 0.5]) AS x
|> AGGREGATE rasterize(COUNT(*), x => x, width => 4, x_domain => [1.0, 10000.0], x_scale => 'log') AS r
|> SELECT r.x_scale.type, r.x_scale.base, r.x_scale.exponent, r.x_scale.constant, r.values";
    let b = &run(log_sql).await.unwrap()[0];
    assert_eq!(
        ScalarValue::try_from_array(b.column(0), 0)
            .unwrap()
            .try_as_str()
            .flatten(),
        Some("log")
    );
    assert_eq!(b.column(1).as_primitive::<Float64Type>().value(0), 10.0);
    assert!(b.column(2).is_null(0));
    assert!(b.column(3).is_null(0));
    assert_eq!(
        col_i64_list(b, 4, 0),
        Some(vec![Some(1), Some(1), Some(1), Some(2)])
    );

    // 'sqrt' normalizes to type = 'pow', exponent = 0.5.
    // Over [0, 16] with width 4: sqrt(x) in [0, 4] -> bins [0,1), [1,4), [4,9), [9,16].
    let sqrt_sql = "FROM UNNEST([0.5, 2.0, 6.0, 12.0, 16.0]) AS x
|> AGGREGATE rasterize(COUNT(*), x => x, width => 4, x_domain => [0.0, 16.0], x_scale => 'sqrt') AS r
|> SELECT r.x_scale.type, r.x_scale.base, r.x_scale.exponent, r.x_scale.constant, r.values";
    let b = &run(sqrt_sql).await.unwrap()[0];
    assert_eq!(
        ScalarValue::try_from_array(b.column(0), 0)
            .unwrap()
            .try_as_str()
            .flatten(),
        Some("pow")
    );
    assert!(b.column(1).is_null(0));
    assert_eq!(b.column(2).as_primitive::<Float64Type>().value(0), 0.5);
    assert!(b.column(3).is_null(0));
    assert_eq!(
        col_i64_list(b, 4, 0),
        Some(vec![Some(1), Some(1), Some(1), Some(2)])
    );

    // STRUCT('log' AS type, 2.0 AS base) and round-trip full RasterScale with NULL unused fields.
    // Over [1, 16] with width 4: log2 in [0, 4] -> [1,2), [2,4), [4,8), [8,16].
    let log2_sql = "IMPORT MODULE avenger.raster.*;
FROM UNNEST([1.5, 3.0, 6.0, 12.0, 16.0]) AS x
|> AGGREGATE
    rasterize(
      COUNT(*),
      x => x,
      width => 4,
      x_domain => [1.0, 16.0],
      x_scale => STRUCT('log' AS type, 2.0 AS base)
    ) AS r1,
    rasterize(
      COUNT(*),
      x => x,
      width => 4,
      x_domain => [1.0, 16.0],
      x_scale => NEW RasterScale { type: 'log', base: 2.0, exponent: NULL, constant: NULL }
    ) AS r2
|> SELECT r1.x_scale.base, r1.values, r2.x_scale.base, r2.values";
    let b = &run(log2_sql).await.unwrap()[0];
    assert_eq!(b.column(0).as_primitive::<Float64Type>().value(0), 2.0);
    assert_eq!(
        col_i64_list(b, 1, 0),
        Some(vec![Some(1), Some(1), Some(1), Some(2)])
    );
    assert_eq!(b.column(2).as_primitive::<Float64Type>().value(0), 2.0);
    assert_eq!(
        col_i64_list(b, 3, 0),
        Some(vec![Some(1), Some(1), Some(1), Some(2)])
    );

    // STRUCT('symlog' AS type, 0.5 AS constant) over symmetric domain [-10, 10] with width 2.
    let symlog_sql = "FROM UNNEST([-5.0, -0.2, 0.2, 5.0]) AS x
|> AGGREGATE rasterize(
    COUNT(*),
    x => x,
    width => 2,
    x_domain => [-10.0, 10.0],
    x_scale => STRUCT('symlog' AS type, 0.5 AS constant)
   ) AS r
|> SELECT r.x_scale.type, r.x_scale.constant, r.values";
    let b = &run(symlog_sql).await.unwrap()[0];
    assert_eq!(
        ScalarValue::try_from_array(b.column(0), 0)
            .unwrap()
            .try_as_str()
            .flatten(),
        Some("symlog")
    );
    assert_eq!(b.column(1).as_primitive::<Float64Type>().value(0), 0.5);
    assert_eq!(col_i64_list(b, 2, 0), Some(vec![Some(2), Some(2)]));
}

/// Auto-fitted domains when `x_domain` / `y_domain` are omitted.
#[tokio::test]
async fn auto_fitted_domains_1d_and_2d() {
    let sql = "FROM UNNEST([10.0, 15.0, 25.0, 35.0, 50.0]) AS x
|> AGGREGATE rasterize(COUNT(*), x => x, width => 4) AS r
|> SELECT r.x_domain, r.values";
    let b = &run(sql).await.unwrap()[0];
    assert_eq!(col_f64_list(b, 0, 0), Some(vec![Some(10.0), Some(50.0)]));
    assert_eq!(
        col_i64_list(b, 1, 0),
        Some(vec![Some(2), Some(1), Some(1), Some(1)])
    );

    let sql_2d = "FROM UNNEST([
  STRUCT(0.0 AS x, 0.0 AS y, 10.0 AS v),
  STRUCT(2.0 AS x, 2.0 AS y, 20.0 AS v),
  STRUCT(0.2 AS x, 1.8 AS y, 30.0 AS v)
])
|> AGGREGATE
    rasterize(COUNT(*), x => x, width => 2, y => y, height => 2) AS n,
    rasterize(AVG(v), x => x, width => 2, y => y, height => 2) AS mean_v
|> SELECT n.x_domain, n.y_domain, n.values, mean_v.x_domain, mean_v.y_domain, mean_v.values";
    let b = &run(sql_2d).await.unwrap()[0];
    assert_eq!(col_f64_list(b, 0, 0), Some(vec![Some(0.0), Some(2.0)]));
    assert_eq!(col_f64_list(b, 1, 0), Some(vec![Some(0.0), Some(2.0)]));
    // Row 0 (top, y in [1, 2]): (0.2, 1.8)->col 0, (2.0, 2.0)->col 1
    // Row 1 (bottom, y in [0, 1)): (0.0, 0.0)->col 0
    assert_eq!(
        col_i64_list(b, 2, 0),
        Some(vec![Some(1), Some(1), Some(1), Some(0)])
    );
    assert_eq!(col_f64_list(b, 3, 0), Some(vec![Some(0.0), Some(2.0)]));
    assert_eq!(col_f64_list(b, 4, 0), Some(vec![Some(0.0), Some(2.0)]));
    assert_eq!(
        col_f64_list(b, 5, 0),
        Some(vec![Some(30.0), Some(20.0), Some(10.0), None])
    );
}

/// Inner `WHERE` modifiers on cell aggregates (`COUNT(* WHERE v > 2)`, `MIN_BY(y, t WHERE ok)`),
/// and `NULL` / `NaN` keys ignored by `MIN_BY` / `MAX_BY`.
#[tokio::test]
async fn inner_where_modifiers_and_nan_keys() {
    let batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("x", DataType::Float64, true),
            Field::new("t", DataType::Float64, true),
            Field::new("v", DataType::Float64, true),
            Field::new("ok", DataType::Boolean, true),
        ])),
        vec![
            Arc::new(Float64Array::from(vec![
                Some(0.5),
                Some(0.5),
                Some(0.5),
                Some(0.5),
                Some(1.5),
                Some(1.5),
            ])),
            Arc::new(Float64Array::from(vec![
                Some(f64::NAN), // NaN key must be ignored
                None,           // NULL key must be ignored
                Some(1.0),      // filtered out by `ok = false`
                Some(2.0),      // winning ok row for px 0
                Some(5.0),      // ok row for px 1
                Some(3.0),      // ok row for px 1 (smaller t -> wins MIN_BY)
            ])),
            Arc::new(Float64Array::from(vec![
                Some(999.0),
                Some(888.0),
                Some(1.0),
                Some(4.0),
                Some(2.0),
                Some(5.0),
            ])),
            Arc::new(arrow::array::BooleanArray::from(vec![
                true, true, false, true, true, true,
            ])),
        ],
    )
    .unwrap();
    let catalog = catalog_with("filtered", batch);

    let sql = "FROM filtered
|> AGGREGATE
    rasterize(COUNT(* WHERE v > 2.0), x => x, width => 2, x_domain => [0.0, 2.0]) AS big_n,
    rasterize(MIN_BY(v, t WHERE ok), x => x, width => 2, x_domain => [0.0, 2.0]) AS first_ok,
    rasterize(MAX_BY(v, t WHERE ok), x => x, width => 2, x_domain => [0.0, 2.0]) AS last_ok
|> SELECT big_n.values, first_ok.values, last_ok.values";
    let b = &run_in(&session(), &catalog, sql).await.unwrap()[0];
    // px 0: v > 2.0 matches 999, 888, 4 -> 3; px 1: matches 5 -> 1
    assert_eq!(col_i64_list(b, 0, 0), Some(vec![Some(3), Some(1)]));
    // px 0: only t=2.0 (v=4.0) is ok and non-NULL/non-NaN
    // px 1: min t=3.0 (v=5.0), max t=5.0 (v=2.0)
    assert_eq!(col_f64_list(b, 1, 0), Some(vec![Some(4.0), Some(5.0)]));
    assert_eq!(col_f64_list(b, 2, 0), Some(vec![Some(4.0), Some(2.0)]));
}

/// Dimension edge cases: `0` emits empty arrays `[]`, `NULL` emits `NULL` arrays, negative
/// dimensions fail at runtime.
#[tokio::test]
async fn dimension_edge_cases() {
    let b = &run("FROM UNNEST([0.5, 1.5]) AS x
|> AGGREGATE
    rasterize(COUNT(*), x => x, width => 0, x_domain => [0.0, 2.0]) AS r0,
    rasterize(COUNT(*), x => x, width => NULL, x_domain => [0.0, 2.0]) AS rn
|> SELECT r0.width, r0.values, rn.width, rn.values")
    .await
    .unwrap()[0];
    assert_eq!(b.column(0).as_primitive::<Int64Type>().value(0), 0);
    assert_eq!(col_i64_list(b, 1, 0), Some(vec![]));
    assert!(b.column(2).is_null(0));
    assert_eq!(col_i64_list(b, 3, 0), None);

    // 2D height => 0 and height => NULL
    let b2 = &run(
        "FROM UNNEST([STRUCT(0.5 AS x, 0.5 AS y)])
|> AGGREGATE
    rasterize(COUNT(*), x => x, width => 4, x_domain => [0.0, 2.0], y => y, height => 0, y_domain => [0.0, 2.0]) AS r0,
    rasterize(COUNT(*), x => x, width => 4, x_domain => [0.0, 2.0], y => y, height => NULL, y_domain => [0.0, 2.0]) AS rn
|> SELECT r0.values, rn.values",
    )
    .await
    .unwrap()[0];
    assert_eq!(col_i64_list(b2, 0, 0), Some(vec![]));
    assert_eq!(col_i64_list(b2, 1, 0), None);

    // Negative width / height fail at execution time.
    let err_w = run("FROM UNNEST([0.5]) AS x
|> AGGREGATE rasterize(COUNT(*), x => x, width => -1, x_domain => [0.0, 1.0]) AS r")
    .await
    .unwrap_err();
    assert!(
        err_w.iter().any(|m| m.contains("non-negative")),
        "{err_w:?}"
    );

    let err_h = run(
        "FROM UNNEST([STRUCT(0.5 AS x, 0.5 AS y)])
|> AGGREGATE rasterize(COUNT(*), x => x, width => 2, x_domain => [0.0, 1.0], y => y, height => -2, y_domain => [0.0, 1.0]) AS r",
    )
    .await
    .unwrap_err();
    assert!(
        err_h.iter().any(|m| m.contains("non-negative")),
        "{err_h:?}"
    );
}

/// Comprehensive analyzer diagnostics and semantic model recording (`enum_values`, `calls`).
#[test]
fn error_diagnostics_and_semantic_model() {
    let cases = [
        // Outside AGGREGATE
        (
            "FROM t |> SELECT rasterize(COUNT(*), x => x, width => 4) AS r",
            "not allowed",
        ),
        (
            "FROM t |> EXTEND rasterize(COUNT(*), x => x, width => 4) AS r",
            "not allowed",
        ),
        // Non-aggregate arg and bare column
        (
            "FROM t |> AGGREGATE rasterize(x, x => x, width => 4) AS r",
            "direct aggregate",
        ),
        (
            "FROM t |> AGGREGATE rasterize(COUNT(*) + 1, x => x, width => 4) AS r",
            "direct aggregate",
        ),
        // Nested rasterize
        (
            "FROM t |> AGGREGATE rasterize(rasterize(COUNT(*), x => x, width => 2), x => x, width => 4) AS r",
            "nested",
        ),
        // DISTINCT
        (
            "FROM t |> AGGREGATE rasterize(COUNT(DISTINCT x), x => x, width => 4) AS r",
            "DISTINCT",
        ),
        // y / height / y_domain / y_scale pairing
        (
            "FROM t |> AGGREGATE rasterize(COUNT(*), x => x, width => 4, y => x) AS r",
            "height",
        ),
        (
            "FROM t |> AGGREGATE rasterize(COUNT(*), x => x, width => 4, height => 4) AS r",
            "requires `y`",
        ),
        (
            "FROM t |> AGGREGATE rasterize(COUNT(*), x => x, width => 4, y_domain => [0.0, 4.0]) AS r",
            "without `y` and `height`",
        ),
        (
            "FROM t |> AGGREGATE rasterize(COUNT(*), x => x, width => 4, y_scale => 'linear') AS r",
            "without `y` and `height`",
        ),
        // Missing required args / unknown parameter
        (
            "FROM t |> AGGREGATE rasterize(COUNT(*), width => 4) AS r",
            "requires named argument `x`",
        ),
        (
            "FROM t |> AGGREGATE rasterize(COUNT(*), x => x) AS r",
            "requires named argument `width`",
        ),
        (
            "FROM t |> AGGREGATE rasterize(COUNT(*), x => x, width => 4, bogus => 1) AS r",
            "no parameter named `bogus`",
        ),
        // Invalid scale names, options, and bounds
        (
            "FROM t |> AGGREGATE rasterize(COUNT(*), x => x, width => 4, x_scale => 'band') AS r",
            "linear",
        ),
        (
            "FROM t |> AGGREGATE rasterize(COUNT(*), x => x, width => 4, x_scale => STRUCT('log' AS type, 1.0 AS base)) AS r",
            "not 1",
        ),
        (
            "FROM t |> AGGREGATE rasterize(COUNT(*), x => x, width => 4, x_scale => STRUCT('log' AS type, -2.0 AS base)) AS r",
            "positive",
        ),
        (
            "FROM t |> AGGREGATE rasterize(COUNT(*), x => x, width => 4, x_scale => STRUCT('symlog' AS type, 0.0 AS constant)) AS r",
            "positive",
        ),
        (
            "FROM t |> AGGREGATE rasterize(COUNT(*), x => x, width => 4, x_scale => STRUCT('linear' AS type, 2.0 AS base)) AS r",
            "not supported for 'linear'",
        ),
        (
            "FROM t |> AGGREGATE rasterize(COUNT(*), x => x, width => 4, x_scale => STRUCT('sqrt' AS type, 0.5 AS exponent)) AS r",
            "not supported for 'sqrt'",
        ),
        (
            "FROM t |> AGGREGATE rasterize(COUNT(*), x => x, width => 4, x_scale => STRUCT('log' AS type, 2.0 AS foo)) AS r",
            "Unknown field `foo`",
        ),
        (
            "DECLARE s STRING DEFAULT 'log'; FROM t |> AGGREGATE rasterize(COUNT(*), x => x, width => 4, x_scale => s) AS r",
            "constant STRING or STRUCT",
        ),
        // Incompatible axis / domain types
        (
            "FROM t |> AGGREGATE rasterize(COUNT(*), x => x, width => 4, x_scale => 'time') AS r",
            "DATE, DATETIME or TIMESTAMP",
        ),
        (
            "FROM t |> AGGREGATE rasterize(COUNT(*), x => s, width => 4) AS r",
            "numeric",
        ),
        (
            "FROM t |> AGGREGATE rasterize(COUNT(*), x => x, width => 4, x_domain => 10) AS r",
            "ARRAY",
        ),
        // STRUCT multi-plane aggregate is rejected in favor of one rasterize() per column
        (
            "FROM t |> AGGREGATE rasterize(STRUCT(COUNT(*) AS n), x => x, width => 4) AS r",
            "direct aggregate",
        ),
        // Outer clauses and SAFE.
        (
            "FROM t |> SELECT rasterize(COUNT(*), x => x, width => 4) OVER () AS r",
            "not allowed",
        ),
        (
            "FROM t |> AGGREGATE rasterize(COUNT(*), x => x, width => 4) OVER () AS r",
            "OVER",
        ),
        (
            "FROM t |> AGGREGATE rasterize(COUNT(*), x => x, width => 4 WHERE x > 0) AS r",
            "WHERE",
        ),
        (
            "FROM t |> AGGREGATE SAFE.rasterize(COUNT(*), x => x, width => 4) AS r",
            "SAFE.",
        ),
        (
            "FROM t |> AGGREGATE rasterize(DISTINCT COUNT(*), x => x, width => 4) AS r",
            "DISTINCT",
        ),
        // Non-MIN_BY/MAX_BY/ANY_VALUE aggregate with HAVING MAX inside rasterize
        (
            "FROM t |> AGGREGATE rasterize(SUM(x HAVING MAX x), x => x, width => 4) AS r",
            "does not support HAVING MAX",
        ),
    ];

    for (query, expected) in cases {
        let errs = errors(query);
        assert!(
            errs.iter().any(|(msg, _)| msg.contains(expected)),
            "query `{query}` expected diagnostic containing `{expected}`, got {errs:?}"
        );
    }

    // Verify semantic model records `enum_values` for `x_scale`/`y_scale` and `CallForm` for 1D/2D.
    let sql = "FROM t |> AGGREGATE rasterize(COUNT(*), x => x, width => 4, x_scale => 'log', y => x, height => 2, y_scale => 'linear') AS r";
    let analysis = pass::analysis(sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let enum_params: Vec<&str> = analysis
        .model
        .enum_values
        .iter()
        .map(|e| e.param.as_str())
        .collect();
    assert!(enum_params.contains(&"x_scale"), "{enum_params:?}");
    assert!(enum_params.contains(&"y_scale"), "{enum_params:?}");
    assert!(
        analysis
            .model
            .calls
            .iter()
            .any(|c| c.form.to_string().starts_with("rasterize(MEASURE<") && c.index == Some(1)),
        "{:?}",
        analysis.model.calls
    );

    let lib = avenger_sql::library::Library::shared();
    for (name, needle) in [
        ("AGG", "MEASURE<ANY>"),
        ("rasterize", "aggregate: MEASURE<ANY>"),
        ("lump", "weight => MEASURE<ANY>"),
    ] {
        let func = lib
            .functions()
            .find(|f| f.name == name)
            .unwrap_or_else(|| panic!("missing library function {name}"));
        assert!(
            func.forms
                .iter()
                .any(|form| form.signature.render(name).contains(needle)),
            "expected `{needle}` in `{name}` forms: {:?}",
            func.forms
                .iter()
                .map(|form| form.signature.render(name))
                .collect::<Vec<_>>()
        );
    }
}

/// A `TableProvider` wrapping `MemTable` that counts how many distinct physical scans execute.
///
/// Each `scan()` call returns a `CountingExec` with its own `counted` flag, so discarded copies
/// count as 0 and multi-partition reads of a single scan count as 1.
#[derive(Debug)]
struct CountingTable {
    inner: Arc<MemTable>,
    scans: Arc<std::sync::atomic::AtomicUsize>,
}

impl CountingTable {
    fn new(batch: RecordBatch) -> (Self, Arc<std::sync::atomic::AtomicUsize>) {
        let scans = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let inner = Arc::new(MemTable::try_new(batch.schema(), vec![vec![batch]]).unwrap());
        (
            Self {
                inner,
                scans: Arc::clone(&scans),
            },
            scans,
        )
    }
}

#[async_trait::async_trait]
impl datafusion::catalog::TableProvider for CountingTable {
    fn schema(&self) -> arrow::datatypes::SchemaRef {
        self.inner.schema()
    }

    fn table_type(&self) -> datafusion::datasource::TableType {
        self.inner.table_type()
    }

    async fn scan(
        &self,
        state: &dyn datafusion::catalog::Session,
        projection: Option<&Vec<usize>>,
        filters: &[datafusion::logical_expr::Expr],
        limit: Option<usize>,
    ) -> datafusion::common::Result<Arc<dyn datafusion::physical_plan::ExecutionPlan>> {
        let inner = self.inner.scan(state, projection, filters, limit).await?;
        Ok(Arc::new(CountingExec {
            inner,
            scans: Arc::clone(&self.scans),
            counted: std::sync::atomic::AtomicBool::new(false),
        }))
    }
}

#[derive(Debug)]
struct CountingExec {
    inner: Arc<dyn datafusion::physical_plan::ExecutionPlan>,
    scans: Arc<std::sync::atomic::AtomicUsize>,
    counted: std::sync::atomic::AtomicBool,
}

impl datafusion::physical_plan::DisplayAs for CountingExec {
    fn fmt_as(
        &self,
        t: datafusion::physical_plan::DisplayFormatType,
        f: &mut std::fmt::Formatter,
    ) -> std::fmt::Result {
        self.inner.fmt_as(t, f)
    }
}

impl datafusion::physical_plan::ExecutionPlan for CountingExec {
    fn name(&self) -> &str {
        "CountingExec"
    }

    fn properties(&self) -> &Arc<datafusion::physical_plan::PlanProperties> {
        self.inner.properties()
    }

    fn children(&self) -> Vec<&Arc<dyn datafusion::physical_plan::ExecutionPlan>> {
        vec![&self.inner]
    }

    fn apply_expressions(
        &self,
        _f: &mut dyn FnMut(
            &Arc<dyn datafusion::physical_expr::PhysicalExpr>,
        ) -> datafusion::common::Result<
            datafusion::common::tree_node::TreeNodeRecursion,
        >,
    ) -> datafusion::common::Result<datafusion::common::tree_node::TreeNodeRecursion> {
        Ok(datafusion::common::tree_node::TreeNodeRecursion::Continue)
    }

    fn with_new_children(
        self: Arc<Self>,
        children: Vec<Arc<dyn datafusion::physical_plan::ExecutionPlan>>,
    ) -> datafusion::common::Result<Arc<dyn datafusion::physical_plan::ExecutionPlan>> {
        Ok(Arc::new(Self {
            inner: Arc::clone(&children[0]),
            scans: Arc::clone(&self.scans),
            counted: std::sync::atomic::AtomicBool::new(false),
        }))
    }

    fn execute(
        &self,
        partition: usize,
        context: Arc<datafusion::execution::TaskContext>,
    ) -> datafusion::common::Result<datafusion::execution::SendableRecordBatchStream> {
        if !self.counted.swap(true, std::sync::atomic::Ordering::SeqCst) {
            self.scans.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        self.inner.execute(partition, context)
    }
}

/// Auto-fitted `rasterize(...)` calls in one `|> AGGREGATE` hoist all distinct axes into a
/// single shared 1-row aggregate, scanning the input exactly twice (1 fit + 1 rasterization) with
/// no `ScalarSubqueryExec`.
#[tokio::test]
async fn auto_fitted_domains_share_single_scan_across_axes_and_calls() {
    use std::sync::atomic::Ordering;

    let batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("x", DataType::Float64, true),
            Field::new("y", DataType::Float64, true),
            Field::new("v", DataType::Float64, true),
        ])),
        vec![
            Arc::new(Float64Array::from(vec![0.0, 2.0, 0.2])),
            Arc::new(Float64Array::from(vec![0.0, 2.0, 1.8])),
            Arc::new(Float64Array::from(vec![10.0, 20.0, 30.0])),
        ],
    )
    .unwrap();

    // 1. Two 2D calls sharing (x, y), mixing explicit `x_scale => 'linear'` and omitted `x_scale`.
    let (table, scans) = CountingTable::new(batch.clone());
    let catalog = pass::catalog().with_table(&["pts"], Arc::new(table));
    let ctx = session();
    let sql_2d = "FROM pts
|> AGGREGATE
    rasterize(COUNT(*), x => x, width => 2, y => y, height => 2) AS n,
    rasterize(AVG(v), x => x, width => 2, x_scale => 'linear', y => y, height => 2) AS mean_v
|> SELECT n.x_domain, n.y_domain, n.values, mean_v.x_domain, mean_v.y_domain, mean_v.values";
    let analysis = analysis_in(&catalog, sql_2d);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let df = analysis
        .dataframe_with(&ctx, &Overrides::new())
        .await
        .unwrap();
    let physical = df.clone().create_physical_plan().await.unwrap();
    let plan_text = datafusion::physical_plan::displayable(physical.as_ref())
        .indent(false)
        .to_string();
    assert!(
        !plan_text.contains("ScalarSubqueryExec"),
        "expected hoisted domain join instead of ScalarSubqueryExec:\n{plan_text}"
    );
    let batches = datafusion::physical_plan::collect(physical, ctx.task_ctx())
        .await
        .unwrap();
    assert_eq!(
        scans.load(Ordering::SeqCst),
        2,
        "expected 2 scans (1 combined fit + 1 rasterization), plan:\n{plan_text}"
    );
    let b = &batches[0];
    assert_eq!(col_f64_list(b, 0, 0), Some(vec![Some(0.0), Some(2.0)]));
    assert_eq!(col_f64_list(b, 1, 0), Some(vec![Some(0.0), Some(2.0)]));
    assert_eq!(
        col_i64_list(b, 2, 0),
        Some(vec![Some(1), Some(1), Some(1), Some(0)])
    );
    assert_eq!(col_f64_list(b, 3, 0), Some(vec![Some(0.0), Some(2.0)]));
    assert_eq!(col_f64_list(b, 4, 0), Some(vec![Some(0.0), Some(2.0)]));
    assert_eq!(
        col_f64_list(b, 5, 0),
        Some(vec![Some(30.0), Some(20.0), Some(10.0), None])
    );

    // 2. Four 1D calls sharing x.
    let (table, scans) = CountingTable::new(batch.clone());
    let catalog = pass::catalog().with_table(&["pts"], Arc::new(table));
    let ctx = session();
    let sql_1d = "FROM pts
|> AGGREGATE
    rasterize(COUNT(*), x => x, width => 2) AS n,
    rasterize(MIN(v), x => x, width => 2) AS lo,
    rasterize(MAX(v), x => x, width => 2) AS hi,
    rasterize(AVG(v), x => x, width => 2) AS avg_v
|> SELECT n.x_domain, n.values, lo.values, hi.values, avg_v.values";
    let batches = run_in(&ctx, &catalog, sql_1d).await.unwrap();
    assert_eq!(scans.load(Ordering::SeqCst), 2);
    assert_eq!(
        col_f64_list(&batches[0], 0, 0),
        Some(vec![Some(0.0), Some(2.0)])
    );

    // 3. Single 2D call with the same expression on both axes (`x => x, y => x`).
    let (table, scans) = CountingTable::new(batch);
    let catalog = pass::catalog().with_table(&["pts"], Arc::new(table));
    let ctx = session();
    let sql_same = "FROM pts
|> AGGREGATE rasterize(COUNT(*), x => x, width => 2, y => x, height => 2) AS r
|> SELECT r.x_domain, r.y_domain, r.values";
    let batches = run_in(&ctx, &catalog, sql_same).await.unwrap();
    assert_eq!(scans.load(Ordering::SeqCst), 2);
    assert_eq!(
        col_f64_list(&batches[0], 0, 0),
        Some(vec![Some(0.0), Some(2.0)])
    );
    assert_eq!(
        col_f64_list(&batches[0], 1, 0),
        col_f64_list(&batches[0], 0, 0)
    );
}

/// Auto-fitted `rasterize(...)` inside a `GROUP ROWS` subquery fits each group's domain against
/// that group's own rows rather than the full input.
#[tokio::test]
async fn auto_fitted_rasterize_inside_group_rows() {
    let batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("facet", DataType::Utf8, true),
            Field::new("x", DataType::Float64, true),
        ])),
        vec![
            Arc::new(StringArray::from(vec!["a", "a", "a", "b", "b"])),
            Arc::new(Float64Array::from(vec![0.0, 1.0, 10.0, 100.0, 200.0])),
        ],
    )
    .unwrap();
    let catalog = catalog_with("faceted", batch);

    let sql = "FROM faceted
|> AGGREGATE
    (FROM GROUP ROWS |> AGGREGATE rasterize(COUNT(*), x => x, width => 2) AS r |> SELECT r) AS gr
   GROUP BY facet
|> SELECT facet, gr.x_domain, gr.values
|> ORDER BY facet";

    let batches = run_in(&session(), &catalog, sql).await.unwrap();
    let b = &batches[0];
    assert_eq!(b.num_rows(), 2);
    assert_eq!(
        ScalarValue::try_from_array(b.column(0), 0)
            .unwrap()
            .try_as_str()
            .flatten(),
        Some("a")
    );
    assert_eq!(col_f64_list(b, 1, 0), Some(vec![Some(0.0), Some(10.0)]));
    assert_eq!(col_i64_list(b, 2, 0), Some(vec![Some(2), Some(1)]));

    assert_eq!(
        ScalarValue::try_from_array(b.column(0), 1)
            .unwrap()
            .try_as_str()
            .flatten(),
        Some("b")
    );
    assert_eq!(col_f64_list(b, 1, 1), Some(vec![Some(100.0), Some(200.0)]));
    assert_eq!(col_i64_list(b, 2, 1), Some(vec![Some(1), Some(1)]));
}

/// Auto-fitted `rasterize(...)` handles 0-row inputs both ungrouped (1 row out) and with
/// `GROUP BY` (0 rows out).
#[tokio::test]
async fn auto_fitted_rasterize_empty_input() {
    let schema = Arc::new(Schema::new(vec![
        Field::new("facet", DataType::Utf8, true),
        Field::new("x", DataType::Float64, true),
    ]));
    let empty = RecordBatch::new_empty(schema);
    let catalog = catalog_with("empty_pts", empty);

    let ungrouped = "FROM empty_pts
|> AGGREGATE rasterize(COUNT(*), x => x, width => 2) AS r
|> SELECT r.width, r.x_domain, r.values";
    let b = &run_in(&session(), &catalog, ungrouped).await.unwrap()[0];
    assert_eq!(b.num_rows(), 1);
    assert_eq!(b.column(0).as_primitive::<Int64Type>().value(0), 2);
    assert_eq!(col_f64_list(b, 1, 0), Some(vec![Some(0.0), Some(1.0)]));
    assert_eq!(col_i64_list(b, 2, 0), Some(vec![Some(0), Some(0)]));

    let grouped = "FROM empty_pts
|> AGGREGATE rasterize(COUNT(*), x => x, width => 2) AS r
   GROUP BY facet
|> SELECT facet, r.x_domain, r.values";
    let batches = run_in(&session(), &catalog, grouped).await.unwrap();
    let total_rows: usize = batches.iter().map(RecordBatch::num_rows).sum();
    assert_eq!(total_rows, 0);
}

#[tokio::test]
async fn geo_rasterize_wraps_antimeridian_filters_poles_and_sets_coord() {
    let schema = Arc::new(Schema::new(vec![
        Field::new("grp", DataType::Utf8, false),
        Field::new("lon", DataType::Float64, false),
        Field::new("lat", DataType::Float64, false),
    ]));
    let batch = RecordBatch::try_new(
        schema,
        vec![
            Arc::new(StringArray::from(vec!["a", "a", "a", "b"])),
            Arc::new(Float64Array::from(vec![175.0, -175.0, 145.0, 0.0])),
            Arc::new(Float64Array::from(vec![10.0, 10.0, -20.0, 89.0])),
        ],
    )
    .unwrap();
    let catalog = catalog_with("geo_pts", batch);

    // 1. Default projection is 'mercator' (EPSG:3857); unwrapped [140, 220] wraps -175 -> 185;
    //    explicit [-90, 90] latitude_domain clamps safely to ±MERCATOR_MAX_LAT and excludes lat=89.
    let sql = "FROM geo_pts
|> AGGREGATE geo_rasterize(
     COUNT(*),
     longitude => lon,
     latitude => lat,
     width => 4,
     height => 2,
     longitude_domain => [140.0, 220.0],
     latitude_domain => [-90.0, 90.0]
   ) AS r
|> SELECT r.coord.kind, r.coord.projection, r.coord.crs, r.latitude_domain, r.values";
    let b = &run_in(&session(), &catalog, sql).await.unwrap()[0];
    assert_eq!(
        ScalarValue::try_from_array(b.column(0), 0)
            .unwrap()
            .try_as_str()
            .flatten(),
        Some("orthogonal")
    );
    assert_eq!(
        ScalarValue::try_from_array(b.column(1), 0)
            .unwrap()
            .try_as_str()
            .flatten(),
        Some("mercator")
    );
    assert_eq!(
        ScalarValue::try_from_array(b.column(2), 0)
            .unwrap()
            .try_as_str()
            .flatten(),
        Some("EPSG:3857")
    );
    let lat_dom = col_f64_list(b, 3, 0).unwrap();
    assert!((lat_dom[0].unwrap() + 85.051_128_779_806_6).abs() < 1e-6);
    assert!((lat_dom[1].unwrap() - 85.051_128_779_806_6).abs() < 1e-6);
    assert_eq!(
        col_i64_list(b, 4, 0),
        Some(vec![
            Some(0),
            Some(1),
            Some(1),
            Some(0),
            Some(1),
            Some(0),
            Some(0),
            Some(0),
        ])
    );

    // 2. All 5 orthogonal projection names compile and populate coord correctly.
    for (proj, expected_crs, expected_total) in [
        ("mercator", Some("EPSG:3857"), 3_i64),
        ("equirectangular", Some("OGC:CRS84"), 4),
        ("miller", None, 4),
        ("cylindrical_equal_area", None, 4),
        ("identity", None, 4),
    ] {
        let q = format!(
            "FROM geo_pts
|> AGGREGATE geo_rasterize(
     COUNT(*),
     longitude => lon,
     latitude => lat,
     width => 4,
     height => 2,
     projection => '{proj}'
   ) AS r
|> SELECT r.coord.projection, r.coord.crs, r.values"
        );
        let b = &run_in(&session(), &catalog, &q).await.unwrap()[0];
        assert_eq!(
            ScalarValue::try_from_array(b.column(0), 0)
                .unwrap()
                .try_as_str()
                .flatten(),
            Some(proj)
        );
        let crs_scalar = ScalarValue::try_from_array(b.column(1), 0).unwrap();
        assert_eq!(crs_scalar.try_as_str().flatten(), expected_crs, "{proj}");
        let total: i64 = col_i64_list(b, 2, 0).unwrap().into_iter().flatten().sum();
        assert_eq!(total, expected_total, "{proj}");
    }

    // 3. Unknown projection name is rejected at compile time.
    let bad = "FROM UNNEST([STRUCT(0.0 AS lon, 0.0 AS lat)])
|> AGGREGATE geo_rasterize(
     COUNT(*),
     longitude => lon,
     latitude => lat,
     width => 4,
     height => 2,
     projection => 'equal_earth'
   ) AS r";
    let errs = errors(bad);
    assert!(
        errs.iter().any(|(_, msg)| msg.contains("equal_earth")),
        "expected projection error, got {errs:?}"
    );

    // 4. GROUP BY composition + structural compatibility with avenger.geo_raster.GeoRaster<INT64>.
    let grouped = "IMPORT MODULE avenger.geo_raster.GeoRaster;
FROM geo_pts
|> AGGREGATE CAST(
     geo_rasterize(
       COUNT(*),
       longitude => lon,
       latitude => lat,
       width => 2,
       height => 2,
       projection => 'equirectangular'
     ) AS GeoRaster<INT64>
   ) AS r
   GROUP BY grp
|> SELECT grp, r.coord.projection, r.values
|> ORDER BY grp";
    let b = &run_in(&session(), &catalog, grouped).await.unwrap()[0];
    assert_eq!(b.num_rows(), 2);

    // 5. Runtime variable latitude_domain clamps safely to ±MERCATOR_MAX_LAT instead of collapsing.
    let runtime_sql = "DECLARE lat_dom ARRAY<FLOAT64> DEFAULT [-90.0, 90.0];
FROM geo_pts
|> AGGREGATE geo_rasterize(
     COUNT(*),
     longitude => lon,
     latitude => lat,
     width => 4,
     height => 2,
     longitude_domain => [140.0, 220.0],
     latitude_domain => lat_dom
   ) AS r
|> SELECT r.latitude_domain, r.values";
    let b = &run_in(&session(), &catalog, runtime_sql).await.unwrap()[0];
    let lat_dom = col_f64_list(b, 0, 0).unwrap();
    assert!((lat_dom[0].unwrap() + 85.051_128_779_806_6).abs() < 1e-6);
    assert!((lat_dom[1].unwrap() - 85.051_128_779_806_6).abs() < 1e-6);
    assert_eq!(
        col_i64_list(b, 1, 0),
        Some(vec![
            Some(0),
            Some(1),
            Some(1),
            Some(0),
            Some(1),
            Some(0),
            Some(0),
            Some(0),
        ])
    );

    // 6. Disallowed modifiers (OVER clause, DISTINCT) are rejected at compile time.
    let over_sql = "FROM UNNEST([STRUCT(0.0 AS lon, 0.0 AS lat)])
|> SELECT geo_rasterize(
     COUNT(*),
     longitude => lon,
     latitude => lat,
     width => 4,
     height => 2
   ) OVER () AS r";
    assert!(
        errors(over_sql)
            .iter()
            .any(|(_, msg)| msg.contains("OVER") || msg.contains("not allowed")),
        "expected OVER rejection, got {:?}",
        errors(over_sql)
    );
    let distinct_sql = "FROM UNNEST([STRUCT(0.0 AS lon, 0.0 AS lat)])
|> AGGREGATE geo_rasterize(
     DISTINCT COUNT(*),
     longitude => lon,
     latitude => lat,
     width => 4,
     height => 2
   ) AS r";
    assert!(
        errors(distinct_sql)
            .iter()
            .any(|(_, msg)| msg.contains("DISTINCT")),
        "expected DISTINCT rejection, got {:?}",
        errors(distinct_sql)
    );
}
