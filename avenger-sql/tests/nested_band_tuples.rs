//! Preserves inferred field names when tuple expressions `(a, b)` are passed into mark,
//! `CREATE MARK`, and `FROM GROUP ROWS` aggregate mark encoding channels.

mod common;

use std::sync::Arc;

use arrow::datatypes::DataType;
use avenger_chart::{
    proto::{encoding, Channel},
    Chart,
};
use avenger_chart_eval::{ChartEvaluator, Registry};
use avenger_format_datetime_googlesql::GoogleSqlDateTimeFormatProvider;
use avenger_format_number_googlesql::GoogleSqlNumberFormatProvider;
use avenger_scenegraph::marks::mark::SceneMark;
use avenger_style::{Cascade, Env, HostInputs, ParseOptions, Sheet, SourceId, StyleTable};
use avenger_typst_label::{EngineOptions, LabelEngine};
use common::{charts, mounted, session};

fn engine() -> LabelEngine {
    LabelEngine::new(EngineOptions {
        fonts: avenger_render_fixtures::scene::fonts(),
    })
    .with_number_formatting(Arc::new(GoogleSqlNumberFormatProvider::new()))
    .with_datetime_formatting(Arc::new(GoogleSqlDateTimeFormatProvider::new()))
}

fn cascade() -> Arc<Cascade> {
    let mut no_files = |url: &str, _: Option<&str>| Err(format!("no file `{url}`"));
    let options = ParseOptions {
        allow_import: true,
        ..Default::default()
    };
    let (sheet, diagnostics) = Sheet::load(
        "@import 'std:base.css';",
        None,
        SourceId(1),
        options,
        &mut no_files,
    );
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    Arc::new(Cascade::new(
        &StyleTable::new().with_author(sheet, Env::new()),
    ))
}

fn collect_scene_texts(marks: &[SceneMark], out: &mut Vec<String>) {
    for mark in marks {
        match mark {
            SceneMark::Text(text) => out.extend(text.text_iter().cloned()),
            SceneMark::Group(group) => collect_scene_texts(&group.marks, out),
            _ => {}
        }
    }
}

fn eval_texts(chart: &Chart) -> Vec<String> {
    let mut eval =
        ChartEvaluator::new(chart.clone(), cascade(), engine(), Registry::new()).unwrap();
    let evaluated = eval.evaluate(&HostInputs::sized(400.0, 280.0)).unwrap();
    let mut texts = Vec::new();
    collect_scene_texts(&evaluated.scene.marks, &mut texts);
    texts
}

fn x_field_names(chart: &Chart) -> Vec<String> {
    let resolved = chart.resolve();
    for layer in &resolved.tree.layers {
        let Some(enc) = layer.mark.encoding(Channel::X) else {
            continue;
        };
        let Some(encoding::Kind::ScaledField(col_name)) = &enc.kind else {
            continue;
        };
        let Some(col) = layer.table.column_by_name(col_name) else {
            continue;
        };
        if let DataType::Struct(fields) = col.data_type() {
            return fields.iter().map(|f| f.name().clone()).collect();
        }
    }
    panic!("no struct x channel found");
}

fn x_encoding_title(chart: &Chart) -> Option<String> {
    let resolved = chart.resolve();
    for layer in &resolved.tree.layers {
        if let Some(enc) = layer.mark.encoding(Channel::X) {
            return enc.title.clone();
        }
    }
    None
}

const SALES: &str = "
FROM UNNEST([
  STRUCT('East' AS region, 'Web' AS product, 3.0 AS revenue),
  STRUCT('East', 'Store', 5.0),
  STRUCT('West', 'Web', 4.0),
  STRUCT('West', 'Store', 2.0)
])";

