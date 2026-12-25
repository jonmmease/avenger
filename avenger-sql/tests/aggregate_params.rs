//! End-to-end tests for `AGGREGATE<T>` and `AGGREGATE<ANY TYPE>` parameters on
//! `CREATE COMPONENT`, `CREATE TOOL`, and `CREATE AGGREGATE FUNCTION`.

mod pass;

use std::sync::Arc;

use arrow::array::{AsArray, BooleanArray, Float64Array, Int64Array, RecordBatch, StringArray};
use arrow::datatypes::{DataType, Field, Float64Type, Int64Type, Schema};
use avenger_chart::{charts_from_arrow, Decode};
use avenger_sql::catalog::MemoryCatalog;
use datafusion::common::ScalarValue;
use datafusion::datasource::MemTable;
use pass::{analysis_in, run_in, session};

fn error_msgs(catalog: &MemoryCatalog, sql: &str) -> Vec<String> {
    analysis_in(catalog, sql)
        .diagnostics
        .into_iter()
        .map(|d| d.message)
        .collect()
}

fn catalog_with(name: &str, batch: RecordBatch) -> MemoryCatalog {
    let table = Arc::new(MemTable::try_new(batch.schema(), vec![vec![batch]]).unwrap());
    pass::catalog().with_table(&[name], table)
}

fn sample_points() -> RecordBatch {
    RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("id", DataType::Int64, true),
            Field::new("grp", DataType::Utf8, true),
            Field::new("x", DataType::Float64, true),
            Field::new("y", DataType::Float64, true),
            Field::new("a", DataType::Float64, true),
            Field::new("b", DataType::Float64, true),
            Field::new("temp", DataType::Float64, true),
            Field::new("valid", DataType::Boolean, true),
            Field::new("label", DataType::Utf8, true),
            Field::new("ts", DataType::Int64, true),
        ])),
        vec![
            Arc::new(Int64Array::from(vec![1, 1, 2, 3])),
            Arc::new(StringArray::from(vec!["g1", "g1", "g2", "g2"])),
            Arc::new(Float64Array::from(vec![0.25, 0.25, 0.75, 0.75])),
            Arc::new(Float64Array::from(vec![0.25, 0.25, 0.75, 0.75])),
            Arc::new(Float64Array::from(vec![2.0, 3.0, 4.0, 5.0])),
            Arc::new(Float64Array::from(vec![10.0, 10.0, 2.0, 2.0])),
            Arc::new(Float64Array::from(vec![10.0, 999.0, 20.0, 30.0])),
            Arc::new(BooleanArray::from(vec![true, false, true, true])),
            Arc::new(StringArray::from(vec!["p1", "p2", "q1", "q2"])),
            Arc::new(Int64Array::from(vec![20, 10, 5, 30])),
        ],
    )
    .unwrap()
}

fn raster_values_type(batch: &RecordBatch, col_name: &str) -> DataType {
    let col = batch.column_by_name(col_name).expect("chart column");
    let charts = charts_from_arrow(col, Decode::Auto).unwrap();
    let chart = charts[0].as_ref().expect("chart");
    let resolved = chart.resolve();
    let table = &resolved.tree.layers[0].table;
    let r = table.column_by_name("r").expect("r column");
    let DataType::Struct(fields) = r.data_type() else {
        panic!("expected Raster2D struct, got {:?}", r.data_type());
    };
    let values = fields.find("values").expect("values field").1;
    let DataType::List(elem) = values.data_type() else {
        panic!("expected List, got {:?}", values.data_type());
    };
    elem.data_type().clone()
}

