//! The examples of `SPEC.md`, the short guide to the language, which agents copy, and of the
//! README: each parses, and each runs in a session of the tests' tables, so a chart example with a
//! wrong name, such as a constructor that its argument does not take, fails. A module's
//! example analyzes without errors, over files of the columns that it reads.

mod common;
#[path = "common/examples.rs"]
mod examples;

use std::sync::Arc;

use avenger_chart::{charts_from_arrow, Decode};
use avenger_sql::catalog::MemoryCatalog;
use avenger_sql::data::ScriptTables;
use datafusion::{
    arrow::{
        array::{Float64Array, Int64Array, RecordBatch, StringArray},
        datatypes::{DataType, Field, Schema},
    },
    dataframe::DataFrame,
    datasource::MemTable,
    prelude::SessionContext,
};

/// A catalog of a table for each file read of `parse`, whose files all have the columns
/// `region`, `month`, and `amount`, and one row.
fn files_catalog(parse: &avenger_sql_syntax::Parse) -> MemoryCatalog {
    let schema = Arc::new(Schema::new(vec![
        Field::new("region", DataType::Utf8, true),
        Field::new("month", DataType::Int64, true),
        Field::new("amount", DataType::Float64, true),
    ]));
    let row = RecordBatch::try_new(
        schema.clone(),
        vec![
            Arc::new(StringArray::from(vec!["east"])),
            Arc::new(Int64Array::from(vec![1])),
            Arc::new(Float64Array::from(vec![10.5])),
        ],
    )
    .unwrap();
    let table = Arc::new(MemTable::try_new(schema, vec![vec![row]]).unwrap());
    let reads = avenger_sql::data::file_reads(&parse.syntax());
    (reads.into_iter()).fold(MemoryCatalog::new(), |catalog, read| {
        catalog.with_files(read.files, table.clone())
    })
}

/// The errors of the analysis of the module `example`, over the tables of
/// [`files_catalog`].
fn analyze_module(example: &str) -> Result<usize, String> {
    let parse = avenger_sql_syntax::parse_module(example);
    let catalog = files_catalog(&parse);
    let library = avenger_sql::library::Library::new();
    let analysis =
        avenger_sql::analyze_module(&parse.syntax(), &catalog, &library, &Default::default());
    match analysis.diagnostics.is_empty() {
        true => Ok(0),
        false => Err(format!("{:?}", analysis.diagnostics)),
    }
}

/// The number of charts of the chart script `example` with its own tables of files, over the
/// tables of [`files_catalog`], as a project runs such a chart, or its error.
async fn run_chart(ctx: &SessionContext, example: &str) -> Result<usize, String> {
    let parse = avenger_sql_syntax::parse(example);
    let catalog = files_catalog(&parse);
    let library = avenger_sql::library::Library::new();
    let analysis = avenger_sql::analyze(&parse.syntax(), &catalog, &library, &Default::default());
    if !analysis.diagnostics.is_empty() {
        return Err(format!("{:?}", analysis.diagnostics));
    }
    let tables = ScriptTables::build(ctx, &analysis.file_tables, &catalog)
        .await
        .map_err(|errors| format!("{errors:?}"))?;
    let query = analysis
        .planned_query(&tables, ctx, &Default::default())
        .await
        .map_err(|error| error.to_string())?;
    let frame = (query.dataframe(ctx).await).map_err(|error| error.to_string())?;
    count_charts(frame).await
}

/// The number of charts that `example` builds in its column `chart`, or the error of its parse,
/// its plan, its run, or the reading of a chart.
async fn run(ctx: &SessionContext, example: &str) -> Result<usize, String> {
    if example.starts_with("MODULE ") {
        return analyze_module(example);
    }
    let parse = avenger_sql_syntax::parse(example);
    if !parse.diagnostics().is_empty() {
        return Err(format!("{:?}", parse.diagnostics()));
    }
    if examples::reads_files(example) {
        return run_chart(ctx, example).await;
    }
    let mount =
        avenger_sql::catalog::ModuleMount::from_schema(ctx, vec!["fixture".into()], "public")
            .await
            .map_err(|e| e.to_string())?;
    let frame = avenger_sql::sql_with_mounts(ctx, example, &[mount])
        .await
        .map_err(|error| error.to_string())?;
    count_charts(frame).await
}

/// The number of charts that the rows of `frame` build in their column `chart`.
async fn count_charts(frame: DataFrame) -> Result<usize, String> {
    let batches = frame.collect().await.map_err(|error| error.to_string())?;
    let mut count = 0;
    for column in (batches.iter()).filter_map(|batch| batch.column_by_name("chart")) {
        let charts = charts_from_arrow(column, Decode::Auto).map_err(|error| error.to_string())?;
        if charts.iter().any(Option::is_none) {
            return Err("a row has no chart".into());
        }
        count += charts.len();
    }
    Ok(count)
}

/// Checks that each example of `text` fits in 100 columns, runs, and, when its last statement
/// names a column `chart`, builds a chart or more.
async fn check(text: &str, count: usize) {
    let examples = examples::examples(text);
    assert_eq!(examples.len(), count);
    let ctx = examples::session(common::session());
    for example in examples {
        for line in example.lines() {
            assert!(
                line.chars().count() <= 100,
                "{example}has a line past 100 columns"
            );
        }
        let charts = run(&ctx, example)
            .await
            .unwrap_or_else(|error| panic!("{example}\n{error}"));
        let last = example.trim_end().trim_end_matches(';');
        let last = last.rsplit(';').next().unwrap_or(last);
        if last.contains("AS chart") {
            assert!(charts > 0, "{example}builds no chart");
        } else {
            assert_eq!(charts, 0, "{example}");
        }
    }
}

#[tokio::test]
async fn the_examples_of_the_guide_run() {
    check(include_str!("../SPEC.md"), 31).await;
}

#[tokio::test]
async fn the_examples_of_the_readme_run() {
    check(include_str!("../README.md"), 16).await;
}

#[tokio::test]
async fn a_chart_example_with_a_wrong_name_fails() {
    let guide = include_str!("../SPEC.md");
    let example = (examples::examples(guide).into_iter())
        .find(|example| example.contains("axis => axis(grid => FALSE)"))
        .unwrap();
    let wrong = example.replace("axis(grid => FALSE)", "axis(show_grid => FALSE)");
    let error = run(&examples::session(common::session()), &wrong)
        .await
        .unwrap_err();
    assert!(error.contains("show_grid"), "{error}");
}
