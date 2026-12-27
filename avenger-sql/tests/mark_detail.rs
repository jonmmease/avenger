//! End-to-end tests for multi-column `detail` across built-in marks: Arrow-table columns,
//! `DetailField` metadata (`column`, `field`, `title`), hygienic disambiguation, lifted `GROUP BY`
//! and `OVER series`, path splitting, diagnostics, and unbound-mark projection pushdown.

mod pass;

use std::sync::Arc;

use arrow::array::{ArrayRef, Float64Array, Int64Array, ListArray, RecordBatch, StringArray};
use arrow::buffer::OffsetBuffer;
use arrow::datatypes::{DataType, Field, Schema};
use avenger_chart::{charts_from_arrow, layer::LayerRef, proto, Chart, Decode};
use avenger_sql::catalog::MemoryCatalog;
use datafusion::datasource::MemTable;
use datafusion::prelude::SessionContext;
use pass::{analysis_in, run_in, session};

fn flights_batch() -> RecordBatch {
    RecordBatch::try_from_iter([
        (
            "carrier",
            Arc::new(StringArray::from(vec!["AA", "AA", "UA", "UA"])) as ArrayRef,
        ),
        (
            "origin",
            Arc::new(StringArray::from(vec!["JFK", "LAX", "JFK", "SFO"])),
        ),
        (
            "flight_id",
            Arc::new(Int64Array::from(vec![101, 102, 201, 202])),
        ),
        (
            "dep_time",
            Arc::new(Float64Array::from(vec![8.0, 9.5, 11.0, 14.0])),
        ),
        (
            "arr_delay",
            Arc::new(Float64Array::from(vec![5.0, -2.0, 12.0, 4.0])),
        ),
    ])
    .unwrap()
}

fn context_with(batch: RecordBatch) -> (SessionContext, MemoryCatalog) {
    let ctx = session();
    let table = Arc::new(MemTable::try_new(batch.schema(), vec![vec![batch]]).unwrap());
    ctx.register_table("t", table.clone()).unwrap();
    let catalog = MemoryCatalog::default().with_table(&["t"], table);
    (ctx, catalog)
}

async fn run_chart(batch: RecordBatch, sql: &str) -> Chart {
    let (ctx, catalog) = context_with(batch);
    let batches = run_in(&ctx, &catalog, sql).await.unwrap();
    let col = batches[0].column_by_name("chart").expect("chart column");
    let charts = charts_from_arrow(col, Decode::Auto).unwrap();
    assert_eq!(charts.len(), 1);
    charts[0].as_ref().expect("a chart").clone()
}

fn first_layer_info(chart: &Chart) -> (Vec<proto::DetailField>, Vec<String>, Vec<String>, usize) {
    let resolved = chart.resolve();
    let layer = resolved.tree.layers.first().expect("one layer");
    let detail = layer.layer.detail().to_vec();
    let keys = layer.layer.keys().to_vec();
    let table = chart.table(layer.layer.table().expect("layer table"));
    let cols = table
        .schema()
        .fields()
        .iter()
        .map(|f| f.name().clone())
        .collect();
    (detail, keys, cols, table.num_rows())
}

async fn error_messages(batch: RecordBatch, sql: &str) -> Vec<String> {
    let (_, catalog) = context_with(batch);
    let analysis = analysis_in(&catalog, sql);
    analysis
        .diagnostics
        .iter()
        .map(|d| d.message.clone())
        .collect()
}

#[tokio::test]
async fn row_level_single_multi_and_empty_detail() {
    let chart = run_chart(
        flights_batch(),
        "FROM t |> AGGREGATE mark_symbol(x => dep_time, y => arr_delay, detail => [origin, flight_id]) AS chart;",
    )
    .await;
    let (detail, keys, cols, rows) = first_layer_info(&chart);
    assert!(keys.is_empty(), "detail must not modify keys: {keys:?}");
    assert_eq!(rows, 4);
    assert_eq!(detail.len(), 2);
    assert_eq!(detail[0].column, "origin");
    assert_eq!(detail[0].field, "");
    assert_eq!(detail[1].column, "flight_id");
    assert_eq!(detail[1].field, "");
    assert!(cols.contains(&"origin".to_string()));
    assert!(cols.contains(&"flight_id".to_string()));

    // Single-column form (without brackets).
    let chart = run_chart(
        flights_batch(),
        "FROM t |> AGGREGATE mark_symbol(x => dep_time, y => arr_delay, detail => origin) AS chart;",
    )
    .await;
    let (detail, _, cols, _) = first_layer_info(&chart);
    assert_eq!(detail.len(), 1);
    assert_eq!(detail[0].column, "origin");
    assert!(cols.contains(&"origin".to_string()));

    // Empty list `detail => []`.
    let chart = run_chart(
        flights_batch(),
        "FROM t |> AGGREGATE mark_symbol(x => dep_time, y => arr_delay, detail => []) AS chart;",
    )
    .await;
    let (detail, _, _, _) = first_layer_info(&chart);
    assert!(detail.is_empty());
}

