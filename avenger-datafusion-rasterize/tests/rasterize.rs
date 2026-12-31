//! Raster queries bin rows into pixel cells through their scales and aggregate each cell's rows.

use std::collections::HashMap;
use std::sync::Arc;

use arrow::array::{
    Array, ArrayRef, AsArray, Float64Array, Int64Array, ListArray, RecordBatch, StringArray,
    TimestampNanosecondArray,
};
use arrow::buffer::OffsetBuffer;
use arrow::datatypes::{DataType, Field, Int64Type, TimeUnit, TimestampNanosecondType};
use avenger_datafusion_rasterize::{Raster, RasterAxis, Rasterize};
use avenger_scales::scales::linear::LinearScale;
use avenger_scales::scales::log::LogScale;
use datafusion::common::{ParamValues, ScalarValue};
use datafusion::datasource::MemTable;
use datafusion::functions::math::expr_fn::round;
use datafusion::functions_aggregate::count::count_all;
use datafusion::functions_aggregate::expr_fn::{
    approx_percentile_cont, avg, count, first_value, sum,
};
use datafusion::logical_expr::expr::Placeholder;
use datafusion::logical_expr::{cast, col, lit, Expr, ExprFunctionExt, LogicalPlanBuilder};
use datafusion::physical_plan::{collect, displayable};
use datafusion::prelude::{DataFrame, SessionConfig, SessionContext};

/// The partitions that each table's rows split into, so each query aggregates partial grids and
/// merges them.
const PARTITIONS: usize = 3;

fn context() -> SessionContext {
    let config = SessionConfig::new().with_target_partitions(PARTITIONS);
    SessionContext::new_with_config(config)
}

fn frame(columns: Vec<(&str, ArrayRef)>) -> DataFrame {
    let batch = RecordBatch::try_from_iter(columns).unwrap();
    let rows = batch.num_rows();
    let chunk = rows.div_ceil(PARTITIONS);
    let partitions = (0..PARTITIONS)
        .map(|partition| {
            let start = (partition * chunk).min(rows);
            vec![batch.slice(start, chunk.min(rows - start))]
        })
        .collect();
    let table = MemTable::try_new(batch.schema(), partitions).unwrap();
    context().read_table(Arc::new(table)).unwrap()
}

fn floats(values: &[Option<f64>]) -> ArrayRef {
    Arc::new(Float64Array::from(values.to_vec()))
}

fn placeholder(name: &str, data_type: DataType) -> Expr {
    Expr::Placeholder(Placeholder::new_with_field(
        name.to_string(),
        Some(Arc::new(Field::new(name, data_type, true))),
    ))
}

fn list_f64_scalar(values: Vec<f64>) -> ScalarValue {
    let field = Arc::new(Field::new_list_field(DataType::Float64, true));
    let offsets = OffsetBuffer::from_lengths([values.len()]);
    let list = ListArray::new(field, offsets, Arc::new(Float64Array::from(values)), None);
    ScalarValue::List(Arc::new(list))
}

fn f64_list_type() -> DataType {
    DataType::new_list(DataType::Float64, true)
}

fn params_map<const N: usize>(entries: [(&str, ScalarValue); N]) -> ParamValues {
    ParamValues::Map(
        entries
            .into_iter()
            .map(|(k, v)| (k.trim_start_matches('$').to_string(), v.into()))
            .collect::<HashMap<_, _>>(),
    )
}

async fn rasters(query: &Rasterize, df: DataFrame, width: usize, height: usize) -> Vec<Raster> {
    let plan = query.plan_dataframe(df).unwrap();
    let context = Arc::new(plan.task_ctx());
    let physical = plan.create_physical_plan().await.unwrap();
    let shown = displayable(physical.as_ref()).indent(false).to_string();
    assert!(shown.contains("mode=Partial"), "{shown}");
    query
        .pack(&collect(physical, context).await.unwrap(), width, height)
        .unwrap()
}

/// A plane's cells, with `None` where no row reached.
fn cells(plane: &Float64Array) -> Vec<Option<f64>> {
    plane.iter().collect()
}

