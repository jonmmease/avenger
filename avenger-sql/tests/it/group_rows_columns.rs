//! Integration tests for `COLUMNS` and `COLUMNS<T>` selectors over `GROUP ROWS` in
//! `CREATE MARK`, `CREATE COMPONENT`, `CREATE TOOL`, and `CREATE AGGREGATE FUNCTION`.

use crate::pass;

use std::sync::Arc;

use arrow::array::{ArrayRef, Float64Array, Int64Array, RecordBatch, StringArray};
use avenger_chart::{charts_from_arrow, proto, Chart, Decode};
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
            "tail_num",
            Arc::new(StringArray::from(vec!["N101", "N102", "N201", "N202"])),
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

fn first_layer_info(chart: &Chart) -> (Vec<proto::DetailField>, Vec<String>, usize) {
    let resolved = chart.resolve();
    let layer = resolved.tree.layers.first().expect("one layer");
    let detail = layer.layer.detail().to_vec();
    let table = chart.table(layer.layer.table().expect("layer table"));
    let cols = table
        .schema()
        .fields()
        .iter()
        .map(|f| f.name().clone())
        .collect();
    (detail, cols, table.num_rows())
}

async fn error_messages(batch: RecordBatch, sql: &str) -> Vec<String> {
    let (_, catalog) = context_with(batch);
    let analysis = analysis_in(&catalog, sql);
    analysis
        .diagnostics
        .iter()
        .map(|d| format!("{} {:?}", d.message, d.help))
        .collect()
}

#[tokio::test]
async fn create_mark_forwards_columns_to_builtin_detail_and_disambiguates_names() {
    let sql_base = "
        CREATE MARK scatter(x FLOAT64, y FLOAT64, detail COLUMNS DEFAULT [])
        BEGIN
          FROM GROUP ROWS
          |> AGGREGATE mark_symbol(x => x, y => y, detail => detail);
        END;
    ";

    // Omitted (DEFAULT [])
    let chart = run_chart(
        flights_batch(),
        &format!("{sql_base} FROM t |> AGGREGATE scatter(x => dep_time, y => arr_delay) AS chart;"),
    )
    .await;
    let (detail, _, rows) = first_layer_info(&chart);
    assert_eq!(rows, 4);
    assert!(detail.is_empty());

    // Single column without brackets
    let chart = run_chart(
        flights_batch(),
        &format!(
            "{sql_base} FROM t |> AGGREGATE scatter(x => dep_time, y => arr_delay, detail => carrier) AS chart;"
        ),
    )
    .await;
    let (detail, cols, _) = first_layer_info(&chart);
    assert_eq!(detail.len(), 1);
    assert_eq!(detail[0].column, "carrier");
    assert!(cols.contains(&"carrier".to_string()));

    // Multi-column list
    let chart = run_chart(
        flights_batch(),
        &format!(
            "{sql_base} FROM t |> AGGREGATE scatter(x => dep_time, y => arr_delay, detail => [carrier, tail_num]) AS chart;"
        ),
    )
    .await;
    let (detail, cols, _) = first_layer_info(&chart);
    let names: Vec<_> = detail.iter().map(|d| d.column.as_str()).collect();
    assert_eq!(names, vec!["carrier", "tail_num"]);
    assert!(cols.contains(&"carrier".to_string()));
    assert!(cols.contains(&"tail_num".to_string()));

    // Caller column name collides with formal parameter `x`.
    let colliding = RecordBatch::try_from_iter([
        (
            "x",
            Arc::new(StringArray::from(vec!["X1", "X2"])) as ArrayRef,
        ),
        ("dep_time", Arc::new(Float64Array::from(vec![1.0, 2.0]))),
        ("arr_delay", Arc::new(Float64Array::from(vec![3.0, 4.0]))),
    ])
    .unwrap();
    let chart = run_chart(
        colliding,
        &format!(
            "{sql_base} FROM t |> AGGREGATE scatter(x => dep_time, y => arr_delay, detail => [x]) AS chart;"
        ),
    )
    .await;
    let (detail, cols, _) = first_layer_info(&chart);
    assert_eq!(detail.len(), 1);
    assert_eq!(detail[0].field, "x");
    assert_ne!(detail[0].column, "x");
    assert!(
        cols.contains(&detail[0].column),
        "expected disambiguated column `{}` in {cols:?}",
        detail[0].column
    );

    // Non-empty default column list `DEFAULT [carrier, origin]`.
    let chart = run_chart(
        flights_batch(),
        "
        CREATE MARK m(x FLOAT64, y FLOAT64, detail COLUMNS DEFAULT [carrier, origin])
        BEGIN
          FROM GROUP ROWS
          |> AGGREGATE mark_symbol(x => x, y => y, detail => detail);
        END;
        FROM t |> AGGREGATE m(x => dep_time, y => arr_delay) AS chart;
        ",
    )
    .await;
    let (detail, _, _) = first_layer_info(&chart);
    let names: Vec<_> = detail.iter().map(|d| d.column.as_str()).collect();
    assert_eq!(names, vec!["carrier", "origin"]);
}

