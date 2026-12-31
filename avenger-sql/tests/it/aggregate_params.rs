//! End-to-end tests for `MEASURE<T>` and `MEASURE<ANY TYPE>` parameters on
//! `CREATE COMPONENT` and `CREATE AGGREGATE FUNCTION`.

use crate::pass;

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

fn chart_layer_info(batch: &RecordBatch, col_name: &str) -> (DataType, bool) {
    let col = batch.column_by_name(col_name).expect("chart column");
    let charts = charts_from_arrow(col, Decode::Auto).unwrap();
    let chart = charts[0].as_ref().expect("chart");
    let resolved = chart.resolve();
    let table = &resolved.tree.layers[0].table;
    let has_op = table.column_by_name("op").is_some();
    let r = table.column_by_name("r").expect("r column");
    let DataType::Struct(fields) = r.data_type() else {
        panic!("expected Raster2D struct, got {:?}", r.data_type());
    };
    let DataType::List(elem) = fields.find("values").expect("values field").1.data_type() else {
        panic!("expected List");
    };
    (elem.data_type().clone(), has_op)
}

#[tokio::test]
async fn component_rasterize_and_state_rows() {
    let catalog = catalog_with("pts", sample_points());
    let comp = "
CREATE COMPONENT state_grid(
    x FLOAT64,
    y FLOAT64,
    agg MEASURE<ANY TYPE> DEFAULT COUNT(*),
)
BEGIN
    DECLARE max_x FLOAT64 DEFAULT 1.0;
    SET max_x = (FROM GROUP ROWS |> AGGREGATE MAX(x));
    FROM GROUP ROWS
    |> WHERE x >= 0.0
    |> EXTEND x + 0.0 AS x2
    |> AGGREGATE rasterize(
        AGG(agg),
        x => x2, width => 2, x_domain => [0.0, max_x + 0.25],
        y => y, height => 2, y_domain => [0.0, 1.0]
    ) AS r
    |> AGGREGATE mark_raster(r) AS chart;
END;
";
    for (call_args, expected_ty) in [
        ("x, y", DataType::Int64),
        ("x, y, agg => AVG(temp WHERE valid)", DataType::Float64),
        ("x, y, agg => SUM(a * b)", DataType::Float64),
        ("x, y, agg => MIN_BY(label, ts)", DataType::Utf8),
    ] {
        let sql = format!("{comp}\nFROM pts |> AGGREGATE state_grid({call_args}) AS chart");
        let batches = run_in(&session(), &catalog, &sql).await.unwrap();
        let (ty, _) = chart_layer_info(&batches[0], "chart");
        assert_eq!(ty, expected_ty, "call: {call_args}");
    }
}

