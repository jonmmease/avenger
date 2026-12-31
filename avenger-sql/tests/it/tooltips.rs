//! Deferred `tooltip(content => hit -> ...)` compiler tests.

use crate::pass;

use avenger_chart::{charts_from_arrow, proto, Chart, Decode};
use avenger_sql::catalog::MemoryCatalog;
use datafusion::arrow::array::{Float64Array, StringArray};
use datafusion::arrow::datatypes::{DataType, Field, Schema};
use datafusion::arrow::record_batch::RecordBatch;
use datafusion::common::{ParamValues, ScalarValue};
use datafusion::datasource::MemTable;
use std::collections::HashMap;
use std::sync::Arc;

fn batch_of(
    fields: Vec<(&str, DataType)>,
    cols: Vec<datafusion::arrow::array::ArrayRef>,
) -> RecordBatch {
    let schema = Arc::new(Schema::new(
        fields
            .into_iter()
            .map(|(n, dt)| Field::new(n, dt, false))
            .collect::<Vec<_>>(),
    ));
    RecordBatch::try_new(schema, cols).unwrap()
}

fn products_batch() -> RecordBatch {
    batch_of(
        vec![
            ("product", DataType::Utf8),
            ("sales", DataType::Float64),
            ("secret", DataType::Utf8),
        ],
        vec![
            Arc::new(StringArray::from(vec!["Atlas", "Cedar"])),
            Arc::new(Float64Array::from(vec![10.0, 20.0])),
            Arc::new(StringArray::from(vec!["s1", "s2"])),
        ],
    )
}

fn history_batch() -> RecordBatch {
    batch_of(
        vec![
            ("product", DataType::Utf8),
            ("day", DataType::Float64),
            ("value", DataType::Float64),
        ],
        vec![
            Arc::new(StringArray::from(vec!["Atlas", "Atlas", "Cedar", "Cedar"])),
            Arc::new(Float64Array::from(vec![1.0, 2.0, 1.0, 2.0])),
            Arc::new(Float64Array::from(vec![5.0, 8.0, 3.0, 9.0])),
        ],
    )
}

fn catalog() -> MemoryCatalog {
    let mem = |b: RecordBatch| Arc::new(MemTable::try_new(b.schema(), vec![vec![b]]).unwrap());
    MemoryCatalog::new()
        .with_table(&["products"], mem(products_batch()))
        .with_table(&["history"], mem(history_batch()))
}

fn assert_ok(sql: &str) -> avenger_sql::analysis::Analysis {
    let a = pass::analysis_in(&catalog(), sql);
    assert!(
        a.diagnostics.is_empty(),
        "unexpected diagnostics: {:?}",
        a.diagnostics
    );
    a
}

fn assert_err(sql: &str, needle: &str) {
    let a = pass::analysis_in(&catalog(), sql);
    assert!(
        a.diagnostics.iter().any(|d| d.message.contains(needle)),
        "expected error containing `{needle}`, got: {:?}",
        a.diagnostics
    );
}

fn tooltip_content_of(chart: &Chart) -> proto::TooltipContent {
    let Some(proto::node::Node::Plot(plot)) = chart.message().root.as_ref().unwrap().node.as_ref()
    else {
        panic!("expected Plot");
    };
    let proto::plot::Coord::Cartesian(c) = plot.coord.as_ref().unwrap() else {
        panic!("expected Cartesian");
    };
    c.layers[0]
        .tools
        .iter()
        .find_map(|t| match &t.kind {
            Some(proto::layer_tool::Kind::Tooltip(tip)) => tip.content.clone(),
            _ => None,
        })
        .or_else(|| {
            plot.tools.iter().find_map(|t| match &t.kind {
                Some(proto::tool::Kind::Tooltip(tip)) => tip.content.clone(),
                _ => None,
            })
        })
        .expect("tooltip content")
}

async fn run_first_chart(sql: &str) -> Chart {
    let ctx = pass::session();
    ctx.register_batch("products", products_batch()).unwrap();
    ctx.register_batch("history", history_batch()).unwrap();
    let batches = pass::run_in(&ctx, &catalog(), sql).await.unwrap();
    charts_from_arrow(batches[0].column_by_name("chart").unwrap(), Decode::Auto)
        .unwrap()
        .remove(0)
        .unwrap()
}

#[tokio::test]
async fn tooltip_capture_and_param_execution() {
    let sql = "
IMPORT MODULE avenger.tools;
CREATE COMPONENT spark(p STRING NOT AGGREGATE) BEGIN
    FROM history |> WHERE product = p |> AGGREGATE mark_line(x => day, y => value, width => 120, height => 60) AS chart;
END;
FROM products |> AGGREGATE mark_symbol(x => sales, y => sales, tools => [tools.tooltip(content => hit -> spark(hit.data.product))]) AS chart;
";
    let tip = &assert_ok(sql).tooltips[0];
    assert_eq!(
        (
            tip.slot,
            tip.captures[0].0.as_str(),
            tip.captures[0].1.as_str()
        ),
        (0, "product", "$__tooltip_0_0")
    );

    let content = tooltip_content_of(&run_first_chart(sql).await);
    assert_eq!(
        (
            content.slot,
            content.captures[0].column.as_str(),
            content.captures[0].internal
        ),
        (0, "product", true)
    );

    let ctx = pass::session();
    ctx.register_batch("products", products_batch()).unwrap();
    ctx.register_batch("history", history_batch()).unwrap();
    let params = HashMap::from([(
        "__tooltip_0_0".to_string(),
        ScalarValue::Utf8(Some("Atlas".into())),
    )]);
    let out = ctx
        .execute_logical_plan(
            tip.plan
                .clone()
                .with_param_values(ParamValues::from(params))
                .unwrap(),
        )
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let tip_chart = charts_from_arrow(out[0].column(0), Decode::Auto)
        .unwrap()
        .remove(0)
        .unwrap();
    assert_eq!(tip_chart.tables()[0].num_rows(), 2);
}

