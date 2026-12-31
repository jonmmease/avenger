//! End-to-end tests for channel-wrapper forwarding on `MEASURE<T>` parameters, caller-over-default
//! `scale`/`axis`/`legend` option merging, `rasterize(...)` scale/domain inheritance, runtime-NULL
//! `x_domain` fallback, and `mark_raster` event `domain.<id>.{x, y}` typing.

use crate::pass;

use std::sync::Arc;

use arrow::array::{AsArray, Float64Array, RecordBatch, StringArray, TimestampMicrosecondArray};
use arrow::datatypes::{DataType, Field, Float64Type, Int64Type, Schema, TimeUnit};
use avenger_chart::{
    charts_from_arrow,
    proto::{
        scale::{Domain, Range, Type as ScaleType},
        Channel,
    },
    Decode,
};
use avenger_sql::catalog::MemoryCatalog;
use datafusion::datasource::MemTable;
use pass::{analysis_in, run_in, session};

fn catalog_with(name: &str, batch: RecordBatch) -> MemoryCatalog {
    let table = Arc::new(MemTable::try_new(batch.schema(), vec![vec![batch]]).unwrap());
    pass::catalog().with_table(&[name], table)
}

fn points_batch() -> RecordBatch {
    RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("x", DataType::Float64, true),
            Field::new("y", DataType::Float64, true),
            Field::new("temp", DataType::Float64, true),
            Field::new(
                "ts",
                DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into())),
                true,
            ),
            Field::new("grp", DataType::Utf8, true),
        ])),
        vec![
            Arc::new(Float64Array::from(vec![1.0, 2.0, 10.0, 100.0])),
            Arc::new(Float64Array::from(vec![0.0, 1.0, 2.0, 3.0])),
            Arc::new(Float64Array::from(vec![10.0, 20.0, 30.0, 40.0])),
            Arc::new(
                TimestampMicrosecondArray::from(vec![1_000_000, 2_000_000, 3_000_000, 4_000_000])
                    .with_timezone("UTC"),
            ),
            Arc::new(StringArray::from(vec!["a", "a", "b", "b"])),
        ],
    )
    .unwrap()
}

fn first_chart(batch: &RecordBatch, col: &str) -> avenger_chart::Chart {
    let arr = batch.column_by_name(col).expect("chart column");
    let charts = charts_from_arrow(arr, Decode::Auto).unwrap();
    charts[0].as_ref().expect("chart").clone()
}

fn error_msgs(catalog: &MemoryCatalog, sql: &str) -> Vec<String> {
    analysis_in(catalog, sql)
        .diagnostics
        .into_iter()
        .map(|d| d.message)
        .collect()
}

#[tokio::test]
async fn measure_param_channel_wrapper_forwards_through_rasterize() {
    let catalog = catalog_with("pts", points_batch());
    let comp = "
CREATE COMPONENT shaded(
    x FLOAT64,
    y FLOAT64,
    fill MEASURE<ANY TYPE> DEFAULT COUNT(*),
)
BEGIN
    FROM GROUP ROWS
    |> AGGREGATE
        rasterize(AGG(fill), x => x, width => 4, x_domain => [0.0, 100.0],
                  y => y, height => 2, y_domain => [0.0, 4.0]) AS r
    |> AGGREGATE mark_raster(
        r,
        fill => fill(r, scale => scale(type => 'symlog')),
        zero_transparent => TRUE
    ) AS chart;
END;
";

    // Caller supplies range + legend title while body supplies default type => 'symlog'.
    let batches = run_in(
        &session(),
        &catalog,
        &format!(
            "{comp}\nFROM pts |> AGGREGATE shaded(
                x, y,
                fill => fill(AVG(temp), scale => scale(range => 'viridis'), legend => title('Mean Temp'))
            ) AS chart"
        ),
    )
    .await
    .unwrap();
    let chart = first_chart(&batches[0], "chart");
    let resolved = chart.resolve();
    let fill_group = resolved
        .scales
        .iter()
        .find(|s| s.channel == Channel::Fill)
        .expect("fill scale");
    assert!(
        matches!(fill_group.spec.r#type, Some(ScaleType::Symlog(_))),
        "expected default symlog preserved, got {:?}",
        fill_group.spec.r#type
    );
    assert!(
        matches!(fill_group.spec.range, Some(Range::Scheme(ref s)) if s == "viridis"),
        "expected caller scheme viridis, got {:?}",
        fill_group.spec.range
    );
    let legend_title = fill_group
        .legend
        .as_ref()
        .and_then(|l| l.title.as_ref())
        .map(|t| t.text.as_str());
    assert_eq!(legend_title, Some("Mean Temp"));

    // Caller overrides default scale type ('symlog' -> 'linear').
    let batches = run_in(
        &session(),
        &catalog,
        &format!(
            "{comp}\nFROM pts |> AGGREGATE shaded(
                x, y,
                fill => fill(AVG(temp), scale => scale(type => 'linear'))
            ) AS chart"
        ),
    )
    .await
    .unwrap();
    let chart = first_chart(&batches[0], "chart");
    let fill_group = chart
        .resolve()
        .scales
        .into_iter()
        .find(|s| s.channel == Channel::Fill)
        .expect("fill scale");
    assert!(
        matches!(fill_group.spec.r#type, Some(ScaleType::Linear(_))),
        "expected caller linear override, got {:?}",
        fill_group.spec.r#type
    );

    // Passing `axis` on `fill` reports a clear misfit error.
    let errs = error_msgs(
        &catalog,
        &format!(
            "{comp}\nFROM pts |> AGGREGATE shaded(
                x, y,
                fill => fill(AVG(temp), axis => title('Bad'))
            ) AS chart"
        ),
    );
    assert!(
        errs.iter()
            .any(|m| m.contains("axis") && m.contains("fill")),
        "expected axis misfit on fill, got {errs:?}"
    );
}