#[tokio::test]
async fn create_mark_preserves_title_option_and_nested_forwarding_across_state_rows() {
    let sql = "
        CREATE TABLE titled (
          dep_time FLOAT64,
          arr_delay FLOAT64,
          origin STRING OPTIONS (title = 'Origin Airport'),
          tail_num STRING OPTIONS (title = 'Aircraft Tail')
        ) AS (
          FROM t |> SELECT dep_time, arr_delay, origin, tail_num
        );

        CREATE MARK inner_mark(x FLOAT64, y FLOAT64, detail COLUMNS DEFAULT [])
        BEGIN
          FROM GROUP ROWS
          |> AGGREGATE mark_symbol(x => x, y => y, detail => detail);
        END;

        CREATE MARK outer_mark(x FLOAT64, y FLOAT64, extra COLUMNS DEFAULT [])
        BEGIN
          DECLARE lo FLOAT64;
          SET lo = (FROM GROUP ROWS |> AGGREGATE MIN(x));
          FROM GROUP ROWS
          |> AGGREGATE inner_mark(x => x, y => y, detail => extra);
        END;

        FROM titled |> AGGREGATE outer_mark(x => dep_time, y => arr_delay, extra => [origin, tail_num]) AS chart;
    ";
    let chart = run_chart(flights_batch(), sql).await;
    let (detail, cols, rows) = first_layer_info(&chart);
    assert_eq!(rows, 4);
    assert_eq!(detail.len(), 2);
    assert_eq!(detail[0].column, "origin");
    assert_eq!(detail[0].title.as_deref(), Some("Origin Airport"));
    assert_eq!(detail[1].column, "tail_num");
    assert_eq!(detail[1].title.as_deref(), Some("Aircraft Tail"));
    assert!(cols.contains(&"origin".to_string()));
    assert!(cols.contains(&"tail_num".to_string()));
}

#[tokio::test]
async fn typed_and_generic_columns_over_group_rows() {
    let ok_sql = "
        CREATE MARK m(x FLOAT64, y FLOAT64, vals COLUMNS<FLOAT64> DEFAULT [])
        BEGIN
          FROM GROUP ROWS
          |> AGGREGATE mark_symbol(x => x, y => y, detail => vals);
        END;
        FROM t |> AGGREGATE m(x => dep_time, y => arr_delay, vals => [dep_time, arr_delay]) AS chart;
    ";
    let chart = run_chart(flights_batch(), ok_sql).await;
    let (detail, _, _) = first_layer_info(&chart);
    assert_eq!(detail.len(), 2);

    let bad_errs = error_messages(
        flights_batch(),
        "
        CREATE MARK m(x FLOAT64, y FLOAT64, vals COLUMNS<FLOAT64> DEFAULT [])
        BEGIN
          FROM GROUP ROWS
          |> AGGREGATE mark_symbol(x => x, y => y, detail => vals);
        END;
        FROM t |> AGGREGATE m(x => dep_time, y => arr_delay, vals => [carrier]) AS chart;
        ",
    )
    .await;
    assert!(
        bad_errs.iter().any(|m| m.contains("requires FLOAT64")),
        "got {bad_errs:?}"
    );

    let generic_ok = "
        CREATE MARK m<T>(x FLOAT64, y FLOAT64, vals COLUMNS<T>)
        BEGIN
          FROM GROUP ROWS
          |> AGGREGATE mark_symbol(x => x, y => y, detail => vals);
        END;
        FROM t |> AGGREGATE m(x => dep_time, y => arr_delay, vals => [carrier, origin]) AS chart;
    ";
    let chart = run_chart(flights_batch(), generic_ok).await;
    let (detail, _, _) = first_layer_info(&chart);
    assert_eq!(detail.len(), 2);

    let generic_bad = error_messages(
        flights_batch(),
        "
        CREATE MARK m<T>(x FLOAT64, y FLOAT64, vals COLUMNS<T>)
        BEGIN
          FROM GROUP ROWS
          |> AGGREGATE mark_symbol(x => x, y => y, detail => vals);
        END;
        FROM t |> AGGREGATE m(x => dep_time, y => arr_delay, vals => [carrier, flight_id]) AS chart;
        ",
    )
    .await;
    assert!(!generic_bad.is_empty(), "expected type mismatch error");
}