#[tokio::test]
async fn component_optional_measure_param_branching() {
    let catalog = catalog_with("pts", sample_points());
    let comp = "
CREATE COMPONENT vba_grid(
    x FLOAT64,
    y FLOAT64,
    agg MEASURE<ANY TYPE> DEFAULT COUNT(*),
    opacity MEASURE<ANY TYPE> DEFAULT NULL,
    zero_transparent BOOL DEFAULT NULL NOT AGGREGATE,
)
BEGIN
    DECLARE zt BOOL;
    SET zt = COALESCE(zero_transparent, opacity IS NULL);
    FROM GROUP ROWS
    |> IF opacity IS NOT NULL THEN (
        |> AGGREGATE
            rasterize(AGG(agg), x => x, width => 2, x_domain => [0.0, 1.0], y => y, height => 2, y_domain => [0.0, 1.0]) AS r,
            rasterize(AGG(opacity), x => x, width => 2, x_domain => [0.0, 1.0], y => y, height => 2, y_domain => [0.0, 1.0]) AS op
        |> AGGREGATE mark_raster(r, fill => r, weight => op, zero_transparent => zt) AS chart
    ) ELSE (
        |> AGGREGATE
            rasterize(AGG(agg), x => x, width => 2, x_domain => [0.0, 1.0], y => y, height => 2, y_domain => [0.0, 1.0]) AS r
        |> AGGREGATE mark_raster(r, zero_transparent => zt) AS chart
    );
END;
";
    let omitted = run_in(
        &session(),
        &catalog,
        &format!("{comp}\nFROM pts |> AGGREGATE vba_grid(x, y, agg => AVG(temp)) AS chart"),
    )
    .await
    .unwrap();
    assert_eq!(
        chart_layer_info(&omitted[0], "chart"),
        (DataType::Float64, false)
    );

    let with_op = run_in(
        &session(),
        &catalog,
        &format!(
            "{comp}\nFROM pts |> AGGREGATE vba_grid(x, y, agg => AVG(temp), opacity => COUNT(*)) AS chart"
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        chart_layer_info(&with_op[0], "chart"),
        (DataType::Float64, true)
    );
}

#[tokio::test]
async fn component_measure_param_bar_chart_with_shadowed_column() {
    let catalog = catalog_with("pts", sample_points());
    let sql = "
CREATE COMPONENT summary_bars(
    x STRING,
    y MEASURE<ANY TYPE> DEFAULT COUNT(*),
)
BEGIN
    FROM GROUP ROWS
    |> AGGREGATE AGG(y) AS y GROUP BY x
    |> WHERE y IS NOT NULL
    |> AGGREGATE mark_bar(x => x, y => y) AS chart;
END;
FROM pts |> AGGREGATE summary_bars(grp, y => SUM(a)) AS chart;
";
    let batches = run_in(&session(), &catalog, sql).await.unwrap();
    let col = batches[0].column_by_name("chart").expect("chart column");
    let charts = charts_from_arrow(col, Decode::Auto).unwrap();
    let chart = charts[0].as_ref().expect("chart");
    let resolved = chart.resolve();
    let table = &resolved.tree.layers[0].table;
    assert_eq!(table.num_rows(), 2);
}

#[tokio::test]
async fn aggregate_function_generic_concrete_and_grouped() {
    let catalog = catalog_with("pts", sample_points());

    // Direct body without GROUP ROWS + generic MEASURE<T>
    let batches = run_in(
        &session(),
        &catalog,
        "CREATE AGGREGATE FUNCTION direct_agg<T>(m MEASURE<T>) RETURNS T AS (AGG(m));
         FROM pts |> AGGREGATE direct_agg(AVG(temp WHERE valid)) AS avg_t;",
    )
    .await
    .unwrap();
    assert!((batches[0].column(0).as_primitive::<Float64Type>().value(0) - 20.0).abs() < 1e-6);

    // GROUP ROWS + WHERE + compound SUM(a) / COUNT(*), COUNT(DISTINCT id), and outer GROUP BY
    let filtered = "
CREATE AGGREGATE FUNCTION group_agg<T>(flag BOOL, m MEASURE<T>) RETURNS T AS (
    (FROM GROUP ROWS |> WHERE flag |> AGGREGATE AGG(m))
);";
    let batches = run_in(
        &session(),
        &catalog,
        &format!("{filtered}\nFROM pts |> AGGREGATE group_agg(valid, SUM(a) / COUNT(*)) AS ratio;"),
    )
    .await
    .unwrap();
    assert!(
        (batches[0].column(0).as_primitive::<Float64Type>().value(0) - 11.0 / 3.0).abs() < 1e-6
    );

    let batches = run_in(
        &session(),
        &catalog,
        &format!("{filtered}\nFROM pts |> AGGREGATE group_agg(TRUE, COUNT(DISTINCT id)) AS n_ids;"),
    )
    .await
    .unwrap();
    assert_eq!(batches[0].column(0).as_primitive::<Int64Type>().value(0), 3);

    let batches = run_in(
        &session(),
        &catalog,
        &format!("{filtered}\nFROM pts |> AGGREGATE group_agg(valid, COUNT(*)) AS n GROUP BY grp |> ORDER BY grp;"),
    )
    .await
    .unwrap();
    let grps: Vec<_> = (0..batches[0].num_rows())
        .map(|i| {
            ScalarValue::try_from_array(batches[0].column(0), i)
                .unwrap()
                .try_as_str()
                .flatten()
                .unwrap()
                .to_string()
        })
        .collect();
    assert_eq!(grps, vec!["g1", "g2"]);
    assert_eq!(
        batches[0].column(1).as_primitive::<Int64Type>().values(),
        &[1, 2]
    );

    // Generic MEASURE<T> returning Raster2D<T>
    let batches = run_in(
        &session(),
        &catalog,
        "IMPORT MODULE avenger.raster.*;
         CREATE AGGREGATE FUNCTION my_grid<T>(x FLOAT64, y FLOAT64, agg MEASURE<T>) RETURNS Raster2D<T> AS (
             (FROM GROUP ROWS |> AGGREGATE rasterize(AGG(agg), x => x, width => 2, x_domain => [0.0, 1.0], y => y, height => 2, y_domain => [0.0, 1.0]))
         );
         FROM pts |> AGGREGATE my_grid(x, y, MIN_BY(label, ts)) AS r |> SELECT r.values AS vals;",
    )
    .await
    .unwrap();
    assert!(matches!(
        batches[0].column(0).data_type(),
        DataType::List(f) if f.data_type() == &DataType::Utf8
    ));

    // Concrete MEASURE<FLOAT64> coerces INT64 COUNT(*) and rejects STRING
    let as_float = "
CREATE AGGREGATE FUNCTION as_float(m MEASURE<FLOAT64>) RETURNS FLOAT64 AS (
    (FROM GROUP ROWS |> AGGREGATE AGG(m))
);";
    let batches = run_in(
        &session(),
        &catalog,
        &format!("{as_float}\nFROM pts |> AGGREGATE as_float(COUNT(*)) AS n;"),
    )
    .await
    .unwrap();
    assert!((batches[0].column(0).as_primitive::<Float64Type>().value(0) - 4.0).abs() < 1e-6);

    let msgs = error_msgs(
        &catalog,
        &format!("{as_float}\nFROM pts |> AGGREGATE as_float(ANY_VALUE(label)) AS n;"),
    );
    assert!(
        msgs.iter().any(|m| m.contains("MEASURE<FLOAT64>")),
        "got: {msgs:?}"
    );
}

#[tokio::test]
async fn hygiene_and_error_diagnostics() {
    let catalog = catalog_with("pts", sample_points());

    // SELECT * on GROUP ROWS does not leak synthetic `__agg_*` columns.
    let batches = run_in(
        &session(),
        &catalog,
        "CREATE AGGREGATE FUNCTION leak_star(x FLOAT64, m MEASURE<FLOAT64>) RETURNS INT64 AS (
             (FROM GROUP ROWS |> SELECT * |> AGGREGATE COUNT(*))
         );
         FROM pts |> AGGREGATE leak_star(x, AVG(temp)) AS n;",
    )
    .await
    .unwrap();
    assert_eq!(batches[0].column(0).as_primitive::<Int64Type>().value(0), 4);

    for (sql, expected) in [
        (
            "CREATE COMPONENT c(x FLOAT64, agg MEASURE<ANY TYPE>) BEGIN
                 FROM GROUP ROWS |> WHERE temp > 0 |> AGGREGATE mark_text(text => CAST(AGG(agg) AS STRING)) AS chart;
             END;
             FROM pts |> AGGREGATE c(x, AVG(temp)) AS chart;",
            "Unrecognized name: temp",
        ),
        (
            "CREATE AGGREGATE FUNCTION f(m MEASURE<FLOAT64>) RETURNS FLOAT64 AS ((FROM GROUP ROWS |> AGGREGATE AGG(m)));
             FROM pts |> AGGREGATE f(temp) AS n;",
            "expects an aggregate expression",
        ),
        (
            "CREATE COMPONENT c(x FLOAT64, agg MEASURE<FLOAT64>) BEGIN
                 FROM GROUP ROWS |> WHERE agg > 0 |> AGGREGATE mark_symbol(x => x) AS chart;
             END;
             FROM pts |> AGGREGATE c(x, AVG(temp)) AS chart;",
            "evaluate it with `AGG(agg)`",
        ),
        (
            "CREATE AGGREGATE FUNCTION f(m MEASURE<FLOAT64>) RETURNS FLOAT64 AS ((FROM GROUP ROWS |> AGGREGATE m));
             FROM pts |> AGGREGATE f(AVG(temp)) AS n;",
            "evaluate it with `AGG(m)`",
        ),
        (
            "CREATE AGGREGATE FUNCTION f(x FLOAT64) RETURNS FLOAT64 AS ((FROM GROUP ROWS |> AGGREGATE AGG(x)));
             FROM pts |> AGGREGATE f(temp) AS n;",
            "is not a MEASURE parameter",
        ),
        (
            "CREATE AGGREGATE FUNCTION f(x FLOAT64, m MEASURE<FLOAT64>) RETURNS FLOAT64 AS ((FROM GROUP ROWS |> SELECT x |> AGGREGATE AGG(m)));
             FROM pts |> AGGREGATE f(x, AVG(temp)) AS n;",
            "no longer in scope",
        ),
        (
            "CREATE AGGREGATE FUNCTION f(m MEASURE<FLOAT64> DEFAULT NULL) RETURNS FLOAT64 AS ((FROM GROUP ROWS |> AGGREGATE AGG(m)));
             FROM pts |> AGGREGATE f() AS n;",
            "was omitted (`NULL`)",
        ),
        (
            "CREATE AGGREGATE FUNCTION f<T>(m MEASURE<T>) RETURNS T AS ((FROM GROUP ROWS |> AGGREGATE AGG(m)));
             FROM pts |> AGGREGATE f(MIN_BY(label, ts)) AS lbl;",
            "MAX_BY or MIN_BY",
        ),
        (
            "CREATE AGGREGATE FUNCTION f(m MEASURE<FLOAT64>) RETURNS FLOAT64 AS ((FROM GROUP ROWS |> AGGREGATE AGG(m WHERE 1)));
             FROM pts |> AGGREGATE f(AVG(temp)) AS n;",
            "BOOL",
        ),
        (
            "CREATE AGGREGATE FUNCTION f(m MEASURE<FLOAT64>) RETURNS FLOAT64 AS ((FROM GROUP ROWS |> AGGREGATE AGG(m WHERE COUNT(*) > 0)));
             FROM pts |> AGGREGATE f(AVG(temp)) AS n;",
            "WHERE modifier",
        ),
    ] {
        let msgs = error_msgs(&catalog, sql);
        assert!(
            msgs.iter().any(|m| m.contains(expected)),
            "expected `{expected}` for:\n{sql}\ngot: {msgs:?}"
        );
    }
}