#[tokio::test]
async fn caller_explicit_domain_clears_default_zero_and_works_dynamically() {
    let catalog = catalog_with("pts", points_batch());
    let comp = "
CREATE COMPONENT boxed(x FLOAT64, y FLOAT64)
BEGIN
    FROM GROUP ROWS
    |> AGGREGATE mark_symbol(
        x => x(x, scale => scale(zero => FALSE)),
        y => y(y, scale => scale(zero => FALSE))
    ) AS chart;
END;
";

    // Constant explicit domain clears default `zero => FALSE`.
    let batches = run_in(
        &session(),
        &catalog,
        &format!(
            "{comp}\nFROM pts |> AGGREGATE boxed(x => x(x, scale => scale(domain => [1.0, 10.0])), y => y) AS chart"
        ),
    )
    .await
    .unwrap();
    let chart = first_chart(&batches[0], "chart");
    let x_group = chart
        .resolve()
        .scales
        .into_iter()
        .find(|s| s.channel == Channel::X)
        .expect("x scale");
    assert!(matches!(x_group.spec.domain, Some(Domain::Explicit(_))));
    assert_eq!(x_group.spec.zero, None);

    // Dynamic DECLARE variable inside explicit domain merged over `zero => FALSE`.
    let batches = run_in(
        &session(),
        &catalog,
        &format!(
            "DECLARE lo FLOAT64 DEFAULT 2.0;\nDECLARE hi FLOAT64 DEFAULT 50.0;\n{comp}\n\
             FROM pts |> AGGREGATE boxed(x => x(x, scale => scale(domain => [lo, hi])), y => y) AS chart"
        ),
    )
    .await
    .unwrap();
    let chart = first_chart(&batches[0], "chart");
    let x_group = chart
        .resolve()
        .scales
        .into_iter()
        .find(|s| s.channel == Channel::X)
        .expect("x scale");
    assert!(matches!(x_group.spec.domain, Some(Domain::Explicit(_))));
    assert_eq!(x_group.spec.zero, None);
}

#[tokio::test]
async fn aggregate_function_rasterize_inherits_scale_and_domain_and_null_domain_autofits() {
    let catalog = catalog_with("pts", points_batch());
    let sql = "
CREATE AGGREGATE FUNCTION binned_scale(x FLOAT64)
AS ((
    FROM GROUP ROWS
    |> EXTEND CAST(x AS FLOAT64) AS xn
    |> AGGREGATE
        rasterize(COUNT(*), x => xn, width => 2, x_domain => NULL, x_scale => NULL) AS r
    |> SELECT AS STRUCT r.x_scale.type AS st, r.x_scale.base AS sb, r.x_domain AS d, r.values AS v
));
FROM pts
|> AGGREGATE binned_scale(x => x(x, scale => scale(type => log(base => 2), domain => [1.0, 100.0]))) AS res
|> SELECT res.st, res.sb, res.d, res.v;
";
    let batches = run_in(&session(), &catalog, sql).await.unwrap();
    let st = batches[0].column_by_name("st").unwrap().as_string_view();
    assert_eq!(st.value(0), "log");
    let sb = batches[0]
        .column_by_name("sb")
        .unwrap()
        .as_primitive::<Float64Type>();
    assert_eq!(sb.value(0), 2.0);
    let d = batches[0]
        .column_by_name("d")
        .unwrap()
        .as_list::<i32>()
        .value(0);
    let d = d.as_primitive::<Float64Type>();
    assert_eq!(d.values(), &[1.0, 100.0]);
    let v = batches[0]
        .column_by_name("v")
        .unwrap()
        .as_list::<i32>()
        .value(0);
    let v = v.as_primitive::<Int64Type>();
    assert_eq!(v.values(), &[2, 2]);

    // Literal NULL x_domain auto-fits cleanly.
    let sql_autofit = "
FROM pts
|> AGGREGATE rasterize(COUNT(*), x => x, width => 2, x_domain => NULL, x_scale => NULL) AS r
|> SELECT r.x_scale.type AS st, r.x_domain AS d, r.values AS v;
";
    let batches = run_in(&session(), &catalog, sql_autofit).await.unwrap();
    let st = batches[0].column_by_name("st").unwrap().as_string_view();
    assert_eq!(st.value(0), "linear");
    let d = batches[0]
        .column_by_name("d")
        .unwrap()
        .as_list::<i32>()
        .value(0);
    let d = d.as_primitive::<Float64Type>();
    assert_eq!(d.values(), &[1.0, 100.0]);
}