#[tokio::test]
async fn aggregate_function_columns_expansion_in_pipe_operators() {
    let (ctx, catalog) = context_with(flights_batch());
    let sql = "
        CREATE AGGREGATE FUNCTION first_key_count(val FLOAT64, keys COLUMNS DEFAULT []) AS (
          (
            FROM GROUP ROWS
            |> DROP val
            |> SELECT COLUMNS(keys), 1 AS one
            |> AGGREGATE COUNT(*) AS n GROUP BY COLUMNS(keys)
            |> ORDER BY COLUMNS(keys)
            |> SELECT n
            |> LIMIT 1
          )
        );
        FROM t |> AGGREGATE first_key_count(arr_delay, [carrier, origin]) AS n;
    ";
    let batches = run_in(&ctx, &catalog, sql).await.unwrap();
    assert_eq!(batches[0].num_rows(), 1);
    let n = batches[0]
        .column_by_name("n")
        .unwrap()
        .as_any()
        .downcast_ref::<Int64Array>()
        .unwrap()
        .value(0);
    assert_eq!(n, 1);

    // UNPIVOT IN (COLUMNS(cols))
    let sql2 = "
        CREATE AGGREGATE FUNCTION unpivot_first(vals COLUMNS<FLOAT64>) AS (
          (
            FROM GROUP ROWS
            |> UNPIVOT (v FOR k IN (COLUMNS(vals)))
            |> ORDER BY k, v
            |> SELECT k
            |> LIMIT 1
          )
        );
        FROM t |> AGGREGATE unpivot_first([dep_time, arr_delay]) AS k;
    ";
    let batches = run_in(&ctx, &catalog, sql2).await.unwrap();
    assert_eq!(batches[0].num_rows(), 1);
    let k = arrow::util::display::array_value_to_string(batches[0].column_by_name("k").unwrap(), 0)
        .unwrap();
    assert_eq!(k, "arr_delay");

    // DROP COLUMNS(keys) removes the selector columns so the scalar subquery returns 1 column.
    let drop_sql = "
        CREATE AGGREGATE FUNCTION drop_keys_max(val FLOAT64, keys COLUMNS) AS (
          (
            FROM GROUP ROWS
            |> SELECT COLUMNS(keys), val
            |> DROP COLUMNS(keys)
            |> ORDER BY val DESC
            |> LIMIT 1
          )
        );
        FROM t |> AGGREGATE drop_keys_max(arr_delay, [carrier, origin]) AS m;
    ";
    let batches = run_in(&ctx, &catalog, drop_sql).await.unwrap();
    assert_eq!(batches[0].num_rows(), 1);
    let m = batches[0]
        .column_by_name("m")
        .unwrap()
        .as_any()
        .downcast_ref::<Float64Array>()
        .unwrap()
        .value(0);
    assert_eq!(m, 12.0);

    // Empty-only COLUMNS parameter must not fail with an empty projection.
    let empty_sql = "
        CREATE AGGREGATE FUNCTION count_with_cols(cols COLUMNS DEFAULT []) AS (
          (FROM GROUP ROWS |> AGGREGATE COUNT(*) AS n)
        );
        FROM t |> AGGREGATE count_with_cols() AS n;
    ";
    let batches = run_in(&ctx, &catalog, empty_sql).await.unwrap();
    let n = batches[0]
        .column_by_name("n")
        .unwrap()
        .as_any()
        .downcast_ref::<Int64Array>()
        .unwrap()
        .value(0);
    assert_eq!(n, 4);
}