#[tokio::test]
async fn component_rasterize_default_and_complex_aggregates() {
    let catalog = catalog_with("pts", sample_points());
    let base = "
CREATE COMPONENT grid_chart(
    x FLOAT64,
    y FLOAT64,
    agg AGGREGATE<ANY TYPE> DEFAULT COUNT(*),
)
BEGIN
    FROM GROUP ROWS
    |> AGGREGATE mark_raster(
        rasterize(agg, x => x, width => 2, x_domain => [0.0, 1.0], y => y, height => 2, y_domain => [0.0, 1.0]) AS r,
        fill => r,
    ) AS chart;
END;
";
    // Note: `rasterize(...)` inside `mark_raster` needs an `EXTEND` or `AGGREGATE` column; use
    // a clean subquery pattern:
    let _ = base;
    let comp = "
CREATE COMPONENT grid_chart(
    x FLOAT64,
    y FLOAT64,
    agg AGGREGATE<ANY TYPE> DEFAULT COUNT(*),
)
BEGIN
    FROM GROUP ROWS
    |> AGGREGATE rasterize(
        agg,
        x => x, width => 2, x_domain => [0.0, 1.0],
        y => y, height => 2, y_domain => [0.0, 1.0]
    ) AS r
    |> AGGREGATE mark_raster(r) AS chart;
END;
";
    // 1. Default COUNT(*) -> Raster2D<INT64>
    let batches = run_in(
        &session(),
        &catalog,
        &format!("{comp}\nFROM pts |> AGGREGATE grid_chart(x, y) AS chart"),
    )
    .await
    .unwrap();
    assert_eq!(raster_values_type(&batches[0], "chart"), DataType::Int64);

    // 2. AVG(temp WHERE valid) -> Raster2D<FLOAT64>
    let batches = run_in(
        &session(),
        &catalog,
        &format!(
            "{comp}\nFROM pts |> AGGREGATE grid_chart(x, y, agg => AVG(temp WHERE valid)) AS chart"
        ),
    )
    .await
    .unwrap();
    assert_eq!(raster_values_type(&batches[0], "chart"), DataType::Float64);

    // 3. SUM(a * b) -> Raster2D<FLOAT64>
    let batches = run_in(
        &session(),
        &catalog,
        &format!("{comp}\nFROM pts |> AGGREGATE grid_chart(x, y, agg => SUM(a * b)) AS chart"),
    )
    .await
    .unwrap();
    assert_eq!(raster_values_type(&batches[0], "chart"), DataType::Float64);

    // 4. MIN_BY(label, ts) -> Raster2D<Utf8>
    let batches = run_in(
        &session(),
        &catalog,
        &format!(
            "{comp}\nFROM pts |> AGGREGATE grid_chart(x, y, agg => MIN_BY(label, ts)) AS chart"
        ),
    )
    .await
    .unwrap();
    assert_eq!(raster_values_type(&batches[0], "chart"), DataType::Utf8);
}

#[tokio::test]
async fn component_state_rows_and_where_extend_preserve_hidden_columns() {
    let catalog = catalog_with("pts", sample_points());
    let sql = "
CREATE COMPONENT state_grid(
    x FLOAT64,
    y FLOAT64,
    agg AGGREGATE<ANY TYPE> DEFAULT COUNT(*),
)
BEGIN
    DECLARE max_x FLOAT64 DEFAULT 1.0;
    SET max_x = (FROM GROUP ROWS |> AGGREGATE MAX(x));
    FROM GROUP ROWS
    |> WHERE x >= 0.0
    |> EXTEND x + 0.0 AS x2
    |> AGGREGATE rasterize(
        agg,
        x => x2, width => 2, x_domain => [0.0, max_x + 0.25],
        y => y, height => 2, y_domain => [0.0, 1.0]
    ) AS r
    |> AGGREGATE mark_raster(r) AS chart;
END;
FROM pts |> AGGREGATE state_grid(x, y, agg => AVG(temp WHERE valid)) AS chart;
";
    let batches = run_in(&session(), &catalog, sql).await.unwrap();
    assert_eq!(raster_values_type(&batches[0], "chart"), DataType::Float64);
}