#[tokio::test]
async fn builtin_mark_tuple_preserves_field_names_and_auto_hides_leaf() {
    let query = format!(
        "{SALES} |> AGGREGATE mark_bar(x => (region, product), y => revenue, color => product) AS chart"
    );
    let chart = charts(&query).await.pop().unwrap();
    assert_eq!(x_field_names(&chart), ["region", "product"]);
    assert_eq!(x_encoding_title(&chart), None);

    let texts = eval_texts(&chart);
    assert_eq!(
        texts.iter().filter(|t| t.as_str() == "Web").count(),
        1,
        "{texts:?}"
    );
    assert!(texts.iter().any(|t| t == "region"), "{texts:?}");
    assert!(!texts.iter().any(|t| t == "region / product"), "{texts:?}");
}

#[tokio::test]
async fn builtin_mark_tuple_inside_channel_function_keeps_both_level_titles() {
    let query = format!(
        "{SALES} |> AGGREGATE mark_bar(
            x => x((region, product), axis => axis(levels => [level(), level(labels => TRUE)])),
            y => revenue,
            color => product
        ) AS chart"
    );
    let chart = charts(&query).await.pop().unwrap();
    assert_eq!(x_field_names(&chart), ["region", "product"]);

    let texts = eval_texts(&chart);
    assert!(texts.iter().any(|t| t == "region / product"), "{texts:?}");
    assert_eq!(
        texts.iter().filter(|t| t.as_str() == "Web").count(),
        3,
        "{texts:?}"
    );
}

#[tokio::test]
async fn builtin_mark_tuple_keeps_anon_name_for_non_path_expressions() {
    let query = format!(
        "{SALES} |> AGGREGATE mark_bar(x => (region, LOWER(product)), y => revenue) AS chart"
    );
    let chart = charts(&query).await.pop().unwrap();
    assert_eq!(x_field_names(&chart), ["region", "_field_2"]);
}

#[tokio::test]
async fn create_mark_tuple_preserves_names_and_inherits_level_titles() {
    let query = format!(
        "CREATE MARK my_bars(x ANY TYPE, y FLOAT64, color ANY TYPE)
         BEGIN
           FROM GROUP ROWS |> AGGREGATE mark_bar(x => x, y => y, color => color) AS chart;
         END;
         {SALES} |> AGGREGATE my_bars(x => (region, product), y => revenue, color => product) AS chart"
    );
    let chart = charts(&query).await.pop().unwrap();
    assert_eq!(x_field_names(&chart), ["region", "product"]);
    assert_eq!(x_encoding_title(&chart), None);

    let texts = eval_texts(&chart);
    assert!(texts.iter().any(|t| t == "region"), "{texts:?}");
    assert!(!texts.iter().any(|t| t == "(region, product)"), "{texts:?}");
    assert_eq!(
        texts.iter().filter(|t| t.as_str() == "Web").count(),
        1,
        "{texts:?}"
    );

    // Wrapped in channel function `x(...)`.
    let wrapped_query = format!(
        "CREATE MARK my_bars(x ANY TYPE, y FLOAT64, color ANY TYPE)
         BEGIN
           FROM GROUP ROWS |> AGGREGATE mark_bar(x => x, y => y, color => color) AS chart;
         END;
         {SALES} |> AGGREGATE my_bars(
           x => x((region, product), axis => axis(levels => [level(), level(labels => TRUE)])),
           y => revenue,
           color => product
         ) AS chart"
    );
    let wrapped_chart = charts(&wrapped_query).await.pop().unwrap();
    assert_eq!(x_field_names(&wrapped_chart), ["region", "product"]);
    assert_eq!(x_encoding_title(&wrapped_chart), None);
    let wrapped_texts = eval_texts(&wrapped_chart);
    assert!(
        wrapped_texts.iter().any(|t| t == "region / product"),
        "{wrapped_texts:?}"
    );
}

