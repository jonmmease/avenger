//! Deferred `tooltip(content => hit -> ...)` compiler tests.

mod pass;

use avenger_chart::{charts_from_arrow, proto, Chart, Decode};
use avenger_sql::catalog::MemoryCatalog;
use datafusion::arrow::array::{ArrayRef, Float64Array, StringArray};
use datafusion::arrow::datatypes::{DataType, Field, Schema};
use datafusion::arrow::record_batch::RecordBatch;
use datafusion::common::ParamValues;
use datafusion::datasource::MemTable;
use std::collections::HashMap;
use std::sync::Arc;

fn products_batch() -> RecordBatch {
    let schema = Arc::new(Schema::new(vec![
        Field::new("product", DataType::Utf8, false),
        Field::new("sales", DataType::Float64, false),
        Field::new("secret", DataType::Utf8, false),
    ]));
    RecordBatch::try_new(
        schema,
        vec![
            Arc::new(StringArray::from(vec!["Atlas", "Cedar"])),
            Arc::new(Float64Array::from(vec![10.0, 20.0])),
            Arc::new(StringArray::from(vec!["s1", "s2"])),
        ],
    )
    .unwrap()
}

fn history_batch() -> RecordBatch {
    let schema = Arc::new(Schema::new(vec![
        Field::new("product", DataType::Utf8, false),
        Field::new("day", DataType::Float64, false),
        Field::new("value", DataType::Float64, false),
    ]));
    RecordBatch::try_new(
        schema,
        vec![
            Arc::new(StringArray::from(vec!["Atlas", "Atlas", "Cedar", "Cedar"])),
            Arc::new(Float64Array::from(vec![1.0, 2.0, 1.0, 2.0])),
            Arc::new(Float64Array::from(vec![5.0, 8.0, 3.0, 9.0])),
        ],
    )
    .unwrap()
}

fn mem_table(batch: RecordBatch) -> Arc<MemTable> {
    Arc::new(MemTable::try_new(batch.schema(), vec![vec![batch]]).unwrap())
}

fn catalog() -> MemoryCatalog {
    MemoryCatalog::new()
        .with_table(&["products"], mem_table(products_batch()))
        .with_table(&["history"], mem_table(history_batch()))
}

fn analyze(sql: &str) -> avenger_sql::analysis::Analysis {
    pass::analysis_in(&catalog(), sql)
}

fn tooltip_of(chart: &Chart) -> proto::Tooltip {
    let plot = match chart
        .message()
        .root
        .as_ref()
        .unwrap()
        .node
        .as_ref()
        .unwrap()
    {
        proto::node::Node::Plot(p) => p,
        other => panic!("expected Plot, got {other:?}"),
    };
    let layers = match plot.coord.as_ref().unwrap() {
        proto::plot::Coord::Cartesian(c) => &c.layers,
        other => panic!("expected Cartesian, got {other:?}"),
    };
    for tool in &layers[0].tools {
        if let Some(proto::layer_tool::Kind::Tooltip(t)) = &tool.kind {
            return t.clone();
        }
    }
    for tool in &plot.tools {
        if let Some(proto::tool::Kind::Tooltip(t)) = &tool.kind {
            return t.clone();
        }
    }
    panic!("no tooltip found on chart");
}

