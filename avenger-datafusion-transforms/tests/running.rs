//! Running aggregates as scans: each running `SUM`, `COUNT`, `MIN`, and `MAX` gives, bit for bit,
//! the result of DataFusion's own window aggregate, over `ROWS`, `RANGE`, and `GROUPS` frames that
//! end at the current row and `ROWS` frames that end before it, in partitions that span batches,
//! with `NULL` values and keys, NaN, signed zeros, and integer overflow, and calls that the rule
//! does not take keep DataFusion's plan.

use std::sync::Arc;

use avenger_datafusion_transforms::running::RunningAggregates;
use datafusion::arrow::array::{
    Float64Array, Int32Array, Int64Array, RecordBatch, StringArray, UInt64Array,
};
use datafusion::arrow::datatypes::{DataType, Field, Schema};
use datafusion::catalog::MemTable;
use datafusion::common::ScalarValue;
use datafusion::physical_plan::collect;
use datafusion::prelude::{SessionConfig, SessionContext};

/// The rows of the table `t`: `id`, unique, `g`, the partition, `k`, an integer key with ties
/// and `NULL`s, `x`, a float key with ties, `NULL`s, NaN, and signed zeros, and the values `i`,
/// `u`, `f`, `n`, and `s`. The partition 8 starts with rows of only `NULL` values, and the
/// partitions 7 and 8 overflow their integer sums.
fn table() -> Arc<MemTable> {
    let rows = 60;
    let id: Vec<i64> = (0..rows).collect();
    let g: Vec<i64> = (0..rows)
        .map(|r| if r >= 50 { 7 + (r % 2) } else { r % 4 })
        .collect();
    let k: Vec<Option<i64>> = (0..rows)
        .map(|r| (r % 11 != 3).then_some((r * 7) % 5))
        .collect();
    let x: Vec<Option<f64>> = (0..rows)
        .map(|r| match r % 7 {
            0 => None,
            1 => Some(f64::NAN),
            2 => Some(-0.0),
            3 => Some(0.0),
            _ => Some(((r * 3) % 4) as f64 - 1.5),
        })
        .collect();
    let empty = |r: i64| r >= 50 && r % 2 == 1 && r < 56;
    let i: Vec<Option<i64>> = (0..rows)
        .map(|r| match r {
            _ if empty(r) || r % 6 == 5 => None,
            _ if r >= 50 => Some(i64::MAX - r),
            _ => Some((r * 13) % 17 - 8),
        })
        .collect();
    let u: Vec<Option<u64>> = (0..rows)
        .map(|r| match r {
            _ if empty(r) || r % 5 == 4 => None,
            _ if r >= 50 => Some(u64::MAX - r as u64),
            _ => Some(((r * 11) % 23) as u64),
        })
        .collect();
    let f: Vec<Option<f64>> = (0..rows)
        .map(|r| match r % 9 {
            _ if empty(r) => None,
            0 => None,
            1 if r > 20 => Some(f64::NAN),
            2 => Some(-0.0),
            5 if r > 30 => Some(f64::INFINITY),
            _ => Some(((r * 37) % 11) as f64 * 0.1 - 0.35),
        })
        .collect();
    let n: Vec<Option<i32>> = (0..rows)
        .map(|r| (!empty(r) && r % 8 != 7).then_some(((r * 5) % 9) as i32 - 4))
        .collect();
    let s: Vec<Option<String>> = (0..rows)
        .map(|r| (!empty(r) && r % 3 != 0).then(|| format!("v{}", r % 10)))
        .collect();
    let schema = Arc::new(Schema::new(vec![
        Field::new("id", DataType::Int64, false),
        Field::new("g", DataType::Int64, false),
        Field::new("k", DataType::Int64, true),
        Field::new("x", DataType::Float64, true),
        Field::new("i", DataType::Int64, true),
        Field::new("u", DataType::UInt64, true),
        Field::new("f", DataType::Float64, true),
        Field::new("n", DataType::Int32, true),
        Field::new("s", DataType::Utf8, true),
    ]));
    let batch = RecordBatch::try_new(
        schema.clone(),
        vec![
            Arc::new(Int64Array::from(id)),
            Arc::new(Int64Array::from(g)),
            Arc::new(Int64Array::from(k)),
            Arc::new(Float64Array::from(x)),
            Arc::new(Int64Array::from(i)),
            Arc::new(UInt64Array::from(u)),
            Arc::new(Float64Array::from(f)),
            Arc::new(Int32Array::from(n)),
            Arc::new(StringArray::from(s)),
        ],
    )
    .unwrap();
    // Batches of 7 rows, so partitions span batches.
    let batches = (0..batch.num_rows())
        .step_by(7)
        .map(|start| batch.slice(start, 7.min(batch.num_rows() - start)))
        .collect();
    Arc::new(MemTable::try_new(schema, vec![batches]).unwrap())
}

/// A session of `partitions` partitions with the table `t`, and the rule when `running` is true.
/// Its batches of 4 rows split the partitions of the windows and their groups of peers.
fn session(running: bool, partitions: usize) -> SessionContext {
    let config = (SessionConfig::new())
        .with_target_partitions(partitions)
        .with_batch_size(4);
    let ctx = SessionContext::new_with_config(config);
    if running {
        ctx.add_optimizer_rule(Arc::new(RunningAggregates));
    }
    ctx.register_table("t", table()).unwrap();
    ctx
}