#[test]
fn mark_raster_event_domain_unwraps_timestamp_axis() {
    let catalog = catalog_with("pts", points_batch());
    for mark_call in [
        "mark_raster(r, id => 'raster')",
        "mark_raster(r, x => x(r.x_domain), id => 'raster')",
    ] {
        let sql = format!(
            "
FROM pts
|> AGGREGATE rasterize(COUNT(*), x => ts, width => 2, y => y, height => 2) AS r
|> AGGREGATE {mark_call} AS chart;
DECLARE x0 TIMESTAMP;
SET x0 = (
    FROM STREAM_NEW(avenger.events)
    |> WHERE event.type = 'viewport'
    |> SELECT domain.raster.x[SAFE_OFFSET(0)]
    |> LIMIT 1
);
"
        );
        let analysis = analysis_in(&catalog, &sql);
        assert!(
            analysis.diagnostics.is_empty(),
            "{mark_call}: {:?}",
            analysis.diagnostics
        );
        let mark = analysis
            .event_marks
            .iter()
            .find(|m| m.id == "raster")
            .expect("event mark raster");
        let x_ty = mark
            .positions
            .iter()
            .find(|(ch, _)| ch == "x")
            .map(|(_, ty)| ty.clone())
            .expect("x position");
        assert!(
            matches!(x_ty, DataType::Timestamp(..)),
            "{mark_call}: expected Timestamp for domain.raster.x element, got {x_ty:?}"
        );
    }
}

#[tokio::test]
async fn raster_domain_fields_propagate_axis_records_for_layered_anchor() {
    let catalog = catalog_with("pts", points_batch());
    let comp = "
CREATE COMPONENT anchored(x FLOAT64, y FLOAT64)
BEGIN
    FROM GROUP ROWS
    |> AGGREGATE
        rasterize(COUNT(*), x => x, width => 4, x_domain => [0.0, 100.0],
                  y => y, height => 2, y_domain => [0.0, 4.0]) AS r,
        MIN(x) AS x0,
        MAX(x) AS x1,
        MIN(y) AS y0,
        MAX(y) AS y1
    |> AGGREGATE layer(
        mark_rect(
            x => x(x0, scale => scale(zero => FALSE)),
            x2 => x1,
            y => y(y0, scale => scale(zero => FALSE)),
            y2 => y1,
            fill => value('transparent'),
            opacity => value(0),
            interactive => FALSE
        ),
        mark_raster(
            r,
            x => x(r.x_domain, scale => scale(zero => FALSE)),
            y => y(r.y_domain, scale => scale(zero => FALSE))
        )
    ) AS chart;
END;
";
    // Explicit domain + title from caller merges cleanly across anchor and raster.
    let batches = run_in(
        &session(),
        &catalog,
        &format!(
            "{comp}\nFROM pts |> AGGREGATE anchored(
                x => x(x, scale => scale(domain => [1.0, 100.0]), axis => title('X Axis')),
                y => y
            ) AS chart"
        ),
    )
    .await
    .unwrap();
    let chart = first_chart(&batches[0], "chart");
    let x_group = chart
        .resolve()
        .scales
        .into_iter()
        .find(|s| s.channel == Channel::X)
        .expect("x scale");
    assert!(matches!(x_group.spec.domain, Some(Domain::Explicit(_))));
    let title = x_group
        .axis
        .as_ref()
        .and_then(|a| a.title.as_ref())
        .map(|t| t.text.as_str());
    assert_eq!(title, Some("X Axis"));

    // Default bare column preserves single axis title `x` (never `r.x_domain`).
    let batches = run_in(
        &session(),
        &catalog,
        &format!("{comp}\nFROM pts |> AGGREGATE anchored(x => x, y => y) AS chart"),
    )
    .await
    .unwrap();
    let chart = first_chart(&batches[0], "chart");
    let resolved = chart.resolve();
    let x_group = resolved
        .scales
        .iter()
        .find(|s| s.channel == Channel::X)
        .expect("x scale");
    let titles: Vec<_> = x_group
        .members
        .iter()
        .filter_map(|m| {
            resolved.tree.layers[m.layer]
                .layer
                .mark()
                .and_then(|mark| mark.encoding(m.channel))
                .and_then(|e| e.title.as_deref())
        })
        .collect();
    assert_eq!(titles, vec!["Minimum of x", "x"]);
}