/// A count raster matches a direct count of the rows in each cell, 0 where no row lies. Rows
/// outside the domains, and rows without values, count nowhere, and a row at a domain's end
/// counts in the edge cell. An aggregate under aliases counts the same.
#[tokio::test]
async fn a_count_raster_counts_the_rows_in_each_cell() {
    // Cell centers and edges in a 4 × 3 grid over x in [0, 4] and y in [0, 3], and rows outside.
    let xs = [
        Some(0.5),
        Some(0.0),
        Some(4.0),
        Some(3.5),
        Some(3.5),
        Some(1.5),
        Some(-0.1),
        Some(4.1),
        Some(2.5),
        Some(f64::NAN),
        Some(2.5),
        None,
        Some(1.5),
    ];
    let ys = [
        Some(0.5),
        Some(3.0),
        Some(0.0),
        Some(2.5),
        Some(2.5),
        Some(1.5),
        Some(1.0),
        Some(1.0),
        Some(3.1),
        Some(1.0),
        Some(-0.1),
        Some(1.0),
        None,
    ];
    let df = frame(vec![("x", floats(&xs)), ("y", floats(&ys))]);
    let query = Rasterize::new(RasterAxis::from_scale(
        col("x"),
        &LinearScale::configured((0.0, 4.0), (0.0, 1.0)),
        lit(4_i64),
    ))
    .with_y(RasterAxis::from_scale(
        col("y"),
        &LinearScale::configured((0.0, 3.0), (0.0, 1.0)),
        lit(3_i64),
    ))
    .aggregate(count(lit(1)))
    .aggregate(count_all().alias("count"));
    let rasters = rasters(&query, df, 4, 3).await;
    assert_eq!(rasters.len(), 1);
    assert_eq!(rasters[0].planes[1], rasters[0].planes[0]);

    // Row 0 is the top, at y's upper end.
    let mut expected = vec![0.0; 12];
    for (x, y) in xs.iter().zip(ys) {
        if let (Some(x), Some(y)) = (*x, y) {
            if (0.0..=4.0).contains(&x) && (0.0..=3.0).contains(&y) {
                let column = (x.floor() as usize).min(3);
                let row = ((3.0 - y).floor() as usize).min(2);
                expected[row * 4 + column] += 1.0;
            }
        }
    }
    assert_eq!(rasters[0].planes[0].values().to_vec(), expected);
    assert_eq!(rasters[0].planes[0].null_count(), 0);
    assert_eq!(expected.iter().sum::<f64>(), 6.0);
    assert_eq!((rasters[0].width, rasters[0].height), (4, 3));
}

/// Each aggregate fills its own plane, with its literal arguments, its ordering when it takes
/// one, and its filter, and each group gets its own raster. Cells without rows have no value,
/// even in a group after one whose rows reach every cell.
#[tokio::test]
async fn aggregates_fill_planes_and_groups_get_rasters() {
    let df = frame(vec![
        ("x", floats(&[0.5, 0.5, 0.5, 1.5, 2.5, 0.5].map(Some))),
        ("v", floats(&[1.0, 2.0, 6.0, 4.0, 8.0, 10.0].map(Some))),
        ("t", Arc::new(Int64Array::from(vec![3, 1, 2, 1, 5, 0]))),
        (
            "kind",
            Arc::new(StringArray::from(vec!["a", "a", "a", "a", "a", "b"])),
        ),
    ]);
    let by_t = || vec![col("t").sort(true, false)];
    let query = Rasterize::new(RasterAxis::from_scale(
        col("x"),
        &LinearScale::configured((0.0, 3.0), (0.0, 1.0)),
        lit(3_i64),
    ))
    .aggregate(avg(col("v")))
    .aggregate(first_value(col("v"), by_t()))
    // `sum` ignores its rows' order.
    .aggregate(sum(col("v")).order_by(by_t()).build().unwrap())
    .aggregate(approx_percentile_cont(
        col("v").sort(true, false),
        lit(0.5),
        None,
    ))
    .aggregate(count(lit(1)).filter(col("v").gt(lit(2.0))).build().unwrap())
    .group_by(col("kind"));
    let rasters = rasters(&query, df, 3, 1).await;
    let groups: Vec<_> = rasters.iter().map(|raster| raster.group.clone()).collect();
    let kind = |kind: &str| vec![ScalarValue::Utf8(Some(kind.to_string()))];
    assert_eq!(groups, [kind("a"), kind("b")]);
    let planes = |raster: &Raster| raster.planes.iter().map(cells).collect::<Vec<_>>();
    assert_eq!(
        planes(&rasters[0]),
        [
            [Some(3.0), Some(4.0), Some(8.0)],
            [Some(2.0), Some(4.0), Some(8.0)],
            [Some(9.0), Some(4.0), Some(8.0)],
            [Some(2.0), Some(4.0), Some(8.0)],
            [Some(1.0), Some(1.0), Some(1.0)],
        ]
    );
    assert_eq!(
        planes(&rasters[1]),
        [
            [Some(10.0), None, None],
            [Some(10.0), None, None],
            [Some(10.0), None, None],
            [Some(10.0), None, None],
            [Some(1.0), Some(0.0), Some(0.0)],
        ]
    );
}

