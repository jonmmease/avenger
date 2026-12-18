//! A project of files in memory builds its charts, takes the changes of an editor, and answers its
//! requests, natively and, under `wasm-pack test`, in a browser.

use std::sync::Arc;

use avenger_sql_web::SqlProject;
use datafusion::arrow::{
    array::{Int64Array, RecordBatch, StringArray},
    datatypes::{DataType, Field, Schema},
};

#[cfg(target_arch = "wasm32")]
wasm_bindgen_test::wasm_bindgen_test_configure!(run_in_browser);

const CHART: &str = "charts/revenue.av.sql";
const BARS: &str = "IMPORT MODULE sources.*; FROM sales |> AGGREGATE mark_bar(x => region, y => SUM(revenue)) AS chart";

/// A Parquet file of the revenues of the regions `north` and `south`.
fn parquet() -> Vec<u8> {
    let batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("region", DataType::Utf8, false),
            Field::new("revenue", DataType::Int64, false),
        ])),
        vec![
            Arc::new(StringArray::from(vec!["north", "south"])),
            Arc::new(Int64Array::from(vec![30, 40])),
        ],
    )
    .unwrap();
    let mut bytes = Vec::new();
    let mut writer =
        datafusion::parquet::arrow::ArrowWriter::try_new(&mut bytes, batch.schema(), None).unwrap();
    writer.write(&batch).unwrap();
    writer.close().unwrap();
    bytes
}

fn files() -> Vec<(String, Vec<u8>)> {
    [
        ("avenger.toml", b"[project]\nname = \"sales\"\n".to_vec()),
        (
            "modules/sources.av.sql",
            b"MODULE sources; CREATE PUBLIC EXTERNAL TABLE sales OPTIONS (format = 'CSV', uris = ['sales.csv']);\n\
              CREATE PUBLIC EXTERNAL TABLE more OPTIONS (format = 'PARQUET', uris = ['more.parquet']);\n"
                .to_vec(),
        ),
        (
            "data/sales.csv",
            b"region,revenue\neast,10\nwest,20\neast,5\n".to_vec(),
        ),
        ("data/more.parquet", parquet()),
        (CHART, BARS.as_bytes().to_vec()),
    ]
    .into_iter()
    .map(|(path, bytes)| (path.to_string(), bytes))
    .collect()
}