#[tokio::test]
async fn tooltip_capture_and_internal_flag_on_row_preserving_mark() {
    let sql = "
IMPORT MODULE avenger.tools;
CREATE COMPONENT spark(p STRING NOT AGGREGATE)
BEGIN
    FROM history
    |> WHERE product = p
    |> AGGREGATE mark_line(x => day, y => value, width => 120, height => 60) AS chart;
END;
FROM products
|> AGGREGATE mark_symbol(
    x => sales,
    y => sales,
    tools => [tools.tooltip(content => hit -> spark(hit.data.product))],
) AS chart;
";
    let analysis = analyze(sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "unexpected diagnostics: {:?}",
        analysis.diagnostics
    );
    assert_eq!(analysis.tooltips.len(), 1);
    let tip = &analysis.tooltips[0];
    assert_eq!(tip.slot, 0);
    assert_eq!(tip.captures.len(), 1);
    assert_eq!(tip.captures[0].0, "product");
    assert_eq!(tip.captures[0].1, "$__tooltip_0_0");

    // Verify the compiled chart has Tooltip.content with internal = true on `product`.
    let ctx = pass::session();
    ctx.register_batch("products", products_batch()).unwrap();
    ctx.register_batch("history", history_batch()).unwrap();
    let batches = pass::run_in(&ctx, &catalog(), sql)
        .await
        .unwrap_or_else(|e| panic!("run failed: {e:?}"));
    let col: &ArrayRef = batches[0].column_by_name("chart").unwrap();
    let chart = charts_from_arrow(col, Decode::Auto)
        .unwrap()
        .remove(0)
        .unwrap();
    let proto_tip = tooltip_of(&chart);
    let content = proto_tip.content.expect("tooltip content");
    assert_eq!(content.slot, 0);
    assert_eq!(content.captures.len(), 1);
    assert_eq!(content.captures[0].column, "product");
    assert_eq!(content.captures[0].param, "$__tooltip_0_0");
    assert!(
        content.captures[0].internal,
        "hidden capture column should be marked internal"
    );

    // Execute the deferred tooltip plan with ParamValues bound for "Atlas".
    let mut params = HashMap::new();
    params.insert(
        "__tooltip_0_0".to_string(),
        datafusion::common::ScalarValue::Utf8(Some("Atlas".to_string())),
    );
    let df = ctx
        .execute_logical_plan(
            tip.plan
                .clone()
                .with_param_values(ParamValues::from(params))
                .unwrap(),
        )
        .await
        .unwrap();
    let out = df.collect().await.unwrap();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].num_rows(), 1);
    let tip_chart = charts_from_arrow(out[0].column(0), Decode::Auto)
        .unwrap()
        .remove(0)
        .unwrap();
    assert_eq!(tip_chart.tables().len(), 1);
    assert_eq!(tip_chart.tables()[0].num_rows(), 2);
}

#[test]
fn tooltip_open_struct_captures_only_required_fields() {
    let sql = "
IMPORT MODULE avenger.tools;
CREATE COMPONENT product_details(d STRUCT<product STRING, sales FLOAT64> NOT AGGREGATE)
BEGIN
    FROM history
    |> WHERE product = d.product
    |> AGGREGATE mark_line(x => day, y => value, width => 120, height => 60) AS chart;
END;
FROM products
|> AGGREGATE mark_symbol(
    x => sales,
    y => sales,
    tools => [tools.tooltip(content => hit -> product_details(hit.data))],
) AS chart;
";
    let analysis = analyze(sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "unexpected diagnostics: {:?}",
        analysis.diagnostics
    );
    assert_eq!(analysis.tooltips.len(), 1);
    let captured: Vec<&str> = analysis.tooltips[0]
        .captures
        .iter()
        .map(|(c, _, _)| c.as_str())
        .collect();
    assert_eq!(captured, vec!["product", "sales"]);
}

#[test]
fn tooltip_grouped_mark_rejects_ungrouped_column() {
    let sql = "
IMPORT MODULE avenger.tools;
FROM products
|> AGGREGATE mark_bar(
    x => product,
    y => COUNT(*),
    tools => [tools.tooltip(content => hit -> (
        FROM history |> WHERE product = hit.data.secret |> AGGREGATE mark_symbol(x => day, y => value)
    ))],
) AS chart;
";
    let analysis = analyze(sql);
    assert!(
        analysis
            .diagnostics
            .iter()
            .any(|d| d.message.contains("grouped mark")),
        "expected grouped mark error, got: {:?}",
        analysis.diagnostics
    );
}

#[test]
fn tooltip_rejects_content_on_layer_and_mutual_exclusions() {
    let on_layer = "
IMPORT MODULE avenger.tools;
FROM products
|> AGGREGATE layer(
    mark_symbol(x => sales, y => sales),
    tools => [tools.tooltip(content => hit -> NULL)],
) AS chart;
";
    let a = analyze(on_layer);
    assert!(
        a.diagnostics
            .iter()
            .any(|d| d.message.contains("not `layer(...)`")),
        "expected layer error, got: {:?}",
        a.diagnostics
    );

    let with_title = "
IMPORT MODULE avenger.tools;
FROM products
|> AGGREGATE mark_symbol(
    x => sales,
    y => sales,
    tools => [tools.tooltip(title => 'product', content => hit -> NULL)],
) AS chart;
";
    let a = analyze(with_title);
    assert!(
        a.diagnostics
            .iter()
            .any(|d| d.message.contains("cannot also set `title`")),
        "expected title conflict error, got: {:?}",
        a.diagnostics
    );
}