#[tokio::test]
async fn lifted_mark_groups_by_detail_and_supports_order_by_and_series_window() {
    let batch = RecordBatch::try_from_iter([
        (
            "carrier",
            Arc::new(StringArray::from(vec!["AA", "AA", "AA", "UA"])) as ArrayRef,
        ),
        (
            "origin",
            Arc::new(StringArray::from(vec!["JFK", "JFK", "LAX", "JFK"])),
        ),
        (
            "delay",
            Arc::new(Float64Array::from(vec![10.0, 20.0, 5.0, 12.0])),
        ),
    ])
    .unwrap();
    let chart = run_chart(
        batch,
        "FROM t |> AGGREGATE mark_bar(x => carrier, y => AVG(delay), detail => [origin] ORDER BY origin) AS chart;",
    )
    .await;
    let (detail, _, cols, rows) = first_layer_info(&chart);
    assert_eq!(rows, 3, "expected (AA,JFK), (AA,LAX), (UA,JFK): {cols:?}");
    assert_eq!(detail.len(), 1);
    assert_eq!(detail[0].column, "origin");
    assert!(cols.contains(&"origin".to_string()));

    // `OVER series` partition includes `detail` columns.
    let batch2 = RecordBatch::try_from_iter([
        (
            "carrier",
            Arc::new(StringArray::from(vec!["AA", "AA", "AA"])) as ArrayRef,
        ),
        (
            "origin",
            Arc::new(StringArray::from(vec!["JFK", "JFK", "LAX"])),
        ),
        ("delay", Arc::new(Float64Array::from(vec![10.0, 20.0, 5.0]))),
    ])
    .unwrap();
    let chart = run_chart(
        batch2,
        "FROM t |> AGGREGATE mark_bar(x => carrier, y => SUM(AVG(delay)) OVER series, detail => [origin]) AS chart;",
    )
    .await;
    let resolved = chart.resolve();
    let LayerRef::Cartesian(layer) = resolved.tree.layers[0].layer else {
        panic!("expected cartesian layer");
    };
    let table = chart.table(layer.table.as_ref().unwrap());
    assert_eq!(table.num_rows(), 2);
    let y_col = table
        .column(1)
        .as_any()
        .downcast_ref::<Float64Array>()
        .expect("f64 y column");
    let origin_col = table
        .column_by_name("origin")
        .unwrap()
        .as_any()
        .downcast_ref::<StringArray>()
        .unwrap();
    let mut pairs: Vec<(&str, f64)> = (0..table.num_rows())
        .map(|i| (origin_col.value(i), y_col.value(i)))
        .collect();
    pairs.sort_by(|a, b| a.0.cmp(b.0));
    assert_eq!(pairs, vec![("JFK", 15.0), ("LAX", 5.0)]);
}

#[tokio::test]
async fn overlapping_detail_deduplicates_arrow_column_but_keeps_detail_field() {
    let chart = run_chart(
        flights_batch(),
        "FROM t |> AGGREGATE mark_line(x => dep_time, y => arr_delay, detail => [dep_time, origin]) AS chart;",
    )
    .await;
    let (detail, _, cols, _) = first_layer_info(&chart);
    assert_eq!(
        cols.iter().filter(|c| c.as_str() == "dep_time").count(),
        1,
        "expected single dep_time column in Arrow table: {cols:?}"
    );
    let detail_cols: Vec<_> = detail.iter().map(|d| d.column.as_str()).collect();
    assert_eq!(detail_cols, vec!["dep_time", "origin"]);
}