#[tokio::test]
async fn component_and_tool_with_columns() {
    let comp_sql = "
        CREATE COMPONENT comp(x FLOAT64, y FLOAT64, extra COLUMNS DEFAULT [])
        BEGIN
          FROM GROUP ROWS
          |> AGGREGATE mark_symbol(x => x, y => y, detail => extra);
        END;
        FROM t |> AGGREGATE comp(x => dep_time, y => arr_delay, extra => [origin]) AS chart;
    ";
    let chart = run_chart(flights_batch(), comp_sql).await;
    let (detail, _, rows) = first_layer_info(&chart);
    assert_eq!(rows, 4);
    assert_eq!(detail.len(), 1);
    assert_eq!(detail[0].column, "origin");

    let tool_sql = "
        CREATE TOOL tl(x FLOAT64, y FLOAT64, extra COLUMNS DEFAULT [])
        BEGIN
          FROM GROUP ROWS
          |> AGGREGATE mark_symbol(x => x, y => y, detail => extra);
        END;
        FROM t |> AGGREGATE mark_symbol(x => dep_time, y => arr_delay, tools => [tl(x => dep_time, y => arr_delay, extra => [carrier])]) AS chart;
    ";
    let chart = run_chart(flights_batch(), tool_sql).await;
    let resolved = chart.resolve();
    let tool_layer = resolved
        .tree
        .layers
        .iter()
        .find(|layer| layer.layer.detail().iter().any(|d| d.column == "carrier"))
        .expect("tool layer with carrier detail");
    let tool_table = chart.table(tool_layer.layer.table().expect("tool layer table"));
    assert!(
        tool_table
            .schema()
            .fields()
            .iter()
            .any(|f| f.name() == "carrier"),
        "expected carrier column in tool layer table"
    );
}

#[tokio::test]
async fn group_rows_columns_diagnostics() {
    let batch = flights_batch();
    for (sql, needle) in [
        (
            "CREATE MARK m(x FLOAT64, y FLOAT64, d COLUMNS) BEGIN FROM GROUP ROWS |> AGGREGATE mark_symbol(x => x, y => y, detail => d); END;
             FROM t |> AGGREGATE m(x => dep_time, y => arr_delay, d => [origin, origin]) AS chart;",
            "Duplicate column",
        ),
        (
            "CREATE MARK m(x FLOAT64, y FLOAT64, d COLUMNS) BEGIN FROM GROUP ROWS |> AGGREGATE mark_symbol(x => x, y => y, detail => d); END;
             FROM t |> AGGREGATE m(x => dep_time, y => arr_delay, d => [CONCAT(carrier, origin)]) AS chart;",
            "unqualified column names",
        ),
        (
            "CREATE MARK m(x FLOAT64, y FLOAT64, d COLUMNS) BEGIN FROM GROUP ROWS |> AGGREGATE mark_symbol(x => x, y => y, detail => COLUMN(d)); END;
             FROM t |> AGGREGATE m(x => dep_time, y => arr_delay, d => [origin]) AS chart;",
            "cardinality",
        ),
        (
            "CREATE MARK m(x FLOAT64, y FLOAT64, detail COLUMNS DEFAULT [nonexistent]) BEGIN FROM GROUP ROWS |> AGGREGATE mark_symbol(x => x, y => y, detail => detail); END;
             FROM t |> AGGREGATE m(x => dep_time, y => arr_delay) AS chart;",
            "Default column nonexistent",
        ),
    ] {
        let errs = error_messages(batch.clone(), sql).await;
        assert!(
            errs.iter().any(|m| m.contains(needle)),
            "expected `{needle}` for `{sql}`, got {errs:?}"
        );
    }
}

#[tokio::test]
async fn state_rows_and_unused_branch_drop_columns_under_projection_pushdown() {
    let (ctx, catalog) = context_with(flights_batch());
    let sql = "
        CREATE MARK adaptive(
          x FLOAT64,
          y FLOAT64,
          use_scatter BOOL NOT AGGREGATE,
          detail COLUMNS DEFAULT []
        )
        BEGIN
          DECLARE lo FLOAT64;
          SET lo = (FROM GROUP ROWS |> AGGREGATE MIN(x));
          FROM GROUP ROWS
          |> IF use_scatter THEN (
               |> AGGREGATE mark_symbol(x => x, y => y, detail => detail)
             ) ELSE (
               |> AGGREGATE mark_symbol(x => x, y => y)
             );
        END;
        FROM t |> AGGREGATE adaptive(x => dep_time, y => arr_delay, use_scatter => FALSE, detail => [origin, tail_num]) AS chart;
    ";
    let analysis = analysis_in(&catalog, sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:#?}",
        analysis.diagnostics
    );
    let mut plan_texts = Vec::new();
    for stmt in &analysis.statements {
        let plan_opt = match &stmt.plan {
            avenger_sql::analysis::StatementPlan::Query(p) => Some(p),
            avenger_sql::analysis::StatementPlan::Variable { plan, .. } => Some(plan),
            _ => None,
        };
        if let Some(plan) = plan_opt {
            let optimized = ctx.state().optimize(plan).unwrap();
            plan_texts.push(format!("{optimized}"));
        }
    }
    let joined = plan_texts.join("\n---\n");
    assert!(
        !joined.contains("origin") && !joined.contains("tail_num"),
        "unused branch / state_rows must drop detail columns: {joined}"
    );
}