/// A log scale bins through the scale, so each decade of its domain gets an equal share of the
/// columns, and a query without y bins into one row.
#[tokio::test]
async fn a_log_scale_bins_equal_ratios_into_equal_widths() {
    let xs = [5.0, 50.0, 500.0, 5000.0, 10000.0, 0.5].map(Some);
    let df = frame(vec![("x", floats(&xs))]);
    let query = Rasterize::new(RasterAxis::from_scale(
        col("x"),
        &LogScale::configured((1.0, 10000.0), (0.0, 1.0)),
        lit(4_i64),
    ))
    .aggregate(count(lit(1)));
    let rasters = rasters(&query, df, 4, 1).await;
    assert_eq!(
        cells(&rasters[0].planes[0]),
        [Some(1.0), Some(1.0), Some(1.0), Some(2.0)]
    );
    assert_eq!(rasters[0].height, 1);
}

/// A single `LogicalPlan` planned with `Expr::Placeholder`s for dimensions and domains can be
/// rebound and executed multiple times via `with_param_values` (resize + pan/zoom), preserving
/// column alias names and native Arrow element types.
#[tokio::test]
async fn dynamic_plan_rebinds_placeholders_for_resize_and_pan_zoom() {
    let xs = [0.5, 0.0, 4.0, 3.5, 3.5, 1.5, 2.5].map(Some);
    let ys = [0.5, 3.0, 0.0, 2.5, 2.5, 1.5, 0.5].map(Some);
    let df = frame(vec![("x", floats(&xs)), ("y", floats(&ys))]);
    let ctx = context();
    let input = df.into_unoptimized_plan();

    let x_axis = RasterAxis::new(
        col("x"),
        Arc::new(LinearScale),
        placeholder("$w", DataType::Int64),
    )
    .with_domain(placeholder("$x_dom", f64_list_type()));
    let y_axis = RasterAxis::new(
        col("y"),
        Arc::new(LinearScale),
        placeholder("$h", DataType::Int64),
    )
    .with_domain(placeholder("$y_dom", f64_list_type()));
    let query = Rasterize::new(x_axis)
        .with_y(y_axis)
        .aggregate(count(lit(1)).alias("n"));

    let plan = query.plan(input).unwrap();

    // First run: 4 × 3 over [0, 4] × [0, 3].
    let params1 = params_map([
        ("$w", ScalarValue::Int64(Some(4))),
        ("$h", ScalarValue::Int64(Some(3))),
        ("$x_dom", list_f64_scalar(vec![0.0, 4.0])),
        ("$y_dom", list_f64_scalar(vec![0.0, 3.0])),
    ]);
    let bound1 = plan.clone().with_param_values(params1).unwrap();
    let batches1 = ctx
        .execute_logical_plan(bound1)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    assert_eq!(batches1[0].schema().field(0).name(), "n");
    let lists1 = batches1[0].column(0).as_list::<i32>();
    assert_eq!(lists1.value_type(), DataType::Int64);
    let vals1 = lists1.value(0);
    let ints1 = vals1.as_primitive::<Int64Type>();
    // Row 0 is top (y in [2, 3]), row 2 is bottom (y in [0, 1]).
    assert_eq!(
        ints1.values().to_vec(),
        vec![
            1, 0, 0, 2, // y in [2, 3]
            0, 1, 0, 0, // y in [1, 2)
            1, 0, 1, 1, // y in [0, 1)
        ]
    );

    // Second run: same plan, 2 × 2 zoomed to [2, 4] × [0, 2].
    let params2 = params_map([
        ("$w", ScalarValue::Int64(Some(2))),
        ("$h", ScalarValue::Int64(Some(2))),
        ("$x_dom", list_f64_scalar(vec![2.0, 4.0])),
        ("$y_dom", list_f64_scalar(vec![0.0, 2.0])),
    ]);
    let bound2 = plan.with_param_values(params2).unwrap();
    let batches2 = ctx
        .execute_logical_plan(bound2)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let lists2 = batches2[0].column(0).as_list::<i32>();
    let vals2 = lists2.value(0);
    let ints2 = vals2.as_primitive::<Int64Type>();
    // Points inside [2, 4] × [0, 2]: (4.0, 0.0) -> (col 1, row 1), (2.5, 0.5) -> (col 0, row 1).
    assert_eq!(ints2.values().to_vec(), vec![0, 0, 1, 1]);

    // `pack` works on dynamic plans when passed the resolved dimensions.
    let packed = query.pack(&batches2, 2, 2).unwrap();
    assert_eq!(packed.len(), 1);
    assert_eq!(
        packed[0].planes[0].values().to_vec(),
        vec![0.0, 0.0, 1.0, 1.0]
    );
}