async fn a_project_builds_its_charts_and_answers_an_editor() {
    let chart = ("root.av.sql".to_string(), b"SELECT 1".to_vec());
    assert!(SqlProject::open("store", vec![chart.clone()])
        .await
        .is_err());
    let empty = SqlProject::open("store", vec![("avenger.toml".into(), vec![]), chart])
        .await
        .unwrap();
    assert_eq!(empty.chart_scripts(), ["root.av.sql"]);

    // The editor checks chart-local files without requiring a chart run.
    let script = "CREATE EXTERNAL TABLE local_sales OPTIONS (format = 'CSV', uris = ['a.csv']);\nFROM local_sales |> SELECT amount";
    let local = SqlProject::open(
        "local",
        vec![
            ("avenger.toml".into(), vec![]),
            ("data/a.csv".into(), b"price\n3\n".to_vec()),
            (CHART.into(), script.as_bytes().to_vec()),
        ],
    )
    .await
    .unwrap();
    assert!(local
        .diagnostics(CHART)
        .iter()
        .any(|d| d.message.contains("amount")));
    local
        .set_text(CHART, script.replace("a.csv", "missing.csv"))
        .await
        .unwrap();
    assert!(local
        .diagnostics(CHART)
        .iter()
        .any(|d| d.message.contains("missing.csv")));
    local
        .set_text(CHART, script.replace("amount", "price"))
        .await
        .unwrap();
    assert!(local.diagnostics(CHART).is_empty());

    let project = SqlProject::open("sales", files()).await.unwrap();
    assert_eq!(project.chart_scripts(), [CHART]);
    assert!(project.diagnostics(CHART).is_empty());
    let first = project.charts(CHART).await.unwrap();
    assert_eq!(first.len(), 1);

    // A chart of the Parquet file's table.
    let parquet = BARS.replace("FROM sales", "FROM more");
    project.set_text(CHART, parquet).await.unwrap();
    let other = project.charts(CHART).await.unwrap();
    assert_ne!(other, first);

    // A data script that changes loads again, and the chart reads its new table.
    let sources = "MODULE sources; CREATE PUBLIC EXTERNAL TABLE sales OPTIONS (format = 'CSV', uris = ['sales.csv']);\n\
                   CREATE PUBLIC VIEW more AS (FROM sales |> WHERE region = 'east');\n";
    project
        .set_text("modules/sources.av.sql", sources.into())
        .await
        .unwrap();
    let east = project.charts(CHART).await.unwrap();
    assert_ne!(east, other);

    // The editor's requests.
    let typed = "IMPORT MODULE sources.*; FROM sales |> WHERE ";
    project.set_text(CHART, typed.into()).await.unwrap();
    let completions = project.completions(CHART, typed.len() as u32).unwrap();
    assert!(completions.items.iter().any(|item| item.label == "revenue"));
    assert!(!project.diagnostics(CHART).is_empty());
    project.set_text(CHART, BARS.into()).await.unwrap();
    let at = BARS.find("SUM").unwrap() as u32 + 1;
    assert!(project.hover(CHART, at).is_some());
    assert!(!project.symbols(CHART).is_empty());
    assert!(completions.items.iter().all(|item| !item.sort.is_empty()));
    let highlights = project.highlights(CHART);
    assert!(highlights
        .iter()
        .any(|highlight| highlight.kind == "Keyword"));

    // A table goes to the data script that defines it, whose name the chart also uses.
    let at = BARS.find("sales").unwrap() as u32 + 1;
    let definition = project.definition(CHART, at).unwrap();
    assert_eq!(definition.path, "modules/sources.av.sql");
    let references = project.references(CHART, at);
    assert!(references.iter().any(|found| found.path == CHART));
    assert!(references.iter().any(|found| found.definition));

    let source="CREATE FUNCTION f(x STRING DEFAULT '⚽🦀', y INT64 DEFAULT 1 OPTIONS(description='The number.')) AS (y); FROM one_row |> SELECT f(y => 2) AS value";
    project.set_text(CHART, source.into()).await.unwrap();
    let at = source[..source.find("=> 2").unwrap() + 3]
        .encode_utf16()
        .count() as u32;
    let help = project.signature_help(CHART, at).unwrap();
    let form = &help.signatures[help.active_signature];
    let parameter = &form.parameters[form.active_parameter.unwrap()];
    assert_eq!(parameter.documentation.as_deref(), Some("The number."));
    let units = form.label.encode_utf16().collect::<Vec<_>>();
    assert_eq!(
        String::from_utf16(&units[parameter.start as usize..parameter.end as usize]).unwrap(),
        "y: INT64 DEFAULT 1"
    );

    // An alias renames at its definition and its use, and a one-line pipe formats onto lines.
    let aliased = "IMPORT MODULE sources.*; FROM sales |> SELECT region AS r, revenue \
                   |> AGGREGATE mark_bar(x => r, y => SUM(revenue)) AS chart";
    project.set_text(CHART, aliased.into()).await.unwrap();
    let at = aliased.find("AS r").unwrap() as u32 + 3;
    assert!(project.prepare_rename(CHART, at).is_ok());
    let renamed = project.rename(CHART, at, "place").unwrap();
    assert_eq!(renamed.len(), 1);
    assert_eq!(renamed[0].edits.len(), 2);
    assert!(!project.formatting(CHART).is_empty());
    project
        .set_text(CHART, "/* a\ncomment */\n".to_string() + BARS)
        .await
        .unwrap();
    assert!(project
        .folding_ranges(CHART)
        .iter()
        .any(|folding| folding.comment));
}

#[cfg(not(target_arch = "wasm32"))]
#[tokio::test]
async fn a_project_runs_natively() {
    a_project_builds_its_charts_and_answers_an_editor().await;
}

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen_test::wasm_bindgen_test]
async fn a_project_runs_in_a_browser() {
    a_project_builds_its_charts_and_answers_an_editor().await;
}