#[tokio::test]
async fn agg_where_modifier_filters_measures() {
    let catalog = catalog_with("pts", sample_points());

    // Conjoin caller WHERE (`valid`) with AGG WHERE (`a > 2.0`).
    let batches = run_in(
        &session(),
        &catalog,
        "CREATE AGGREGATE FUNCTION high_a<T>(a FLOAT64, m MEASURE<T>) RETURNS T AS (
             (FROM GROUP ROWS |> AGGREGATE AGG(m WHERE a > 2.0))
         );
         FROM pts |> AGGREGATE high_a(a, AVG(temp WHERE valid)) AS avg_t;",
    )
    .await
    .unwrap();
    assert!((batches[0].column(0).as_primitive::<Float64Type>().value(0) - 25.0).abs() < 1e-6);

    // Compound measure + GROUP BY (non-grouped `flag` allowed in WHERE).
    let batches = run_in(
        &session(),
        &catalog,
        "CREATE AGGREGATE FUNCTION valid_ratio<T>(flag BOOL, m MEASURE<T>) RETURNS T AS (
             (FROM GROUP ROWS |> AGGREGATE AGG(m WHERE flag))
         );
         FROM pts
         |> AGGREGATE valid_ratio(valid, SUM(a) / COUNT(*)) AS ratio GROUP BY grp
         |> ORDER BY grp;",
    )
    .await
    .unwrap();
    let vals = batches[0].column(1).as_primitive::<Float64Type>();
    assert!((vals.value(0) - 2.0).abs() < 1e-6);
    assert!((vals.value(1) - 4.5).abs() < 1e-6);

    // Two AGG(m WHERE ...) slices side-by-side in one AGGREGATE.
    let batches = run_in(
        &session(),
        &catalog,
        "CREATE AGGREGATE FUNCTION valid_diff(flag BOOL, m MEASURE<FLOAT64>) RETURNS FLOAT64 AS (
             (FROM GROUP ROWS |> AGGREGATE AGG(m WHERE flag) - AGG(m WHERE NOT flag))
         );
         FROM pts |> AGGREGATE valid_diff(valid, SUM(a)) AS diff;",
    )
    .await
    .unwrap();
    assert!((batches[0].column(0).as_primitive::<Float64Type>().value(0) - 8.0).abs() < 1e-6);

    // Direct-body aggregate function without GROUP ROWS.
    let batches = run_in(
        &session(),
        &catalog,
        "CREATE AGGREGATE FUNCTION filtered_direct<T>(flag BOOL, m MEASURE<T>) RETURNS T AS (AGG(m WHERE flag));
         FROM pts |> AGGREGATE filtered_direct(valid, SUM(a)) AS total;",
    )
    .await
    .unwrap();
    assert!((batches[0].column(0).as_primitive::<Float64Type>().value(0) - 11.0).abs() < 1e-6);

    // Inside rasterize(...): only rows with x >= 0.5 contribute to cells.
    let batches = run_in(
        &session(),
        &catalog,
        "CREATE COMPONENT right_half(x FLOAT64, y FLOAT64, agg MEASURE<ANY TYPE> DEFAULT COUNT(*))
         BEGIN
             FROM GROUP ROWS
             |> AGGREGATE rasterize(
                 AGG(agg WHERE x >= 0.5),
                 x => x, width => 2, x_domain => [0.0, 1.0],
                 y => y, height => 1, y_domain => [0.0, 1.0]
             ) AS r
             |> AGGREGATE mark_raster(r) AS chart;
         END;
         FROM pts |> AGGREGATE right_half(x, y) AS r_chart;",
    )
    .await
    .unwrap();
    let col = batches[0].column_by_name("r_chart").expect("chart column");
    let charts = charts_from_arrow(col, Decode::Auto).unwrap();
    let resolved = charts[0].as_ref().expect("chart").resolve();
    let r = resolved.tree.layers[0].table.column_by_name("r").unwrap();
    let struct_arr = r.as_struct();
    let values = struct_arr
        .column_by_name("values")
        .unwrap()
        .as_list::<i32>();
    let cells = values.value(0);
    assert_eq!(cells.as_primitive::<Int64Type>().values(), &[0, 2]);
}