#[tokio::test]
async fn create_mark_declared_struct_keeps_declared_field_names() {
    let query = format!(
        "CREATE MARK typed_bars(x STRUCT<a STRING, b STRING>, y FLOAT64)
         BEGIN
           FROM GROUP ROWS |> AGGREGATE mark_bar(x => x, y => y) AS chart;
         END;
         {SALES} |> AGGREGATE typed_bars(x => (region, product), y => revenue) AS chart"
    );
    let chart = charts(&query).await.pop().unwrap();
    assert_eq!(x_field_names(&chart), ["a", "b"]);
}

#[tokio::test]
async fn mark_boxplot_tuple_preserves_names_and_inherits_level_titles() {
    let query = "
        IMPORT MODULE avenger.distribution.*;
        FROM penguins
        |> WHERE body_mass_g IS NOT NULL AND sex IS NOT NULL
        |> AGGREGATE mark_boxplot(x => (species, sex), y => body_mass_g, color => sex) AS chart
    ";
    let chart = charts(query).await.pop().unwrap();
    assert_eq!(x_field_names(&chart), ["species", "sex"]);
    assert_eq!(x_encoding_title(&chart), None);

    let texts = eval_texts(&chart);
    assert!(texts.iter().any(|t| t == "species"), "{texts:?}");
    assert!(!texts.iter().any(|t| t == "(species, sex)"), "{texts:?}");
}

#[tokio::test]
async fn general_sql_tuple_remains_anonymous() {
    let query = format!("{SALES} |> SELECT (region, product) AS s");
    let batches = mounted::sql(&session(), &query)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let col = batches[0].column_by_name("s").unwrap();
    let DataType::Struct(fields) = col.data_type() else {
        panic!("expected struct, got {:?}", col.data_type());
    };
    let names: Vec<&str> = fields.iter().map(|f| f.name().as_str()).collect();
    assert_eq!(names, ["_field_1", "_field_2"]);
}

#[tokio::test]
async fn non_chart_group_rows_aggregate_keeps_anonymous_tuple_fields() {
    let first_query = format!(
        "CREATE AGGREGATE FUNCTION first_tuple_field(p ANY TYPE) RETURNS STRING AS (
           (FROM GROUP ROWS |> SELECT p._field_1 |> LIMIT 1)
         );
         {SALES} |> AGGREGATE first_tuple_field((region, product)) AS first_val"
    );
    let first_batches = mounted::sql(&session(), &first_query)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let first_col = first_batches[0]
        .column_by_name("first_val")
        .unwrap()
        .as_any()
        .downcast_ref::<arrow::array::StringViewArray>()
        .expect("string view column");
    assert_eq!(first_col.value(0), "East");

    let id_query = format!(
        "CREATE AGGREGATE FUNCTION id_tuple(p ANY TYPE) AS (
           (FROM GROUP ROWS |> SELECT p |> LIMIT 1)
         );
         {SALES} |> AGGREGATE id_tuple((region, product)) AS s"
    );
    let id_batches = mounted::sql(&session(), &id_query)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let col = id_batches[0].column_by_name("s").unwrap();
    let DataType::Struct(fields) = col.data_type() else {
        panic!("expected struct, got {:?}", col.data_type());
    };
    let names: Vec<&str> = fields.iter().map(|f| f.name().as_str()).collect();
    assert_eq!(names, ["_field_1", "_field_2"]);
}

#[tokio::test]
async fn builtin_mark_tuple_keeps_anon_names_on_duplicate_inferred_names() {
    let dup_query =
        format!("{SALES} |> AGGREGATE mark_bar(x => (region, region), y => revenue) AS chart");
    let dup_chart = charts(&dup_query).await.pop().unwrap();
    assert_eq!(x_field_names(&dup_chart), ["_field_1", "_field_2"]);

    let mixed_query = format!(
        "{SALES} |> AGGREGATE mark_bar(x => (region, product, region), y => revenue) AS chart"
    );
    let mixed_chart = charts(&mixed_query).await.pop().unwrap();
    assert_eq!(
        x_field_names(&mixed_chart),
        ["_field_1", "product", "_field_3"]
    );
}