/// The rows of the batches `batches` as scalar values, which compare floats by their bits.
fn values(batches: &[RecordBatch]) -> Vec<Vec<ScalarValue>> {
    let mut rows = Vec::new();
    for batch in batches {
        for row in 0..batch.num_rows() {
            rows.push(
                (batch.columns().iter())
                    .map(|column| ScalarValue::try_from_array(column, row).unwrap())
                    .collect(),
            );
        }
    }
    rows
}

/// The rows of `sql` in `ctx`.
async fn rows(ctx: &SessionContext, sql: &str) -> Vec<Vec<ScalarValue>> {
    values(&ctx.sql(sql).await.unwrap().collect().await.unwrap())
}

/// Whether the optimized plan of `sql` in `ctx` computes a running aggregate as a scan.
async fn scans(ctx: &SessionContext, sql: &str) -> bool {
    let plan = ctx.sql(sql).await.unwrap().into_optimized_plan().unwrap();
    plan.display_indent().to_string().contains("running_")
}

/// Checks that `sql` gives the rows of DataFusion's own window aggregates, in sessions of 1 and
/// of 4 partitions, and that the rule computes a running aggregate of its plan as a scan when
/// `scanned` is true, and not otherwise.
async fn check(sql: &str, scanned: bool) {
    for partitions in [1, 4] {
        let with = session(true, partitions);
        assert_eq!(scans(&with, sql).await, scanned, "{sql}");
        let expected = rows(&session(false, partitions), sql).await;
        assert_eq!(rows(&with, sql).await, expected, "{sql}");
    }
}

#[tokio::test]
async fn running_aggregates_give_datafusions_results_over_each_frame() {
    let aggregates = [
        "SUM(i)", "SUM(u)", "SUM(f)", "SUM(n)", "COUNT(f)", "COUNT(s)", "COUNT(*)", "MIN(f)",
        "MAX(f)", "MIN(n)", "MAX(i)", "MIN(u)", "MAX(u)",
    ];
    let windows = [
        "PARTITION BY g ORDER BY k, id ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW",
        "PARTITION BY g ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW",
        "PARTITION BY g ORDER BY k, id ROWS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING",
        "PARTITION BY g ORDER BY x, id ROWS BETWEEN UNBOUNDED PRECEDING AND 3 PRECEDING",
        // Longer than every partition, so every frame is empty.
        "PARTITION BY g ORDER BY id ROWS BETWEEN UNBOUNDED PRECEDING AND 100 PRECEDING",
        "PARTITION BY g ORDER BY k",
        "PARTITION BY g ORDER BY k DESC NULLS FIRST RANGE BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW",
        "PARTITION BY g ORDER BY k GROUPS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW",
        "PARTITION BY g ORDER BY x",
        "PARTITION BY g ORDER BY x DESC GROUPS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW",
        "ORDER BY k, x",
        // DataFusion orders this frame by a constant, so every row of a partition is a peer.
        "PARTITION BY g RANGE BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW",
    ];
    for aggregate in aggregates {
        for window in windows {
            let sql = format!("SELECT id, {aggregate} OVER ({window}) AS r FROM t ORDER BY id");
            check(&sql, true).await;
        }
    }
}

#[tokio::test]
async fn other_aggregates_and_frames_stay_datafusions() {
    let window = "PARTITION BY g ORDER BY k";
    for call in [
        format!("SUM(DISTINCT i) OVER ({window})"),
        format!("SUM(i) FILTER (WHERE i > 0) OVER ({window})"),
        format!("SUM(i) OVER ({window} ROWS BETWEEN 1 PRECEDING AND CURRENT ROW)"),
        format!("SUM(i) OVER ({window} ROWS BETWEEN UNBOUNDED PRECEDING AND 1 FOLLOWING)"),
        format!("SUM(i) OVER ({window} RANGE BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING)"),
        format!("SUM(i) OVER ({window} GROUPS BETWEEN UNBOUNDED PRECEDING AND 1 PRECEDING)"),
        format!("SUM(CAST(i AS DECIMAL(38, 2))) OVER ({window})"),
        format!("MAX(s) OVER ({window})"),
        format!("AVG(f) OVER ({window})"),
    ] {
        check(&format!("SELECT id, {call} AS r FROM t ORDER BY id"), false).await;
    }
}

#[tokio::test]
async fn a_scan_runs_beside_the_other_window_functions_of_its_window() {
    let window = "PARTITION BY g ORDER BY k";
    let sql = format!(
        "SELECT id, SUM(f) OVER ({window}) AS a,
           SUM(f) OVER ({window} ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS b,
           LAG(f) OVER ({window}) AS c,
           COUNT(*) OVER ({window} ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) AS d
         FROM t ORDER BY id"
    );
    check(&sql, true).await;
}

#[tokio::test]
async fn a_prepared_plan_scans_with_the_values_that_it_binds() {
    let sql = "SELECT id, SUM(f * $1) OVER (PARTITION BY g ORDER BY k) AS r FROM t ORDER BY id";
    let ctx = session(true, 1);
    let state = ctx.state();
    let plan = state.create_logical_plan(sql).await.unwrap();
    let optimized = state.optimize(&plan).unwrap();
    assert!(
        optimized
            .display_indent()
            .to_string()
            .contains("running_sum")
    );
    let bound = (optimized.with_param_values(vec![ScalarValue::Float64(Some(2.5))])).unwrap();
    let physical = (state.query_planner().create_physical_plan(&bound, &state))
        .await
        .unwrap();
    let ran = values(&collect(physical, state.task_ctx()).await.unwrap());
    let literal = sql.replace("$1", "2.5");
    assert_eq!(ran, rows(&session(false, 1), &literal).await);
}