#[tokio::test]
async fn measure_captures_dynamic_selection_reads_and_rejects_bare_selected() {
    use avenger_selection::{Clause, Condition, Resolution, SelectionState};
    use avenger_sql::analysis::Overrides;

    let catalog = catalog_with("pts", sample_points());
    let brush = SelectionState::new(
        Resolution::Global,
        vec![Clause::new("pick").condition(Condition::values(
            "label",
            None,
            Arc::new(StringArray::from(vec!["p1", "q2"])),
        ))],
    );

    // Selection filters on `label`, which is not otherwise passed to `count_m`.
    let sql = "
DECLARE brush SELECTION;
CREATE AGGREGATE FUNCTION count_m(m MEASURE<INT64>) RETURNS INT64 AS (
    (FROM GROUP ROWS |> AGGREGATE AGG(m))
);
FROM pts |> AGGREGATE
    count_m(COUNT(* WHERE selected(brush))) AS n_where,
    count_m(COUNTIF(selected(brush))) AS n_if;
";
    let sess = session();
    let mut query = analysis_in(&catalog, sql)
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
    assert_eq!(batches[0].column(0).as_primitive::<Int64Type>().value(0), 2);
    assert_eq!(batches[0].column(1).as_primitive::<Int64Type>().value(0), 2);

    // Bare `selected(...)` outside an aggregate in a MEASURE argument is rejected cleanly.
    let bad_sql = "
DECLARE brush SELECTION;
CREATE AGGREGATE FUNCTION count_m(m MEASURE<INT64>) RETURNS INT64 AS (
    (FROM GROUP ROWS |> AGGREGATE AGG(m))
);
FROM pts |> AGGREGATE count_m(IF(selected(brush), COUNT(*), 0)) AS bad;
";
    let errs = error_msgs(&catalog, bad_sql);
    assert!(
        errs.iter()
            .any(|m| m.contains("cannot reference row columns outside an aggregate function")),
        "expected bare selection error, got {errs:?}"
    );
}