/// Computed dimension expressions over placeholders (such as `round($plot_w * $dpr)`) resolve
/// cleanly at execution time across multiple partitions.
#[tokio::test]
async fn computed_dimension_expressions_over_placeholders() {
    let xs = [0.5, 1.5, 2.5, 3.5].map(Some);
    let df = frame(vec![("x", floats(&xs))]);
    let ctx = context();
    let width_expr = cast(
        round(vec![
            placeholder("$plot_w", DataType::Float64) * placeholder("$dpr", DataType::Float64),
        ]),
        DataType::Int64,
    );
    let x_axis = RasterAxis::new(col("x"), Arc::new(LinearScale), width_expr)
        .with_domain(placeholder("$x_dom", f64_list_type()));
    let plan = Rasterize::new(x_axis)
        .aggregate(count(lit(1)).alias("n"))
        .plan(df.into_unoptimized_plan())
        .unwrap();

    // 2.0 * 2.0 = 4 columns
    let params = params_map([
        ("$plot_w", ScalarValue::Float64(Some(2.0))),
        ("$dpr", ScalarValue::Float64(Some(2.0))),
        ("$x_dom", list_f64_scalar(vec![0.0, 4.0])),
    ]);
    let bound = plan.with_param_values(params).unwrap();
    let batches = ctx
        .execute_logical_plan(bound)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let lists = batches[0].column(0).as_list::<i32>();
    let vals = lists.value(0);
    assert_eq!(
        vals.as_primitive::<Int64Type>().values().to_vec(),
        vec![1, 1, 1, 1]
    );
}

/// Dynamic log scale options (e.g., `base = 10` with `clamp` forced off) round-trip cleanly
/// through `named_struct` and `ScaleUdf`.
#[tokio::test]
async fn dynamic_log_scale_with_options() {
    let xs = [5.0, 50.0, 500.0, 5000.0, 10000.0, 0.5].map(Some);
    let df = frame(vec![("x", floats(&xs))]);
    let ctx = context();
    let x_axis = RasterAxis::new(col("x"), Arc::new(LogScale), lit(4_i64))
        .with_option("base", 10.0.into())
        .with_option("clamp", true.into()) // must be forced off during binning
        .with_domain(placeholder("$x_dom", f64_list_type()));
    let plan = Rasterize::new(x_axis)
        .aggregate(count(lit(1)).alias("n"))
        .plan(df.into_unoptimized_plan())
        .unwrap();
    let bound = plan
        .with_param_values(params_map([(
            "$x_dom",
            list_f64_scalar(vec![1.0, 10000.0]),
        )]))
        .unwrap();
    let batches = ctx
        .execute_logical_plan(bound)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let lists = batches[0].column(0).as_list::<i32>();
    let vals = lists.value(0);
    assert_eq!(
        vals.as_primitive::<Int64Type>().values().to_vec(),
        vec![1, 1, 1, 2]
    );
}

/// When no explicit domain is supplied on a `RasterAxis`, the query auto-fits the domain to the
/// input rows via `avenger-scales`'s `summary_expr` and `fit_expr`.
#[tokio::test]
async fn dynamic_axis_autofits_domain_when_omitted() {
    let xs = [10.0, 15.0, 25.0, 35.0, 50.0].map(Some);
    let df = frame(vec![("x", floats(&xs))]);
    let ctx = context();
    let x_axis = RasterAxis::new(col("x"), Arc::new(LinearScale), lit(4_i64));
    let plan = Rasterize::new(x_axis)
        .aggregate(count(lit(1)).alias("n"))
        .plan(df.into_unoptimized_plan())
        .unwrap();
    let batches = ctx
        .execute_logical_plan(plan)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let lists = batches[0].column(0).as_list::<i32>();
    let vals = lists.value(0);
    // Domain auto-fit to [10, 50] -> bin width 10: [10,20)=2, [20,30)=1, [30,40)=1, [40,50]=1.
    assert_eq!(
        vals.as_primitive::<Int64Type>().values().to_vec(),
        vec![2, 1, 1, 1]
    );
}