#[tokio::test]
async fn component_optional_aggregate_param_with_pipe_if_and_is_null() {
    let catalog = catalog_with("pts", sample_points());
    let sql = "
CREATE COMPONENT vba_grid(
    x FLOAT64,
    y FLOAT64,
    agg AGGREGATE<ANY TYPE> DEFAULT COUNT(*),
    opacity AGGREGATE<ANY TYPE> DEFAULT NULL,
    zero_transparent BOOL DEFAULT NULL NOT AGGREGATE,
)
BEGIN
    DECLARE zt BOOL;
    SET zt = COALESCE(zero_transparent, opacity IS NULL);
    FROM GROUP ROWS
    |> IF opacity IS NOT NULL THEN (
        |> AGGREGATE
            rasterize(agg, x => x, width => 2, x_domain => [0.0, 1.0], y => y, height => 2, y_domain => [0.0, 1.0]) AS r,
            rasterize(opacity, x => x, width => 2, x_domain => [0.0, 1.0], y => y, height => 2, y_domain => [0.0, 1.0]) AS op
        |> AGGREGATE mark_raster(r, fill => r, opacity => op, zero_transparent => zt) AS chart
    ) ELSE (
        |> AGGREGATE
            rasterize(agg, x => x, width => 2, x_domain => [0.0, 1.0], y => y, height => 2, y_domain => [0.0, 1.0]) AS r
        |> AGGREGATE mark_raster(r, zero_transparent => zt) AS chart
    );
END;
FROM pts |> AGGREGATE vba_grid(x, y, agg => AVG(temp)) AS chart;
";
    let batches = run_in(&session(), &catalog, sql).await.unwrap();
    assert_eq!(raster_values_type(&batches[0], "chart"), DataType::Float64);

    let sql_with_op = "
CREATE COMPONENT vba_grid(
    x FLOAT64,
    y FLOAT64,
    agg AGGREGATE<ANY TYPE> DEFAULT COUNT(*),
    opacity AGGREGATE<ANY TYPE> DEFAULT NULL,
)
BEGIN
    FROM GROUP ROWS
    |> IF opacity IS NOT NULL THEN (
        |> AGGREGATE
            rasterize(agg, x => x, width => 2, x_domain => [0.0, 1.0], y => y, height => 2, y_domain => [0.0, 1.0]) AS r,
            rasterize(opacity, x => x, width => 2, x_domain => [0.0, 1.0], y => y, height => 2, y_domain => [0.0, 1.0]) AS op
        |> AGGREGATE mark_raster(r, fill => r, opacity => op) AS chart
    ) ELSE (
        |> AGGREGATE
            rasterize(agg, x => x, width => 2, x_domain => [0.0, 1.0], y => y, height => 2, y_domain => [0.0, 1.0]) AS r
        |> AGGREGATE mark_raster(r) AS chart
    );
END;
FROM pts |> AGGREGATE vba_grid(x, y, agg => AVG(temp), opacity => COUNT(*)) AS chart;
";
    let batches = run_in(&session(), &catalog, sql_with_op).await.unwrap();
    assert_eq!(raster_values_type(&batches[0], "chart"), DataType::Float64);
}