#[tokio::test]
async fn column_title_option_propagates_to_detail_field() {
    let chart = run_chart(
        flights_batch(),
        "CREATE TABLE titled (dep_time FLOAT64, arr_delay FLOAT64, origin STRING OPTIONS (title = 'Origin Airport')) AS (FROM t |> SELECT dep_time, arr_delay, origin);
         FROM titled |> AGGREGATE mark_symbol(x => dep_time, y => arr_delay, detail => [origin]) AS chart;",
    )
    .await;
    let (detail, _, _, _) = first_layer_info(&chart);
    assert_eq!(detail.len(), 1);
    assert_eq!(detail[0].column, "origin");
    assert_eq!(detail[0].title.as_deref(), Some("Origin Airport"));
}

#[tokio::test]
async fn detail_diagnostics_and_non_keyable_types() {
    let batch = flights_batch();
    for (sql, needle) in [
        (
            "FROM t |> AGGREGATE mark_symbol(x => dep_time, y => arr_delay, detail => [origin, origin]) AS chart;",
            "Duplicate detail column",
        ),
        (
            "FROM t |> AGGREGATE mark_symbol(x => dep_time, y => arr_delay, detail => [missing]) AS chart;",
            "missing",
        ),
        (
            "FROM t |> AGGREGATE mark_symbol(x => dep_time, y => arr_delay, detail => [CONCAT(carrier, origin)]) AS chart;",
            "unqualified column names",
        ),
        (
            "FROM t |> AGGREGATE mark_symbol(x => dep_time, y => arr_delay, detail => ARRAY[origin]) AS chart;",
            "bracketed list",
        ),
        (
            "FROM t |> AGGREGATE mark_symbol(x => dep_time, y => arr_delay, detail => [t.origin]) AS chart;",
            "unqualified column names",
        ),
    ] {
        let errs = error_messages(batch.clone(), sql).await;
        assert!(
            errs.iter().any(|m| m.contains(needle)),
            "expected `{needle}` for `{sql}`, got {errs:?}"
        );
    }

    // Heterogeneous non-keyable types (FLOAT64, ARRAY<INT64>) are accepted without interval_key.
    let list_field = Arc::new(Field::new_list_field(DataType::Int64, true));
    let tags = Arc::new(ListArray::new(
        list_field,
        OffsetBuffer::from_lengths([1, 2]),
        Arc::new(Int64Array::from(vec![1, 2, 3])),
        None,
    )) as ArrayRef;
    let rich = RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("x", DataType::Float64, false),
            Field::new("y", DataType::Float64, false),
            Field::new("score", DataType::Float64, false),
            Field::new("tags", tags.data_type().clone(), true),
        ])),
        vec![
            Arc::new(Float64Array::from(vec![1.0, 2.0])),
            Arc::new(Float64Array::from(vec![3.0, 4.0])),
            Arc::new(Float64Array::from(vec![0.5, 0.9])),
            tags,
        ],
    )
    .unwrap();
    let chart = run_chart(
        rich,
        "FROM t |> AGGREGATE mark_symbol(x => x, y => y, detail => [score, tags]) AS chart;",
    )
    .await;
    let (detail, _, cols, _) = first_layer_info(&chart);
    assert_eq!(detail.len(), 2);
    assert!(cols.contains(&"score".to_string()));
    assert!(cols.contains(&"tags".to_string()));
}

#[tokio::test]
async fn unbound_mark_retains_detail_columns_through_projection_pushdown() {
    let (ctx, catalog) = context_with(flights_batch());
    let sql = "DECLARE lim FLOAT64 DEFAULT 20.0;
               FROM t |> AGGREGATE mark_symbol(
                 x => x(dep_time, scale => scale(domain => [0.0, lim])),
                 y => arr_delay,
                 detail => [origin, flight_id]
               ) AS chart;";
    let analysis = analysis_in(&catalog, sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:#?}",
        analysis.diagnostics
    );
    let statement = analysis.statements.last().expect("query statement");
    let avenger_sql::analysis::StatementPlan::Query(plan) = &statement.plan else {
        panic!("expected query plan");
    };
    let plan_text = format!("{plan}");
    assert!(
        plan_text.contains("__detail_columns"),
        "expected __detail_columns carrier in unbound plan: {plan_text}"
    );
    let batches = analysis.run(&ctx).await.unwrap();
    let col = batches[0].column_by_name("chart").expect("chart column");
    let charts = charts_from_arrow(col, Decode::Auto).unwrap();
    let chart = charts[0].as_ref().expect("a chart");
    let (detail, _, cols, rows) = first_layer_info(chart);
    assert_eq!(rows, 4);
    assert_eq!(detail.len(), 2);
    assert!(cols.contains(&"origin".to_string()));
    assert!(cols.contains(&"flight_id".to_string()));
}