/// `plan` preserves native Arrow element types (e.g. `Timestamp(Nanosecond)`, `Int64`) without
/// casting to `Float64`.
#[tokio::test]
async fn plan_preserves_native_arrow_types() {
    let timestamps = Arc::new(TimestampNanosecondArray::from(vec![
        Some(1_000_i64),
        Some(2_000),
        Some(3_000),
        Some(4_000),
    ]));
    let df = frame(vec![
        ("x", floats(&[0.2, 0.8, 1.5, 1.2].map(Some))),
        ("ts", timestamps),
    ]);
    let ctx = context();
    let x_axis = RasterAxis::new(col("x"), Arc::new(LinearScale), lit(2_i64))
        .with_domain(lit(list_f64_scalar(vec![0.0, 2.0])));
    let plan = Rasterize::new(x_axis)
        .aggregate(first_value(col("ts"), vec![col("x").sort(true, false)]).alias("first_ts"))
        .aggregate(count(lit(1)).alias("n"))
        .plan(df.into_unoptimized_plan())
        .unwrap();
    let batches = ctx
        .execute_logical_plan(plan)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let ts_lists = batches[0].column(0).as_list::<i32>();
    assert_eq!(
        ts_lists.value_type(),
        DataType::Timestamp(TimeUnit::Nanosecond, None)
    );
    let ts_vals = ts_lists.value(0);
    assert_eq!(
        ts_vals
            .as_primitive::<TimestampNanosecondType>()
            .values()
            .to_vec(),
        vec![1_000, 4_000]
    );
    let count_lists = batches[0].column(1).as_list::<i32>();
    assert_eq!(count_lists.value_type(), DataType::Int64);
}

/// Zero dimensions emit empty lists `[]`, NULL dimensions emit NULL lists, negative dimensions
/// fail, and exceeding `max_cells` fails.
#[tokio::test]
async fn dynamic_dimension_edge_cases() {
    let xs = [0.5, 1.5].map(Some);
    let kinds = Arc::new(StringArray::from(vec!["a", "b"]));
    let ctx = context();

    let build = |grouped: bool, max_cells: Option<usize>| {
        let df = frame(vec![("x", floats(&xs)), ("kind", kinds.clone())]);
        let x_axis = RasterAxis::new(
            col("x"),
            Arc::new(LinearScale),
            placeholder("$w", DataType::Int64),
        )
        .with_domain(lit(list_f64_scalar(vec![0.0, 2.0])));
        let mut query = Rasterize::new(x_axis).aggregate(count(lit(1)).alias("n"));
        if grouped {
            query = query.group_by(col("kind"));
        }
        if let Some(limit) = max_cells {
            query = query.with_max_cells(limit);
        }
        query.plan(df.into_unoptimized_plan()).unwrap()
    };

    for grouped in [false, true] {
        // width = 0 -> empty list []
        let zero = build(grouped, None)
            .with_param_values(params_map([("$w", ScalarValue::Int64(Some(0)))]))
            .unwrap();
        let batches = ctx
            .execute_logical_plan(zero)
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        let col_idx = usize::from(grouped);
        let lists = batches[0].column(col_idx).as_list::<i32>();
        for row in 0..lists.len() {
            assert!(!lists.is_null(row));
            assert_eq!(lists.value(row).len(), 0);
        }

        // width = NULL -> NULL list
        let null = build(grouped, None)
            .with_param_values(params_map([("$w", ScalarValue::Int64(None))]))
            .unwrap();
        let batches = ctx
            .execute_logical_plan(null)
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        let lists = batches[0].column(col_idx).as_list::<i32>();
        for row in 0..lists.len() {
            assert!(lists.is_null(row));
        }
    }

    // Negative width -> execution error
    let neg = build(false, None)
        .with_param_values(params_map([("$w", ScalarValue::Int64(Some(-1)))]))
        .unwrap();
    let err = ctx
        .execute_logical_plan(neg)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap_err();
    assert!(err.to_string().contains("non-negative"), "{err}");

    // Exceeding max_cells -> execution error
    let over = build(false, Some(4))
        .with_param_values(params_map([("$w", ScalarValue::Int64(Some(5)))]))
        .unwrap();
    let err = ctx
        .execute_logical_plan(over)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap_err();
    assert!(err.to_string().contains("exceeds maximum"), "{err}");
}