#[test]
fn tooltip_open_struct_and_isolation_and_select_combo() {
    let open_struct = "
IMPORT MODULE avenger.tools;
CREATE COMPONENT product_details(d STRUCT<product STRING, sales FLOAT64> NOT AGGREGATE) BEGIN
    FROM history |> WHERE product = d.product |> AGGREGATE mark_line(x => day, y => value, width => 120, height => 60) AS chart;
END;
FROM products |> AGGREGATE mark_symbol(x => sales, y => sales, tools => [tools.tooltip(content => hit -> product_details(hit.data))]) AS chart;
";
    let captured: Vec<String> = assert_ok(open_struct).tooltips[0]
        .captures
        .iter()
        .map(|(c, _, _)| c.clone())
        .collect();
    assert_eq!(captured, vec!["product", "sales"]);

    let isolated = "
IMPORT MODULE avenger.tools;
CREATE COMPONENT badge(label STRING NOT AGGREGATE) BEGIN
    FROM products |> LIMIT 1 |> SELECT text_box(label) AS chart;
END;
FROM products |> AGGREGATE hconcat(badge('live'), mark_symbol(x => sales, y => sales, tools => [tools.tooltip(content => hit -> badge(hit.data.product))])) AS chart;
";
    assert_eq!(assert_ok(isolated).tooltips.len(), 1);

    let combined = "
IMPORT MODULE avenger.tools;
DECLARE sel SELECTION;
CREATE COMPONENT spark(p STRING NOT AGGREGATE) BEGIN
    FROM history |> WHERE product = p |> AGGREGATE mark_line(x => day, y => value, width => 120, height => 60) AS chart;
END;
FROM products |> AGGREGATE mark_symbol(x => sales, y => sales, id => 'pts', keys => ['product'], tools => [tools.select(&sel, type => point()), tools.tooltip(content => hit -> spark(hit.data.product))]) AS chart;
";
    assert_eq!(assert_ok(combined).tooltips.len(), 1);
}

#[test]
fn tooltip_rejects_invalid_targets_options_and_non_passive_bodies() {
    let cases = [
        (
            "IMPORT MODULE avenger.tools; FROM products |> AGGREGATE mark_bar(x => product, y => COUNT(*), tools => [tools.tooltip(content => hit -> (FROM history |> WHERE product = hit.data.secret |> AGGREGATE mark_symbol(x => day, y => value)))]) AS chart;",
            "grouped mark",
        ),
        (
            "IMPORT MODULE avenger.tools; FROM products |> AGGREGATE layer(mark_symbol(x => sales, y => sales), tools => [tools.tooltip(content => hit -> NULL)]) AS chart;",
            "not `layer(...)`",
        ),
        (
            "IMPORT MODULE avenger.tools; FROM products |> AGGREGATE mark_symbol(x => sales, y => sales, tools => [tools.tooltip(title => 'product', content => hit -> NULL)]) AS chart;",
            "cannot also set `title`",
        ),
        (
            "IMPORT MODULE avenger.tools; CREATE COMPONENT bad(p STRING NOT AGGREGATE) BEGIN DECLARE x INT64 DEFAULT 1; FROM history |> WHERE product = p |> AGGREGATE mark_line(x => day, y => value) AS chart; END; FROM products |> AGGREGATE mark_symbol(x => sales, y => sales, tools => [tools.tooltip(content => hit -> bad(hit.data.product))]) AS chart;",
            "setup statements",
        ),
        (
            "IMPORT MODULE avenger.tools; CREATE COMPONENT bad(OUT s STREAM (v INT64) DEFAULT NULL) BEGIN FROM history |> AGGREGATE mark_line(x => day, y => value) AS chart; END; FROM products |> AGGREGATE mark_symbol(x => sales, y => sales, tools => [tools.tooltip(content => hit -> bad())]) AS chart;",
            "plain IN parameter",
        ),
        (
            "IMPORT MODULE avenger.tools; FROM products |> AGGREGATE mark_symbol(x => sales, y => sales, tools => [tools.tooltip(content => hit -> popup(text_box('hi'), text_box('body')))]) AS chart;",
            "cannot be used inside a tooltip",
        ),
    ];
    for (sql, needle) in cases {
        assert_err(sql, needle);
    }
}

#[tokio::test]
async fn tooltip_preserves_window_lifted_captures() {
    let sql = "
IMPORT MODULE avenger.tools;
CREATE COMPONENT spark(p STRING NOT AGGREGATE) BEGIN
    FROM history |> WHERE product = p |> AGGREGATE mark_line(x => day, y => value, width => 120, height => 60) AS chart;
END;
FROM products |> AGGREGATE mark_symbol(x => RANK() OVER (ORDER BY sales), y => sales, tools => [tools.tooltip(content => hit -> spark(hit.data.product))]) AS chart;
";
    assert_ok(sql);
    let content = tooltip_content_of(&run_first_chart(sql).await);
    assert_eq!(
        (
            content.captures.len(),
            content.captures[0].column.as_str(),
            content.captures[0].internal
        ),
        (1, "product", true)
    );
}