#[tokio::test]
async fn aggregate_function_generic_concrete_compound_and_direct_body() {
    let catalog = catalog_with("pts", sample_points());

    // 1. Direct body without GROUP ROWS + generic AGGREGATE<T>
    let sql = "
CREATE AGGREGATE FUNCTION direct_agg<T>(m AGGREGATE<T>) RETURNS T AS (m);
FROM pts |> AGGREGATE direct_agg(AVG(temp WHERE valid)) AS avg_t;
";
    let batches = run_in(&session(), &catalog, sql).await.unwrap();
    let v = batches[0].column(0).as_primitive::<Float64Type>().value(0);
    assert!((v - 20.0).abs() < 1e-6, "got {v}");

    // 2. Generic AGGREGATE<T> over GROUP ROWS + compound aggregate SUM(a) / COUNT(*)
    let sql = "
CREATE AGGREGATE FUNCTION group_agg<T>(flag BOOL, m AGGREGATE<T>) RETURNS T AS (
    (FROM GROUP ROWS |> WHERE flag |> AGGREGATE m)
);
FROM pts |> AGGREGATE group_agg(valid, SUM(a) / COUNT(*)) AS ratio;
";
    let batches = run_in(&session(), &catalog, sql).await.unwrap();
    let v = batches[0].column(0).as_primitive::<Float64Type>().value(0);
    // valid rows: a = 2.0, 4.0, 5.0 -> 11/3
    assert!((v - 11.0 / 3.0).abs() < 1e-6, "got {v}");

    // 3. Generic AGGREGATE<T> returning Raster2D<T>
    let sql = "
IMPORT MODULE avenger.raster.*;
CREATE AGGREGATE FUNCTION my_grid<T>(x FLOAT64, y FLOAT64, agg AGGREGATE<T>) RETURNS Raster2D<T> AS (
    (FROM GROUP ROWS |> AGGREGATE rasterize(agg, x => x, width => 2, x_domain => [0.0, 1.0], y => y, height => 2, y_domain => [0.0, 1.0]))
);
FROM pts |> AGGREGATE my_grid(x, y, MIN_BY(label, ts)) AS r |> SELECT r.values AS vals;
";
    let batches = run_in(&session(), &catalog, sql).await.unwrap();
    assert!(matches!(
        batches[0].column(0).data_type(),
        DataType::List(f) if f.data_type() == &DataType::Utf8
    ));

    // 4. COUNT(DISTINCT id) works inside regular |> AGGREGATE m
    let sql = "
CREATE AGGREGATE FUNCTION group_distinct<T>(m AGGREGATE<T>) RETURNS T AS (
    (FROM GROUP ROWS |> AGGREGATE m)
);
FROM pts |> AGGREGATE group_distinct(COUNT(DISTINCT id)) AS n_ids;
";
    let batches = run_in(&session(), &catalog, sql).await.unwrap();
    assert_eq!(batches[0].column(0).as_primitive::<Int64Type>().value(0), 3);

    // 5. Concrete AGGREGATE<FLOAT64> coerces COUNT(*) (INT64 -> FLOAT64)
    let sql = "
CREATE AGGREGATE FUNCTION as_float(m AGGREGATE<FLOAT64>) RETURNS FLOAT64 AS (
    (FROM GROUP ROWS |> AGGREGATE m)
);
FROM pts |> AGGREGATE as_float(COUNT(*)) AS n;
";
    let batches = run_in(&session(), &catalog, sql).await.unwrap();
    let v = batches[0].column(0).as_primitive::<Float64Type>().value(0);
    assert!((v - 4.0).abs() < 1e-6, "got {v}");

    // 5. Concrete AGGREGATE<FLOAT64> rejects STRING aggregate
    let sql_bad = "
CREATE AGGREGATE FUNCTION as_float(m AGGREGATE<FLOAT64>) RETURNS FLOAT64 AS (
    (FROM GROUP ROWS |> AGGREGATE m)
);
FROM pts |> AGGREGATE as_float(ANY_VALUE(label)) AS n;
";
    let msgs = error_msgs(&catalog, sql_bad);
    assert!(
        msgs.iter().any(|m| m.contains("AGGREGATE<FLOAT64>")),
        "got: {msgs:?}"
    );
}

#[tokio::test]
async fn outer_group_by_with_aggregate_param() {
    let catalog = catalog_with("pts", sample_points());
    let sql = "
CREATE AGGREGATE FUNCTION filtered_agg<T>(flag BOOL, m AGGREGATE<T>) RETURNS T AS (
    (FROM GROUP ROWS |> WHERE flag |> AGGREGATE m)
);
FROM pts |> AGGREGATE filtered_agg(valid, COUNT(*)) AS n GROUP BY grp |> ORDER BY grp;
";
    let batches = run_in(&session(), &catalog, sql).await.unwrap();
    let b = &batches[0];
    let grps: Vec<_> = (0..b.num_rows())
        .map(|i| {
            ScalarValue::try_from_array(b.column(0), i)
                .unwrap()
                .try_as_str()
                .flatten()
                .unwrap()
                .to_string()
        })
        .collect();
    let ns: Vec<i64> = b.column(1).as_primitive::<Int64Type>().values().to_vec();
    assert_eq!(grps, vec!["g1", "g2"]);
    assert_eq!(ns, vec![1, 2]);
}