/// When all input rows are filtered out across partitions, ungrouped queries still emit a full
/// `width * height` grid of empty-cell values (`0` for `count`, `NULL` for `avg`), and grouped
/// queries emit 0 rows.
#[tokio::test]
async fn empty_input_emits_full_grid_ungrouped_and_zero_rows_grouped() {
    let df = frame(vec![
        ("x", floats(&[0.5, 1.5, 2.5].map(Some))),
        ("v", floats(&[10.0, 20.0, 30.0].map(Some))),
        ("kind", Arc::new(StringArray::from(vec!["a", "b", "c"]))),
    ]);
    let ctx = context();
    let filtered = LogicalPlanBuilder::from(df.into_unoptimized_plan())
        .filter(col("x").gt(lit(100.0)))
        .unwrap()
        .build()
        .unwrap();

    let x_axis = RasterAxis::new(col("x"), Arc::new(LinearScale), lit(3_i64))
        .with_domain(lit(list_f64_scalar(vec![0.0, 3.0])));
    let y_axis = RasterAxis::new(col("x"), Arc::new(LinearScale), lit(2_i64))
        .with_domain(lit(list_f64_scalar(vec![0.0, 3.0])));
    let ungrouped = Rasterize::new(x_axis.clone())
        .with_y(y_axis.clone())
        .aggregate(count(lit(1)).alias("n"))
        .aggregate(avg(col("v")).alias("mean"))
        .plan(filtered.clone())
        .unwrap();
    let batches = ctx
        .execute_logical_plan(ungrouped)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let counts = batches[0].column(0).as_list::<i32>().value(0);
    assert_eq!(
        counts.as_primitive::<Int64Type>().values().to_vec(),
        vec![0; 6]
    );
    let means = batches[0].column(1).as_list::<i32>().value(0);
    assert_eq!(means.len(), 6);
    assert_eq!(means.null_count(), 6);

    let grouped = Rasterize::new(x_axis)
        .with_y(y_axis)
        .aggregate(count(lit(1)).alias("n"))
        .group_by(col("kind"))
        .plan(filtered)
        .unwrap();
    let batches = ctx
        .execute_logical_plan(grouped)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let total_rows: usize = batches.iter().map(RecordBatch::num_rows).sum();
    assert_eq!(total_rows, 0);
}

/// Dimension expressions that depend on input columns are rejected.
#[tokio::test]
async fn column_dependent_dimensions_are_rejected() {
    let df = frame(vec![
        ("x", floats(&[0.5, 1.5].map(Some))),
        ("w", Arc::new(Int64Array::from(vec![4, 4])) as ArrayRef),
    ]);
    let ctx = context();
    let plan = Rasterize::new(
        RasterAxis::new(col("x"), Arc::new(LinearScale), col("w"))
            .with_domain(lit(list_f64_scalar(vec![0.0, 4.0]))),
    )
    .aggregate(count(lit(1)).alias("n"))
    .plan(df.into_unoptimized_plan())
    .unwrap();
    let err = ctx
        .execute_logical_plan(plan)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("must not depend on input columns"),
        "{err}"
    );
}