#[cfg_attr(not(target_arch = "wasm32"), tokio::test)]
#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
async fn language_reads_schemas_without_data() {
    use avenger_sql_project::{FileSource, ProjectFiles};
    use avenger_sql_web::project::Queries;

    let mut input = files();
    let local = "charts/local.av.sql";
    input.push((local.into(),b"CREATE EXTERNAL TABLE local_sales OPTIONS (format = 'CSV', uris = ['absent.csv']); FROM local_sales".to_vec()));
    let mut text = input.clone();
    for (name, bytes) in &mut text {
        if name.starts_with("data/") {
            bytes.clear();
        }
    }
    let language = SqlProject::language("sales", text).await.unwrap();
    let invalid = BARS.replace("region", "missing");
    language.set_text(CHART, invalid.clone()).await.unwrap();
    assert!(language.charts(CHART).await.is_err());
    let data = FileSource::embedded("sales", input).await.unwrap();
    let queries = Queries::open(ProjectFiles::open(data).await.unwrap())
        .await
        .unwrap();
    let schemas = queries.schemas().await.unwrap();
    assert!(queries
        .charts("modules/sources.av.sql", BARS)
        .await
        .is_err());
    assert!(language.apply_schemas(b"bad").is_err());
    language.apply_schemas(&schemas).unwrap();
    assert!(language
        .diagnostics(local)
        .iter()
        .any(|d| d.message.contains("absent.csv")));
    assert!(language.apply_schemas(&schemas).unwrap().is_empty());
    assert!(language
        .diagnostics(CHART)
        .iter()
        .any(|d| d.message.contains("missing")));
    language.set_text(CHART, BARS.into()).await.unwrap();
    assert!(language.diagnostics(CHART).is_empty());
    assert_eq!(queries.charts(CHART, BARS).await.unwrap().len(), 1);
    let module = "modules/sources.av.sql";
    let changed = language
        .text(module)
        .unwrap()
        .replace("sales.csv", "missing.csv");
    language.set_text(module, changed.clone()).await.unwrap();
    queries.update(module, changed).await.unwrap();
    language
        .apply_schemas(&queries.schemas().await.unwrap())
        .unwrap();
    assert!(language
        .diagnostics(module)
        .iter()
        .any(|d| d.message.contains("missing.csv")));
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), tokio::test)]
async fn generic_project_specializes_the_daily_chart() {
    const DAILY: &str = "charts/daily.av.sql";
    let project = SqlProject::open(
        "daily",
        vec![
            (
                "avenger.toml".into(),
                include_bytes!("../../examples/sql-generics/avenger.toml").to_vec(),
            ),
            (
                "modules/activity.av.sql".into(),
                include_bytes!("../../examples/sql-generics/modules/activity.av.sql").to_vec(),
            ),
            (
                DAILY.into(),
                include_bytes!("../../examples/sql-generics/charts/daily.av.sql").to_vec(),
            ),
        ],
    )
    .await
    .unwrap();
    assert!(project.diagnostics(DAILY).is_empty());
    assert_eq!(project.charts(DAILY).await.unwrap().len(), 1);
}

#[cfg_attr(target_arch = "wasm32", wasm_bindgen_test::wasm_bindgen_test)]
#[cfg_attr(not(target_arch = "wasm32"), tokio::test)]
async fn chart_state_tracks_imported_type_changes() {
    let module = "modules/geometry.av.sql";
    let source = "MODULE geometry; CREATE PUBLIC TYPE Point<T = FLOAT64> AS STRUCT<x T, y T>;";
    let chart = "IMPORT MODULE geometry AS g;
        DECLARE p g.Point DEFAULT NEW g.Point { y: 2, x: 1 };
        DECLARE pixel g.Point<INT64> DEFAULT NEW g.Point<INT64> { x: 1, y: 2 };
        FROM one_row |> SELECT p.x + pixel.x AS x, p.y AS y
        |> AGGREGATE mark_symbol(x => x, y => y) AS chart;";
    let project = SqlProject::open(
        "points",
        vec![
            ("avenger.toml".into(), vec![]),
            (module.into(), source.as_bytes().to_vec()),
            (CHART.into(), chart.as_bytes().to_vec()),
        ],
    )
    .await
    .unwrap();
    assert!(
        project.diagnostics(CHART).is_empty(),
        "{:?}",
        project.diagnostics(CHART)
    );
    let original = project.charts(CHART).await.unwrap();
    assert_eq!(original.len(), 1);
    let at = chart.find("Point DEFAULT").unwrap() as u32;
    let pixel = chart.find("Point<INT64>").unwrap() as u32;
    let explicit = project.hover(CHART, pixel).unwrap().markdown;
    assert!(explicit.contains("x INT64"), "{explicit}");
    assert!(project
        .hover(CHART, at)
        .unwrap()
        .markdown
        .contains("x FLOAT64"));
    project
        .set_text(module, source.replace("FLOAT64", "DATE"))
        .await
        .unwrap();
    assert!(!project.diagnostics(CHART).is_empty());
    assert!(project
        .hover(CHART, at)
        .unwrap()
        .markdown
        .contains("x DATE"));
    assert!(project
        .hover(CHART, pixel)
        .unwrap()
        .markdown
        .contains("x INT64"));
    project
        .set_text(module, source.replace("y T", "z T"))
        .await
        .unwrap();
    assert!(!project.diagnostics(CHART).is_empty());
    project.set_text(module, source.into()).await.unwrap();
    assert!(project.diagnostics(CHART).is_empty());
    assert_eq!(project.charts(CHART).await.unwrap().len(), 1);
}