#[tokio::test]
async fn hygiene_and_error_diagnostics() {
    let catalog = catalog_with("pts", sample_points());

    // 1. Caller column (`temp`) is invisible inside component GROUP ROWS.
    let leak = "
CREATE COMPONENT c(x FLOAT64, agg AGGREGATE<ANY TYPE>)
BEGIN
    FROM GROUP ROWS |> WHERE temp > 0 |> AGGREGATE mark_text(text => CAST(agg AS STRING)) AS chart;
END;
FROM pts |> AGGREGATE c(x, AVG(temp)) AS chart;
";
    let msgs = error_msgs(&catalog, leak);
    assert!(!msgs.is_empty(), "expected error for caller column leak");

    // 2. SELECT * on GROUP ROWS does not leak synthetic `__agg_*` columns.
    let star = "
CREATE AGGREGATE FUNCTION leak_star(x FLOAT64, m AGGREGATE<FLOAT64>) RETURNS INT64 AS (
    (FROM GROUP ROWS |> SELECT * |> AGGREGATE COUNT(*))
);
FROM pts |> AGGREGATE leak_star(x, AVG(temp)) AS n;
";
    let batches = run_in(&session(), &catalog, star).await.unwrap();
    assert_eq!(batches[0].column(0).as_primitive::<Int64Type>().value(0), 4);

    // 3. Passing a bare row column to AGGREGATE<T> fails clearly.
    let bare = "
CREATE AGGREGATE FUNCTION f(m AGGREGATE<FLOAT64>) RETURNS FLOAT64 AS (
    (FROM GROUP ROWS |> AGGREGATE m)
);
FROM pts |> AGGREGATE f(temp) AS n;
";
    let msgs = error_msgs(&catalog, bare);
    assert!(
        msgs.iter()
            .any(|m| m.contains("expects an aggregate expression")),
        "got: {msgs:?}"
    );

    // 4. Using `agg` outside AGGREGATE fails clearly.
    let outside = "
CREATE COMPONENT c(x FLOAT64, agg AGGREGATE<FLOAT64>)
BEGIN
    FROM GROUP ROWS |> WHERE agg > 0 |> AGGREGATE mark_symbol(x => x) AS chart;
END;
FROM pts |> AGGREGATE c(x, AVG(temp)) AS chart;
";
    let msgs = error_msgs(&catalog, outside);
    assert!(
        msgs.iter()
            .any(|m| m.contains("can only be used inside `AGGREGATE`")),
        "got: {msgs:?}"
    );

    // 5. Using `agg` after PIPE_SELECT drops hidden columns fails clearly.
    let dropped = "
CREATE AGGREGATE FUNCTION f(x FLOAT64, m AGGREGATE<FLOAT64>) RETURNS FLOAT64 AS (
    (FROM GROUP ROWS |> SELECT x |> AGGREGATE m)
);
FROM pts |> AGGREGATE f(x, AVG(temp)) AS n;
";
    let msgs = error_msgs(&catalog, dropped);
    assert!(
        msgs.iter().any(|m| m.contains("no longer in scope")),
        "got: {msgs:?}"
    );

    // 6. Unguarded reference to omitted DEFAULT NULL aggregate param fails clearly.
    let unguarded = "
CREATE AGGREGATE FUNCTION f(m AGGREGATE<FLOAT64> DEFAULT NULL) RETURNS FLOAT64 AS (
    (FROM GROUP ROWS |> AGGREGATE m)
);
FROM pts |> AGGREGATE f() AS n;
";
    let msgs = error_msgs(&catalog, unguarded);
    assert!(
        msgs.iter().any(|m| m.contains("was omitted (`NULL`)")),
        "got: {msgs:?}"
    );

    // 7. MIN_BY passed to a non-raster regular |> AGGREGATE fails clearly.
    let min_by_non_raster = "
CREATE AGGREGATE FUNCTION f<T>(m AGGREGATE<T>) RETURNS T AS (
    (FROM GROUP ROWS |> AGGREGATE m)
);
FROM pts |> AGGREGATE f(MIN_BY(label, ts)) AS lbl;
";
    let msgs = error_msgs(&catalog, min_by_non_raster);
    assert!(
        msgs.iter().any(|m| m.contains("MAX_BY or MIN_BY")),
        "got: {msgs:?}"
    );
}