/// `RasterAxis::domain_fit` + `Rasterize::aggregate_exprs` hoist temporal (`TimeScale`) and
/// numeric (`LinearScale`) auto-fit summaries into one 1-row aggregate, and `Rasterize::plan`
/// produces the same auto-fitted raster directly.
#[tokio::test]
async fn temporal_autofit_and_domain_fit_with_aggregate_exprs() {
    use avenger_scales::scales::time::TimeScale;

    let ts = Arc::new(
        arrow::array::TimestampMicrosecondArray::from(vec![
            Some(0_i64),
            Some(1_000_000),
            Some(2_500_000),
            Some(4_000_000),
        ])
        .with_timezone("UTC"),
    );
    let df = frame(vec![
        ("t", ts as ArrayRef),
        ("y", floats(&[0.5, 1.5, 1.5, 2.5].map(Some))),
    ]);
    let ctx = context();
    let input = df.into_unoptimized_plan();

    // 1. Hoisted `domain_fit` + `aggregate_exprs()` with explicit domain columns.
    let x_axis = RasterAxis::new(col("t"), Arc::new(TimeScale), lit(4_i64));
    let y_axis = RasterAxis::new(col("y"), Arc::new(LinearScale), lit(2_i64));
    let x_fit = x_axis.domain_fit(input.schema(), col("__sx")).unwrap();
    let y_fit = y_axis.domain_fit(input.schema(), col("__sy")).unwrap();
    let fit_plan = LogicalPlanBuilder::from(input.clone())
        .aggregate(
            Vec::<Expr>::new(),
            vec![x_fit.summary.alias("__sx"), y_fit.summary.alias("__sy")],
        )
        .unwrap()
        .project(vec![
            x_fit.domain.alias("x_domain"),
            y_fit.domain.alias("y_domain"),
        ])
        .unwrap()
        .build()
        .unwrap();

    // Unconfigured axes must be rejected by `aggregate_exprs`.
    assert!(Rasterize::new(x_axis.clone())
        .aggregate(count(lit(1)))
        .aggregate_exprs()
        .is_err());

    let query = Rasterize::new(x_axis.clone().with_domain(col("x_domain")))
        .with_y(y_axis.clone().with_domain(col("y_domain")))
        .aggregate(count(lit(1)).alias("n"));
    let mut agg_exprs = query.aggregate_exprs().unwrap();
    assert_eq!(agg_exprs.len(), 1);
    assert!(matches!(agg_exprs[0], Expr::AggregateFunction(_)));

    let plan = LogicalPlanBuilder::from(fit_plan.clone())
        .cross_join(input.clone())
        .unwrap()
        .aggregate(Vec::<Expr>::new(), vec![agg_exprs.remove(0).alias("n")])
        .unwrap()
        .cross_join(fit_plan)
        .unwrap()
        .project(vec![col("x_domain"), col("y_domain"), col("n")])
        .unwrap()
        .build()
        .unwrap();
    let batches = ctx
        .execute_logical_plan(plan)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();

    let x_dom = batches[0].column(0).as_list::<i32>();
    assert_eq!(
        x_dom.value_type(),
        DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into()))
    );
    let x_vals = x_dom
        .value(0)
        .as_primitive::<arrow::datatypes::TimestampMicrosecondType>()
        .values()
        .to_vec();
    assert_eq!(x_vals, vec![0, 4_000_000]);

    let y_dom = batches[0].column(1).as_list::<i32>();
    assert_eq!(y_dom.value_type(), DataType::Float64);
    let y_vals = y_dom
        .value(0)
        .as_primitive::<arrow::datatypes::Float64Type>()
        .values()
        .to_vec();
    assert_eq!(y_vals, vec![0.5, 2.5]);

    let counts = batches[0].column(2).as_list::<i32>().value(0);
    // 4 × 2 grid over t in [0, 4s], y in [0.5, 2.5]:
    // row 0 (top, y in [1.5, 2.5]): (t=4s, y=2.5)->col 3
    // row 1 (bottom, y in [0.5, 1.5]): (t=0s, y=0.5)->col 0, (t=1s, y=1.5)->col 1, (t=2.5s, y=1.5)->col 2
    assert_eq!(
        counts.as_primitive::<Int64Type>().values().to_vec(),
        vec![0, 0, 0, 1, 1, 1, 1, 0]
    );

    // 2. Direct `Rasterize::plan` with auto-fitted `TimeScale` + `LinearScale`.
    let direct = Rasterize::new(x_axis)
        .with_y(y_axis)
        .aggregate(count(lit(1)).alias("n"))
        .plan(input)
        .unwrap();
    let direct_batches = ctx
        .execute_logical_plan(direct)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let direct_counts = direct_batches[0].column(0).as_list::<i32>().value(0);
    assert_eq!(
        direct_counts.as_primitive::<Int64Type>().values().to_vec(),
        vec![0, 0, 0, 1, 1, 1, 1, 0]
    );
}