#[test]
fn tooltip_rejects_non_passive_components_and_events() {
    let with_setup = "
IMPORT MODULE avenger.tools;
CREATE COMPONENT bad(p STRING NOT AGGREGATE)
BEGIN
    DECLARE x INT64 DEFAULT 1;
    FROM history |> WHERE product = p |> AGGREGATE mark_line(x => day, y => value) AS chart;
END;
FROM products
|> AGGREGATE mark_symbol(
    x => sales,
    y => sales,
    tools => [tools.tooltip(content => hit -> bad(hit.data.product))],
) AS chart;
";
    let a = analyze(with_setup);
    assert!(
        a.diagnostics
            .iter()
            .any(|d| d.message.contains("setup statements")),
        "expected setup error, got: {:?}",
        a.diagnostics
    );

    let with_out = "
IMPORT MODULE avenger.tools;
CREATE COMPONENT bad(OUT s STREAM (v INT64) DEFAULT NULL)
BEGIN
    FROM history |> AGGREGATE mark_line(x => day, y => value) AS chart;
END;
FROM products
|> AGGREGATE mark_symbol(
    x => sales,
    y => sales,
    tools => [tools.tooltip(content => hit -> bad())],
) AS chart;
";
    let a = analyze(with_out);
    assert!(
        a.diagnostics
            .iter()
            .any(|d| d.message.contains("plain IN parameter")),
        "expected OUT param error, got: {:?}",
        a.diagnostics
    );

    let with_popup = "
IMPORT MODULE avenger.tools;
FROM products
|> AGGREGATE mark_symbol(
    x => sales,
    y => sales,
    tools => [tools.tooltip(content => hit -> popup(text_box('hi'), text_box('body')))],
) AS chart;
";
    let a = analyze(with_popup);
    assert!(
        a.diagnostics
            .iter()
            .any(|d| d.message.contains("cannot be used inside a tooltip")),
        "expected popup error, got: {:?}",
        a.diagnostics
    );
}

#[test]
fn tooltip_isolates_component_ids_from_live_instances() {
    let sql = "
IMPORT MODULE avenger.tools;
CREATE COMPONENT badge(label STRING NOT AGGREGATE)
BEGIN
    FROM products |> LIMIT 1 |> SELECT text_box(label) AS chart;
END;
FROM products
|> AGGREGATE hconcat(
    badge('live'),
    mark_symbol(
        x => sales,
        y => sales,
        tools => [tools.tooltip(content => hit -> badge(hit.data.product))],
    ),
) AS chart;
";
    let analysis = analyze(sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "expected no ID collision or errors, got: {:?}",
        analysis.diagnostics
    );
    assert_eq!(analysis.tooltips.len(), 1);
}

#[tokio::test]
async fn tooltip_combines_with_select_and_preserves_window_lifted_captures() {
    let combined = "
IMPORT MODULE avenger.tools;
DECLARE sel SELECTION;
CREATE COMPONENT spark(p STRING NOT AGGREGATE)
BEGIN
    FROM history
    |> WHERE product = p
    |> AGGREGATE mark_line(x => day, y => value, width => 120, height => 60) AS chart;
END;
FROM products
|> AGGREGATE mark_symbol(
    x => sales,
    y => sales,
    id => 'pts',
    keys => ['product'],
    tools => [
        tools.select(&sel, type => point()),
        tools.tooltip(content => hit -> spark(hit.data.product)),
    ],
) AS chart;
";
    let analysis = analyze(combined);
    assert!(
        analysis.diagnostics.is_empty(),
        "combined select+tooltip diagnostics: {:?}",
        analysis.diagnostics
    );
    assert_eq!(analysis.tooltips.len(), 1);

    let windowed = "
IMPORT MODULE avenger.tools;
CREATE COMPONENT spark(p STRING NOT AGGREGATE)
BEGIN
    FROM history
    |> WHERE product = p
    |> AGGREGATE mark_line(x => day, y => value, width => 120, height => 60) AS chart;
END;
FROM products
|> AGGREGATE mark_symbol(
    x => RANK() OVER (ORDER BY sales),
    y => sales,
    tools => [tools.tooltip(content => hit -> spark(hit.data.product))],
) AS chart;
";
    let analysis = analyze(windowed);
    assert!(
        analysis.diagnostics.is_empty(),
        "windowed row-preserving diagnostics: {:?}",
        analysis.diagnostics
    );
    let ctx = pass::session();
    ctx.register_batch("products", products_batch()).unwrap();
    ctx.register_batch("history", history_batch()).unwrap();
    let batches = pass::run_in(&ctx, &catalog(), windowed)
        .await
        .unwrap_or_else(|e| panic!("windowed run failed: {e:?}"));
    let col: &ArrayRef = batches[0].column_by_name("chart").unwrap();
    let chart = charts_from_arrow(col, Decode::Auto)
        .unwrap()
        .remove(0)
        .unwrap();
    let content = tooltip_of(&chart).content.expect("tooltip content");
    assert_eq!(content.captures.len(), 1);
    assert_eq!(content.captures[0].column, "product");
    assert!(content.captures[0].internal);
}