#[tokio::test]
async fn rasterize_geo_scales_wrap_antimeridian_and_filter_poles() {
    use avenger_scales::scales::geo::{
        LongitudeScale, MercatorLatScale, MillerLatScale, SinLatScale, MERCATOR_MAX_LAT,
    };

    let ctx = SessionContext::new();
    let schema = Arc::new(arrow::datatypes::Schema::new(vec![
        Field::new("lon", DataType::Float64, false),
        Field::new("lat", DataType::Float64, false),
    ]));
    // Points straddling the antimeridian (175° and -175°) plus a polar point (89°).
    let batch = RecordBatch::try_new(
        schema.clone(),
        vec![
            Arc::new(Float64Array::from(vec![175.0, -175.0, 145.0, 0.0])),
            Arc::new(Float64Array::from(vec![10.0, 10.0, -20.0, 89.0])),
        ],
    )
    .unwrap();
    let table_name = "geo_pts";
    ctx.register_batch(table_name, batch).unwrap();
    let df = ctx.table(table_name).await.unwrap();
    let input = df.logical_plan().clone();

    // LongitudeScale without explicit `wrap_center` centers on domain midpoint (180.0).
    let x_dom = list_f64(vec![140.0, 220.0]);
    let y_dom = list_f64(vec![-MERCATOR_MAX_LAT, MERCATOR_MAX_LAT]);
    let x_axis =
        RasterAxis::new(col("lon"), Arc::new(LongitudeScale), lit(4_i64)).with_domain(x_dom);
    let y_axis =
        RasterAxis::new(col("lat"), Arc::new(MercatorLatScale), lit(2_i64)).with_domain(y_dom);
    let plan = Rasterize::new(x_axis)
        .with_y(y_axis)
        .aggregate(count(lit(1)).alias("n"))
        .plan(input.clone())
        .unwrap();
    let batches = ctx
        .execute_logical_plan(plan)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let counts = batches[0]
        .column(0)
        .as_list::<i32>()
        .value(0)
        .as_primitive::<Int64Type>()
        .values()
        .to_vec();
    // 4 cols over [140, 220] -> [140..160), [160..180), [180..200), [200..220].
    // 2 rows (top lat >= 0, bottom lat < 0):
    //   175° -> col 1 top, -175° (wraps to 185°) -> col 2 top, 145° -> col 0 bottom.
    //   (0°, 89°) is outside MERCATOR_MAX_LAT and excluded.
    assert_eq!(counts, vec![0, 1, 1, 0, 1, 0, 0, 0]);

    // Auto-fitted MercatorLatScale ignores the polar row (89.0) and stays in [-MERCATOR_MAX_LAT, MERCATOR_MAX_LAT].
    let fit = RasterAxis::new(col("lat"), Arc::new(MercatorLatScale), lit(4_i64))
        .domain_fit(input.schema(), col("__s"))
        .unwrap();
    let fit_plan = LogicalPlanBuilder::from(input.clone())
        .aggregate(Vec::<Expr>::new(), vec![fit.summary.alias("__s")])
        .unwrap()
        .project(vec![fit.domain.alias("dom")])
        .unwrap()
        .build()
        .unwrap();
    let fit_batches = ctx
        .execute_logical_plan(fit_plan)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let fitted = fit_batches[0]
        .column(0)
        .as_list::<i32>()
        .value(0)
        .as_primitive::<arrow::datatypes::Float64Type>()
        .values()
        .to_vec();
    assert!(
        (fitted[0] - (-20.0)).abs() < 1e-4 && (fitted[1] - 10.0).abs() < 1e-4,
        "{fitted:?}"
    );

    // Smoke-test MillerLatScale and SinLatScale binning.
    for lat_scale in [
        Arc::new(MillerLatScale) as Arc<dyn avenger_scales::scales::ScaleImpl>,
        Arc::new(SinLatScale) as Arc<dyn avenger_scales::scales::ScaleImpl>,
    ] {
        let p = Rasterize::new(
            RasterAxis::new(col("lon"), Arc::new(LongitudeScale), lit(4_i64))
                .with_domain(list_f64(vec![-180.0, 180.0])),
        )
        .with_y(
            RasterAxis::new(col("lat"), lat_scale, lit(2_i64))
                .with_domain(list_f64(vec![-90.0, 90.0])),
        )
        .aggregate(count(lit(1)).alias("n"))
        .plan(input.clone())
        .unwrap();
        let b = ctx
            .execute_logical_plan(p)
            .await
            .unwrap()
            .collect()
            .await
            .unwrap();
        let total: i64 = b[0]
            .column(0)
            .as_list::<i32>()
            .value(0)
            .as_primitive::<Int64Type>()
            .values()
            .iter()
            .sum();
        assert_eq!(total, 4);
    }
}

fn list_f64(values: Vec<f64>) -> Expr {
    let arr: arrow::array::ArrayRef = Arc::new(arrow::array::Float64Array::from(values));
    let field = Arc::new(Field::new_list_field(DataType::Float64, true));
    let offsets = arrow::buffer::OffsetBuffer::from_lengths([arr.len()]);
    let list = arrow::array::ListArray::new(field, offsets, arr, None);
    lit(datafusion::common::ScalarValue::List(Arc::new(list)))
}
