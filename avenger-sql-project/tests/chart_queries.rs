//! The runs of a project's chart queries through its store of results: the rows that a collect
//! gives, equal to its frame's, the results that a later run reuses, and the files that a run
//! checks before it reuses a result that reads them.

use std::{
    path::Path,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

use async_trait::async_trait;
use avenger_sql::analysis::Overrides;
use avenger_sql_project::{ChartQuery, FileSource, LoadedProject, ProjectFiles};
use datafusion::{
    arrow::{
        array::{Int64Array, RecordBatch, StringArray},
        datatypes::{DataType, Field, Schema, SchemaRef},
        util::pretty::pretty_format_batches,
    },
    catalog::{Session, TableProvider},
    common::{Result, ScalarValue},
    datasource::{MemTable, TableType},
    logical_expr::Expr,
    physical_plan::ExecutionPlan,
    prelude::SessionContext,
};

/// A table of the host that counts the scans that runs plan of it.
#[derive(Debug)]
struct Counted {
    table: MemTable,
    scans: Arc<AtomicUsize>,
}

#[async_trait]
impl TableProvider for Counted {
    fn schema(&self) -> SchemaRef {
        self.table.schema()
    }

    fn table_type(&self) -> TableType {
        TableType::Base
    }

    async fn scan(
        &self,
        state: &dyn Session,
        projection: Option<&Vec<usize>>,
        filters: &[Expr],
        limit: Option<usize>,
    ) -> Result<Arc<dyn ExecutionPlan>> {
        self.scans.fetch_add(1, Ordering::SeqCst);
        self.table.scan(state, projection, filters, limit).await
    }
}

/// A project in a temporary directory, with a data script of the table `regions` of a CSV file
/// and of the view `east` over it, and the host's table `host`, whose scans count in the
/// returned counter.
async fn project() -> (tempfile::TempDir, LoadedProject, Arc<AtomicUsize>) {
    project_in(SessionContext::new()).await
}

/// The lines of a file of JSON objects, of 60 trips: a table as a project reads one from a
/// file, with a schema that the reader infers, strings of the reader's own type, a date as a
/// string, nine columns of which the first is a name, and combinations of `kind` and `zone`
/// that no row holds.
fn trips() -> String {
    let zones = ["north", "south", "east", "west"];
    let mut lines = String::new();
    for row in 0..60_usize {
        let kind = ["bus", "tram", "ferry"][row % 3];
        // A ferry stops only in two zones, so a count of each kind and zone lacks rows.
        let zone = match kind {
            "ferry" => zones[row % 2],
            _ => zones[(row * 7 + row / 5) % 4],
        };
        let km = ((row * 37) % 101) as f64 / 4.0 + 1.0;
        let day = format!("2024-{:02}-{:02}", 1 + (row * 5) % 6, 1 + (row * 11) % 27);
        lines.push_str(&format!(
            "{{\"name\": \"trip {row:02}\", \"km\": {km}, \"stops\": {}, \"wait\": {}, \
             \"day\": \"{day}\", \"fare\": {}, \"kind\": \"{kind}\", \"zone\": \"{zone}\", \
             \"rating\": {}}}\n",
            1 + (row * 3) % 9,
            (row % 13) as f64 / 2.0,
            2 + (row * 5) % 17,
            1 + row % 5,
        ));
    }
    lines
}

/// The [`project`] in the session `ctx`.
async fn project_in(ctx: SessionContext) -> (tempfile::TempDir, LoadedProject, Arc<AtomicUsize>) {
    let root = tempfile::tempdir().unwrap();
    let files = [
        ("avenger.toml", "[project]\nname = \"charts\"\nformat = 1\n"),
        ("data/regions.csv", "region,name\neast,East\nwest,West\n"),
        ("data/sales.csv", "k,amount\na,10\nb,20\n"),
        (
            "data/events.csv",
            "k,v,d\na,1,2024-01-15\nb,2,2024-02-03\na,3,2024-02-20\nc,4,2024-03-01\nb,5,2024-04-11\na,6,2024-04-30\n",
        ),
        (
            "modules/observed.av.sql",
            "MODULE observed; CREATE PUBLIC EXTERNAL TABLE events (k STRING, v INT64, d DATE) \
             OPTIONS (format = 'CSV', skip_leading_rows = 1, uris = ['events.csv']);\n",
        ),
        ("data/trips.json", &trips()),
        (
            "modules/travel.av.sql",
            "MODULE travel; CREATE PUBLIC EXTERNAL TABLE trips OPTIONS (format = 'JSON', uris = ['trips.json']);\n",
        ),
        (
            "modules/geo.av.sql",
            "MODULE geo; CREATE PUBLIC EXTERNAL TABLE regions OPTIONS (format = 'CSV', uris = ['regions.csv']);\n\
             CREATE PUBLIC VIEW east AS (FROM regions |> WHERE region = 'east');\n",
        ),
    ];
    for (path, text) in files {
        write(root.path(), path, text);
    }
    let schema = Arc::new(Schema::new(vec![
        Field::new("k", DataType::Utf8, false),
        Field::new("v", DataType::Int64, false),
    ]));
    let batch = RecordBatch::try_new(
        schema.clone(),
        vec![
            Arc::new(StringArray::from(vec!["a", "b", "a", "c"])),
            Arc::new(Int64Array::from(vec![1, 2, 3, 4])),
        ],
    )
    .unwrap();
    let scans = Arc::new(AtomicUsize::new(0));
    let host = Counted {
        table: MemTable::try_new(schema, vec![vec![batch]]).unwrap(),
        scans: scans.clone(),
    };
    ctx.register_table("host", Arc::new(host)).unwrap();
    let files = ProjectFiles::open(FileSource::directory(root.path()).unwrap())
        .await
        .unwrap();
    let mount =
        avenger_sql::catalog::ModuleMount::from_schema(&ctx, vec!["fixture".into()], "public")
            .await
            .unwrap();
    let project = LoadedProject::load_with_mounts(files, ctx, vec![mount])
        .await
        .unwrap();
    (root, project, scans)
}

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

const CHART: &str = "charts/chart.av.sql";

/// The rows of the chart script `text`, collected through the project's store, as a table.
async fn collected(project: &LoadedProject, text: &str, overrides: &Overrides) -> String {
    let query = project
        .run_chart_with(CHART, text, overrides)
        .await
        .unwrap();
    let batches = query.collect().await.unwrap();
    for batch in &batches {
        assert_eq!(batch.schema(), query.schema());
    }
    pretty_format_batches(&batches).unwrap().to_string()
}

/// The rows of the chart script `text`, collected from its frame, without the store, as a table.
async fn direct(project: &LoadedProject, text: &str) -> String {
    direct_with(project, text, &Overrides::new()).await
}

#[tokio::test]
async fn a_collect_gives_the_rows_of_its_frame() {
    let (_root, project, _) = project().await;
    let texts = [
        // A variable, which the graph takes as a parameter.
        "IMPORT MODULE fixture.*; DECLARE least INT64 DEFAULT 2;\nFROM host |> WHERE v >= least |> ORDER BY v",
        // A lump of a column whose rows a variable filters, so the graph cuts between them.
        "IMPORT MODULE fixture.*; DECLARE least INT64 DEFAULT 2;\nFROM host |> WHERE v >= least |> SET k = lump(k, n => 1) OVER () |> ORDER BY v",
        // A selection, whose empty state the graph binds, so it keeps every row.
        "IMPORT MODULE fixture.*; DECLARE brush SELECTION;\nFROM host |> WHERE brush AND v > 1 |> ORDER BY v",
        // An order, and projections after it.
        "IMPORT MODULE fixture.*; FROM host |> ORDER BY v DESC |> SELECT k |> SELECT k AS key",
        // Two columns of one name.
        "IMPORT MODULE fixture.*; FROM host |> SELECT k, v AS k |> ORDER BY 2",
    ];
    for text in texts {
        let overrides = Overrides::new();
        assert_eq!(
            collected(&project, text, &overrides).await,
            direct(&project, text).await,
            "{text}"
        );
    }
}

#[tokio::test]
async fn a_collect_of_a_shared_input_gives_the_rows_of_its_frame() {
    // One partition, so the groups of the mark's items keep one order from run to run.
    let config = datafusion::prelude::SessionConfig::new().with_target_partitions(1);
    let (_root, project, _) = project_in(SessionContext::new_with_config(config)).await;
    // A mark whose channels compute statistics reads a shared input.
    let text =
        "IMPORT MODULE fixture.*; FROM host |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart";
    assert_eq!(
        collected(&project, text, &Overrides::new()).await,
        direct(&project, text).await
    );
}

/// A column of a shared input whose type the analyzer coerces: the results of the `IF` are a
/// string column of a table and a string literal, of two types of strings, and the mark's
/// statistic reads the column from the shared input.
#[tokio::test]
async fn a_mark_reads_a_coerced_column_of_its_shared_input() {
    let config = datafusion::prelude::SessionConfig::new().with_target_partitions(1);
    let (_root, project, _) = project_in(SessionContext::new_with_config(config)).await;
    let text = "IMPORT MODULE fixture.*; FROM host |> EXTEND IF(v > 1, k, 'low') AS color \
                |> AGGREGATE mark_bar(x => k, y => COUNT(*), fill => color) AS chart";
    assert_eq!(
        collected(&project, text, &Overrides::new()).await,
        direct(&project, text).await
    );
}

#[tokio::test]
async fn a_chart_column_keeps_its_extension_type() {
    let (_root, project, _) = project().await;
    let text =
        "IMPORT MODULE fixture.*; FROM host |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart";
    let query = project.run_chart(CHART, text).await.unwrap();
    let batches = query.collect().await.unwrap();
    let schema = batches[0].schema();
    assert!(avenger_chart::results::is_chart_field(
        schema.field_with_name("chart").unwrap()
    ));
}

#[tokio::test]
async fn an_unchanged_chart_runs_again_from_its_kept_result() {
    let (_root, project, scans) = project().await;
    let texts = [
        "IMPORT MODULE fixture.*; FROM host |> AGGREGATE SUM(v) AS total GROUP BY k |> ORDER BY k",
        // Charts whose channels call `value`, `datum`, a channel function, and a restyle, over
        // the rows of the table and over an aggregate of them.
        "IMPORT MODULE fixture.*; DECLARE brush SELECTION;\nFROM host |> AGGREGATE mark_symbol(x => x(v, title => 'V'), y => v, \
         fill => IF(brush, value('red'), value('gray')), opacity => datum(0.5)) AS chart",
        "IMPORT MODULE fixture.*; FROM host |> AGGREGATE mark_bar(x => k, y => SUM(v), fill => value('red')) AS chart",
        // A table of files, whose listing a run checks before it reuses a result that reads it.
        "IMPORT MODULE fixture.*; CREATE EXTERNAL TABLE sales OPTIONS (format = 'CSV', uris = ['sales.csv']);\n\
         FROM host JOIN sales USING (k) |> SELECT k, v, amount |> ORDER BY v",
    ];
    for text in texts {
        let overrides = Overrides::new();
        let first = collected(&project, text, &overrides).await;
        let scanned = scans.load(Ordering::SeqCst);
        assert_eq!(collected(&project, text, &overrides).await, first, "{text}");
        assert_eq!(scans.load(Ordering::SeqCst), scanned, "{text}");
    }
}

/// A scalar subquery over no row is `NULL`, also where its expression is never `NULL`, in the
/// plans that the graph cuts as in a run of the frame.
#[tokio::test]
async fn a_scalar_subquery_over_no_row_is_null_through_the_store() {
    let (_root, project, _) = project().await;
    let texts = [
        // As the value of a variable, which keeps the rows of the key `b`.
        "IMPORT MODULE fixture.*; DECLARE found STRING;\n\
         SET found = IFNULL((FROM host |> WHERE v > 1000 |> SELECT 'a'), 'b');\n\
         FROM host |> WHERE k = found |> SELECT k AS f, v |> ORDER BY v",
        // As a column of a table.
        "IMPORT MODULE fixture.*; FROM host |> SELECT IFNULL((FROM host |> WHERE v > 1000 |> SELECT 'a'), 'b') AS f, v \
         |> ORDER BY v",
    ];
    for text in texts {
        let rows = collected(&project, text, &Overrides::new()).await;
        assert_eq!(rows, direct(&project, text).await, "{text}");
        assert!(rows.contains("| b "), "{rows}");
        assert!(!rows.contains("| a "), "{rows}");
    }
}

#[tokio::test]
async fn a_new_value_of_a_variable_reruns_what_reads_it() {
    let (_root, project, scans) = project().await;
    let text = "IMPORT MODULE fixture.*; DECLARE least INT64 DEFAULT 0;\n\
                FROM host |> AGGREGATE SUM(v) AS total GROUP BY k |> WHERE total >= least |> ORDER BY k";
    let least =
        |value: i64| Overrides::from([("least".to_string(), ScalarValue::Int64(Some(value)))]);
    let all = collected(&project, text, &least(0)).await;
    let scanned = scans.load(Ordering::SeqCst);
    let some = collected(&project, text, &least(3)).await;
    // The aggregate below the filter is kept, so the new value reads no table.
    assert_eq!(scans.load(Ordering::SeqCst), scanned);
    assert_ne!(some, all);
    assert_eq!(some, direct_with(&project, text, &least(3)).await);
}

/// A new value of a variable chooses another branch of a `CASE` over the kept result of its input,
/// so the choice reads no table, and the old value chooses the first branch again.
#[tokio::test]
async fn a_new_value_of_a_variable_chooses_another_branch_from_the_kept_input() {
    let (_root, project, scans) = project().await;
    let text = "IMPORT MODULE fixture.*; DECLARE pick INT64 DEFAULT 1;\n\
                FROM host |> AGGREGATE SUM(v) AS total GROUP BY k \
                |> CASE WHEN pick = 1 THEN (|> WHERE total > 2) ELSE (|> SET total = total * 10) END \
                |> ORDER BY k";
    let pick =
        |value: i64| Overrides::from([("pick".to_string(), ScalarValue::Int64(Some(value)))]);
    let first = collected(&project, text, &pick(1)).await;
    let scanned = scans.load(Ordering::SeqCst);
    let other = collected(&project, text, &pick(2)).await;
    assert_eq!(collected(&project, text, &pick(1)).await, first);
    assert_eq!(scans.load(Ordering::SeqCst), scanned);
    assert_ne!(other, first);
    assert_eq!(other, direct_with(&project, text, &pick(2)).await);
}

/// A widget sets its variable in place of the variable's `DEFAULT`, so a `SET` of another
/// variable that reads it is computed from the widget's value, and so are the rows of a chart
/// that reads that other variable: in a run of the script with the value, and in a run of the
/// live graph, which a window keeps. The graph takes the values of widgets only for the
/// variables that the widgets of the script set, and only in the types of those variables.
#[tokio::test]
async fn a_new_value_of_the_variable_of_a_widget_changes_the_rows_that_read_a_set_of_it() {
    let (_root, project, _) = project().await;
    let text = "IMPORT MODULE fixture.*; DECLARE least_text STRING DEFAULT '0' WITH STREAM;\n\
                DECLARE least INT64;\n\
                DECLARE twice INT64;\n\
                DECLARE other INT64 DEFAULT 0;\n\
                IMPORT MODULE avenger.controls.text_input;\n\
                SET least = CAST(least_text AS INT64);\n\
                SET twice = least * 2;\n\
                FROM one_row |> SELECT text_input(least_text, &least_text, id => 'least') AS controls;\n\
                FROM host |> AGGREGATE SUM(v) AS total GROUP BY k \
                |> WHERE total >= twice + other |> ORDER BY k";
    let rows = |values: Overrides| {
        let project = &project;
        async move {
            let query = project.run_chart_with(CHART, text, &values).await;
            let query = query.unwrap();
            // The rows of the chart depend on the widget's variable through the `SET`.
            let reads: Vec<&str> = query.variable_reads().iter().map(String::as_str).collect();
            assert_eq!(reads, ["least", "least_text", "other", "twice"]);
            pretty_format_batches(&query.collect().await.unwrap())
                .unwrap()
                .to_string()
        }
    };
    let value = |name: &str, value: &str| (name.to_string(), ScalarValue::from(value));
    let all = rows(Overrides::new()).await;
    assert_eq!(all, collected(&project, text, &Overrides::new()).await);
    // The widget at 2 keeps the groups whose total is 4 or more: `a` and `c`.
    let some = rows(Overrides::from([value("least_text", "2")])).await;
    assert_ne!(some, all);
    let filtered = "IMPORT MODULE fixture.*; FROM host |> AGGREGATE SUM(v) AS total GROUP BY k |> WHERE total >= 4 \
                    |> ORDER BY k";
    assert_eq!(some, direct(&project, filtered).await);
    // The live graph of the query gives the same rows when the control edits `least_text`.
    let parts = [
        part(text, "FROM one_row |> SELECT text_input"),
        part(text, "FROM host |> AGGREGATE SUM"),
    ];
    let queries = project
        .run_parts(CHART, text, &parts, &Overrides::new())
        .await
        .unwrap();
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    let ran = |values: Overrides| {
        let graph = &graph;
        async move {
            let ran = graph
                .run(&Default::default(), &graph_values(&values), None)
                .await;
            pretty_format_batches(&ran.unwrap()[1]).unwrap().to_string()
        }
    };
    assert_eq!(ran(Overrides::new()).await, all);
    // No widget sets `other`, so a value of it is no value of the run.
    let same = ran(Overrides::from([(
        "other".to_string(),
        ScalarValue::Int64(Some(100)),
    )]))
    .await;
    assert_eq!(same, all);
    // A value of another type than the variable is no value of the run, and not a cast of it.
    let wrong = Overrides::from([("least_text".to_string(), ScalarValue::Float64(Some(2.5)))]);
    assert_eq!(ran(wrong).await, all);
    deliver_input(&graph, text_edit("least", "2"))
        .await
        .unwrap();
    assert_eq!(ran(Overrides::new()).await, some);
}

/// A `DEFAULT` is computed once, when the script opens, so a `DEFAULT` that reads the initial
/// value of a variable keeps that value when a control later updates the variable.
#[tokio::test]
async fn a_default_that_reads_the_variable_of_a_widget_keeps_its_first_value() {
    let (_root, project, _) = project().await;
    let text = "IMPORT MODULE fixture.*; DECLARE seed STRING DEFAULT '0';\n\
                DECLARE least_text STRING DEFAULT seed WITH STREAM;\n\
                DECLARE twice INT64 DEFAULT CAST(seed AS INT64) * 2;\n\
                IMPORT MODULE avenger.controls.text_input;\n\
                FROM one_row |> SELECT text_input(least_text, &least_text, id => 'least') AS controls;\n\
                FROM host |> AGGREGATE SUM(v) AS total GROUP BY k \
                |> WHERE total >= twice |> ORDER BY k";
    let all = collected(&project, text, &Overrides::new()).await;
    let parts = [
        part(text, "FROM one_row |> SELECT text_input"),
        part(text, "FROM host |> AGGREGATE SUM"),
    ];
    let queries = project
        .run_parts(CHART, text, &parts, &Overrides::new())
        .await
        .unwrap();
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    deliver_input(&graph, text_edit("least", "2"))
        .await
        .unwrap();
    let ran = graph
        .run(&Default::default(), &Default::default(), None)
        .await
        .unwrap();
    assert_eq!(pretty_format_batches(&ran[1]).unwrap().to_string(), all);
}

#[tokio::test]
async fn a_mark_of_constants_draws_the_rows_of_a_run_of_the_graph() {
    let (_root, project, _) = project().await;
    let text = "IMPORT MODULE fixture.*; DECLARE least STRING DEFAULT '0' WITH STREAM;\n\
                IMPORT MODULE avenger.controls.text_input;\n\
                FROM one_row |> SELECT text_input(least, &least, id => 'least') AS controls;\n\
                FROM host |> WHERE v >= CAST(least AS INT64) \
                |> AGGREGATE mark_symbol(x => value(0.5), y => value(0.5)) AS chart";
    let moved = Overrides::from([("least".to_string(), ScalarValue::from("2"))]);
    let direct = collected(&project, text, &moved).await;
    let parts = [
        part(text, "FROM one_row |> SELECT text_input"),
        part(text, "FROM host |> WHERE v >="),
    ];
    let queries = project
        .run_parts(CHART, text, &parts, &Overrides::new())
        .await
        .unwrap();
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    deliver_input(&graph, text_edit("least", "2"))
        .await
        .unwrap();
    let ran = graph
        .run(&Default::default(), &Default::default(), None)
        .await
        .unwrap();
    assert_eq!(pretty_format_batches(&ran[1]).unwrap().to_string(), direct);
    assert_ne!(direct, collected(&project, text, &Overrides::new()).await);
}

/// The rows of the chart script `text` with `overrides`, collected from its frame, as a table.
async fn direct_with(project: &LoadedProject, text: &str, overrides: &Overrides) -> String {
    let query = project
        .run_chart_with(CHART, text, overrides)
        .await
        .unwrap();
    let batches = query.into_frame().collect().await.unwrap();
    pretty_format_batches(&batches).unwrap().to_string()
}

#[tokio::test]
async fn a_changed_file_gives_its_new_rows() {
    let (root, mut project, _) = project().await;
    let texts = [
        "IMPORT MODULE geo.*; FROM regions |> ORDER BY region",
        "IMPORT MODULE geo.*; FROM east",
        "CREATE EXTERNAL TABLE sales OPTIONS (format = 'CSV', uris = ['sales.csv']);\n\
         FROM sales |> AGGREGATE SUM(amount) AS total",
    ];
    let overrides = Overrides::new();
    let before: Vec<String> = collect_all(&project, &texts, &overrides).await;
    // Without a reload, as when no watcher sees the change, a run lists the files again.
    write(
        root.path(),
        "data/regions.csv",
        "region,name\neast,Eastern\nwest,West\nnorth,North\n",
    );
    write(
        root.path(),
        "data/sales.csv",
        "k,amount\na,10\nb,20\nc,30\n",
    );
    let after = collect_all(&project, &texts, &overrides).await;
    for ((text, before), after) in texts.iter().zip(&before).zip(&after) {
        assert_ne!(before, after, "{text}");
        assert_eq!(*after, direct(&project, text).await, "{text}");
    }
    // After a reload, which registers the tables again.
    project
        .reload_files(&["data/regions.csv", "data/sales.csv"])
        .await;
    for (text, after) in texts.iter().zip(&after) {
        assert_eq!(
            collected(&project, text, &overrides).await,
            *after,
            "{text}"
        );
    }
}

/// A live graph lists the files of its tables at each run, as the collect of a chart query does,
/// so a host that keeps the graph shows the rows of a file that changed without a reload.
#[tokio::test]
async fn a_live_graph_gives_the_new_rows_of_a_changed_file() {
    let (root, project, _) = project().await;
    let text = "IMPORT MODULE geo.*; FROM regions |> ORDER BY region";
    // The query does not collect, so only the builder of the graph sets the check of the files.
    let query = project.run_chart(CHART, text).await.unwrap();
    let graph = query.chart_graph().unwrap();
    let rows = || async {
        let ran = graph
            .run(&Default::default(), &Default::default(), None)
            .await;
        pretty_format_batches(&ran.unwrap()[0]).unwrap().to_string()
    };
    let before = rows().await;
    write(
        root.path(),
        "data/regions.csv",
        "region,name\neast,Eastern\nwest,West\nnorth,North\n",
    );
    let after = rows().await;
    assert_ne!(before, after);
    assert_eq!(after, direct(&project, text).await);
}

/// The collected rows of each of `texts`, in order.
async fn collect_all(
    project: &LoadedProject,
    texts: &[&str],
    overrides: &Overrides,
) -> Vec<String> {
    let mut rows = Vec::new();
    for text in texts {
        rows.push(collected(project, text, overrides).await);
    }
    rows
}

#[tokio::test]
async fn a_chart_reruns_with_the_clauses_of_its_selections() {
    use avenger_selection::{Clause, Condition};
    let (_root, project, _) = project().await;
    let text = "IMPORT MODULE fixture.*; DECLARE brush SELECTION;\nDECLARE other SELECTION;\n\
                FROM host |> WHERE brush |> ORDER BY v";
    let query = project.run_chart(CHART, text).await.unwrap();
    // The query reads `brush`, so only a new state of `brush` reruns it.
    assert_eq!(query.reads().into_iter().collect::<Vec<_>>(), ["brush"]);
    let values = Arc::new(StringArray::from(vec!["a"]));
    let clauses = vec![Clause::new("scatter").condition(Condition::values("k", None, values))];
    let states = [("brush".to_string(), clauses)];
    let query = query
        .with_clauses(states.iter().map(|(name, clauses)| (name, clauses)))
        .await
        .unwrap();
    let rows = pretty_format_batches(&query.collect().await.unwrap())
        .unwrap()
        .to_string();
    let framed = pretty_format_batches(&query.frame().clone().collect().await.unwrap())
        .unwrap()
        .to_string();
    let expected = "\
+---+---+
| k | v |
+---+---+
| a | 1 |
| a | 3 |
+---+---+";
    assert_eq!(rows, expected);
    assert_eq!(framed, expected);
}

/// The bytes of the chart of the first row of `batches`.
fn chart_bytes(batches: &[RecordBatch]) -> Vec<u8> {
    use datafusion::arrow::array::AsArray;
    let column = batches[0].column(0);
    match column.data_type() {
        DataType::BinaryView => column.as_binary_view().value(0).to_vec(),
        _ => column.as_binary::<i32>().value(0).to_vec(),
    }
}

/// The file of the baked graph of the charts of `queries`, as a page reads it.
async fn encode(
    queries: &[avenger_sql_project::ChartQuery],
) -> avenger_query_graph::chart_graph::Encoded {
    let session = avenger_sql::bake::baked_session().unwrap();
    let graph = avenger_sql_project::ChartQuery::chart_graph_of(queries).unwrap();
    let baked = graph.bake(&session.state()).await.unwrap();
    baked.encode().await.unwrap()
}

/// The graph of a chart builds the charts of the project's runs, for an empty brush, for a
/// brush that moves, and for a brush that the reader clears: the live graph, the graph baked,
/// and the graph that the baked graph's file gives.
#[tokio::test]
async fn a_chart_graph_builds_the_charts_of_the_native_run() {
    use avenger_query_graph::chart_graph::ChartGraph;
    use avenger_selection::{Clause, Condition};
    // One partition, so the groups of the mark's items keep one order from run to run.
    let config = datafusion::prelude::SessionConfig::new().with_target_partitions(1);
    let (_root, project, _) = project_in(SessionContext::new_with_config(config)).await;
    let text = "IMPORT MODULE fixture.*; DECLARE brush SELECTION;\n\
                FROM host |> WHERE brush |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart";
    let query = project.run_chart(CHART, text).await.unwrap();
    let session = avenger_sql::bake::baked_session().unwrap();
    let live = query.chart_graph().unwrap();
    let baked = live.bake(&session.state()).await.unwrap();
    let encoded = baked.encode().await.unwrap();
    assert!(encoded.warnings.is_empty(), "{:?}", encoded.warnings);
    let graph = ChartGraph::decode(&encoded.bytes, &session.state()).unwrap();
    assert_eq!(graph.reads().into_iter().collect::<Vec<_>>(), ["brush"]);
    let brushed = |low: i64, high: i64| {
        let ends = Arc::new(Int64Array::from(vec![low, high]));
        vec![Clause::new("scatter").condition(Condition::Range {
            column: "v".into(),
            channel: None,
            ends,
            exclude_start: false,
            exclude_end: false,
            cells: None,
        })]
    };
    let mut charts = Vec::new();
    for clauses in [Vec::new(), brushed(2, 3), brushed(1, 1), Vec::new()] {
        let selections = std::collections::BTreeMap::from([("brush".to_string(), clauses)]);
        let native = (query.clone().with_clauses(&selections).await.unwrap())
            .collect()
            .await
            .unwrap();
        let ran = graph
            .run(&selections, &Default::default(), None)
            .await
            .unwrap();
        assert_eq!(chart_bytes(&ran[0]), chart_bytes(&native));
        charts.push(chart_bytes(&ran[0]));
        for other in [&live, &baked] {
            let ran = other
                .run(&selections, &Default::default(), None)
                .await
                .unwrap();
            assert_eq!(chart_bytes(&ran[0]), chart_bytes(&native));
        }
    }
    assert_ne!(charts[0], charts[1]);
    // The graph's file and a brushed chart, which the browser's test of avenger-query-graph runs,
    // written beside its baselines. Accept them by copying the output over the baselines.
    let output = Path::new(env!("CARGO_MANIFEST_DIR")).join("../avenger-query-graph/tests/output");
    std::fs::create_dir_all(&output).unwrap();
    std::fs::write(output.join("bars.graph"), &encoded.bytes).unwrap();
    std::fs::write(output.join("bars-brushed.chart"), &charts[1]).unwrap();
}

/// The charts of one document travel in one file: its tables are the rows below the charts'
/// brushes, once for the charts that share them, with the columns of the brush's tools.
#[tokio::test]
async fn the_charts_of_a_document_share_the_tables_of_their_graph() {
    use avenger_query_graph::{chart_graph::ChartGraph, proto::ChartGraphFile};
    let (_root, project, _) = project().await;
    let first = "IMPORT MODULE fixture.*; DECLARE brush SELECTION;\n\
                 FROM host |> WHERE brush |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart";
    let second = "IMPORT MODULE fixture.*; DECLARE brush SELECTION;\n\
                  FROM host |> WHERE brush |> AGGREGATE mark_bar(x => k, y => COUNT(*)) AS chart";
    let third =
        "IMPORT MODULE fixture.*; FROM host |> AGGREGATE mark_bar(x => k, y => COUNT(*)) AS chart";
    let mut queries = Vec::new();
    for text in [first, second, third] {
        queries.push(project.run_chart(CHART, text).await.unwrap());
    }
    let encoded = encode(&queries).await;
    assert!(encoded.warnings.is_empty(), "{:?}", encoded.warnings);
    let file = ChartGraphFile::from_bytes(&encoded.bytes).unwrap();
    assert_eq!(file.tables.len(), 1);
    let plans: Vec<bool> = (file.charts.iter().map(|chart| chart.plan.is_some())).collect();
    assert_eq!(plans, [true, true, false]);
    let session = avenger_sql::bake::baked_session().unwrap();
    let graph = ChartGraph::decode(&encoded.bytes, &session.state()).unwrap();
    let outputs = graph
        .run(&Default::default(), &Default::default(), None)
        .await
        .unwrap();
    assert_eq!(outputs.len(), 3);
}

/// The rows that a baked graph keeps for empty selections have the order of its runs, also when the
/// project's session plans with several partitions, so a chart keeps the order of its marks when a
/// brush first moves: a brush of every row builds the chart of the first rows.
#[tokio::test]
async fn the_first_rows_of_a_baked_graph_have_the_order_of_its_runs() {
    use avenger_query_graph::chart_graph::ChartGraph;
    use avenger_selection::{Clause, Condition};
    let config = datafusion::prelude::SessionConfig::new().with_target_partitions(8);
    let (_root, project, _) = project_in(SessionContext::new_with_config(config)).await;
    let text = "IMPORT MODULE fixture.*; DECLARE brush SELECTION;\n\
                FROM host |> WHERE brush |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart";
    let query = project.run_chart(CHART, text).await.unwrap();
    let encoded = encode(std::slice::from_ref(&query)).await;
    let session = avenger_sql::bake::baked_session().unwrap();
    let graph = ChartGraph::decode(&encoded.bytes, &session.state()).unwrap();
    let first = graph
        .run(&Default::default(), &Default::default(), None)
        .await
        .unwrap();
    let every = vec![Clause::new("scatter").condition(Condition::Range {
        column: "v".into(),
        channel: None,
        ends: Arc::new(Int64Array::from(vec![-100, 100])),
        exclude_start: false,
        exclude_end: false,
        cells: None,
    })];
    let selections = std::collections::BTreeMap::from([("brush".to_string(), every)]);
    let ran = graph
        .run(&selections, &Default::default(), None)
        .await
        .unwrap();
    assert_eq!(chart_bytes(&ran[0]), chart_bytes(&first[0]));
}

/// The clauses of a brush of the values `v` from `low` to `high`.
fn brushed(low: i64, high: i64) -> Vec<avenger_selection::Clause> {
    use avenger_selection::{Clause, Condition};
    let ends = Arc::new(Int64Array::from(vec![low, high]));
    vec![Clause::new("scatter").condition(Condition::Range {
        column: "v".into(),
        channel: None,
        ends,
        exclude_start: false,
        exclude_end: false,
        cells: None,
    })]
}

/// The chart that the file of a baked graph builds of `query` for each of a series of states of the
/// selection `brush`, each equal to the chart of the project's run, or the file's warnings. The
/// graph is of a document of two charts: `brusher`, whose tool writes the brush over `v`, so the
/// graph's tables hold `v`, and `query`.
async fn file_charts(
    brusher: &ChartQuery,
    query: &ChartQuery,
) -> Result<Vec<Vec<u8>>, Vec<String>> {
    use avenger_query_graph::chart_graph::ChartGraph;
    let encoded = encode(&[brusher.clone(), query.clone()]).await;
    if !encoded.warnings.is_empty() {
        return Err(encoded.warnings);
    }
    let session = avenger_sql::bake::baked_session().unwrap();
    let graph = ChartGraph::decode(&encoded.bytes, &session.state()).unwrap();
    let mut charts = Vec::new();
    for clauses in [Vec::new(), brushed(2, 3), brushed(1, 1), Vec::new()] {
        let selections = std::collections::BTreeMap::from([("brush".to_string(), clauses)]);
        let native = (query.clone().with_clauses(&selections).await.unwrap())
            .collect()
            .await
            .unwrap();
        let ran = graph
            .run(&selections, &Default::default(), None)
            .await
            .unwrap();
        assert_eq!(chart_bytes(&ran[1]), chart_bytes(&native));
        charts.push(chart_bytes(&ran[1]));
    }
    // A node whose plan fails to prepare computes at the cost of a node without one.
    assert_eq!(graph.fallbacks(), Vec::<String>::new());
    Ok(charts)
}

/// A session of one partition, so the groups of the marks' items keep one order from run to run.
async fn one_partition() -> (tempfile::TempDir, LoadedProject) {
    let config = datafusion::prelude::SessionConfig::new().with_target_partitions(1);
    let (root, project, _) = project_in(SessionContext::new_with_config(config)).await;
    (root, project)
}

/// The cases of the survey: a chart that filters `events`, a table of a CSV file, by `WHERE brush`
/// and calls one function above the filter, by the function's name.
const SURVEY: &[(&str, &str)] = &[
    ("UPPER", "|> SELECT UPPER(k) AS x, v |> AGGREGATE mark_bar(x => x, y => SUM(v)) AS chart"),
    (
        "layer",
        "|> AGGREGATE layer(mark_bar(x => k, y => SUM(v)), mark_symbol(x => k, y => SUM(v))) AS chart",
    ),
    (
        "FORMAT_DATE",
        "|> SELECT FORMAT_DATE('%b', d) AS x, v |> AGGREGATE mark_bar(x => x, y => SUM(v)) AS chart",
    ),
    (
        "PARSE_DATE",
        "|> SELECT PARSE_DATE('%Y-%m-%d', FORMAT_DATE('%Y-%m-01', d)) AS x, v \
         |> AGGREGATE mark_bar(x => x, y => SUM(v)) AS chart",
    ),
    (
        "CAST AS STRING",
        "|> SELECT CAST(v * 1.5 AS STRING) AS x, v |> AGGREGATE mark_bar(x => x, y => SUM(v)) AS chart",
    ),
    (
        "TO_HEX",
        "|> SELECT TO_HEX(CAST(k AS BYTES)) AS x, v |> AGGREGATE mark_bar(x => x, y => SUM(v)) AS chart",
    ),
    (
        "INTERVAL",
        "|> SELECT DATE_ADD(d, INTERVAL v DAY) AS x, v |> AGGREGATE mark_bar(x => x, y => SUM(v)) AS chart",
    ),
    (
        "REGEXP_CONTAINS",
        "|> SELECT IF(REGEXP_CONTAINS(k, r'^a'), 'a', 'other') AS x, v \
         |> AGGREGATE mark_bar(x => x, y => SUM(v)) AS chart",
    ),
    (
        "FORMAT",
        "|> SELECT FORMAT('%d', v) AS x, v |> AGGREGATE mark_bar(x => x, y => SUM(v)) AS chart",
    ),
    (
        "INITCAP",
        "|> SELECT INITCAP(k) AS x, v |> AGGREGATE mark_bar(x => x, y => SUM(v)) AS chart",
    ),
    ("bin", "|> AGGREGATE mark_bar(x => bin(v), y => COUNT(*)) AS chart"),
    (
        "timeunit",
        "|> AGGREGATE mark_bar(x => timeunit(d, unit => 'month'), y => COUNT(*)) AS chart",
    ),
    ("lump", "|> AGGREGATE mark_bar(x => lump(k, n => 1), y => COUNT(*)) AS chart"),
    (
        "stack",
        "|> AGGREGATE mark_area(x => v, y => stack(COUNT(*)), color => k) AS chart",
    ),
    (
        "impute",
        "|> AGGREGATE COUNT(*) AS c GROUP BY k, v |> CALL impute(v, [k], c, value => 0) \
         |> AGGREGATE mark_line(x => v, y => c, color => k) AS chart",
    ),
    (
        "MATCH_RECOGNIZE",
        "|> MATCH_RECOGNIZE(PARTITION BY k ORDER BY v MEASURES first(v) AS low, last(v) AS high \
         PATTERN (up+) DEFINE up AS v > 0) |> AGGREGATE mark_bar(x => k, y => SUM(high)) AS chart",
    ),
];

/// A fitted widget follows changes in its input rows. A fixed domain does not.
const WIDGET_SURVEY: &[(&str, &str, bool)] = &[
    (
        "a panel of widgets",
        "IMPORT MODULE observed.*; DECLARE span STRUCT<low INT64, high INT64> WITH STREAM; DECLARE kinds ARRAY<STRING> WITH STREAM;\n\
         FROM events |> WHERE brush |> AGGREGATE vconcat(range_slider(span, &span, v, id => 'values'), \
         checkboxes(kinds, &kinds, k, id => 'items')) AS chart",
        true,
    ),
    (
        "slider of a variable",
        "IMPORT MODULE observed.*; DECLARE least INT64 DEFAULT 2 WITH STREAM;\n\
         FROM events |> WHERE brush |> AGGREGATE slider(least, &least, v) AS chart",
        true,
    ),
    (
        "range_slider of a variable",
        "IMPORT MODULE observed.*; DECLARE span STRUCT<low INT64, high INT64> DEFAULT STRUCT(2 AS low, 5 AS high) WITH STREAM;\n\
         FROM events |> WHERE brush |> AGGREGATE range_slider(span, &span, v) AS chart",
        true,
    ),
    (
        "radio of a variable",
        "IMPORT MODULE observed.*; DECLARE pick STRING DEFAULT 'a' WITH STREAM;\n\
         FROM events |> WHERE brush |> AGGREGATE radio(pick, &pick, k, clear_label => 'All') AS chart",
        true,
    ),
    (
        "checkboxes of a variable",
        "IMPORT MODULE observed.*; DECLARE kinds ARRAY<STRING> DEFAULT ['a', 'b'] WITH STREAM;\n\
         FROM events |> WHERE brush |> AGGREGATE checkboxes(kinds, &kinds, k) AS chart",
        true,
    ),
    (
        "checkbox of a variable",
        "IMPORT MODULE observed.*; DECLARE every BOOL DEFAULT TRUE WITH STREAM;\n\
         FROM events |> WHERE brush \
         |> AGGREGATE hconcat(checkbox(every, &every, label => 'Every row'), \
         mark_bar(x => k, y => SUM(v))) AS chart",
        true,
    ),
    (
        "a widget of a variable in a layer",
        "IMPORT MODULE observed.*; DECLARE search STRING DEFAULT '' WITH STREAM;\n\
         FROM events |> WHERE brush \
         |> AGGREGATE layer(mark_bar(x => bin(v), y => COUNT(*)), \
         controls => [text_input(search, &search)]) AS chart",
        true,
    ),
];

/// The threshold widget is excluded from its own input by the SQL writer ID.
#[tokio::test]
async fn a_graph_s_file_follows_a_widget_and_skips_its_own_clause() {
    let (_root, project) = one_partition().await;
    let text = "IMPORT MODULE observed.*; IMPORT MODULE avenger.controls.text_input;
    DECLARE threshold STRING DEFAULT '' WITH STREAM;
    DECLARE brush SELECTION;
    SET brush = IF(threshold != '', v >= CAST(threshold AS INT64), NULL) OPTIONS (id = 'cutoff');
    FROM events |> WHERE selected(brush, exclude => 'cutoff')
    |> AGGREGATE hconcat(text_input(threshold, &threshold, id => 'minimum'), mark_bar(x => k, y => SUM(v))) AS controls;
    FROM events |> WHERE brush |> AGGREGATE mark_bar(x => k,y => SUM(v)) AS chart";
    let parts = [
        part(text, "FROM events |> WHERE selected"),
        part(text, "FROM events |> WHERE brush"),
    ];
    let queries = project
        .run_parts(CHART, text, &parts, &Overrides::new())
        .await
        .unwrap();
    let mut reference = None;
    for graph in three_graphs(&queries).await {
        let mut snapshots = Vec::new();
        for (i, threshold) in ["", "4", ""].into_iter().enumerate() {
            if i > 0 {
                deliver_input(&graph, text_edit("minimum", threshold))
                    .await
                    .unwrap();
            }
            let ran = graph
                .run(&Default::default(), &Default::default(), None)
                .await
                .unwrap();
            let panel = avenger_chart::Chart::from_bytes(chart_bytes(&ran[0])).unwrap();
            snapshots.push((panel.tables()[0].clone(), chart_bytes(&ran[1])));
        }
        assert_eq!(
            snapshots[0].0, snapshots[1].0,
            "the control keeps its unfiltered rows"
        );
        assert_ne!(snapshots[0].1, snapshots[1].1, "the bars follow the widget");
        assert_eq!(snapshots[0], snapshots[2]);
        assert_eq!(
            &snapshots,
            reference.get_or_insert_with(|| snapshots.clone())
        );
    }
}

/// Each case of the survey builds, from the file of a baked graph, the charts of the project's runs
/// for a brush that moves.
#[tokio::test]
async fn a_graph_s_file_builds_the_charts_of_each_function() {
    let (_root, project) = one_partition().await;
    let brusher = "IMPORT MODULE observed.*; DECLARE brush SELECTION;\n\
                   IMPORT MODULE avenger.tools.*;\n\
                   FROM events |> AGGREGATE mark_symbol(x => v, y => v, \
                   tools => [select(&brush, type => interval(channels => ['x']))]) AS chart";
    let brusher = project.run_chart(CHART, brusher).await.unwrap();
    let mut wrong = Vec::new();
    for (name, pipes) in SURVEY {
        let text = format!("IMPORT MODULE observed.*; DECLARE brush SELECTION;\nFROM events |> WHERE brush {pipes}");
        let query = project.run_chart(CHART, &text).await.unwrap();
        if let Err(warnings) = file_charts(&brusher, &query).await {
            wrong.push(format!("{name}: {warnings:?}"));
        }
    }
    // Each function again above a filter by the variable of a widget, in place of the brush.
    for (name, pipes) in SURVEY {
        let script = |default: &str| {
            format!(
                "IMPORT MODULE observed.*; IMPORT MODULE avenger.controls.text_input;\n\
                 DECLARE least STRING DEFAULT '{default}' WITH STREAM;\n\
                 FROM one_row |> SELECT text_input(least, &least, id => 'ctrl') AS controls;\n\
                 FROM events |> WHERE v >= CAST(least AS INT64) {pipes}"
            )
        };
        wrong.extend(place_differences(&project, name, ["1", "5"], "a variable", script).await);
    }
    for (name, text, fits) in WIDGET_SURVEY {
        let text = if let Some((decls, rest)) = text.rsplit_once(";\n") {
            format!("DECLARE brush SELECTION;\n{decls};\nIMPORT MODULE avenger.controls.*;\n{rest}")
        } else {
            format!("DECLARE brush SELECTION;\nIMPORT MODULE avenger.controls.*;\n{text}")
        };
        let query = project.run_chart(CHART, &text).await.unwrap();
        match file_charts(&brusher, &query).await {
            // A widget that fits its domain to the brushed rows builds another chart for them.
            Ok(charts) if *fits && charts[0] == charts[2] => {
                wrong.push(format!("{name}: the widget does not follow the brush"))
            }
            Ok(_) => {}
            Err(warnings) => wrong.push(format!("{name}: {warnings:?}")),
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The filters of the charts of the test of subqueries: a subquery in one term of the filter
/// with the brush, in each form that DataFusion's message of a plan does not hold, and a scalar
/// subquery, alone and with a reference to the query outside it.
const SUBQUERIES: &[(&str, &str)] = &[
    ("IN", "brush OR k IN (FROM host |> WHERE v > 2 |> SELECT k)"),
    (
        "NOT IN",
        "brush OR k NOT IN (FROM host |> WHERE v > 2 |> SELECT k)",
    ),
    (
        "EXISTS",
        "brush OR EXISTS (FROM host |> WHERE host.k = events.k AND host.v > 2)",
    ),
    (
        "NOT EXISTS",
        "brush OR NOT EXISTS (FROM host |> WHERE host.k = events.k AND host.v > 2)",
    ),
    (
        "a scalar subquery",
        "brush OR v > (FROM host |> AGGREGATE AVG(v)) + 2",
    ),
    (
        "a scalar subquery of the row",
        "brush OR v > (FROM host AS h |> WHERE h.k = events.k |> AGGREGATE SUM(h.v))",
    ),
    (
        "IN, in a term of its own",
        "brush AND k IN (FROM host |> WHERE v > 2 |> SELECT k)",
    ),
];

/// A chart whose filter holds a subquery beside its brush builds, from the file of a baked
/// graph, the charts of the project's runs for a brush that moves: the graph holds the subquery
/// as a join, so the plan passes through the file.
#[tokio::test]
async fn a_graph_s_file_follows_a_brush_beside_a_subquery() {
    let (_root, project) = one_partition().await;
    let brusher = "IMPORT MODULE observed.*; DECLARE brush SELECTION;\n\
                   IMPORT MODULE avenger.tools.*;\n\
                   FROM events |> AGGREGATE mark_symbol(x => v, y => v, \
                   tools => [select(&brush, type => interval(channels => ['x']))]) AS chart";
    let brusher = project.run_chart(CHART, brusher).await.unwrap();
    let mut wrong = Vec::new();
    for (name, filter) in SUBQUERIES {
        let text = format!(
            "IMPORT MODULE observed.*; IMPORT MODULE fixture.*; DECLARE brush SELECTION;\nFROM events |> WHERE {filter} \
             |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart"
        );
        let query = project.run_chart(CHART, &text).await.unwrap();
        match file_charts(&brusher, &query).await {
            Ok(charts) if charts[0] == charts[1] && charts[0] == charts[2] => {
                wrong.push(format!("{name}: the chart does not follow the brush"))
            }
            Ok(_) => {}
            Err(warnings) => wrong.push(format!("{name}: {warnings:?}")),
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The chart of each of `queries` as the project's run builds it.
async fn native_charts(queries: &[ChartQuery]) -> Vec<Vec<u8>> {
    let mut charts = Vec::new();
    for query in queries {
        charts.push(chart_bytes(&query.collect().await.unwrap()));
    }
    charts
}

/// Two cells of one document run on two scripts, each with the declarations that its cell reads,
/// so a variable can be the second declaration of one script and the first of the other. The
/// cells' queries get one graph, which names each variable by its name, and builds the charts of
/// the project's runs.
#[tokio::test]
async fn the_cells_of_a_document_that_read_different_declarations_get_one_graph() {
    let (_root, project) = one_partition().await;
    let first = "IMPORT MODULE fixture.*; DECLARE least INT64 DEFAULT 2;\n\
                 DECLARE most INT64 DEFAULT 3;\n\
                 FROM host |> WHERE v >= least AND v <= most \
                 |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart";
    let second = "IMPORT MODULE fixture.*; DECLARE most INT64 DEFAULT 3;\n\
                  FROM host |> WHERE v <= most |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart";
    let mut queries = Vec::new();
    for text in [first, second] {
        queries.push(project.run_chart(CHART, text).await.unwrap());
    }
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    let ran = graph
        .run(&Default::default(), &Default::default(), None)
        .await
        .unwrap();
    let native = native_charts(&queries).await;
    assert_ne!(native[0], native[1]);
    for (index, native) in native.iter().enumerate() {
        assert_eq!(&chart_bytes(&ran[index]), native, "chart {index}");
    }
}

/// A named constant of a mark that reads a variable, such as its title, builds a graph, whose
/// chart is the chart of the project's run.
#[tokio::test]
async fn a_named_constant_of_a_mark_that_reads_a_variable_builds_a_graph() {
    let (_root, project) = one_partition().await;
    let text = "IMPORT MODULE fixture.*; DECLARE label STRING DEFAULT 'Totals';\n\
                FROM host |> AGGREGATE mark_bar(x => k, y => SUM(v), title => label) AS chart";
    let query = project.run_chart(CHART, text).await.unwrap();
    let graph = query.chart_graph().unwrap();
    let ran = graph
        .run(&Default::default(), &Default::default(), None)
        .await
        .unwrap();
    assert_eq!(chart_bytes(&ran[0]), native_charts(&[query]).await[0]);
}

/// The query of a widget of a variable builds a graph, whose chart declares the variable with
/// the value of the run.
#[tokio::test]
async fn the_widget_of_a_variable_builds_a_graph() {
    let (_root, project) = one_partition().await;
    let text = "IMPORT MODULE fixture.*; DECLARE bins STRING DEFAULT '10' WITH STREAM;\n\
                IMPORT MODULE avenger.controls.text_input;\n\
                FROM one_row |> SELECT text_input(bins, &bins) AS controls";
    let query = project.run_chart(CHART, text).await.unwrap();
    let graph = query.chart_graph().unwrap();
    let ran = graph
        .run(&Default::default(), &Default::default(), None)
        .await
        .unwrap();
    assert_eq!(chart_bytes(&ran[0]), native_charts(&[query]).await[0]);
}

/// Each query of a graph evaluated its variables in its own run, so two queries can hold two
/// values of one variable, as when its `DEFAULT` reads the time. Two texts that differ stand for
/// two such runs here. The graph fails for a value that two queries compute in two ways.
#[tokio::test]
async fn a_graph_fails_for_queries_that_disagree_about_a_variable() {
    let (_root, project) = one_partition().await;
    let bins_decl = "DECLARE bins INT64 DEFAULT 10;\nSET bins = avenger.previous.bins + 1 OPTIONS (every = 1000);\n";
    let bars = "IMPORT MODULE fixture.*; FROM host |> WHERE v <= bins |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart";
    let twice = |factor: i64| {
        format!(
            "IMPORT MODULE fixture.*; {bins_decl}DECLARE twice INT64;\nSET twice = bins * \
             {factor};\nFROM host |> WHERE v <= twice |> AGGREGATE mark_bar(x => k, y => \
             SUM(v)) AS chart"
        )
    };
    let cases = [(
        vec![twice(2), twice(3)],
        "the variable `twice` takes another value in another chart of the document",
    )];
    for (texts, expected) in cases {
        let mut queries = Vec::new();
        for text in &texts {
            queries.push(project.run_chart(CHART, text).await.unwrap());
        }
        let error = match ChartQuery::chart_graph_of(&queries) {
            Ok(_) => panic!("{texts:?} build a graph"),
            Err(error) => error.to_string(),
        };
        assert!(error.contains(expected), "{error}");
    }
    // The queries that agree build a graph.
    let mut queries = Vec::new();
    for text in [format!("{bins_decl}{bars}"), twice(2), twice(2)] {
        queries.push(project.run_chart(CHART, &text).await.unwrap());
    }
    ChartQuery::chart_graph_of(&queries).unwrap();
}

/// The live graph of `queries`, the graph baked, and the graph that the baked graph's file gives,
/// whose file has no warning.
async fn three_graphs(queries: &[ChartQuery]) -> Vec<avenger_query_graph::chart_graph::ChartGraph> {
    use avenger_query_graph::chart_graph::ChartGraph;
    let session = avenger_sql::bake::baked_session().unwrap();
    let live = ChartQuery::chart_graph_of(queries).unwrap();
    let baked = live.bake(&session.state()).await.unwrap();
    let encoded = baked.encode().await.unwrap();
    assert!(encoded.warnings.is_empty(), "{:?}", encoded.warnings);
    let decoded = ChartGraph::decode(&encoded.bytes, &session.state()).unwrap();
    vec![live, baked, decoded]
}

#[tokio::test]
async fn canvas_playfield_tracks_clicks_live_and_after_a_graph_round_trip() {
    use avenger_chart::{
        charts_from_arrow,
        events::{self, Event},
        Decode,
    };
    let (_root, project) = one_partition().await;
    let query = project
        .run_chart(
            CHART,
            include_str!("../../examples/canvas/playfield.av.sql"),
        )
        .await
        .unwrap();
    for graph in three_graphs(&[query]).await {
        for (x, y) in [(120., 60.), (10.5, 99.25), (52., 13.)] {
            if x != 120. {
                graph
                    .update(
                        vec![events::frame(&[Event {
                            ty: events::types::CLICK.into(),
                            plot_marks: vec![None, None, None, Some("ball".into())],
                            inverted_texts: vec![
                                None,
                                None,
                                None,
                                None,
                                None,
                                None,
                                Some(x.to_string()),
                                Some(y.to_string()),
                            ],
                            ..Event::default()
                        }])],
                        None,
                        false,
                        &Default::default(),
                        &Default::default(),
                    )
                    .await
                    .unwrap();
            }
            // A later batch without a click must keep the previous position.
            graph
                .update(
                    vec![events::frame(&[Event {
                        ty: events::types::CURSOR_MOVED.into(),
                        ..Event::default()
                    }])],
                    None,
                    false,
                    &Default::default(),
                    &Default::default(),
                )
                .await
                .unwrap();
            let run = graph
                .run(&Default::default(), &Default::default(), None)
                .await
                .unwrap();
            let charts = charts_from_arrow(run[0][0].column(0).as_ref(), Decode::Auto).unwrap();
            let chart = charts[0].as_ref().unwrap();
            let ball = chart
                .tables()
                .iter()
                .find(|table| table.column_by_name("cx").is_some())
                .unwrap();
            for (name, want) in [("cx", x), ("cy", y)] {
                assert_eq!(
                    ball.column_by_name(name)
                        .unwrap()
                        .as_any()
                        .downcast_ref::<datafusion::arrow::array::Float64Array>()
                        .unwrap()
                        .value(0),
                    want
                );
            }
        }
    }
}

#[tokio::test]
async fn layout_choices_toggle_across_deliveries() {
    use avenger_chart::events::{self, Event};
    let (_root, project) = one_partition().await;
    let query = project
        .run_chart(CHART, include_str!("../../examples/canvas/choices.av.sql"))
        .await
        .unwrap();
    for graph in three_graphs(&[query]).await {
        first_chart(&graph).await;
        for (clicks, changed) in [(1, true), (2, false), (1, true)] {
            let before = first_chart(&graph).await;
            let events = (0..clicks)
                .map(|_| Event {
                    ty: events::types::CLICK.into(),
                    mark_id: Some("choice".into()),
                    key_texts: vec![Some("Apples".into())],
                    ..Default::default()
                })
                .collect::<Vec<_>>();
            graph
                .update(
                    vec![events::frame(&events)],
                    None,
                    false,
                    &Default::default(),
                    &Default::default(),
                )
                .await
                .unwrap();
            assert_eq!(first_chart(&graph).await != before, changed);
        }
    }
}

#[tokio::test]
async fn layout_keys_and_grouped_text_survive_baking() {
    use avenger_chart::{charts_from_arrow, proto::node::Node, Decode};
    let sql="FROM UNNEST([1, 2, 3, 4]) AS id
      |> EXTEND CAST(id AS STRING) AS label
      |> AGGREGATE layout(
      layer(mark_canvas_rect(x=>1,y=>1,width=>12,height=>12,interactive=>FALSE),width=>14,height=>14),
      item(text_box(label), flex_grow => id),padding=>4,id=>'choice',keys=>['id'],interactive=>TRUE
    ) AS item GROUP BY id,label
    |> AGGREGATE layout_agg(item, flex_wrap => 'wrap', align_items => 'end' ORDER BY id DESC) AS chart";
    let (_root, project) = one_partition().await;
    let query = project.run_chart(CHART, sql).await.unwrap();
    for graph in three_graphs(&[query]).await {
        let run = graph
            .run(&Default::default(), &Default::default(), None)
            .await
            .unwrap();
        let c = charts_from_arrow(run[0][0].column(0).as_ref(), Decode::Auto)
            .unwrap()
            .remove(0)
            .unwrap();
        let Some(Node::Layout(flow)) = &c.root().node else {
            panic!("flow")
        };
        assert_eq!(flow.flex_wrap(), avenger_chart::proto::FlexWrap::Wrap);
        assert_eq!(
            flow.align_items(),
            avenger_chart::proto::CrossAlignment::End
        );
        assert_eq!(flow.children.len(), 4);
        for (child, key) in flow.children.iter().zip((1..=4).rev()) {
            let Some(Node::Layout(p)) = &child.node else {
                panic!("layout")
            };
            assert_eq!(
                c.partition_value(&p.key_values[0])
                    .as_any()
                    .downcast_ref::<Int64Array>()
                    .unwrap()
                    .value(0),
                key
            );
            assert_eq!(
                p.children[1].item.as_ref().unwrap().flex_grow,
                Some(key as f32)
            );
            assert!(matches!(p.children[1].node, Some(Node::Text(_))));
        }
    }
}

/// The values of variables by their names, as a run of a graph takes them.
fn graph_values(values: &Overrides) -> std::collections::BTreeMap<String, ScalarValue> {
    (values.iter())
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

/// An input event frame targeting the `text_input` component `id` with `text`.
fn text_edit(id: &str, text: &str) -> RecordBatch {
    use avenger_chart::events::{frame, types, Event};
    frame(&[Event {
        ty: types::INPUT.into(),
        mark_id: Some(format!("{id}.editor")),
        key_texts: vec![Some(text.to_string())],
        ..Default::default()
    }])
}

/// The displayed text value of the first `text_input` in `bytes`.
fn initial(bytes: &[u8], _name: &str) -> String {
    let chart = avenger_chart::Chart::from_bytes(bytes.to_vec()).unwrap();
    let resolved = chart.resolve();
    resolved
        .tree
        .boxes
        .iter()
        .find_map(|b| match b.node {
            avenger_chart::proto::node::Node::Layout(l) => {
                l.text_input.as_ref().map(|t| t.value.clone())
            }
            _ => None,
        })
        .expect("a text_input box")
}

/// A single multi-cell script whose widget sets `bins`: the widget, in a query of its own, and
/// four charts that read the variable, in a filter and in the option of a transform, in a filter
/// through a `SET`, in a named constant of a mark through a `SET`, and beside a second copy of
/// the widget in one query.
const FOLLOWING_DECLS: &str = "IMPORT MODULE observed.*;\n\
     IMPORT MODULE avenger.controls.text_input;\n\
     DECLARE bins STRING DEFAULT '4' WITH STREAM;\n\
     DECLARE twice INT64;\n\
     SET twice = CAST(bins AS INT64) * 2;\n\
     DECLARE label STRING;\n\
     SET label = CONCAT('Up to ', bins);\n";

const FOLLOWING_CELLS: [&str; 5] = [
    "FROM one_row |> SELECT text_input(bins, &bins, id => 'bins') AS controls",
    "FROM events |> WHERE v <= CAST(bins AS INT64) \
     |> AGGREGATE mark_bar(x => bin(v, maxbins => CAST(bins AS INT64)), y => COUNT(*)) AS chart",
    "FROM events |> WHERE v <= twice - 5 |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart",
    "FROM events |> AGGREGATE mark_bar(x => k, y => SUM(v), title => label) AS chart",
    "FROM events |> AGGREGATE hconcat(\
     text_input(bins, &bins, id => 'bins2'), \
     mark_bar(x => bin(v, maxbins => CAST(bins AS INT64)), y => COUNT(*))) AS chart",
];

fn query_parts(text: &str) -> Vec<avenger_sql_project::Part> {
    use avenger_sql_syntax::ast::{self, AstNode};
    let root = ast::Script::cast(avenger_sql_syntax::parse(text).syntax()).unwrap();
    root.stmts()
        .filter(|stmt| matches!(stmt, ast::Stmt::Query(_)))
        .map(|stmt| avenger_sql_project::Part {
            statement: Some(stmt.syntax().text_range()),
            cell: None,
        })
        .collect()
}

/// A document of a widget cell and of cells whose charts read the widget's variable gets one
/// graph. An input event to the widget builds the charts of the project's runs with the new value
/// in place of the variable's default: the live graph, the graph baked, and the graph that the
/// baked graph's file gives, with the cell of the widget before the cells of the charts and after
/// them. Both widget cells reflect the updated variable value.
#[tokio::test]
async fn a_document_follows_the_variable_of_its_widget() {
    let (_root, project) = one_partition().await;
    let bins = |value: i64| {
        Overrides::from([(
            "bins".to_string(),
            ScalarValue::Utf8View(Some(value.to_string())),
        )])
    };
    for widget_first in [true, false] {
        let mut cells = FOLLOWING_CELLS.to_vec();
        if !widget_first {
            cells.rotate_left(1);
        }
        let script = format!("{FOLLOWING_DECLS}{}", cells.join(";\n"));
        let parts = query_parts(&script);
        let queries = project
            .run_parts(CHART, &script, &parts, &Overrides::new())
            .await
            .unwrap();
        for graph in three_graphs(&queries).await {
            let mut seen = Vec::new();
            for (step, value) in [4, 8, 2, 4].into_iter().enumerate() {
                if step > 0 {
                    deliver_input(&graph, text_edit("bins", &value.to_string()))
                        .await
                        .unwrap();
                }
                let ran = graph
                    .run(&Default::default(), &Default::default(), None)
                    .await
                    .unwrap();
                // Ordinary live, baked and decoded graphs never retain inspection data.
                assert!(graph.current_values().is_none());
                let native_queries = project
                    .run_parts(CHART, &script, &parts, &bins(value))
                    .await
                    .unwrap();
                for (index, text) in cells.iter().enumerate() {
                    let label = format!("cell {index} at {value}, widget first: {widget_first}");
                    let native = chart_bytes(&native_queries[index].collect().await.unwrap());
                    assert_eq!(chart_bytes(&ran[index]), native, "{label}");
                    // Both widgets declare the value of the run.
                    if text.contains("text_input(") {
                        let declared = initial(&chart_bytes(&ran[index]), "bins");
                        assert_eq!(declared, value.to_string(), "{label}");
                    }
                }
                seen.push(ran.iter().map(|rows| chart_bytes(rows)).collect::<Vec<_>>());
            }
            for (index, _) in cells.iter().enumerate() {
                assert_ne!(seen[0][index], seen[1][index], "cell {index} follows");
                assert_ne!(seen[1][index], seen[2][index], "cell {index} follows");
                assert_eq!(seen[0][index], seen[3][index], "cell {index} returns");
            }
        }
    }
}

/// A chart whose recursive union reads the variable of a widget, as the depth's bound and in a
/// filter of a term that scans the table `events`, follows the variable in the live graph, the
/// graph baked, and the graph of the baked graph's file.
#[tokio::test]
async fn a_recursion_follows_the_variable_of_its_widget() {
    let (_root, project) = one_partition().await;
    let script = "IMPORT MODULE observed.*;\n\
         IMPORT MODULE avenger.controls.text_input;\n\
         DECLARE most_text STRING DEFAULT '2' WITH STREAM;\n\
         DECLARE most INT64;\n\
         SET most = CAST(most_text AS INT64);\n\
         FROM one_row |> SELECT text_input(most_text, &most_text, id => 'most') AS controls;\n\
         FROM events |> WHERE v = 1 |> SELECT v \
         |> RECURSIVE UNION ALL WITH DEPTH MAX most \
         (FROM r |> JOIN events AS e ON e.v = r.v + 1 |> WHERE e.v < most + 3 |> SELECT e.v) AS r \
         |> AGGREGATE mark_bar(x => v, y => COUNT(*)) AS chart";
    let parts = query_parts(script);
    let queries = project
        .run_parts(CHART, script, &parts, &Overrides::new())
        .await
        .unwrap();
    let most = |value: i64| {
        Overrides::from([(
            "most_text".to_string(),
            ScalarValue::from(value.to_string()),
        )])
    };
    for graph in three_graphs(&queries).await {
        let mut seen = Vec::new();
        for (step, value) in [2, 4, 1, 2].into_iter().enumerate() {
            if step > 0 {
                deliver_input(&graph, text_edit("most", &value.to_string()))
                    .await
                    .unwrap();
            }
            let ran = graph
                .run(&Default::default(), &Default::default(), None)
                .await
                .unwrap();
            let native_queries = project
                .run_parts(CHART, script, &parts, &most(value))
                .await
                .unwrap();
            let native = chart_bytes(&native_queries[1].collect().await.unwrap());
            assert_eq!(chart_bytes(&ran[1]), native, "most = {value}");
            seen.push(chart_bytes(&ran[1]));
        }
        assert_ne!(seen[0], seen[1]);
        assert_ne!(seen[1], seen[2]);
        assert_eq!(seen[0], seen[3]);
    }
}

/// The file of the graph of `FOLLOWING_CELLS` holds the plans of every chart that reads the
/// reactive variable, the stream and insert of the control, and the plan of each `SET` derived
/// from it.
#[tokio::test]
async fn the_file_of_a_graph_holds_its_variables_and_the_values_of_their_sets() {
    use avenger_query_graph::proto::ChartGraphFile;
    let (_root, project) = one_partition().await;
    let script = format!("{FOLLOWING_DECLS}{}", FOLLOWING_CELLS.join(";\n"));
    let parts = query_parts(&script);
    let queries = project
        .run_parts(CHART, &script, &parts, &Overrides::new())
        .await
        .unwrap();
    let encoded = encode(&queries).await;
    assert!(encoded.warnings.is_empty(), "{:?}", encoded.warnings);
    let file = ChartGraphFile::from_bytes(&encoded.bytes).unwrap();
    let plans: Vec<bool> = (file.charts.iter().map(|chart| chart.plan.is_some())).collect();
    assert_eq!(plans, [true, true, true, true, true]);
    assert_eq!(encoded.plans, 5);
    assert!(file.streams.iter().any(|s| s.name == "bins"));
    assert!(!file.inserts.is_empty());
    let values: Vec<(&str, bool)> = (file.values.iter())
        .filter(|v| matches!(v.name.as_str(), "bins" | "twice" | "label"))
        .map(|value| (value.name.as_str(), value.plan.is_some()))
        .collect();
    assert_eq!(values, [("bins", true), ("twice", true), ("label", true)]);
    let session = avenger_sql::bake::baked_session().unwrap();
    let graph =
        (avenger_query_graph::chart_graph::ChartGraph::decode(&encoded.bytes, &session.state()))
            .unwrap();
    deliver_input(&graph, text_edit("bins", "8")).await.unwrap();
    let ran = graph
        .run(&Default::default(), &Default::default(), None)
        .await
        .unwrap();
    let output = Path::new(env!("CARGO_MANIFEST_DIR")).join("../avenger-query-graph/tests/output");
    std::fs::create_dir_all(&output).unwrap();
    std::fs::write(output.join("bins.graph"), &encoded.bytes).unwrap();
    std::fs::write(output.join("bins-8.chart"), chart_bytes(&ran[1])).unwrap();
}

/// A widget of a variable works whether its cell stands before or after the chart cell in the
/// document.
#[tokio::test]
async fn a_variable_of_a_widget_is_one_variable_at_any_place_of_its_cells() {
    let (_root, project) = one_partition().await;
    let decls = "IMPORT MODULE observed.*;\n\
                 IMPORT MODULE avenger.controls.text_input;\n\
                 DECLARE other INT64 DEFAULT 1;\n\
                 DECLARE most STRING DEFAULT '4' WITH STREAM;\n";
    let widget = "FROM one_row |> SELECT text_input(most, &most, id => 'most') AS controls";
    let chart = "FROM events |> WHERE v <= CAST(most AS INT64) |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart";
    let most =
        |value: i64| Overrides::from([("most".to_string(), ScalarValue::from(value.to_string()))]);
    for cells in [[widget, chart], [chart, widget]] {
        let at = cells.iter().position(|text| *text == chart).unwrap();
        let script = format!("{decls}{};\n{}", cells[0], cells[1]);
        let parts = query_parts(&script);
        let queries = project
            .run_parts(CHART, &script, &parts, &Overrides::new())
            .await
            .unwrap();
        for graph in three_graphs(&queries).await {
            for (step, value) in [4, 2].into_iter().enumerate() {
                if step > 0 {
                    deliver_input(&graph, text_edit("most", &value.to_string()))
                        .await
                        .unwrap();
                }
                let ran = graph
                    .run(&Default::default(), &Default::default(), None)
                    .await
                    .unwrap();
                let native_queries = project
                    .run_parts(CHART, &script, &parts, &most(value))
                    .await
                    .unwrap();
                let native = chart_bytes(&native_queries[at].collect().await.unwrap());
                assert_eq!(chart_bytes(&ran[at]), native, "most {value}");
            }
        }
    }
}

/// The cases of the kinds of widgets of variables: the `DECLARE` of the variable with `{}` in
/// the place of its `DEFAULT`, the first `DEFAULT` and another (unquoted), the call of the
/// widget, and the pipes of a chart over `events` that reads the variable.
const KINDS: &[(&str, &str, &str, &str, &str)] = &[(
    "DECLARE kind STRING{} WITH STREAM;",
    "a",
    "c",
    "text_input(kind, &kind, id => 'ctrl')",
    "|> WHERE k = kind",
)];

/// The value of a `text_input` control binds in a run of a graph.
/// Compare the live, baked and reloaded graphs with a script that sets the same default.
#[tokio::test]
async fn the_value_of_each_kind_of_widget_binds_in_a_graph() {
    let (_root, project) = one_partition().await;
    let mut wrong = Vec::new();
    for (declare, first, other, widget, pipes) in KINDS {
        let script = |default: &str| {
            let declare = declare.replace("{}", &format!(" DEFAULT '{default}'"));
            format!(
                "IMPORT MODULE observed.*; IMPORT MODULE avenger.controls.*;\n{declare}\n\
                 FROM one_row |> SELECT {widget} AS controls;\n\
                 FROM events {pipes} |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart"
            )
        };
        let s_first = script(first);
        let p_first = query_parts(&s_first);
        let queries = project
            .run_parts(CHART, &s_first, &p_first, &Overrides::new())
            .await
            .unwrap();
        let s_other = script(other);
        let p_other = query_parts(&s_other);
        let expected_queries = project
            .run_parts(CHART, &s_other, &p_other, &Overrides::new())
            .await
            .unwrap();
        let expected = native_charts(&expected_queries[1..]).await.remove(0);
        let first_chart_bytes = native_charts(&queries[1..]).await.remove(0);
        if first_chart_bytes == expected {
            wrong.push(format!("{widget}: the two values give one chart"));
        }
        for (graph, kind) in (three_graphs(&queries).await.iter()).zip(["live", "baked", "file"]) {
            deliver_input(graph, text_edit("ctrl", other))
                .await
                .unwrap();
            let ran = graph
                .run(&Default::default(), &Default::default(), None)
                .await
                .unwrap();
            if chart_bytes(&ran[1]) != expected {
                wrong.push(format!("{widget}: the {kind} graph for {other:?}"));
            }
            deliver_input(graph, text_edit("ctrl", first))
                .await
                .unwrap();
            let ran = graph
                .run(&Default::default(), &Default::default(), None)
                .await
                .unwrap();
            if chart_bytes(&ran[1]) != first_chart_bytes {
                wrong.push(format!("{widget}: the {kind} graph for the first value"));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A value that its variable rejects, of another type than the variable, is no value of a run
/// of a graph: the charts are those of the variable's first value, and the run does not fail.
#[tokio::test]
async fn a_graph_runs_from_the_first_value_for_a_value_of_another_type() {
    let (_root, project) = one_partition().await;
    let script = format!(
        "{FOLLOWING_DECLS}{};\n{}",
        FOLLOWING_CELLS[0], FOLLOWING_CELLS[1]
    );
    let parts = query_parts(&script);
    let queries = project
        .run_parts(CHART, &script, &parts, &Overrides::new())
        .await
        .unwrap();
    let first = native_charts(&queries).await;
    for graph in three_graphs(&queries).await {
        for wrong in [ScalarValue::Float64(Some(8.0)), ScalarValue::Int64(Some(8))] {
            let values = std::collections::BTreeMap::from([("bins".to_string(), wrong)]);
            let ran = graph.run(&Default::default(), &values, None).await.unwrap();
            assert_eq!(chart_bytes(&ran[1]), first[1]);
        }
    }
}

/// The cells of a document share the values that its `SET`s compute from the variable of a
/// widget: two cells that read one `SET` read one value of the graph, a `SET` whose query reads
/// a table is a value too, and a derived `SET` computes its own value. The charts are those of
/// the project's runs with the widget's value: from the live graph, the graph baked, and the
/// graph that the baked graph's file gives.
#[tokio::test]
async fn the_cells_of_a_document_share_the_values_of_its_sets() {
    use avenger_query_graph::proto::ChartGraphFile;
    let (_root, project) = one_partition().await;
    let bars = "|> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart";
    let script = format!(
        "IMPORT MODULE observed.*;\n\
         IMPORT MODULE avenger.controls.text_input;\n\
         DECLARE bins_text STRING DEFAULT '4' WITH STREAM;\n\
         DECLARE bins INT64;\n\
         SET bins = CAST(bins_text AS INT64);\n\
         DECLARE twice INT64;\n\
         SET twice = bins * 2;\n\
         DECLARE twice_plus INT64;\n\
         SET twice_plus = twice + 1;\n\
         DECLARE most INT64;\n\
         SET most = (FROM events |> WHERE v <= bins |> AGGREGATE MAX(v));\n\
         FROM one_row |> SELECT text_input(bins_text, &bins_text, id => 'bins') AS controls;\n\
         FROM events |> WHERE v <= twice - 5 AND v <= most {bars};\n\
         FROM events |> WHERE v < twice - 4 {bars};\n\
         FROM events |> WHERE v >= most - 2 {bars};\n\
         FROM events |> WHERE v <= twice_plus - 5 {bars}"
    );
    let parts = query_parts(&script);
    let queries = project
        .run_parts(CHART, &script, &parts, &Overrides::new())
        .await
        .unwrap();
    let encoded = encode(&queries).await;
    assert!(encoded.warnings.is_empty(), "{:?}", encoded.warnings);
    let file = ChartGraphFile::from_bytes(&encoded.bytes).unwrap();
    let values: Vec<(&str, bool)> = (file.values.iter())
        .filter(|v| {
            matches!(
                v.name.as_str(),
                "bins_text" | "bins" | "twice" | "twice_plus" | "most"
            )
        })
        .map(|value| (value.name.as_str(), value.plan.is_some()))
        .collect();
    assert_eq!(
        values,
        [
            ("bins_text", true),
            ("bins", true),
            ("twice", true),
            ("most", true),
            ("twice_plus", true),
        ]
    );
    let value = |value: i64| {
        Overrides::from([(
            "bins_text".to_string(),
            ScalarValue::from(value.to_string()),
        )])
    };
    for graph in three_graphs(&queries).await {
        let mut seen = Vec::new();
        for (step, bins) in [4, 8, 3].into_iter().enumerate() {
            if step > 0 {
                deliver_input(&graph, text_edit("bins", &bins.to_string()))
                    .await
                    .unwrap();
            }
            let ran = graph
                .run(&Default::default(), &Default::default(), None)
                .await
                .unwrap();
            let native_queries = project
                .run_parts(CHART, &script, &parts, &value(bins))
                .await
                .unwrap();
            for index in 1..parts.len() {
                let native = chart_bytes(&native_queries[index].collect().await.unwrap());
                assert_eq!(chart_bytes(&ran[index]), native, "cell {index} at {bins}");
            }
            seen.push(ran.iter().map(|rows| chart_bytes(rows)).collect::<Vec<_>>());
        }
        let pairs = seen[0].iter().zip(&seen[1]).enumerate().skip(1);
        for (index, (first, moved)) in pairs {
            assert_ne!(first, moved, "cell {index} follows");
        }
        // `twice_plus` gives the last cell another value than the cell reading `twice`.
        assert_ne!(seen[0][1], seen[0][4]);
    }
}

/// A query that holds only the widget of a variable runs again in the project with a new value
/// of the widget, as each native run does, and its chart declares the value of the run, equal
/// to the chart of its frame.
#[tokio::test]
async fn the_chart_of_a_widget_alone_declares_the_value_of_each_native_run() {
    let (_root, project) = one_partition().await;
    let text = format!("{FOLLOWING_DECLS}{}", FOLLOWING_CELLS[0]);
    for value in ["4", "8", "4", "6"] {
        let values = Overrides::from([("bins".to_string(), ScalarValue::from(value))]);
        let query = (project.run_chart_with(CHART, &text, &values).await).unwrap();
        let collected = chart_bytes(&query.collect().await.unwrap());
        assert_eq!(initial(&collected, "bins"), value);
        let frame = chart_bytes(&query.into_frame().collect().await.unwrap());
        assert_eq!(collected, frame);
    }
}

/// A second bake of a document's graph on the project's store, which then keeps the results of
/// the first, gives a file that runs as the first does. The store cuts a new graph at each
/// subplan whose result it keeps, so the two bakes cut their plans at other places, and the
/// widget of the chart reads only the rows of the rows that the brush filters: the tables of
/// both files hold the column that a run of the file reads for those rows.
#[tokio::test]
async fn a_second_bake_on_the_project_s_store_gives_a_file_that_runs() {
    use avenger_query_graph::chart_graph::ChartGraph;
    let (_root, project) = one_partition().await;
    let brusher = "IMPORT MODULE observed.*; DECLARE brush SELECTION;\n\
                   IMPORT MODULE avenger.tools.*;\n\
                   FROM events |> AGGREGATE mark_symbol(x => v, y => v, \
                   tools => [select(&brush, type => interval(channels => ['x']))]) AS chart";
    let brusher = project.run_chart(CHART, brusher).await.unwrap();
    let text =
        "IMPORT MODULE observed.*; DECLARE brush SELECTION;\nDECLARE bins STRING DEFAULT '4' WITH STREAM;\n\
                IMPORT MODULE avenger.controls.text_input;\n\
                FROM events |> WHERE brush \
                |> AGGREGATE layer(mark_bar(x => bin(v, maxbins => CAST(bins AS INT64)), y => COUNT(*)), \
                controls => [text_input(bins, &bins)]) AS chart";
    let query = project.run_chart(CHART, text).await.unwrap();
    let session = avenger_sql::bake::baked_session().unwrap();
    for bake in 0..2 {
        let encoded = encode(&[brusher.clone(), query.clone()]).await;
        assert!(encoded.warnings.is_empty(), "{:?}", encoded.warnings);
        let graph = ChartGraph::decode(&encoded.bytes, &session.state()).unwrap();
        for clauses in [Vec::new(), brushed(2, 3), brushed(1, 1), Vec::new()] {
            let selections = std::collections::BTreeMap::from([("brush".to_string(), clauses)]);
            let native = (query.clone().with_clauses(&selections).await.unwrap())
                .collect()
                .await
                .unwrap();
            let ran = graph.run(&selections, &Default::default(), None).await;
            let ran = ran.unwrap_or_else(|error| panic!("bake {bake}: {error}"));
            assert_eq!(chart_bytes(&ran[1]), chart_bytes(&native), "bake {bake}");
        }
    }
}

/// A widget beside a chart in one query: the graph of the query bakes, and its file
/// builds the chart of the project's run for each value of the widget's variable.
#[tokio::test]
async fn a_slider_without_a_column_beside_its_chart_follows_from_the_file() {
    let (_root, project) = one_partition().await;
    let cell = |default: &str| {
        format!(
            "IMPORT MODULE observed.*; DECLARE bins STRING DEFAULT '{default}' WITH STREAM;\n\
             IMPORT MODULE avenger.controls.text_input;\n\
             FROM events |> AGGREGATE hconcat(\
             text_input(bins, &bins, id => 'bins'), \
             mark_bar(x => bin(v, maxbins => CAST(bins AS INT64)), y => COUNT(*))) AS chart"
        )
    };
    let query = project.run_chart(CHART, &cell("2")).await.unwrap();
    let moved = project.run_chart(CHART, &cell("5")).await.unwrap();
    let [first, expected] = [&query, &moved].map(|query| query.clone());
    let first = native_charts(&[first]).await.remove(0);
    let expected = native_charts(&[expected]).await.remove(0);
    assert_ne!(first, expected);
    for (graph, kind) in (three_graphs(&[query]).await.iter()).zip(["live", "baked", "file"]) {
        deliver_input(graph, text_edit("bins", "5")).await.unwrap();
        let ran = graph
            .run(&Default::default(), &Default::default(), None)
            .await
            .unwrap();
        assert_eq!(chart_bytes(&ran[0]), expected, "the {kind} graph");
        deliver_input(graph, text_edit("bins", "2")).await.unwrap();
        let ran = graph
            .run(&Default::default(), &Default::default(), None)
            .await
            .unwrap();
        assert_eq!(
            chart_bytes(&ran[0]),
            first,
            "the {kind} graph for the first value"
        );
    }
}

/// A place of a script that takes a variable: its name, the `DECLARE` of the variable without
/// its `DEFAULT`, two values of the variable as text, the call of the widget that sets it, and
/// the query of a chart that reads the variable at the place, after the `DECLARE`.
type Place = (
    &'static str,
    &'static str,
    [&'static str; 2],
    &'static str,
    &'static str,
);

/// The places of a variable that a page holds to the behavior of a window, over `trips`: an
/// expression of a `WHERE` and of a channel, the options of `bin`, `timeunit`, `lump`, `stack`,
/// and `impute`, a `LIMIT` and an `OFFSET`, a named constant of a mark, an option of a
/// constructor, a `SET` that reads the variable, and a subquery. Each mark orders its rows, since
/// the order of the rows of a mark without an `ORDER BY` is unspecified, in a window too.
const PLACES: &[Place] = &[
    (
        "WHERE",
        "DECLARE least FLOAT64;\nDECLARE least_text STRING",
        ["'5'", "'18'"],
        "text_input(least_text, &least_text, id => 'ctrl')",
        "SET least = CAST(least_text AS FLOAT64);\nFROM trips |> WHERE km >= least |> AGGREGATE mark_bar(x => zone, y => COUNT(*) ORDER BY MIN(name)) AS chart",
    ),
    (
        "a channel",
        "DECLARE least FLOAT64;\nDECLARE least_text STRING",
        ["'5'", "'18'"],
        "text_input(least_text, &least_text, id => 'ctrl')",
        "SET least = CAST(least_text AS FLOAT64);\nFROM trips |> AGGREGATE mark_bar(x => zone, y => COUNTIF(km >= least) ORDER BY MIN(name)) AS chart",
    ),
    (
        "bin, maxbins",
        "DECLARE bins INT64;\nDECLARE bins_text STRING",
        ["'4'", "'9'"],
        "text_input(bins_text, &bins_text, id => 'ctrl')",
        "SET bins = CAST(bins_text AS INT64);\nFROM trips |> AGGREGATE mark_bar(x => bin(km, maxbins => bins), y => COUNT(*) ORDER BY MIN(name)) AS chart",
    ),
    (
        "bin, step",
        "DECLARE width FLOAT64;\nDECLARE width_text STRING",
        ["'10'", "'4'"],
        "text_input(width_text, &width_text, id => 'ctrl')",
        "SET width = CAST(width_text AS FLOAT64);\nFROM trips |> AGGREGATE mark_bar(x => bin(km, step => width), y => COUNT(*) ORDER BY MIN(name)) AS chart",
    ),
    (
        "timeunit, unit",
        "DECLARE unit STRING",
        ["'month'", "'week'"],
        "text_input(unit, &unit, id => 'ctrl')",
        "FROM trips |> AGGREGATE mark_bar(\
         x => timeunit(CAST(day AS DATE), unit => unit), y => COUNT(*) ORDER BY MIN(name)) AS chart",
    ),
    (
        "lump, n",
        "DECLARE top INT64;\nDECLARE top_text STRING",
        ["'1'", "'3'"],
        "text_input(top_text, &top_text, id => 'ctrl')",
        "SET top = CAST(top_text AS INT64);\nFROM trips |> AGGREGATE mark_bar(x => lump(zone, n => top), y => COUNT(*) ORDER BY MIN(name)) AS chart",
    ),
    (
        "stack, offset",
        "DECLARE offset STRING",
        ["'zero'", "'normalize'"],
        "text_input(offset, &offset, id => 'ctrl')",
        "FROM trips |> AGGREGATE mark_bar(\
         x => kind, y => stack(COUNT(*), offset => offset), fill => zone ORDER BY MIN(name)) AS chart",
    ),
    (
        "impute, value",
        "DECLARE gap INT64;\nDECLARE gap_text STRING",
        ["'0'", "'5'"],
        "text_input(gap_text, &gap_text, id => 'ctrl')",
        "SET gap = CAST(gap_text AS INT64);\nFROM trips |> AGGREGATE COUNT(*) AS n GROUP BY kind, zone \
         |> CALL impute(zone, [kind], n, value => gap) \
         |> AGGREGATE mark_bar(x => zone, y => SUM(n), fill => kind ORDER BY zone, kind) AS chart",
    ),
    (
        "LIMIT",
        "DECLARE top INT64;\nDECLARE top_text STRING",
        ["'5'", "'12'"],
        "text_input(top_text, &top_text, id => 'ctrl')",
        "SET top = CAST(top_text AS INT64);\nFROM trips |> ORDER BY km DESC, name |> LIMIT top \
         |> AGGREGATE mark_bar(x => zone, y => COUNT(*) ORDER BY MIN(name)) AS chart",
    ),
    (
        "OFFSET",
        "DECLARE skip INT64;\nDECLARE skip_text STRING",
        ["'0'", "'20'"],
        "text_input(skip_text, &skip_text, id => 'ctrl')",
        "SET skip = CAST(skip_text AS INT64);\nFROM trips |> ORDER BY km DESC, name |> LIMIT 15 OFFSET skip \
         |> AGGREGATE mark_bar(x => zone, y => COUNT(*) ORDER BY MIN(name)) AS chart",
    ),
    (
        "a named constant of a mark",
        "DECLARE label STRING",
        ["'First'", "'Second'"],
        "text_input(label, &label, id => 'ctrl')",
        "FROM trips |> AGGREGATE mark_bar(x => zone, y => COUNT(*), title => label ORDER BY MIN(name)) AS chart",
    ),
    (
        "an option of a constructor",
        "DECLARE size INT64;\nDECLARE size_text STRING",
        ["'12'", "'20'"],
        "text_input(size_text, &size_text, id => 'ctrl')",
        "SET size = CAST(size_text AS INT64);\nFROM trips |> AGGREGATE mark_bar(\
         x => zone, y => COUNT(*), title => title('Trips', font_size => size) ORDER BY MIN(name)) AS chart",
    ),
    (
        "a SET that reads the variable",
        "DECLARE twice FLOAT64;\nDECLARE least_text STRING",
        ["'3'", "'9'"],
        "text_input(least_text, &least_text, id => 'ctrl')",
        "SET twice = CAST(least_text AS FLOAT64) * 2;\n\
         FROM trips |> WHERE km >= twice |> AGGREGATE mark_bar(x => zone, y => COUNT(*) ORDER BY MIN(name)) AS chart",
    ),
    (
        "a subquery",
        "DECLARE least FLOAT64;\nDECLARE least_text STRING",
        ["'5'", "'24'"],
        "text_input(least_text, &least_text, id => 'ctrl')",
        "SET least = CAST(least_text AS FLOAT64);\nFROM trips |> WHERE zone IN (FROM trips |> WHERE km >= least |> SELECT zone) \
         OR kind = 'ferry' |> AGGREGATE mark_bar(x => zone, y => COUNT(*) ORDER BY MIN(name)) AS chart",
    ),
    (
        "a correlated count with no matching trips",
        "DECLARE least FLOAT64;\nDECLARE least_text STRING",
        ["'5'", "'24'"],
        "text_input(least_text, &least_text, id => 'ctrl')",
        "SET least = CAST(least_text AS FLOAT64);\nFROM trips |> WHERE 1 + (FROM trips AS other \
         |> WHERE other.zone = trips.zone AND other.km >= least |> AGGREGATE COUNT(*) AS c) = 1 \
         |> AGGREGATE mark_bar(x => zone, y => COUNT(*) ORDER BY MIN(name)) AS chart",
    ),
    (
        "nullable membership with a correlated candidate set",
        "DECLARE least FLOAT64;\nDECLARE least_text STRING",
        ["'5'", "'24'"],
        "text_input(least_text, &least_text, id => 'ctrl')",
        "SET least = CAST(least_text AS FLOAT64);\nFROM trips |> WHERE name NOT IN (FROM trips AS other \
         |> WHERE other.zone = trips.zone AND other.km >= least |> SELECT other.name AS n) \
         |> AGGREGATE mark_bar(x => zone, y => COUNT(*) ORDER BY MIN(name)) AS chart",
    ),
    (
        "a scalar with one row per key",
        "DECLARE least FLOAT64;\nDECLARE least_text STRING",
        ["'5'", "'24'"],
        "text_input(least_text, &least_text, id => 'ctrl')",
        "SET least = CAST(least_text AS FLOAT64);\nFROM trips |> WHERE (FROM trips AS other \
         |> WHERE other.name = trips.name |> SELECT other.km AS k) >= least \
         |> AGGREGATE mark_bar(x => zone, y => COUNT(*) ORDER BY MIN(name)) AS chart",
    ),
    (
        "a projected existence test with an offset",
        "DECLARE least FLOAT64;\nDECLARE least_text STRING",
        ["'5'", "'24'"],
        "text_input(least_text, &least_text, id => 'ctrl')",
        "SET least = CAST(least_text AS FLOAT64);\nFROM trips |> EXTEND EXISTS(FROM trips AS other \
         |> WHERE other.zone = trips.zone AND other.km >= least |> LIMIT 1 OFFSET 1) AS enough |> WHERE enough \
         |> AGGREGATE mark_bar(x => zone, y => COUNT(*) ORDER BY MIN(name)) AS chart",
    ),
    (
        "a Boolean choice, in a column that a mark reads",
        "DECLARE split STRING",
        ["'1'", "'0'"],
        "text_input(split, &split, id => 'ctrl')",
        "FROM trips |> EXTEND IF(split = '1', zone, 'every zone') AS color \
         |> AGGREGATE mark_bar(x => kind, y => stack(COUNT(*)), fill => color ORDER BY MIN(name)) AS chart",
    ),
];

/// The graphs of `queries`: the live graph, the graph baked, and the graph that the baked
/// graph's file gives, or the warnings of the file, or the error of a step.
async fn graphs_or_error(
    queries: &[ChartQuery],
) -> std::result::Result<Vec<avenger_query_graph::chart_graph::ChartGraph>, String> {
    use avenger_query_graph::chart_graph::ChartGraph;
    let session = avenger_sql::bake::baked_session().unwrap();
    let live =
        ChartQuery::chart_graph_of(queries).map_err(|error| format!("the graph: {error}"))?;
    let baked =
        (live.bake(&session.state()).await).map_err(|error| format!("the bake: {error}"))?;
    let encoded = (baked.encode().await).map_err(|error| format!("the file: {error}"))?;
    if !encoded.warnings.is_empty() {
        return Err(format!("the file: {:?}", encoded.warnings));
    }
    let decoded = ChartGraph::decode(&encoded.bytes, &session.state())
        .map_err(|error| format!("the read of the file: {error}"))?;
    Ok(vec![live, baked, decoded])
}

/// Whether two charts evaluate to the same resolved layers, encodings, and text boxes
/// (tolerating late-bound mark channel representation differences such as `DirectField` vs
/// `DirectValue` or placeholder names in unnamed field columns).
fn charts_equivalent(a: &[u8], b: &[u8]) -> bool {
    use avenger_chart::{
        proto::{encoding::Kind, node::Node},
        Chart,
    };
    use datafusion::arrow::util::display::array_value_to_string;
    if a == b {
        return true;
    }
    let (Ok(ca), Ok(cb)) = (Chart::from_bytes(a.to_vec()), Chart::from_bytes(b.to_vec())) else {
        return false;
    };
    let (ra, rb) = (ca.resolve(), cb.resolve());
    if ra.tree.layers.len() != rb.tree.layers.len()
        || ra.tree.boxes.len() != rb.tree.boxes.len()
        || ra.tree.plots.len() != rb.tree.plots.len()
    {
        return false;
    }
    for (pa, pb) in ra.tree.plots.iter().zip(&rb.tree.plots) {
        if pa.plot.title != pb.plot.title
            || pa.plot.width != pb.plot.width
            || pa.plot.height != pb.plot.height
        {
            return false;
        }
    }
    let eval_enc = |chart: &Chart, table: &RecordBatch, kind: &Kind| -> Option<Vec<String>> {
        let n = table.num_rows();
        match kind {
            Kind::DirectValue(v) | Kind::ScaledValue(v) => {
                let s = array_value_to_string(chart.value(v), 0).ok()?;
                Some(vec![s; n])
            }
            Kind::DirectField(name) | Kind::ScaledField(name) => {
                let col = table.column_by_name(name)?;
                (0..n).map(|r| array_value_to_string(col, r).ok()).collect()
            }
        }
    };
    for (la, lb) in ra.tree.layers.iter().zip(&rb.tree.layers) {
        if la.path != lb.path || la.table.num_rows() != lb.table.num_rows() {
            return false;
        }
        let ea: Vec<_> = la.mark.encodings().collect();
        let eb: Vec<_> = lb.mark.encodings().collect();
        if ea.len() != eb.len() {
            return false;
        }
        for ((ch_a, enc_a), (ch_b, enc_b)) in ea.iter().zip(&eb) {
            if ch_a != ch_b {
                return false;
            }
            match (&enc_a.kind, &enc_b.kind) {
                (Some(ka), Some(kb)) => {
                    if eval_enc(&ca, la.table, ka) != eval_enc(&cb, lb.table, kb) {
                        return false;
                    }
                }
                (None, None) => {}
                _ => return false,
            }
        }
    }
    for (ba, bb) in ra.tree.boxes.iter().zip(&rb.tree.boxes) {
        if let (Node::Text(ta), Node::Text(tb)) = (&ba.node, &bb.node) {
            let va = ta
                .value
                .as_ref()
                .and_then(|v| array_value_to_string(ca.value(v), 0).ok());
            let vb = tb
                .value
                .as_ref()
                .and_then(|v| array_value_to_string(cb.value(v), 0).ok());
            if va != vb {
                return false;
            }
        }
    }
    true
}

/// What is wrong with the place `name` in a document of `script`, which gives the script of the
/// document for a `DEFAULT` of the variable (the chart last), for the two values `first` and
/// `other` of the variable: nothing, or a line for each difference between the chart of a graph,
/// for each value, and the chart of the project's run with that value.
async fn place_differences(
    project: &LoadedProject,
    name: &str,
    [first, other]: [&str; 2],
    form: &str,
    script: impl Fn(&str) -> String,
) -> Vec<String> {
    let label = format!("{name}, {form}");
    let unquote = |s: &str| {
        s.strip_prefix('\'')
            .and_then(|s| s.strip_suffix('\''))
            .unwrap_or(s)
            .to_string()
    };
    let s_first = script(first);
    let p_first = query_parts(&s_first);
    let queries = match project
        .run_parts(CHART, &s_first, &p_first, &Overrides::new())
        .await
    {
        Ok(queries) => queries,
        Err(error) => return vec![format!("{label}: the project's run: {error}")],
    };
    let position = queries.len() - 1;
    // The other value, as the run of the script with it as the `DEFAULT` binds it.
    let s_other = script(other);
    let p_other = query_parts(&s_other);
    let moved = match project
        .run_parts(CHART, &s_other, &p_other, &Overrides::new())
        .await
    {
        Ok(moved) => moved,
        Err(error) => return vec![format!("{label}: the project's run of {other}: {error}")],
    };
    let expected = native_charts(&moved[position..]).await.remove(0);
    let started = native_charts(&queries[position..]).await.remove(0);
    if charts_equivalent(&started, &expected) {
        return vec![format!("{label}: the two values give one chart")];
    }
    let graphs = match graphs_or_error(&queries).await {
        Ok(graphs) => graphs,
        Err(error) => return vec![format!("{label}: {error}")],
    };
    let mut wrong = Vec::new();
    for (graph, kind) in graphs.iter().zip(["live", "baked", "file"]) {
        for (edit_val, chart, value) in [
            (unquote(other), &expected, other),
            (unquote(first), &started, first),
        ] {
            if let Err(error) = deliver_input(graph, text_edit("ctrl", &edit_val)).await {
                wrong.push(format!("{label}: the {kind} graph update {value}: {error}"));
                continue;
            }
            match graph
                .run(&Default::default(), &Default::default(), None)
                .await
            {
                Ok(ran) if !charts_equivalent(&chart_bytes(&ran[position]), chart) => {
                    wrong.push(format!(
                        "{label}: the {kind} graph for {value}: another chart"
                    ));
                }
                Ok(_) => {}
                Err(error) => wrong.push(format!("{label}: the {kind} graph for {value}: {error}")),
            }
        }
        for error in graph.fallbacks() {
            wrong.push(format!(
                "{label}: the {kind} graph prepares no plan: {error}"
            ));
        }
    }
    wrong
}

/// The text of the chart of `bytes` without the lines that tell whether a column can hold a
/// null, and without the bytes of the streams of its tables, which hold the same schemas: the
/// text has the columns and the rows of each table.
fn chart_text(bytes: &[u8]) -> String {
    let chart = avenger_chart::Chart::from_bytes(bytes.to_vec()).unwrap();
    (format!("{chart:#?}").lines())
        .map(str::trim_start)
        .filter(|line| !line.starts_with("nullable:") && !line.starts_with("b\""))
        .collect::<Vec<_>>()
        .join("\n")
}

/// A page holds each place of a variable to the behavior of a window: for each place, the graph
/// of a document, live, baked, and from its file, builds the chart of the project's run for the
/// first value of the variable and for another. The document has the widget in a cell of its
/// own, before the cell of the chart, or beside the chart in one query.
#[tokio::test]
async fn a_page_follows_a_variable_at_each_place_as_a_window_does() {
    let (_root, project) = one_partition().await;
    let mut wrong = Vec::new();
    for place in PLACES {
        let (_, declare, _, widget, chart) = place;
        let before = |default: &str| {
            let declare = format!("{declare} DEFAULT {default} WITH STREAM;");
            format!(
                "IMPORT MODULE travel.*; IMPORT MODULE avenger.controls.*;\n\
                 {declare}\n\
                 FROM one_row |> SELECT {widget} AS controls;\n\
                 {chart}"
            )
        };
        let (name, values) = (place.0, place.2);
        let differences =
            place_differences(&project, name, values, "the widget's cell first", before).await;
        wrong.extend(differences);
        // The widget beside the chart in one query, where the query's last statement is one
        // aggregate of a mark.
        if let Some(mark) = chart.strip_suffix(" AS chart").and_then(|chart| {
            let (head, mark) = chart.rsplit_once("|> AGGREGATE mark_bar(")?;
            Some((head.to_string(), format!("mark_bar({mark}")))
        }) {
            let beside = |default: &str| {
                let (head, mark) = &mark;
                format!(
                    "IMPORT MODULE travel.*; IMPORT MODULE avenger.controls.*;\n\
                     {declare} DEFAULT {default} WITH STREAM;\n\
                     {head}|> AGGREGATE hconcat({widget}, {mark}) AS chart"
                )
            };
            let differences =
                place_differences(&project, name, values, "beside the chart", beside).await;
            wrong.extend(differences);
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The part of `text` whose query starts with `starts`.
fn part(text: &str, starts: &str) -> avenger_sql_project::Part {
    use avenger_sql_syntax::ast::{self, AstNode};
    let root = ast::Script::cast(avenger_sql_syntax::parse(text).syntax()).unwrap();
    let statement = (root.stmts())
        .map(|stmt| stmt.syntax().text_range())
        .find(|range| text[*range].trim_start().starts_with(starts))
        .unwrap_or_else(|| panic!("{text} has no statement {starts}"));
    avenger_sql_project::Part {
        statement: Some(statement),
        cell: None,
    }
}

/// The run of the part of `text` whose query starts with `starts`.
async fn run_part(
    project: &LoadedProject,
    text: &str,
    starts: &str,
) -> Result<ChartQuery, avenger_sql_project::ChartError> {
    (project.run_part(CHART, text, part(text, starts), &Overrides::new())).await
}

/// The rows of the part of `text` whose query starts with `starts`, as a table.
async fn part_rows(project: &LoadedProject, text: &str, starts: &str) -> String {
    let query = run_part(project, text, starts).await.unwrap();
    pretty_format_batches(&query.collect().await.unwrap())
        .unwrap()
        .to_string()
}

/// The errors of the script of the run `run`, which failed.
fn part_errors(
    run: Result<ChartQuery, avenger_sql_project::ChartError>,
) -> Vec<avenger_sql::analysis::Diagnostic> {
    let Err(avenger_sql_project::ChartError::Run(error)) = run else {
        panic!("an error of the run");
    };
    let datafusion::common::DataFusionError::External(error) = error else {
        panic!("a script error: {error}");
    };
    let error = error.downcast_ref::<avenger_sql::ScriptError>().unwrap();
    error.diagnostics.clone()
}

/// A project runs any query of a text as a part: the query with what it reads, as the
/// statements before it leave its variables. A part fails only for the errors that belong to
/// it, so an earlier query runs beside a later statement with an error, and a later query runs
/// beside an earlier one that it does not read.
#[tokio::test]
async fn a_part_runs_a_query_of_a_text_with_what_it_reads() {
    let (_root, project, _) = project().await;
    let text = "IMPORT MODULE fixture.*; DECLARE most INT64 DEFAULT 2;\n\
                FROM host |> WHERE v <= most |> AGGREGATE COUNT(*) AS n;\n\
                SET most = 3;\n\
                CREATE TABLE broken AS (FROM no_such_table);\n\
                FROM broken;\n\
                FROM host |> WHERE v <= most |> AGGREGATE COUNT(*) AS m";
    // Definitions are order-independent in the reactive DAG, so both queries see `SET most = 3`.
    let first = part_rows(
        &project,
        text,
        "FROM host |> WHERE v <= most |> AGGREGATE COUNT(*) AS n",
    )
    .await;
    assert!(first.contains("| 3 |"), "{first}");
    let last = project.run_chart(CHART, text).await.unwrap();
    let last = pretty_format_batches(&last.collect().await.unwrap())
        .unwrap()
        .to_string();
    assert!(last.contains("| 3 |"), "{last}");
    // The query of the failed table has its own error and the error of the table.
    let errors = part_errors(run_part(&project, text, "FROM broken").await);
    let messages: Vec<&str> = (errors.iter())
        .map(|error| error.message.as_str())
        .collect();
    assert_eq!(errors.len(), 2, "{messages:?}");
    assert!(messages[0].contains("no_such_table"), "{messages:?}");
}

/// Two parts of one text that read one table of files build the table once: the second part
/// reads the rows that the first part loaded, and not the file as it is now.
#[tokio::test]
async fn two_parts_of_a_text_build_a_table_of_files_once() {
    let (root, project, _) = project().await;
    let text = "LOAD DATA OVERWRITE sales \
                FROM FILES (format = 'CSV', uris = ['sales.csv']);\n\
                FROM sales |> AGGREGATE SUM(amount) AS total;\n\
                FROM sales |> AGGREGATE COUNT(*) AS n, SUM(amount) AS total";
    let first = part_rows(&project, text, "FROM sales |> AGGREGATE SUM").await;
    assert!(first.contains("| 30    |"), "{first}");
    write(root.path(), "data/sales.csv", "k,amount\na,1\n");
    let second = part_rows(&project, text, "FROM sales |> AGGREGATE COUNT").await;
    assert!(second.contains("| 2 | 30    |"), "{second}");
}

/// A part builds the tables of files that its plans read and no other, so a part runs beside
/// a statement whose table of files does not build, and a part that reads that table fails
/// with the error at the statement.
#[tokio::test]
async fn a_part_builds_only_the_tables_of_files_that_it_reads() {
    let (_root, project, _) = project().await;
    // The files have two columns, and the column list one, so their rows fail to load.
    let text = "LOAD DATA OVERWRITE bad (k STRING) FROM FILES \
                (format = 'CSV', uris = ['sales.csv'], skip_leading_rows = 1);\n\
                LOAD DATA OVERWRITE sales \
                FROM FILES (format = 'CSV', uris = ['sales.csv']);\n\
                FROM bad |> AGGREGATE COUNT(*) AS n;\n\
                DECLARE most INT64 DEFAULT (FROM sales |> AGGREGATE MAX(amount));\n\
                FROM sales |> WHERE amount < most |> AGGREGATE COUNT(*) AS n";
    let errors = part_errors(run_part(&project, text, "FROM bad").await);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(text[errors[0].range].starts_with("LOAD DATA OVERWRITE bad"));
    // The last query reads the other table, in its plan and in the plan of its variable.
    let rows = part_rows(&project, text, "FROM sales").await;
    assert!(rows.contains("| 1 |"), "{rows}");
}

/// The id of the widget of the chart of `query`, a widget alone.
async fn widget_id(query: &ChartQuery) -> String {
    let bytes = chart_bytes(&query.collect().await.unwrap());
    let chart = avenger_chart::Chart::from_bytes(bytes).unwrap();
    let Some(avenger_chart::proto::node::Node::Component(comp)) = &chart.root().node else {
        panic!("a widget alone")
    };
    comp.scope.as_ref().unwrap().id.clone()
}

/// The parts of one text share its analysis, so a call without an `id` has the id that the
/// whole text gives it, in every part: a part alone would count its calls again from one.
#[tokio::test]
async fn the_parts_of_a_text_keep_the_ids_of_the_whole_text() {
    let (_root, project, _) = project().await;
    let text =
        "IMPORT MODULE observed.*; DECLARE f STRING DEFAULT '' WITH STREAM; DECLARE g STRING DEFAULT '' WITH STREAM;\n\
                IMPORT MODULE avenger.controls.text_input;\n\
                FROM one_row |> SELECT text_input(f, &f) AS first;\n\
                FROM one_row |> SELECT text_input(g, &g) AS second";
    let first = run_part(
        &project,
        text,
        "FROM one_row |> SELECT text_input(f, &f) AS first",
    );
    assert_eq!(widget_id(&first.await.unwrap()).await, "text_input_1");
    let second = project.run_chart(CHART, text).await.unwrap();
    assert_eq!(widget_id(&second).await, "text_input_2");
    // A text of its own that a host cuts from a script after a statement, as a debugger's
    // stage is, holds every earlier call, so its ids are those of the script.
    let cut =
        "IMPORT MODULE observed.*; DECLARE f STRING DEFAULT '' WITH STREAM; DECLARE g STRING DEFAULT '' WITH STREAM;\n\
               IMPORT MODULE avenger.controls.text_input;\n\
               CREATE TABLE first AS (FROM one_row |> SELECT text_input(f, &f) AS c);\n\
               CREATE TABLE second AS (FROM one_row |> SELECT text_input(g, &g) AS c);\n\
               FROM second";
    let table = project.run_chart("<part>", cut).await.unwrap();
    assert_eq!(widget_id(&table).await, "text_input_2");
}

#[path = "../../avenger-sql/tests/common/examples.rs"]
mod examples;
#[path = "../../avenger-sql/tests/common/mod.rs"]
mod sql_tables;

/// The rows of `batches`, each as the text of its values, in an order that does not depend on
/// the order of the rows. The text of a chart is its [`chart_text`], and `exact` holds the
/// bytes of the charts beside the other values, so two results of equal rows that differ in
/// `exact` differ only in what the tables of their charts say of nulls.
fn row_texts(batches: &[RecordBatch], exact: bool) -> Vec<String> {
    use datafusion::arrow::{array::AsArray, util::display::array_value_to_string};
    let mut rows = Vec::new();
    for batch in batches {
        for row in 0..batch.num_rows() {
            let mut values = Vec::new();
            for (field, column) in batch.schema().fields().iter().zip(batch.columns()) {
                let chart = avenger_chart::results::is_chart_field(field) && !column.is_null(row);
                let value = match (chart, column.data_type()) {
                    (true, DataType::BinaryView) => {
                        let bytes = column.as_binary_view().value(row);
                        match exact {
                            true => format!("{bytes:?}"),
                            false => chart_text(bytes),
                        }
                    }
                    (true, _) => {
                        let bytes = column.as_binary::<i32>().value(row);
                        match exact {
                            true => format!("{bytes:?}"),
                            false => chart_text(bytes),
                        }
                    }
                    (false, _) => array_value_to_string(column, row).unwrap(),
                };
                values.push(value);
            }
            rows.push(values.join(" | "));
        }
    }
    rows.sort();
    rows
}

/// A window of `avenger view` runs the live graph of its chart, so every chart that runs has
/// to build one, and the graph has to give the rows of the chart's own run. The charts are the
/// examples of the guide and of the README that run in a session, and the chart scripts of the
/// fixture project. A graph plans a mark before a run binds its variables, so the tables of a
/// chart can say other things of nulls, and nothing else differs. A script whose schedule asks
/// for the rows of its variable builds and runs its graph, whose rows are not compared.
#[tokio::test]
async fn every_chart_that_runs_builds_a_live_graph_of_the_rows_of_its_run() {
    let config = || datafusion::prelude::SessionConfig::new().with_target_partitions(1);
    // The examples, in a project of no files, over the tables of avenger-sql's tests.
    let root = tempfile::tempdir().unwrap();
    write(
        root.path(),
        "avenger.toml",
        "[project]\nname = \"examples\"\nformat = 1\n",
    );
    let files = ProjectFiles::open(FileSource::directory(root.path()).unwrap())
        .await
        .unwrap();
    let ctx = examples::session(sql_tables::session_with(config()));
    let mount =
        avenger_sql::catalog::ModuleMount::from_schema(&ctx, vec!["fixture".into()], "public")
            .await
            .unwrap();
    let project = LoadedProject::load_with_mounts(files, ctx, vec![mount])
        .await
        .unwrap();
    let readme = include_str!("../../avenger-sql/README.md");
    let mut charts: Vec<(String, &LoadedProject, String)> = Vec::new();
    for (name, text) in [("SPEC", avenger_sql::SPEC), ("README", readme)] {
        for (index, example) in examples::chart_scripts(text).into_iter().enumerate() {
            charts.push((
                format!("{name} {}", index + 1),
                &project,
                example.to_string(),
            ));
        }
    }
    // The chart scripts of the fixture project.
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/projects/vega");
    let files = ProjectFiles::open(FileSource::directory(&fixture).unwrap())
        .await
        .unwrap();
    let paths = files.chart_scripts().to_vec();
    let mut texts = Vec::new();
    for path in &paths {
        texts.push(files.source().read_text(path).await.unwrap());
    }
    let vega = LoadedProject::load(files, SessionContext::new_with_config(config()))
        .await
        .unwrap();
    for (path, text) in paths.iter().zip(texts) {
        charts.push((path.clone(), &vega, text));
    }
    assert!(charts.len() > 15, "{} charts", charts.len());

    let mut wrong = Vec::new();
    let mut nulls = Vec::new();
    for (name, project, text) in &charts {
        let query = match project.run_chart(CHART, text).await {
            Ok(query) => query,
            Err(error) => panic!("{name}: the run of the script: {error}\n{text}"),
        };
        let native = query.collect().await.unwrap();
        let graph = match query.chart_graph() {
            Ok(graph) => graph,
            Err(error) => {
                wrong.push(format!("{name}: the graph does not build: {error}"));
                continue;
            }
        };
        let ran = match graph
            .run(&Default::default(), &Default::default(), None)
            .await
        {
            Ok(mut ran) => ran.remove(0),
            Err(error) => {
                wrong.push(format!("{name}: the graph does not run: {error}"));
                continue;
            }
        };
        for error in graph.fallbacks() {
            wrong.push(format!("{name}: the graph prepares no plan: {error}"));
        }
        // A schedule that asks for the rows of its variable writes the row of its start to the
        // events of a graph, and a run that happens once writes none.
        if text.contains("events = TRUE") {
            continue;
        }
        let is_single_chart = ran.len() == 1
            && native.len() == 1
            && ran[0].num_columns() == 1
            && ran[0].num_rows() == 1
            && avenger_chart::results::is_chart_field(ran[0].schema().field(0));
        if row_texts(&ran, false) != row_texts(&native, false) {
            if !is_single_chart || !charts_equivalent(&chart_bytes(&ran), &chart_bytes(&native)) {
                wrong.push(format!("{name}: the graph gives other rows"));
            }
        } else if row_texts(&ran, true) != row_texts(&native, true) {
            nulls.push(name.as_str());
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    // The charts whose graphs differ from their runs in what a column says of nulls.
    assert_eq!(nulls, Vec::<&str>::new());
}

/// The indices of the queries of `text` that show with its query that starts with `starts`,
/// where the queries of the text start with `queries`, in order.
async fn connected(
    project: &LoadedProject,
    text: &str,
    queries: &[&str],
    starts: &str,
) -> Vec<usize> {
    let mut names = Vec::new();
    for query in queries {
        let query = run_part(project, text, query).await.unwrap();
        names.push(Some(query.shared_names()));
    }
    let at = (queries.iter()).position(|query| *query == starts).unwrap();
    avenger_sql_project::connected_queries(&names, at)
}

/// The queries of one file that show with one of them are the queries that change it and the
/// queries that it changes, through chains of selections and of variables that widgets set. A
/// selection that a file declares links only the queries that write it and that read it, a
/// variable that no widget sets links none, and two queries that only follow one control do not
/// show with each other.
#[tokio::test]
async fn the_queries_of_a_query_are_those_that_change_it_and_that_it_changes() {
    let (_root, project) = one_partition().await;
    // A selection that the script declares and that no chart uses links no query.
    let text = "IMPORT MODULE observed.*; DECLARE brush SELECTION;\n\
                FROM events |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS a;\n\
                FROM events |> AGGREGATE mark_symbol(x => v, y => k) AS b";
    let queries = [
        "FROM events |> AGGREGATE mark_bar",
        "FROM events |> AGGREGATE mark_symbol",
    ];
    assert_eq!(connected(&project, text, &queries, queries[0]).await, [0]);
    assert_eq!(connected(&project, text, &queries, queries[1]).await, [1]);

    // A slider sets `top`, a chart reads `top` and writes `brush`, a chart and a table read
    // `brush`, a table reads a variable that no widget sets, and a chart shares nothing.
    let text = "IMPORT MODULE observed.*; DECLARE brush SELECTION;\n\
                DECLARE top STRING DEFAULT '3' WITH STREAM;\n\
                DECLARE floor INT64 DEFAULT 1;\n\
                IMPORT MODULE avenger.tools.*;\n\
                IMPORT MODULE avenger.controls.text_input;\n\
                FROM one_row |> SELECT text_input(top, &top) AS controls;\n\
                FROM events |> WHERE v <= CAST(top AS INT64) |> AGGREGATE mark_symbol(x => v, y => k, \
                tools => [select(&brush, type => interval(channels => ['x']))]) AS points;\n\
                FROM events |> WHERE brush |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS bars;\n\
                FROM events |> WHERE brush |> ORDER BY v;\n\
                FROM events |> WHERE v >= floor |> ORDER BY v;\n\
                FROM events |> AGGREGATE mark_bar(x => k, y => COUNT(*)) AS counts";
    let queries = [
        "FROM one_row |> SELECT text_input",
        "FROM events |> WHERE v <= CAST(top",
        "FROM events |> WHERE brush |> AGGREGATE",
        "FROM events |> WHERE brush |> ORDER",
        "FROM events |> WHERE v >= floor",
        "FROM events |> AGGREGATE mark_bar(x => k, y => COUNT",
    ];
    // The widget and the chart of the brush change every query of the chain.
    assert_eq!(
        connected(&project, text, &queries, queries[0]).await,
        [0, 1, 2, 3]
    );
    assert_eq!(
        connected(&project, text, &queries, queries[1]).await,
        [0, 1, 2, 3]
    );
    // A query that only reads the brush shows with the chart of the brush and with its widget,
    // and not with the other query that reads the brush.
    assert_eq!(
        connected(&project, text, &queries, queries[2]).await,
        [0, 1, 2]
    );
    assert_eq!(
        connected(&project, text, &queries, queries[3]).await,
        [0, 1, 3]
    );
    assert_eq!(connected(&project, text, &queries, queries[4]).await, [4]);
    assert_eq!(connected(&project, text, &queries, queries[5]).await, [5]);

    // Both readers follow one widget. A reader does not need the other reader.
    let text = "IMPORT MODULE observed.*; DECLARE top STRING DEFAULT '3' WITH STREAM;
                IMPORT MODULE avenger.controls.text_input;
                FROM one_row |> SELECT text_input(top, &top, id => 'top') AS control;
                FROM events |> WHERE v <= CAST(top AS INT64) |> ORDER BY v;
                FROM events |> WHERE v > CAST(top AS INT64) |> ORDER BY v";
    let queries = [
        "FROM one_row |> SELECT text_input",
        "FROM events |> WHERE v <= CAST(top",
        "FROM events |> WHERE v > CAST(top",
    ];
    assert_eq!(
        connected(&project, text, &queries, queries[0]).await,
        [0, 1, 2]
    );
    assert_eq!(
        connected(&project, text, &queries, queries[2]).await,
        [0, 2]
    );

    // A query that did not plan shares nothing, and a selection and a variable of one name
    // are two names.
    use avenger_sql_project::{SharedName, SharedNames};
    let names = |writes: &[SharedName], reads: &[SharedName]| {
        Some(SharedNames {
            writes: writes.iter().cloned().collect(),
            reads: reads.iter().cloned().collect(),
        })
    };
    let (selection, variable) = (
        SharedName::Selection("a".into()),
        SharedName::Variable("a".into()),
    );
    let all = [
        names(std::slice::from_ref(&selection), &[]),
        None,
        names(&[], std::slice::from_ref(&selection)),
        names(&[], std::slice::from_ref(&variable)),
    ];
    assert_eq!(avenger_sql_project::connected_queries(&all, 0), [0, 2]);
    assert_eq!(avenger_sql_project::connected_queries(&all, 1), [1]);
    assert_eq!(avenger_sql_project::connected_queries(&all, 2), [0, 2]);
    assert_eq!(avenger_sql_project::connected_queries(&all, 3), [3]);
}

/// The charts of a pipe `CASE` follow the variable of a slider in the live graph, the graph baked,
/// and the graph of its file: a scalar `CASE` whose branch scans a source, a scalar `CASE` whose
/// condition reads a source, a per-row `CASE` whose branch that no row reaches gives no bar, and a
/// mixed `CASE`.
#[tokio::test]
async fn the_charts_of_a_case_follow_the_variable_of_a_widget() {
    let (_root, project) = one_partition().await;
    const CASES: &[(&str, &str)] = &[
        (
            "a scalar CASE whose branch scans a source",
            "IMPORT MODULE observed.*; FROM events |> AGGREGATE SUM(v) AS v GROUP BY k \
             |> CASE WHEN least > 2 THEN (|> WHERE v > least) \
             ELSE (|> UNION ALL (FROM events |> SELECT k, v)) END",
        ),
        (
            "a scalar CASE whose condition reads a source",
            "IMPORT MODULE observed.*; FROM events \
             |> CASE WHEN (FROM events |> WHERE v >= least |> AGGREGATE COUNT(*)) > 3 \
             THEN (|> WHERE v > 2) ELSE (|> WHERE v <= 2) END",
        ),
        (
            "a per-row CASE",
            "IMPORT MODULE observed.*; FROM events \
             |> CASE WHEN v >= least THEN (|> AGGREGATE SUM(v) AS v |> SELECT 'hi' AS k, v) \
             ELSE (|> AGGREGATE SUM(v) AS v |> SELECT 'lo' AS k, v) END",
        ),
        (
            "a mixed CASE",
            "IMPORT MODULE observed.*; FROM events |> IF FALSE THEN (|> CROSS JOIN missing) |> CASE WHEN least > 4 THEN (|> SELECT 'big' AS k, v) \
             WHEN v >= 3 THEN (|> SELECT 'hi' AS k, v) ELSE (|> SELECT 'lo' AS k, v) END",
        ),
    ];
    let mut wrong = Vec::new();
    for (name, pipes) in CASES {
        let pipes = pipes.strip_prefix("IMPORT MODULE observed.*; ").unwrap();
        let script = |default: &str| {
            format!(
                "IMPORT MODULE observed.*; IMPORT MODULE avenger.controls.text_input;\n\
                 DECLARE least_text STRING DEFAULT '{default}' WITH STREAM;\n\
                 DECLARE least INT64;\n\
                 SET least = CAST(least_text AS INT64);\n\
                 FROM one_row |> SELECT text_input(least_text, &least_text, id => 'ctrl') AS controls;\n\
                 {pipes} |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart"
            )
        };
        wrong.extend(place_differences(&project, name, ["1", "5"], "a variable", script).await);
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Frames of clicks on the bars of the keys `keys`, each after a move, and of a click on no
/// mark, as a host captures them.
fn clicks(keys: &[&str]) -> Vec<RecordBatch> {
    use avenger_chart::events::{frame, types, Event};
    let event = |at: usize, ty: &str, key: Option<&str>| Event {
        ts: at as i64 * 16_667,
        ty: ty.to_string(),
        px: Some(10.0 * at as f64),
        py: Some(20.0),
        mark_id: key.map(|_| "bars".to_string()),
        instance: key.map(|_| 0),
        key_texts: key.iter().map(|key| Some(key.to_string())).collect(),
        plot_marks: vec![Some("bars".to_string())],
        inverted_texts: vec![None, None],
        ..Event::default()
    };
    let mut frames = Vec::new();
    for (at, key) in keys.iter().enumerate() {
        frames.push(frame(&[event(at, types::CURSOR_MOVED, None)]));
        frames.push(frame(&[
            event(at, types::MOUSE_DOWN, Some(key)),
            event(at, types::MOUSE_UP, Some(key)),
            event(at, types::CLICK, Some(key)),
        ]));
    }
    frames.push(frame(&[event(keys.len(), types::CLICK, None)]));
    frames
}

/// The chart of `graph` for no clause and the first values of its variables.
async fn first_chart(graph: &avenger_query_graph::chart_graph::ChartGraph) -> Vec<u8> {
    let (clauses, values) = (Default::default(), Default::default());
    chart_bytes(&graph.run(&clauses, &values, None).await.unwrap()[0])
}

/// Frames of `count` clicks on the mark `mark`, each after a move, as a host captures them.
fn clicks_on(mark: &str, count: usize) -> Vec<RecordBatch> {
    use avenger_chart::events::{frame, types, Event};
    let event = |at: usize, ty: &str, on: bool| Event {
        ts: at as i64 * 16_667,
        ty: ty.to_string(),
        px: Some(10.0),
        py: Some(10.0),
        mark_id: on.then(|| mark.to_string()),
        instance: on.then_some(0),
        plot_marks: vec![Some(mark.to_string())],
        ..Event::default()
    };
    let mut frames = Vec::new();
    for at in 0..count {
        frames.push(frame(&[event(2 * at, types::CURSOR_MOVED, false)]));
        frames.push(frame(&[
            event(2 * at + 1, types::MOUSE_DOWN, true),
            event(2 * at + 1, types::MOUSE_UP, true),
            event(2 * at + 1, types::CLICK, true),
        ]));
    }
    frames
}

/// An instance of a component whose body counts the clicks on its button into its target
/// follows the frames that a host pushes to the live graph: the count of its view, and a chart
/// that reads the target, change with each click, and no plan reads every event again.
#[tokio::test]
async fn an_instance_of_a_component_counts_the_clicks_on_its_button_in_a_live_graph() {
    let text = "IMPORT MODULE fixture.*; DECLARE clicks INT64 WITH STREAM;
CREATE COMPONENT click_counter(n_clicks INT64 NOT AGGREGATE, OUT on_click STREAM (value INT64))
BEGIN
    INSERT INTO on_click
    FROM STREAM_NEW(avenger.events)
    |> WHERE type = 'click' AND mark_id = 'button'
    |> AGGREGATE COUNT(*) AS delta
    |> WHERE delta > 0
    |> SELECT IFNULL(avenger.previous.n_clicks, 0) + delta AS value;
    FROM one_row
    |> SELECT n_clicks AS n
    |> AGGREGATE layer(
        mark_rect(x => value(0), x2 => value(1), y => value(0), y2 => value(1), id => 'button'),
        mark_text(x => value(0.5), y => value(0.5), text => CAST(n AS STRING)),
    ) AS chart;
END;
FROM host
|> WHERE v <= IFNULL(clicks, 0) + 1
|> AGGREGATE vconcat(click_counter(clicks, &clicks, id => 'counter'), mark_bar(x => k, y => SUM(v))) AS chart";
    let (_root, project) = one_partition().await;
    let run = || async {
        let query = project.run_chart(CHART, text).await.unwrap();
        chart_bytes(&query.collect().await.unwrap())
    };
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    assert!(graph.reads_events());
    let mut charts = vec![run().await];
    assert_eq!(first_chart(&graph).await, charts[0]);
    // The log holds the id of the instance's mark qualified by the instance.
    for frame in clicks_on("counter.button", 3) {
        let changed = graph
            .update(
                vec![frame],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        let want = first_chart(&graph).await;
        if charts.last() != Some(&want) {
            assert!(changed);
            charts.push(want);
        }
    }
    // The first chart, and one for each click.
    assert_eq!(charts.len(), 4);
    assert_eq!(graph.fallbacks(), Vec::<String>::new());
}

/// A component of a module, whose body reads `avenger.events` and whose script names no read
/// of the events, counts the clicks on its button in a live graph: the catalog of the script
/// holds the tables that the modules of its imports read.
#[tokio::test]
async fn an_instance_of_a_component_of_a_module_counts_the_clicks_on_its_button() {
    let module = "MODULE counters;
CREATE PUBLIC COMPONENT click_counter(n_clicks INT64 NOT AGGREGATE, OUT on_click STREAM (value INT64))
BEGIN
    INSERT INTO on_click
    FROM STREAM_NEW(avenger.events)
    |> WHERE type = 'click' AND mark_id = 'button'
    |> AGGREGATE COUNT(*) AS delta
    |> WHERE delta > 0
    |> SELECT IFNULL(avenger.previous.n_clicks, 0) + delta AS value;
    FROM one_row
    |> SELECT n_clicks AS n
    |> AGGREGATE layer(
        mark_rect(x => value(0), x2 => value(1), y => value(0), y2 => value(1), id => 'button'),
        mark_text(x => value(0.5), y => value(0.5), text => CAST(n AS STRING)),
    ) AS chart;
END;
";
    let text = "DECLARE clicks INT64 WITH STREAM;
IMPORT MODULE counters.*;
FROM one_row
|> AGGREGATE vconcat(click_counter(clicks, &clicks, id => 'counter'), mark_text(text => CAST(IFNULL(clicks, 0) AS STRING))) AS chart";
    let (root, mut project) = one_partition().await;
    write(root.path(), "modules/counters.av.sql", module);
    project.reload_all().await.unwrap();
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    assert!(graph.reads_events());
    let before = first_chart(&graph).await;
    for frame in clicks_on("counter.button", 2) {
        graph
            .update(
                vec![frame],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
    }
    assert_ne!(first_chart(&graph).await, before);
}

/// Two instances of a component each count the clicks on their own button: a click on the
/// button of the first raises the count of the first alone, and a read of the events in the
/// script sees the id of the instance as the `mark_id` of a click on its button.
#[tokio::test]
async fn two_instances_of_a_component_each_count_the_clicks_on_their_own_button() {
    let text = "DECLARE a INT64 WITH STREAM;
DECLARE b INT64 WITH STREAM;
DECLARE last STRING;
CREATE COMPONENT click_counter(n_clicks INT64 NOT AGGREGATE, OUT on_click STREAM (value INT64))
BEGIN
    INSERT INTO on_click
    FROM STREAM_NEW(avenger.events)
    |> WHERE type = 'click' AND mark_id = 'button'
    |> AGGREGATE COUNT(*) AS delta
    |> WHERE delta > 0
    |> SELECT IFNULL(avenger.previous.n_clicks, 0) + delta AS value;
    FROM one_row
    |> SELECT n_clicks AS n
    |> AGGREGATE layer(
        mark_rect(x => value(0), x2 => value(1), y => value(0), y2 => value(1), id => 'button'),
        mark_text(x => value(0.5), y => value(0.5), text => CAST(n AS STRING)),
    ) AS chart;
END;
SET last = IFNULL((
    FROM STREAM_NEW(avenger.events)
    |> WHERE type = 'click'
    |> ORDER BY seq DESC
    |> LIMIT 1
    |> SELECT mark_id
), avenger.previous.last);
FROM one_row
|> SELECT FORMAT('%d %d %s', IFNULL(a, 0), IFNULL(b, 0), IFNULL(last, 'none')) AS counts
|> AGGREGATE vconcat(
    click_counter(a, &a, id => 'first'),
    click_counter(b, &b, id => 'second'),
    mark_text(x => value(0.5), y => value(0.5), text => ANY_VALUE(counts)),
) AS chart";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    let counts = |bytes: Vec<u8>| {
        let chart = avenger_chart::Chart::from_bytes(bytes).unwrap();
        let text = (chart.tables().iter())
            .map(|table| {
                datafusion::arrow::util::pretty::pretty_format_batches(std::slice::from_ref(table))
                    .unwrap()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n");
        ["0 0 none", "2 0 first", "2 1 second"]
            .into_iter()
            .find(|counts| text.contains(counts))
            .map(String::from)
    };
    assert_eq!(
        counts(first_chart(&graph).await).as_deref(),
        Some("0 0 none")
    );
    for frame in clicks_on("first.button", 2) {
        graph
            .update(
                vec![frame],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
    }
    assert_eq!(
        counts(first_chart(&graph).await).as_deref(),
        Some("2 0 first")
    );
    for frame in clicks_on("second.button", 1) {
        graph
            .update(
                vec![frame],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
    }
    assert_eq!(
        counts(first_chart(&graph).await).as_deref(),
        Some("2 1 second")
    );
    assert_eq!(graph.fallbacks(), Vec::<String>::new());
}

/// An instance of a component whose view reads the rows of its call through `GROUP ROWS` and
/// the count of the clicks on its marks, its target, which a click on them moves.
#[tokio::test]
async fn the_view_of_a_component_over_the_rows_of_its_call_counts_the_clicks_on_its_marks() {
    let text = "IMPORT MODULE observed.*; DECLARE a INT64 WITH STREAM;
CREATE COMPONENT strip(n_clicks INT64 NOT AGGREGATE, OUT on_click STREAM (value INT64), v INT64)
BEGIN
    INSERT INTO on_click
    FROM STREAM_NEW(avenger.events)
    |> WHERE type = 'click' AND mark_id = 'dots'
    |> AGGREGATE COUNT(*) AS delta
    |> WHERE delta > 0
    |> SELECT IFNULL(avenger.previous.n_clicks, 0) + delta AS value;
    FROM GROUP ROWS
    |> AGGREGATE layer(
        mark_symbol(x => v, y => value(0.5), id => 'dots'),
        mark_text(x => value(0.5), y => value(0.9), text => FORMAT('clicks %d of %d rows', IFNULL(n_clicks, 0), COUNT(*))),
    ) AS chart;
END;
FROM events
|> AGGREGATE strip(a, &a, v, id => 'one') AS chart";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    let label = |bytes: Vec<u8>| {
        let chart = avenger_chart::Chart::from_bytes(bytes).unwrap();
        let text = (chart.tables().iter())
            .map(|table| {
                datafusion::arrow::util::pretty::pretty_format_batches(std::slice::from_ref(table))
                    .unwrap()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join("\n");
        ["clicks 0 of 6 rows", "clicks 2 of 6 rows"]
            .into_iter()
            .find(|label| text.contains(label))
            .map(String::from)
    };
    assert_eq!(
        label(first_chart(&graph).await).as_deref(),
        Some("clicks 0 of 6 rows")
    );
    for frame in clicks_on("one.dots", 2) {
        graph
            .update(
                vec![frame],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
    }
    assert_eq!(
        label(first_chart(&graph).await).as_deref(),
        Some("clicks 2 of 6 rows")
    );
    assert_eq!(graph.fallbacks(), Vec::<String>::new());
}

/// Rectangles drawn, moved, and deleted over the plot of an image, as a plot component whose
/// tables of drags and edits belong to its instance.
async fn deliver_input(
    graph: &avenger_query_graph::chart_graph::ChartGraph,
    frame: RecordBatch,
) -> Result<bool> {
    graph
        .update(
            vec![frame],
            None,
            false,
            &Default::default(),
            &Default::default(),
        )
        .await
}

/// A drag that draws a rectangle, a drag that moves it, and a click on it and the Delete key
/// that delete it, over the plot of an image, on a live graph.
#[tokio::test]
async fn a_plot_component_draws_moves_and_deletes_rectangles_over_an_image() {
    use avenger_chart::events::{frame, types, Event};
    let report = include_str!("../../examples/quarto-events/reports/events.av.qmd");
    let tool = &report[report.find("CREATE TOOL box_annotator(").unwrap()..];
    let tool = &tool[..tool.find("END;").unwrap() + 4];
    let text = format!(
        "DECLARE regions ARRAY<STRUCT<id STRING, x0 FLOAT64, y0 FLOAT64, x1 FLOAT64, y1 FLOAT64>> DEFAULT ARRAY<STRUCT<id STRING, x0 FLOAT64, y0 FLOAT64, x1 FLOAT64, y1 FLOAT64>>[] WITH STREAM;
{tool}
FROM UNNEST(['https://example.com/photo.png']) AS file
|> AGGREGATE layer(
     mark_image(image => file,
                x => x(0, scale => scale(domain => [0, 800]), axis => FALSE), x2 => 800,
                y => y(0, scale => scale(domain => [0, 600]), axis => FALSE), y2 => 600),
     tools => [box_annotator(regions, &regions, id => 'notes')],
     width => 640, height => 480) AS chart"
    );
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, &text).await.unwrap()];
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    // The rows of the rectangles, as text.
    let boxes = |bytes: Vec<u8>| {
        let chart = avenger_chart::Chart::from_bytes(bytes).unwrap();
        let resolved = chart.resolve();
        let layer = (resolved.tree.layers.iter())
            .find(|layer| layer.identity.name() == "notes.rects")
            .expect("the layer of the rectangles");
        let mut rows = Vec::new();
        let table = layer.table;
        let column = |name: &str| table.column_by_name(name).cloned();
        if let (Some(id), Some(x0), Some(y0), Some(x1), Some(y1)) = (
            column("id"),
            column("x0"),
            column("y0"),
            column("x1"),
            column("y1"),
        ) {
            use datafusion::arrow::util::display::array_value_to_string as text;
            for row in 0..table.num_rows() {
                rows.push(
                    [&id, &x0, &y0, &x1, &y1]
                        .map(|column| text(column, row).unwrap())
                        .join(" "),
                );
            }
        }
        rows
    };
    // An event at the position `at` of the image, on the rectangle of the keys `on`, or on no
    // mark.
    let mut seq = 0;
    let mut event = |ty: &str, at: Option<(f64, f64)>, on: Option<&[String]>, key: Option<&str>| {
        seq += 1;
        let position = at.map(|(x, y)| [Some(x.to_string()), Some(y.to_string())]);
        Event {
            ts: seq * 16_667,
            ty: ty.to_string(),
            px: at.map(|(x, _)| x),
            py: at.map(|(_, y)| y),
            mark_id: on.map(|_| "notes.rects".to_string()),
            instance: on.map(|_| 0),
            key_texts: on.map_or(Vec::new(), |keys| keys.iter().cloned().map(Some).collect()),
            plot_marks: match at {
                Some(_) => vec![
                    None,
                    Some("notes.rects".to_string()),
                    Some("notes.handles".to_string()),
                ],
                None => Vec::new(),
            },
            inverted_texts: position.map_or(Vec::new(), |position| {
                (0..3).flat_map(|_| position.clone()).collect()
            }),
            key: key.map(String::from),
            ..Event::default()
        }
    };
    assert_eq!(boxes(first_chart(&graph).await), Vec::<String>::new());
    // A drag on the image draws a rectangle.
    let frames = [
        frame(&[event(types::MOUSE_DOWN, Some((100.0, 100.0)), None, None)]),
        frame(&[event(types::CURSOR_MOVED, Some((300.0, 250.0)), None, None)]),
        frame(&[event(types::MOUSE_UP, Some((300.0, 250.0)), None, None)]),
    ];
    for frame in frames {
        deliver_input(&graph, frame).await.unwrap();
    }
    let drawn = boxes(first_chart(&graph).await);
    let [row] = drawn.as_slice() else {
        panic!("one rectangle: {drawn:?}");
    };
    let id = row.split(' ').next().unwrap().to_string();
    assert!(id.starts_with("box_"), "{row}");
    assert_eq!(row, &format!("{id} 100.0 100.0 300.0 250.0"));
    // A drag on the rectangle moves it.
    let keys: Vec<String> = [id.as_str(), "100", "100", "300", "250"]
        .map(String::from)
        .to_vec();
    let frames = [
        frame(&[event(
            types::MOUSE_DOWN,
            Some((120.0, 120.0)),
            Some(&keys),
            None,
        )]),
        frame(&[event(types::CURSOR_MOVED, Some((170.0, 140.0)), None, None)]),
        frame(&[event(types::MOUSE_UP, Some((170.0, 140.0)), None, None)]),
    ];
    for frame in frames {
        deliver_input(&graph, frame).await.unwrap();
    }
    assert_eq!(
        boxes(first_chart(&graph).await),
        [format!("{id} 150.0 120.0 350.0 270.0")]
    );
    // A click on the rectangle and the Delete key, with the focus on the annotator, delete it.
    // The key with the focus on another instance reaches no body of the annotator.
    let mut elsewhere = event(types::KEY_PRESS, None, None, Some("Delete"));
    elsewhere.focused = Some("other".to_string());
    let mut delete = event(types::KEY_PRESS, None, None, Some("Delete"));
    delete.focused = Some("notes".to_string());
    let keys: Vec<String> = [id.as_str(), "150", "120", "350", "270"]
        .map(String::from)
        .to_vec();
    let frames = [
        frame(&[
            event(types::MOUSE_DOWN, Some((200.0, 200.0)), Some(&keys), None),
            event(types::MOUSE_UP, Some((200.0, 200.0)), Some(&keys), None),
            event(types::CLICK, Some((200.0, 200.0)), Some(&keys), None),
        ]),
        frame(&[elsewhere]),
    ];
    for frame in frames {
        deliver_input(&graph, frame).await.unwrap();
    }
    assert_eq!(
        boxes(first_chart(&graph).await),
        [format!("{id} 150.0 120.0 350.0 270.0")]
    );
    deliver_input(&graph, frame(&[delete])).await.unwrap();
    assert_eq!(boxes(first_chart(&graph).await), Vec::<String>::new());
    assert_eq!(graph.fallbacks(), Vec::<String>::new());
}

/// One control updates both its own view and a separate chart reading its output.
#[tokio::test]
async fn a_second_quarto_cell_cannot_redeclare_the_control() {
    let doc = avenger_sql_project::qmd::Qmd::parse(
        "```{avenger-sql}
DECLARE n STRING DEFAULT '1' WITH STREAM;
IMPORT MODULE avenger.controls.text_input;
FROM one_row |> SELECT text_input(n, &n, id => 'top') AS chart;
```

```{avenger-sql}
FROM one_row |> SELECT text_input(n, &n, id => 'top') AS chart;
```",
    );
    let (_root, project) = one_partition().await;
    let errors = part_errors(project.run_chart(CHART, &doc.script.text).await);
    assert!(
        errors.iter().any(|d| d.message.contains("already declared")
            && doc.script.cell_at(usize::from(d.range.start())) == Some(1)),
        "{errors:?}"
    );
}

#[tokio::test]
async fn one_control_and_a_linked_chart_follow_the_same_clicks() {
    let text = "IMPORT MODULE fixture.*; DECLARE clicks INT64 WITH STREAM;
CREATE COMPONENT click_counter(n_clicks INT64 NOT AGGREGATE, OUT on_click STREAM (value INT64))
BEGIN
    INSERT INTO on_click
    FROM STREAM_NEW(avenger.events)
    |> WHERE type = 'click' AND mark_id = 'button'
    |> AGGREGATE COUNT(*) AS delta
    |> WHERE delta > 0
    |> SELECT IFNULL(avenger.previous.n_clicks, 0) + delta AS value;
    FROM one_row
    |> SELECT FORMAT('count %d', IFNULL(n_clicks, 0)) AS n
    |> AGGREGATE layer(
        mark_rect(x => value(0), x2 => value(1), y => value(0), y2 => value(1), id => 'button'),
        mark_text(x => value(0.5), y => value(0.5), text => ANY_VALUE(n)),
    ) AS chart;
END;
FROM one_row |> SELECT click_counter(clicks, &clicks, id => 'counter') AS first;
FROM host |> SELECT FORMAT('count %d', IFNULL(clicks,0)) AS label |> AGGREGATE mark_text(text => label) AS second";
    let (_root, project) = one_partition().await;
    let queries = [
        run_part(&project, text, "FROM one_row |> SELECT click_counter")
            .await
            .unwrap(),
        run_part(&project, text, "FROM host").await.unwrap(),
    ];
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    let counts = |batches: &[RecordBatch]| {
        let chart = avenger_chart::Chart::from_bytes(chart_bytes(batches)).unwrap();
        (chart.tables().iter())
            .map(|table| {
                datafusion::arrow::util::pretty::pretty_format_batches(std::slice::from_ref(table))
                    .unwrap()
                    .to_string()
            })
            .find_map(|table| {
                let at = table.find("count ")?;
                Some(table[at..].split(" |").next()?.trim().to_string())
            })
    };
    let run = || async {
        let (clauses, values) = (Default::default(), Default::default());
        let charts = graph.run(&clauses, &values, None).await.unwrap();
        charts
            .iter()
            .map(|batches| counts(batches))
            .collect::<Vec<_>>()
    };
    let count = |n: &str| Some(format!("count {n}"));
    assert_eq!(run().await, [count("0"), count("0")]);
    for frame in clicks_on("counter.button", 2) {
        graph
            .update(
                vec![frame],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
    }
    assert_eq!(run().await, [count("2"), count("2")]);
    assert_eq!(graph.fallbacks(), Vec::<String>::new());
}

/// The row of the latest click on the bars of `host`, whose key the scripts select.
const CLICKED: &str =
    "FROM STREAM_NEW(avenger.events) |> WHERE type = 'click' AND mark_id = 'bars' \
                       |> ORDER BY seq DESC |> LIMIT 1";

/// Two graphs of the same prepared query own separate sequences.
#[tokio::test]
async fn a_document_does_not_inherit_another_documents_events() {
    let (_root, project) = one_partition().await;
    let sql="DECLARE n INT64 DEFAULT 0; SET n=avenger.previous.n+(FROM STREAM_NEW(avenger.events) |> AGGREGATE COUNT(*)); FROM one_row |> SELECT n";
    let queries = [project.run_chart(CHART, sql).await.unwrap()];
    let first = ChartQuery::chart_graph_of(&queries).unwrap();
    let second = ChartQuery::chart_graph_of(&queries).unwrap();
    first
        .update(
            clicks(&[]),
            None,
            false,
            &Default::default(),
            &Default::default(),
        )
        .await
        .unwrap();
    assert_eq!(first_rows(&first).await, table("n", &["1"]));
    assert_eq!(first_rows(&second).await, table("n", &["0"]));
    assert!(project
        .session()
        .table_provider("avenger.events")
        .await
        .is_err());
}
/// The file of the graph of a document whose cells read the events, through a value, through a
/// temporary table, and in a chart, follows the frames as the live graph of the document does:
/// after each frame, the graph of the file builds the charts of the live graph, and no plan of
/// it reads every event again. The file holds no event, so the events before the bake are not
/// in it.
#[tokio::test]
async fn the_file_of_a_graph_follows_the_frames_of_the_events() {
    use avenger_query_graph::chart_graph::ChartGraph;
    let cells = [
        format!(
            "IMPORT MODULE fixture.*; DECLARE picked STRING;\n\
             SET picked = IFNULL(({CLICKED} |> SELECT keys.bars.k), avenger.previous.picked);\n\
             FROM host |> WHERE picked IS NULL OR k = picked \
             |> AGGREGATE mark_bar(x => k, y => SUM(v), id => 'bars', keys => ['k']) AS chart"
        ),
        format!(
            "IMPORT MODULE fixture.*; CREATE TABLE chosen (k STRING) AS ({CLICKED} |> SELECT keys.bars.k AS k,seq |> UNION ALL (FROM avenger.previous.chosen |> SELECT k,0) |> ORDER BY seq DESC |> LIMIT 1 |> SELECT k);\n\
             FROM host |> WHERE k NOT IN (FROM chosen |> SELECT k) \
             |> AGGREGATE mark_bar(x => k, y => SUM(v), id => 'bars', keys => ['k']) AS chart"
        ),
        "CREATE TABLE hits (target STRING) AS (FROM avenger.previous.hits
         |> UNION ALL (FROM STREAM_NEW(avenger.events) |> WHERE type='click' |> SELECT IFNULL(mark_id,'none')));
         FROM hits |> AGGREGATE COUNT(*) AS clicks GROUP BY target
         |> AGGREGATE mark_bar(x => target, y => clicks) AS chart".to_string(),
        "CREATE STREAM completed_clicks AS (
             FROM avenger.events
             |> WHERE type IN ('mouse_down', 'mouse_up')
             |> SELECT type, px
             |> MATCH_RECOGNIZE(
                 MEASURES
                     SUM(px) AS total,
                     AVG(px) AS mean,
                     COUNTIF(CLASSIFIER() = 'release') AS ends,
                     LAST(CLASSIFIER()) AS last_c,
                     MATCH_NUMBER() AS m
                 PATTERN (press release)
                 DEFINE press AS type = 'mouse_down', release AS type = 'mouse_up'
             )
             |> SELECT CONCAT('c:', last_c, ':', CAST(m AS STRING)) AS label, total + mean + CAST(ends AS FLOAT64) AS v
         );
         CREATE STREAM live_clicks AS (
             FROM avenger.events
             |> WHERE type IN ('mouse_down', 'mouse_up')
             |> SELECT type, px
             |> MATCH_RECOGNIZE(
                 MEASURES
                     CLASSIFIER() AS c,
                     FIRST(CLASSIFIER()) AS fc,
                     SUM(px) AS total,
                     AVG(px) AS mean,
                     COUNTIF(CLASSIFIER() = 'press') AS starts
                 ALL ROWS PER MATCH
                 PATTERN (press release?)
                 DEFINE press AS type = 'mouse_down', release AS type = 'mouse_up'
             )
             |> SELECT CONCAT('l:', fc, '->', c) AS label, total + mean + CAST(starts AS FLOAT64) AS v
         );
         CREATE STREAM part_completed_clicks AS (
             FROM avenger.events
             |> WHERE type IN ('mouse_down', 'mouse_up')
             |> EXTEND MOD(CAST(px AS INT64), 20) AS bucket
             |> SELECT type, px, bucket
             |> MATCH_RECOGNIZE(
                 PARTITION BY bucket
                 MEASURES
                     SUM(px) AS total,
                     MATCH_NUMBER() AS m,
                     COUNT(*) AS n
                 PATTERN (press release)
                 DEFINE press AS type = 'mouse_down', release AS type = 'mouse_up'
             )
             |> SELECT CONCAT('pc:', CAST(bucket AS STRING), ':', CAST(m AS STRING)) AS label, total + CAST(n AS FLOAT64) AS v
         );
         CREATE STREAM part_expr_completed_clicks AS (
             FROM avenger.events
             |> WHERE type IN ('mouse_down', 'mouse_up')
             |> SELECT type, px
             |> MATCH_RECOGNIZE(
                 PARTITION BY MOD(CAST(px AS INT64), 20)
                 MEASURES
                     MATCH_NUMBER() AS m,
                     SUM(px) AS total
                 PATTERN (press release)
                 DEFINE press AS type = 'mouse_down', release AS type = 'mouse_up'
             )
             |> SELECT CONCAT('pe:', CAST(m AS STRING)) AS label, total AS v
         );
         CREATE STREAM part_live_clicks AS (
             FROM avenger.events
             |> WHERE type IN ('mouse_down', 'mouse_up')
             |> SELECT type, px
             |> MATCH_RECOGNIZE(
                 PARTITION BY MOD(CAST(px AS INT64), 20)
                 MEASURES
                     CLASSIFIER() AS c,
                     MATCH_NUMBER() AS m,
                     SUM(px) AS total
                 ALL ROWS PER MATCH
                 PATTERN (press release?)
                 DEFINE press AS type = 'mouse_down', release AS type = 'mouse_up'
             )
             |> SELECT CONCAT('pl:', CAST(MOD(CAST(px AS INT64), 20) AS STRING), ':', CAST(m AS STRING), ':', c) AS label, total AS v
         );
         CREATE STREAM click_measures AS (FROM STREAM_MERGE(completed_clicks, live_clicks, part_completed_clicks, part_expr_completed_clicks, part_live_clicks));
         CREATE TABLE click_totals (label STRING, v FLOAT64) AS (
             FROM avenger.previous.click_totals
             |> UNION ALL (FROM STREAM_NEW(click_measures) |> SELECT label, v)
         );
         FROM click_totals |> AGGREGATE SUM(v) AS total GROUP BY label
         |> AGGREGATE mark_bar(x => label, y => total) AS chart".to_string(),
    ];
    async fn charts(graph: &ChartGraph) -> Vec<Vec<u8>> {
        let (clauses, values) = (Default::default(), Default::default());
        let ran = graph.run(&clauses, &values, None).await.unwrap();
        ran.iter().map(|batches| chart_bytes(batches)).collect()
    }
    let (_root, project) = one_partition().await;
    let mut queries = Vec::new();
    for text in &cells {
        queries.push(project.run_chart(CHART, text).await.unwrap());
    }
    // Events before the bake, which the file does not hold.
    let before = ChartQuery::chart_graph_of(&queries).unwrap();
    let first = charts(&before).await;
    for frame in clicks(&["c"]) {
        before
            .update(
                vec![frame],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
    }
    assert_ne!(charts(&before).await, first);
    let encoded = encode(&queries).await;
    assert!(encoded.warnings.is_empty(), "{:?}", encoded.warnings);
    assert_eq!(encoded.plans, 4);
    let session = avenger_sql::bake::baked_session().unwrap();
    let file = ChartGraph::decode(&encoded.bytes, &session.state()).unwrap();
    assert!(file.reads_events());
    assert_eq!(charts(&file).await, first);

    // The live graph of the document in a project without an event.
    let (_root, project) = one_partition().await;
    let mut queries = Vec::new();
    for text in &cells {
        queries.push(project.run_chart(CHART, text).await.unwrap());
    }
    let live = ChartQuery::chart_graph_of(&queries).unwrap();
    let mut distinct = vec![first];
    for frame in clicks(&["a", "b", "b", "c", "a"]) {
        let changed = live
            .update(
                vec![frame.clone()],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        assert_eq!(
            file.update(
                vec![frame],
                None,
                false,
                &Default::default(),
                &Default::default()
            )
            .await
            .unwrap(),
            changed
        );
        let want = charts(&live).await;
        assert_eq!(charts(&file).await, want);
        if distinct.last() != Some(&want) {
            distinct.push(want);
        }
    }
    assert!(distinct.len() >= 5, "{} charts", distinct.len());
    assert_eq!(file.fallbacks(), Vec::<String>::new());
    // The graph's file, which the tests of avenger-query-web run, written beside its baseline.
    // Accept it by copying the output over the baseline.
    let output = Path::new(env!("CARGO_MANIFEST_DIR")).join("../avenger-query-graph/tests/output");
    std::fs::create_dir_all(&output).unwrap();
    std::fs::write(output.join("events.graph"), &encoded.bytes).unwrap();
}

/// A chart that reads no event computes nothing for a frame: the push changes no table, and a
/// run after it reads the results that the store keeps.
#[tokio::test]
async fn a_chart_that_reads_no_event_runs_nothing_for_a_frame() {
    let (_root, project, scans) = project().await;
    let text =
        "IMPORT MODULE fixture.*; FROM host |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart";
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    assert!(!graph.reads_events());
    let chart = first_chart(&graph).await;
    let scanned = scans.load(Ordering::SeqCst);
    for frame in clicks(&["a", "b"]) {
        assert!(!graph
            .update(
                vec![frame],
                None,
                false,
                &Default::default(),
                &Default::default()
            )
            .await
            .unwrap());
    }
    assert_eq!(first_chart(&graph).await, chart);
    assert_eq!(scans.load(Ordering::SeqCst), scanned);
    assert_eq!(graph.fallbacks(), Vec::<String>::new());
}

/// The file of a graph holds a chart over a chain of 60 temporary tables that read the events,
/// whose plan nests past the 100 levels that prost decodes by default, and the graph of the file
/// builds the chart of the live graph.
#[tokio::test]
async fn the_file_of_a_graph_holds_a_chart_over_a_long_chain_of_tables() {
    use avenger_query_graph::chart_graph::ChartGraph;
    let mut text = String::from(
        "CREATE TABLE t0 (target STRING,n INT64) AS (FROM STREAM_NEW(avenger.events) |> WHERE type='click' |> SELECT IFNULL(mark_id,'none'),0);
",
    );
    for index in 1..=60 {
        let before = index - 1;
        text.push_str(&format!(
            "CREATE TABLE t{index} AS (FROM t{before} |> SELECT target, n + 1 AS n);\n"
        ));
    }
    text.push_str(
        "FROM t60 |> AGGREGATE COUNT(*) AS clicks GROUP BY target \
         |> AGGREGATE mark_bar(x => target, y => clicks) AS chart",
    );
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, &text).await.unwrap()];
    let encoded = encode(&queries).await;
    assert!(encoded.warnings.is_empty(), "{:?}", encoded.warnings);
    assert_eq!(encoded.plans, 1);
    let session = avenger_sql::bake::baked_session().unwrap();
    let decoded = ChartGraph::decode(&encoded.bytes, &session.state()).unwrap();
    let live = ChartQuery::chart_graph_of(&queries).unwrap();
    for graph in [&live, &decoded] {
        for frame in clicks(&["a", "b"]) {
            graph
                .update(
                    vec![frame],
                    None,
                    false,
                    &Default::default(),
                    &Default::default(),
                )
                .await
                .unwrap();
        }
    }
    assert_eq!(first_chart(&decoded).await, first_chart(&live).await);
}

/// A chart that reads the clock has the time of each run of its live graph, and not the time
/// of the analysis of its script, and its plan is prepared once.
#[tokio::test]
async fn a_chart_that_reads_the_clock_has_the_time_of_each_run() {
    let text =
        "IMPORT MODULE fixture.*; FROM host |> EXTEND UNIX_MICROS(CURRENT_TIMESTAMP()) AS micros \
                |> AGGREGATE mark_bar(x => k, y => MAX(micros)) AS chart";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    let first = first_chart(&graph).await;
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    let second = first_chart(&graph).await;
    assert!(first != second, "the charts of two runs have one time");
    assert_eq!(graph.fallbacks(), Vec::<String>::new());
}

/// The chart of the script `text` with the values `values` of its variables, as a run that
/// happens once builds it.
async fn chart_with(project: &LoadedProject, text: &str, values: &[(&str, i64)]) -> Vec<u8> {
    let overrides: Overrides = (values.iter())
        .map(|(name, value)| (name.to_string(), ScalarValue::from(*value)))
        .collect();
    let query = project.run_chart_with(CHART, text, &overrides).await;
    chart_bytes(&query.unwrap().collect().await.unwrap())
}

/// The value that `graph` holds of the variable `name` of a `SET` with a schedule.
fn scheduled(graph: &avenger_query_graph::chart_graph::ChartGraph, name: &str) -> ScalarValue {
    graph.scheduled_values()[name].clone()
}

/// The tick of `graph` at the time of `at` milliseconds, with no clause and no value of a
/// widget.
async fn tick(graph: &avenger_query_graph::chart_graph::ChartGraph, at: u64) -> bool {
    let (clauses, values) = (Default::default(), Default::default());
    let at = Duration::from_millis(at);
    graph.tick(at, &clauses, &values).await.unwrap()
}

/// A counter, whose `SET` with a schedule reads its own previous value.
const COUNTER: &str = "IMPORT MODULE fixture.*; DECLARE n INT64 DEFAULT 0;\n\
                       SET n = avenger.previous.n + 1 OPTIONS (every = 1000);\n\
                       FROM host |> WHERE v <= n |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart";

/// Two instances of a component whose body steps a variable of its own on a schedule, from
/// its value at the tick before, by a parameter of the call: each instance keeps its own value,
/// which its target follows, in the live graph, the graph baked, and the graph of the file.
#[tokio::test]
async fn the_instances_of_a_component_step_their_own_variables_on_a_schedule() {
    let text = "IMPORT MODULE fixture.*; DECLARE a INT64 WITH STREAM;
DECLARE b INT64 WITH STREAM;
CREATE COMPONENT ticker(OUT on_tick STREAM (value INT64), step INT64 NOT AGGREGATE) BEGIN
    DECLARE k INT64 DEFAULT 0;
    SET k = IFNULL(avenger.previous.k, 0) + step OPTIONS (every = 1000);
    INSERT INTO on_tick
    FROM STREAM_NEW(STREAM_CHANGES(k))
    |> SELECT value;
    FROM one_row
    |> AGGREGATE mark_text(x => value(0.5), y => value(0.5), text => CAST(k AS STRING)) AS chart;
END;
FROM host
|> WHERE v <= IFNULL(a, 0) + IFNULL(b, 0)
|> AGGREGATE vconcat(ticker(&a, 1, id => 'one'), ticker(&b, 10, id => 'two'), mark_bar(x => k, y => SUM(v))) AS chart";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        first_chart(graph).await;
        assert!(!tick(graph, 50).await, "{kind}");
        for n in 1..=2_i64 {
            assert!(tick(graph, 50 + 1000 * n as u64).await, "{kind}");
            assert_eq!(scheduled(graph, "one.k"), ScalarValue::from(n), "{kind}");
            assert_eq!(
                scheduled(graph, "two.k"),
                ScalarValue::from(10 * n),
                "{kind}"
            );
        }
        assert_eq!(graph.fallbacks(), Vec::<String>::new(), "{kind}");
    }
}

/// Two instances of a component whose timers emit changes: the body of each counts
/// the changes of its own timer alone, by the body's name of its variable, and the script reads
/// no event row for a variable of an instance's own.
#[tokio::test]
async fn the_instances_of_a_component_each_read_the_rows_of_their_own_timer() {
    let text = "DECLARE a INT64 DEFAULT 0 WITH STREAM;
DECLARE b INT64 DEFAULT 0 WITH STREAM;
DECLARE seen INT64 DEFAULT 0;
CREATE COMPONENT timer(ticks INT64 NOT AGGREGATE, OUT on_tick STREAM (value INT64)) BEGIN
    DECLARE t INT64 DEFAULT 0;
    SET t = avenger.previous.t + 1 OPTIONS (every = 1000);
    INSERT INTO on_tick
    FROM STREAM_NEW(STREAM_CHANGES(t))
    |> AGGREGATE COUNT(*) AS delta
    |> WHERE delta > 0
    |> SELECT avenger.previous.ticks + delta AS value;
    FROM one_row
    |> AGGREGATE mark_text(x => value(0.5), y => value(0.5), text => CAST(t AS STRING)) AS chart;
END;
SET seen = IFNULL(avenger.previous.seen, 0) + (FROM STREAM_NEW(avenger.events) |> WHERE type = 'set' |> AGGREGATE COUNT(*));
FROM one_row
|> SELECT FORMAT('counts %d %d %d', IFNULL(a, -1), IFNULL(b, -1), IFNULL(seen, -1)) AS counts
|> AGGREGATE vconcat(
    timer(a, &a, id => 'one'),
    timer(b, &b, id => 'two'),
    mark_text(x => value(0.5), y => value(0.5), text => ANY_VALUE(counts)),
) AS chart";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    let counts = |bytes: Vec<u8>| {
        let chart = avenger_chart::Chart::from_bytes(bytes).unwrap();
        (chart.tables().iter())
            .map(|table| {
                datafusion::arrow::util::pretty::pretty_format_batches(std::slice::from_ref(table))
                    .unwrap()
                    .to_string()
            })
            .find_map(|table| {
                let at = table.find("counts ")?;
                Some(table[at..].split(" |").next()?.trim().to_string())
            })
    };
    assert_eq!(
        counts(first_chart(&graph).await).as_deref(),
        Some("counts 0 0 0")
    );
    assert!(!tick(&graph, 50).await);
    for n in 1..=2_u64 {
        assert!(tick(&graph, 50 + 1000 * n).await);
        assert_eq!(scheduled(&graph, "one.t"), ScalarValue::from(n as i64));
        let want = format!("counts {n} {n} 0");
        assert_eq!(counts(first_chart(&graph).await), Some(want));
    }
    assert_eq!(graph.fallbacks(), Vec::<String>::new());
}

/// A `SET` with a period first runs when its first period ends, and then at each tick where
/// its period ends and at no run between: the counter adds one, and the chart that reads it is
/// the chart of a run of the script with that value. The first tick of its graph does not run
/// it, and neither does a run that happens once. The live graph, the graph baked, and the
/// graph of the file do the same, each from the value of the `DECLARE`. A graph that takes
/// kept values starts from them, and goes on with a kept period.
#[tokio::test]
async fn a_counter_adds_one_at_each_tick_and_at_no_run_between() {
    use avenger_query_graph::chart_graph::NextTick;
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, COUNTER).await.unwrap()];
    // A run that happens once is the first tick, where the statement waits.
    let once = chart_bytes(&queries[0].collect().await.unwrap());
    assert_eq!(once, chart_with(&project, COUNTER, &[("n", 0)]).await);
    let mut charts = Vec::new();
    for n in 0..=3 {
        charts.push(chart_with(&project, COUNTER, &[("n", n)]).await);
    }
    assert!(charts[0] != charts[1] && charts[1] != charts[2] && charts[2] != charts[3]);
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        // The period has no start before the first tick, so the graph wants a tick at once.
        let at = |millis| Some(NextTick::At(Duration::from_millis(millis)));
        assert_eq!(graph.next_tick(), at(0), "{kind}");
        // The start, and a run after it: the statement waits.
        for _ in 0..2 {
            assert!(first_chart(graph).await == charts[0], "{kind}");
            assert_eq!(scheduled(graph, "n"), ScalarValue::from(0_i64), "{kind}");
        }
        // The period starts at the first tick, and a tick before its end runs nothing.
        for early in [50, 1049] {
            assert!(!tick(graph, early).await, "{kind}");
            assert_eq!(scheduled(graph, "n"), ScalarValue::from(0_i64), "{kind}");
            assert_eq!(graph.next_tick(), at(1050), "{kind}");
        }
        for n in 1..=3_i64 {
            assert!(tick(graph, 50 + 1000 * n as u64).await, "{kind}");
            for _ in 0..2 {
                assert!(first_chart(graph).await == charts[n as usize], "{kind}");
                assert_eq!(scheduled(graph, "n"), ScalarValue::from(n), "{kind}");
            }
        }
        assert_eq!(graph.fallbacks(), Vec::<String>::new(), "{kind}");
    }
    // The first tick of a graph that has not run is its start, where the period starts.
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    assert!(!tick(&graph, 7).await);
    assert_eq!(scheduled(&graph, "n"), ScalarValue::from(0_i64));
    assert!(!tick(&graph, 1006).await);
    assert!(tick(&graph, 1007).await);
    assert_eq!(scheduled(&graph, "n"), ScalarValue::from(1_i64));
    // The values of the graph before a reload, each with the start of its period in
    // milliseconds: the graph starts from them.
    let kept = |values: &[(&str, ScalarValue)], start: Option<u64>| {
        avenger_query_graph::chart_graph::Scheduled {
            values: (values.iter())
                .map(|(name, value)| {
                    let kept = avenger_query_graph::chart_graph::KeptStatement {
                        held: value.clone(),
                        previous: None,
                        enabled: true,
                        start: start.map(Duration::from_millis),
                        period: None,
                        input: None,
                    };
                    (name.to_string(), kept)
                })
                .collect(),
            ..Default::default()
        }
    };
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    let values = [
        ("n", ScalarValue::from(1_i64)),
        ("other", ScalarValue::from(5_i64)),
    ];
    graph.set_scheduled(&kept(&values, None)).await;
    assert!(first_chart(&graph).await == charts[1]);
    // A kept period goes on: a first tick at its end is the start of the graph, and runs the
    // statement.
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    graph.set_scheduled(&kept(&values[..1], Some(40))).await;
    assert!(tick(&graph, 1040).await);
    assert_eq!(scheduled(&graph, "n"), ScalarValue::from(2_i64));
    assert!(!tick(&graph, 2039).await);
    assert!(tick(&graph, 2040).await);
    assert_eq!(scheduled(&graph, "n"), ScalarValue::from(3_i64));
    // A value of another type is left out.
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    graph
        .set_scheduled(&kept(&[("n", ScalarValue::from("two"))], None))
        .await;
    assert!(first_chart(&graph).await == charts[0]);

    // The graph's file, which the tests of avenger-query-web run, written beside its baseline.
    // Accept it by copying the output over the baseline.
    let encoded = encode(&queries).await;
    assert_eq!(encoded.plans, 1);
    let output = Path::new(env!("CARGO_MANIFEST_DIR")).join("../avenger-query-graph/tests/output");
    std::fs::create_dir_all(&output).unwrap();
    std::fs::write(output.join("counter.graph"), &encoded.bytes).unwrap();
    // The chart after two runs of the statement.
    std::fs::write(output.join("counter-2.chart"), &charts[2]).unwrap();
}

/// A period keeps its times: a statement is due when the time of a tick reaches the start of
/// its period plus the period, and its next period starts where the run was due, so ticks that
/// come late do not delay the runs after them. A tick later than a whole period runs the
/// statement once, and the periods that passed are left out. Two statements of one period
/// that start at one tick run in the same ticks.
#[tokio::test]
async fn a_period_keeps_its_times_through_late_ticks() {
    use avenger_query_graph::chart_graph::NextTick;
    let text = "DECLARE n INT64 DEFAULT 0;\n\
                DECLARE m INT64 DEFAULT 0;\n\
                SET n = avenger.previous.n + 1 OPTIONS (every = 1000);\n\
                SET m = avenger.previous.m + 1 OPTIONS (every = 1000);\n\
                FROM one_row |> SELECT n, m";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let at = |millis| Some(NextTick::At(Duration::from_millis(millis)));
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        // The start, by a run, and the first tick, which starts the periods and runs nothing.
        assert_eq!(first_rows(graph).await, table("n,m", &["0,0"]), "{kind}");
        assert!(!tick(graph, 0).await, "{kind}");
        // Ticks that come 20 milliseconds late.
        for (period, rows) in (1..).zip(["1,1", "2,2", "3,3"]) {
            assert_eq!(graph.next_tick(), at(1000 * period), "{kind}");
            assert!(!tick(graph, 1000 * period - 1).await, "{kind}");
            assert!(tick(graph, 1000 * period + 20).await, "{kind}");
            assert_eq!(first_rows(graph).await, table("n,m", &[rows]), "{kind}");
        }
        // A tick two periods and a half late runs each statement once.
        assert!(tick(graph, 6500).await, "{kind}");
        assert_eq!(first_rows(graph).await, table("n,m", &["4,4"]), "{kind}");
        assert_eq!(graph.next_tick(), at(7000), "{kind}");
        assert!(!tick(graph, 6999).await, "{kind}");
        assert!(tick(graph, 7000).await, "{kind}");
        assert_eq!(first_rows(graph).await, table("n,m", &["5,5"]), "{kind}");
        assert_eq!(graph.fallbacks(), Vec::<String>::new(), "{kind}");
    }
}

/// A tick where no statement is due is no tick of the graph: the value of the tick before
/// stays as it is between two runs of a statement.
#[tokio::test]
async fn a_tick_where_no_statement_is_due_keeps_the_tick_before() {
    let text = "DECLARE n INT64 DEFAULT 0;\n\
                SET n = avenger.previous.n + 1 OPTIONS (every = 1000);\n\
                FROM one_row |> SELECT n, avenger.previous.n AS was";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        assert_eq!(first_rows(graph).await, table("n,was", &["0,0"]), "{kind}");
        for (period, rows) in (0..).zip(["0,0", "1,0", "2,1"]) {
            // The tick where the period ends, which is the first tick for the period 0, and
            // a tick in the middle of the period after it.
            assert_eq!(tick(graph, 1000 * period).await, period > 0, "{kind}");
            assert_eq!(first_rows(graph).await, table("n,was", &[rows]), "{kind}");
            assert!(!tick(graph, 1000 * period + 500).await, "{kind}");
            assert_eq!(first_rows(graph).await, table("n,was", &[rows]), "{kind}");
        }
        assert_eq!(graph.fallbacks(), Vec::<String>::new(), "{kind}");
    }
}

/// A tick whose statements change nothing can still change the rows of a chart: the value of
/// the tick before follows the value of now one tick later, and a chart that reads it runs
/// again then.
#[tokio::test]
async fn a_tick_that_only_moves_the_tick_before_runs_the_charts_that_read_it() {
    let text = "DECLARE n INT64 DEFAULT 0;\n\
                SET n = IF(avenger.previous.n < 2, avenger.previous.n + 1, avenger.previous.n) OPTIONS (every = 'frame');\n\
                FROM one_row |> SELECT n, avenger.previous.n AS was";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        assert_eq!(first_rows(graph).await, table("n,was", &["1,0"]), "{kind}");
        // The value settles, then the value of the tick before reaches it, then nothing moves.
        for (frame, (changed, rows)) in (0..).zip([(true, "2,1"), (true, "2,2"), (false, "2,2")]) {
            assert_eq!(tick(graph, 16 * frame).await, changed, "{kind}");
            assert_eq!(first_rows(graph).await, table("n,was", &[rows]), "{kind}");
        }
        assert_eq!(graph.fallbacks(), Vec::<String>::new(), "{kind}");
    }
}

/// A `SET` with a schedule that reads the events reads them at its ticks: a frame of events
/// runs it at no other time, and a tick gives it what the events so far give. The graph of the
/// file does the same.
#[tokio::test]
async fn a_scheduled_set_reads_the_events_of_its_tick() {
    let text = "IMPORT MODULE fixture.*; DECLARE seen INT64 DEFAULT 0;\n\
                SET seen = IFNULL(avenger.previous.seen, 0) + (FROM STREAM_NEW(avenger.events) |> WHERE type = 'click' |> AGGREGATE COUNT(*)) \
                OPTIONS (every = 500);\n\
                FROM host |> WHERE v <= seen |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let mut charts = Vec::new();
    for seen in [0, 2, 3] {
        charts.push(chart_with(&project, text, &[("seen", seen)]).await);
    }
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        assert!(graph.reads_events(), "{kind}");
        assert!(first_chart(graph).await == charts[0], "{kind}");
        assert!(!tick(graph, 0).await, "{kind}");
        // Two clicks: the statement does not run for their frames.
        let frames = clicks(&["a"]);
        for frame in &frames[..2] {
            graph
                .update(
                    vec![frame.clone()],
                    None,
                    false,
                    &Default::default(),
                    &Default::default(),
                )
                .await
                .unwrap();
            assert!(first_chart(graph).await == charts[0], "{kind}");
        }
        graph
            .update(
                vec![frames[2].clone()],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        assert_eq!(scheduled(graph, "seen"), ScalarValue::from(0_i64), "{kind}");
        assert!(tick(graph, 500).await, "{kind}");
        assert_eq!(scheduled(graph, "seen"), ScalarValue::from(2_i64), "{kind}");
        assert!(first_chart(graph).await == charts[1], "{kind}");
        // A tick without a new click changes nothing.
        assert!(!tick(graph, 1000).await, "{kind}");
        graph
            .update(
                vec![clicks(&[]).remove(0)],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        assert!(tick(graph, 1500).await, "{kind}");
        assert!(first_chart(graph).await == charts[2], "{kind}");
        assert_eq!(graph.fallbacks(), Vec::<String>::new(), "{kind}");
    }
}

/// A variable without a schedule that reads the variable of a `SET` with a schedule and the
/// events follows both: it is computed again after a tick and after a frame.
#[tokio::test]
async fn a_variable_that_reads_a_schedule_and_the_events_follows_both() {
    let text = "IMPORT MODULE fixture.*; DECLARE beat INT64 DEFAULT 0;\n\
                DECLARE level INT64;\n\
                SET beat = avenger.previous.beat + 1 OPTIONS (every = 100, immediate = TRUE);\n\
                DECLARE seen INT64 DEFAULT 0; SET seen=avenger.previous.seen+(FROM STREAM_NEW(avenger.events) |> WHERE type='click' |> AGGREGATE COUNT(*)); SET level=MOD(beat,3)+seen;
                FROM host |> WHERE v <= level |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let mut charts = Vec::new();
    for level in 0..=4 {
        charts.push(chart_with(&project, text, &[("level", level)]).await);
    }
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        // The start: the beat is 1.
        assert!(first_chart(graph).await == charts[1], "{kind}");
        assert!(!tick(graph, 0).await, "{kind}");
        assert!(tick(graph, 100).await, "{kind}");
        assert!(first_chart(graph).await == charts[2], "{kind}");
        // Two clicks, without a tick.
        for (frame, level) in clicks(&["a"]).into_iter().zip([2, 3, 4]) {
            graph
                .update(
                    vec![frame],
                    None,
                    false,
                    &Default::default(),
                    &Default::default(),
                )
                .await
                .unwrap();
            assert!(first_chart(graph).await == charts[level], "{kind}");
        }
        // The beat is 3, whose rest is 0.
        assert!(tick(graph, 200).await, "{kind}");
        assert!(first_chart(graph).await == charts[2], "{kind}");
        assert_eq!(graph.fallbacks(), Vec::<String>::new(), "{kind}");
    }
}

/// A frame between a tick and the run after it is in the run: the run computes again the
/// variable without a schedule that reads the events, which the tick computed before the frame.
#[tokio::test]
async fn a_frame_between_a_tick_and_its_run_is_in_the_run() {
    use datafusion::arrow::array::AsArray;
    let text = "IMPORT MODULE fixture.*; DECLARE beat INT64 DEFAULT 0;\n\
                DECLARE level INT64;\n\
                SET beat = avenger.previous.beat + 1 OPTIONS (every = 'frame');\n\
                DECLARE seen INT64 DEFAULT 0; SET seen=avenger.previous.seen+(FROM STREAM_NEW(avenger.events) |> WHERE type='click' |> AGGREGATE COUNT(*)); SET level=beat+seen;
                FROM host |> WHERE v <= level |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let mut charts = Vec::new();
    for level in 0..=4 {
        charts.push(chart_with(&project, text, &[("level", level)]).await);
    }
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        // The start: the beat is 1.
        assert!(first_chart(graph).await == charts[1], "{kind}");
        // The beat is 2, and a click comes before the run.
        assert!(tick(graph, 16).await, "{kind}");
        let click = clicks(&["a"]).into_iter().find(|frame| {
            let types = frame.column_by_name("type").unwrap().as_string::<i32>();
            types.iter().any(|ty| ty == Some("click"))
        });
        graph
            .update(
                vec![click.unwrap()],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        assert!(first_chart(graph).await == charts[3], "{kind}");
        assert_eq!(graph.fallbacks(), Vec::<String>::new(), "{kind}");
    }
}

/// The variables of one `SET` with a schedule step as one: each value of a tick reads the values
/// before the tick.
#[tokio::test]
async fn the_variables_of_one_scheduled_set_step_as_one() {
    use avenger_query_graph::chart_graph::NextTick;
    let text = "IMPORT MODULE fixture.*; DECLARE a INT64 DEFAULT 1;\n\
                DECLARE b INT64 DEFAULT 2;\n\
                SET (a, b) = (avenger.previous.b, avenger.previous.a + avenger.previous.b) OPTIONS (every = 'frame');\n\
                FROM host |> WHERE v <= a |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        assert_eq!(graph.next_tick(), Some(NextTick::Frame), "{kind}");
        let mut steps = Vec::new();
        first_chart(graph).await;
        for frame in 0..3 {
            let (a, b) = (scheduled(graph, "a"), scheduled(graph, "b"));
            steps.push((a, b));
            assert!(tick(graph, 16 * frame).await, "{kind}");
        }
        let expected = [(2_i64, 3_i64), (3, 5), (5, 8)]
            .map(|(a, b)| (ScalarValue::from(a), ScalarValue::from(b)));
        assert_eq!(steps, expected, "{kind}");
        let chart = chart_with(&project, text, &[("a", 8), ("b", 13)]).await;
        assert!(first_chart(graph).await == chart, "{kind}");
        assert_eq!(graph.fallbacks(), Vec::<String>::new(), "{kind}");
    }
}

#[tokio::test]
async fn one_scheduled_set_has_one_timestamp_across_its_outputs() {
    // Use the live clock. Replay already freezes time for an entire frame.
    let text = "DECLARE a INT64; DECLARE b INT64;
                SET (a, b) = (FROM one_row
                    |> EXTEND UNIX_MICROS(CURRENT_TIMESTAMP()) AS t
                    |> SELECT AS STRUCT t, t) OPTIONS (every = 'frame');
                FROM one_row |> SELECT text_box(CAST(a AS STRING)) AS chart";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        first_chart(graph).await;
        let before = scheduled(graph, "a");
        assert_eq!(before, scheduled(graph, "b"), "{kind}");
        tokio::time::sleep(Duration::from_millis(5)).await;
        tick(graph, 16).await;
        let after = scheduled(graph, "a");
        assert_eq!(after, scheduled(graph, "b"), "{kind}");
        assert_ne!(before, after, "{kind}");
    }
}

/// A `SET` with a schedule whose value is a query over a table follows a change of the table at
/// its tick, and not at a run before it.
#[tokio::test]
async fn a_scheduled_query_follows_its_table_at_its_tick() {
    let text = "IMPORT MODULE fixture.*; DECLARE top INT64 DEFAULT 0;\n\
                CREATE EXTERNAL TABLE sales \
                OPTIONS (format = 'CSV', uris = ['sales.csv']);\n\
                SET top = (FROM sales |> AGGREGATE MAX(amount)) \
                OPTIONS (every = 1000, immediate = TRUE);\n\
                FROM host |> WHERE v * 10 <= top \
                |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart";
    let (root, project, _) = project().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    first_chart(&graph).await;
    assert!(!tick(&graph, 0).await);
    assert_eq!(scheduled(&graph, "top"), ScalarValue::from(20_i64));
    write(
        root.path(),
        "data/sales.csv",
        "k,amount\na,10\nb,20\nc,30\n",
    );
    let before = first_chart(&graph).await;
    assert_eq!(scheduled(&graph, "top"), ScalarValue::from(20_i64));
    assert!(tick(&graph, 1000).await);
    assert_eq!(scheduled(&graph, "top"), ScalarValue::from(30_i64));
    assert!(first_chart(&graph).await != before);
    assert_eq!(graph.fallbacks(), Vec::<String>::new());
}

/// A variable that a script computes from the variable of a `SET` with a schedule, and that
/// comes out the same after a tick, runs no chart that reads it.
#[tokio::test]
async fn a_tick_that_changes_no_derived_value_runs_no_chart() {
    let text = "IMPORT MODULE fixture.*; DECLARE n INT64 DEFAULT 0;\n\
                DECLARE big BOOL;\n\
                SET n = avenger.previous.n + 1 OPTIONS (every = 1000, immediate = TRUE);\n\
                SET big = n > 2;\n\
                FROM host |> WHERE big OR v < 3 \
                |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart";
    let (_root, project, scans) = project().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    let small = first_chart(&graph).await;
    assert!(!tick(&graph, 0).await);
    let scanned = scans.load(Ordering::SeqCst);
    // The counter changes, and the value that the chart reads does not.
    assert!(tick(&graph, 1000).await);
    assert!(first_chart(&graph).await == small);
    assert_eq!(scans.load(Ordering::SeqCst), scanned);
    assert!(tick(&graph, 2000).await);
    assert!(first_chart(&graph).await != small);
    assert!(scans.load(Ordering::SeqCst) > scanned);
    assert_eq!(graph.fallbacks(), Vec::<String>::new());
}

/// A `SET` with a schedule whose variable no query reads still runs, in the live graph and in
/// the graph of the file, whose chart has no plan.
#[tokio::test]
async fn a_scheduled_set_that_nothing_reads_still_runs() {
    let text = "IMPORT MODULE fixture.*; DECLARE n INT64 DEFAULT 0;\n\
                SET n = avenger.previous.n + 1 OPTIONS (every = 1000);\n\
                FROM host |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    assert_eq!(encode(&queries).await.plans, 0);
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        let chart = first_chart(graph).await;
        assert!(!tick(graph, 0).await, "{kind}");
        assert_eq!(scheduled(graph, "n"), ScalarValue::from(0_i64), "{kind}");
        assert!(tick(graph, 1000).await, "{kind}");
        assert_eq!(scheduled(graph, "n"), ScalarValue::from(1_i64), "{kind}");
        assert!(first_chart(graph).await == chart, "{kind}");
        assert_eq!(graph.fallbacks(), Vec::<String>::new(), "{kind}");
    }
}

/// A counter observed via `STREAM_CHANGES(n)`, beside a quiet counter, a derived variable, and
/// a text_input control. `sets` counts the change rows of `n`, and `latest` is the latest value.
const ROWS: &str = "IMPORT MODULE fixture.*; DECLARE n INT64 DEFAULT 0;\n\
    DECLARE quiet INT64 DEFAULT 0;\n\
    DECLARE least_text STRING DEFAULT '0' WITH STREAM;\n\
    DECLARE least, twice, sets, latest INT64;\n\
    IMPORT MODULE avenger.controls.text_input;\n\
    SET least = CAST(least_text AS INT64);\n\
    SET n = avenger.previous.n + 1 OPTIONS (every = 1000);\n\
    SET quiet = avenger.previous.quiet + 1 OPTIONS (every = 1000);\n\
    SET twice = n * 2;\n\
    SET sets = IFNULL(avenger.previous.sets, 0) + (FROM STREAM_NEW(STREAM_CHANGES(n)) |> AGGREGATE COUNT(*));\n\
    SET latest = IFNULL((FROM STREAM_NEW(STREAM_CHANGES(n)) |> ORDER BY seq DESC |> LIMIT 1 \
    |> SELECT value), avenger.previous.latest);\n\
    FROM one_row |> SELECT text_input(least_text, &least_text, id => 'least') AS controls;\n\
    FROM host |> WHERE v <= sets + IFNULL(latest, 0) - 1 - least + twice - quiet * 2 \
    |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart";

/// A new value of a scheduled variable observed by `STREAM_CHANGES(n)` produces a row after its
/// tick, while unrelated variables and controls do not. The start writes no row, since the
/// statement waits for the end of its first period. The live graph, the graph baked, and the
/// graph of the file do the same.
#[tokio::test]
async fn a_new_value_of_a_schedule_that_asks_is_a_row_of_the_events() {
    let (_root, project) = one_partition().await;
    let parts = query_parts(ROWS);
    let queries = project
        .run_parts(CHART, ROWS, &parts, &Overrides::new())
        .await
        .unwrap();
    // The chart after `rows` rows whose latest value is `latest`, with the widget at `least`.
    // `twice` and `quiet * 2` are equal at each tick.
    let chart = |rows: i64, latest: i64, least: i64| {
        let values = [
            ("sets", rows),
            ("latest", latest),
            ("least", least),
            ("twice", 0),
            ("quiet", 0),
        ];
        let project = &project;
        async move { chart_with(project, ROWS, &values).await }
    };
    let (none, one, two) = (
        chart(0, 0, 0).await,
        chart(1, 1, 0).await,
        chart(2, 2, 0).await,
    );
    let moved = chart(2, 2, 1).await;
    assert!(none != one && one != two && two != moved);
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        assert!(graph.reads_events(), "{kind}");
        async fn chart_at(graph: &avenger_query_graph::chart_graph::ChartGraph) -> Vec<u8> {
            let ran = graph
                .run(&Default::default(), &Default::default(), None)
                .await
                .unwrap();
            chart_bytes(&ran[1])
        }
        // The statement waits at the start, which writes no row.
        for _ in 0..2 {
            assert!(chart_at(graph).await == none, "{kind}");
        }
        assert!(!tick(graph, 0).await, "{kind}");
        // Each run of the statement gives `n` a new value, whose row the run after it reads.
        for (period, chart) in (1..).zip([&one, &two]) {
            assert!(tick(graph, 1000 * period).await, "{kind}");
            assert!(chart_at(graph).await == *chart, "{kind}");
        }
        // A new value of the widget's variable emits no row on STREAM_CHANGES(n).
        deliver_input(graph, text_edit("least", "1")).await.unwrap();
        for _ in 0..2 {
            assert!(chart_at(graph).await == moved, "{kind}");
        }
        assert_eq!(graph.fallbacks(), Vec::<String>::new(), "{kind}");
    }
}

/// A `SET` with a schedule that reads a change stream of its prior value runs at its ticks only:
/// the change runs it at no other time, and neither does a frame of other events.
#[tokio::test]
async fn a_scheduled_set_that_reads_its_own_rows_runs_at_its_ticks_only() {
    let text = "IMPORT MODULE fixture.*; DECLARE n INT64 DEFAULT 0; DECLARE ignored INT64 DEFAULT 0;\n\
                SET ignored = avenger.previous.ignored + (FROM STREAM_NEW(avenger.events) |> WHERE FALSE |> AGGREGATE COUNT(*));\n\
                SET n = GREATEST(avenger.previous.n, 1) + (FROM STREAM_NEW(STREAM_CHANGES(avenger.previous.n)) |> AGGREGATE COUNT(*)) \
                OPTIONS (every = 500, immediate = TRUE);\n\
                FROM host |> WHERE v <= n |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let mut charts = Vec::new();
    for n in 1..=3 {
        charts.push(chart_with(&project, text, &[("n", n)]).await);
    }
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        // The start runs the statement, which counts no row, and writes the first.
        for _ in 0..2 {
            assert!(first_chart(graph).await == charts[0], "{kind}");
            assert_eq!(scheduled(graph, "n"), ScalarValue::from(1_i64), "{kind}");
        }
        assert!(!tick(graph, 0).await, "{kind}");
        for frame in clicks(&["a"]) {
            graph
                .update(
                    vec![frame],
                    None,
                    false,
                    &Default::default(),
                    &Default::default(),
                )
                .await
                .unwrap();
            assert!(first_chart(graph).await == charts[0], "{kind}");
        }
        for n in 2..=3_i64 {
            assert!(tick(graph, 500 * (n as u64 - 1)).await, "{kind}");
            assert_eq!(scheduled(graph, "n"), ScalarValue::from(n), "{kind}");
            assert!(first_chart(graph).await == charts[n as usize - 1], "{kind}");
        }
        assert_eq!(graph.fallbacks(), Vec::<String>::new(), "{kind}");
    }
}

/// A pattern reads the change stream of a variable merged with clicks: setting `crashed` to `TRUE`
/// ends a match of the clicks before it. A chart reads the resulting table and not the variable.
#[tokio::test]
async fn a_row_of_a_scheduled_variable_ends_a_pattern_of_the_clicks() {
    let text = "IMPORT MODULE fixture.*; DECLARE crashed BOOL DEFAULT FALSE;\n\
        SET crashed = avenger.previous.crashed OR (FROM STREAM_NEW(avenger.events) |> WHERE type = 'click' |> AGGREGATE COUNT(*)) >= 2 \
        OPTIONS (every = 500);\n\
        CREATE STREAM click_events AS (
          FROM avenger.events
          |> WHERE type = 'click'
          |> SELECT 'click' AS kind
        );
        CREATE STREAM crash_events AS (
          FROM STREAM_CHANGES(crashed)
          |> WHERE value
          |> SELECT 'crash' AS kind
        );
        CREATE STREAM merged AS (FROM STREAM_MERGE(click_events, crash_events));
        CREATE STREAM finished AS (
          FROM merged\n\
          |> MATCH_RECOGNIZE(\n\
               MEASURES COUNT(flap.seq) AS flaps, MAX(seq) AS ended\n\
               PATTERN (flap+ crash)\n\
               DEFINE flap AS kind = 'click', crash AS kind = 'crash'\n\
             )\n\
        ); CREATE TABLE games (flaps INT64, ended INT64) AS (FROM avenger.previous.games |> UNION ALL (FROM STREAM_NEW(finished) |> SELECT flaps, ended));
        FROM host\n\
        |> WHERE v <= IFNULL((FROM games |> ORDER BY ended DESC |> LIMIT 1 |> SELECT flaps), 0)\n\
        |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let level = |level: i64| {
        let text = format!(
            "IMPORT MODULE fixture.*; FROM host |> WHERE v <= {level} |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart"
        );
        let project = &project;
        async move { chart_with(project, &text, &[]).await }
    };
    let (none, three) = (level(0).await, level(3).await);
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        assert!(first_chart(graph).await == none, "{kind}");
        assert!(!tick(graph, 0).await, "{kind}");
        // Three clicks, with no row of the variable.
        for frame in clicks(&["a", "b"]) {
            graph
                .update(
                    vec![frame],
                    None,
                    false,
                    &Default::default(),
                    &Default::default(),
                )
                .await
                .unwrap();
        }
        assert!(first_chart(graph).await == none, "{kind}");
        // The tick finds the clicks, and its row ends the match.
        assert!(tick(graph, 500).await, "{kind}");
        assert!(first_chart(graph).await == three, "{kind}");
        // A tick whose value is the same writes no row.
        assert!(!tick(graph, 1000).await, "{kind}");
        assert_eq!(graph.fallbacks(), Vec::<String>::new(), "{kind}");
    }
}

/// The rows of the first query of `graph` for no clause and the first values of its variables,
/// as a table.
async fn first_rows(graph: &avenger_query_graph::chart_graph::ChartGraph) -> String {
    let (clauses, values) = (Default::default(), Default::default());
    let batches = graph.run(&clauses, &values, None).await.unwrap();
    pretty_format_batches(&batches[0]).unwrap().to_string()
}

/// The lines of a table of the columns `header` and the rows `rows`, as `first_rows` gives it.
fn table(header: &str, rows: &[&str]) -> String {
    let batches = [
        RecordBatch::try_from_iter(header.split(',').enumerate().map(|(at, name)| {
            let cells = rows.iter().map(|row| row.split(',').nth(at).unwrap());
            let cells: Vec<Option<i64>> = cells.map(|cell| cell.trim().parse().ok()).collect();
            (name.trim(), Arc::new(Int64Array::from(cells)) as _)
        }))
        .unwrap(),
    ];
    pretty_format_batches(&batches).unwrap().to_string()
}

/// A table that counts, whose query reads its own rows of the tick before.
const STEPS: &str = "CREATE TABLE steps (n INT64) OPTIONS (every = 1000) AS (\n\
                         FROM avenger.previous.steps\n\
                         |> SELECT n + 1 AS n\n\
                         |> UNION ALL (FROM one_row |> SELECT 0 AS n)\n\
                         |> WHERE n < 3\n\
                     );\n\
                     FROM steps |> SELECT n |> ORDER BY n";

/// A temporary table with a period has no row until its first period ends, and then steps at
/// each tick where its period ends and at no run between: the rows of its query, which reads
/// its rows of the tick before, are its rows. The first tick of its graph does not run it, and
/// neither does a run that happens once. A document needs no variable for it. The live graph,
/// the graph baked, and the graph of the file do the same, each from no row.
#[tokio::test]
async fn a_table_with_a_schedule_steps_at_each_tick_and_at_no_run_between() {
    use avenger_query_graph::chart_graph::NextTick;
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, STEPS).await.unwrap()];
    let count = |batches: &[RecordBatch]| batches.iter().map(RecordBatch::num_rows).sum::<usize>();
    // A run that happens once is the first tick, where the statement waits.
    assert_eq!(count(&queries[0].collect().await.unwrap()), 0);
    let (clauses, values) = (Default::default(), Default::default());
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        assert_eq!(
            graph.next_tick(),
            Some(NextTick::At(Duration::ZERO)),
            "{kind}"
        );
        assert!(!graph.reads_events(), "{kind}");
        // The start, and a run after it, and the first tick, where the period starts, and a
        // tick before its end: the statement waits.
        for early in [None, None, Some(0), Some(999)] {
            if let Some(early) = early {
                assert!(!tick(graph, early).await, "{kind}");
            }
            let ran = graph.run(&clauses, &values, None).await.unwrap();
            assert_eq!(count(&ran[0]), 0, "{kind}");
        }
        for (period, rows) in (1..).zip([&["0"][..], &["0", "1"], &["0", "1", "2"]]) {
            assert!(tick(graph, 1000 * period).await, "{kind}");
            for _ in 0..2 {
                assert_eq!(first_rows(graph).await, table("n", rows), "{kind}");
            }
        }
        // A run of the statement that gives the rows that the table holds changes nothing.
        assert!(!tick(graph, 4000).await, "{kind}");
        assert_eq!(
            first_rows(graph).await,
            table("n", &["0", "1", "2"]),
            "{kind}"
        );
        assert_eq!(graph.fallbacks(), Vec::<String>::new(), "{kind}");
    }
    // The first tick of a graph that has not run is its start, where the period starts.
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    assert!(!tick(&graph, 0).await);
    assert!(tick(&graph, 1000).await);
    assert_eq!(first_rows(&graph).await, table("n", &["0"]));

    // The graph's file, which the tests of avenger-query-web run, written beside its baseline.
    // Accept it by copying the output over the baseline.
    let encoded = encode(&queries).await;
    assert_eq!(encoded.plans, 1);
    let output = Path::new(env!("CARGO_MANIFEST_DIR")).join("../avenger-query-graph/tests/output");
    std::fs::create_dir_all(&output).unwrap();
    std::fs::write(output.join("steps.graph"), &encoded.bytes).unwrap();
}

/// The statements with a schedule of a tick run in the order of the script, tables and `SET`s:
/// a table reads the new value of a variable that a statement above it set in the tick, and a
/// statement below the table reads its new rows, as a variable without a schedule does. The
/// rows of a table and the value of a variable of the tick before are those that the graph
/// held when the latest tick began, so a query without a schedule that reads them runs again
/// at the tick after they changed.
#[tokio::test]
async fn a_tick_runs_its_statements_in_order_and_keeps_the_tick_before() {
    use avenger_query_graph::chart_graph::NextTick;
    let text = "DECLARE base INT64 DEFAULT 10;\n\
                DECLARE total INT64 DEFAULT 0;\n\
                DECLARE most INT64 DEFAULT 0;\n\
                SET base = avenger.previous.base + 1 OPTIONS (every = 'frame');\n\
                CREATE TABLE steps (n INT64) OPTIONS (every = 'frame') AS (\n\
                    FROM one_row |> SELECT base AS n\n\
                );\n\
                SET most = (FROM steps |> AGGREGATE max(n));\n\
                SET total = avenger.previous.total + (FROM steps |> AGGREGATE sum(n)) OPTIONS (every = 'frame');\n\
                FROM steps AS s\n\
                |> SELECT\n\
                    s.n AS n,\n\
                    (FROM avenger.previous.steps AS p |> AGGREGATE max(p.n)) AS was,\n\
                    most,\n\
                    total,\n\
                    avenger.previous.base AS base_was,\n\
                    avenger.previous.total AS total_was";
    let header = "n,was,most,total,base_was,total_was";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        assert_eq!(graph.next_tick(), Some(NextTick::Frame), "{kind}");
        // The start: no table held a row, and each variable held the value of its DECLARE.
        let start = table(header, &["11,,11,11,10,0"]);
        assert_eq!(first_rows(graph).await, start, "{kind}");
        assert!(tick(graph, 0).await, "{kind}");
        let second = table(header, &["12,11,12,23,11,11"]);
        assert_eq!(first_rows(graph).await, second, "{kind}");
        assert!(tick(graph, 16).await, "{kind}");
        let third = table(header, &["13,12,13,36,12,23"]);
        assert_eq!(first_rows(graph).await, third, "{kind}");
        assert_eq!(graph.fallbacks(), Vec::<String>::new(), "{kind}");
    }
}

/// `SET`s of each kind of first run: of each frame, of a period, of a period with `immediate`,
/// and of a period that asks for its rows, with a variable that the script computes from
/// them, the number of the rows that set a variable, and the values of the tick before.
const FIRST_SETS: &str = "DECLARE ticks INT64 DEFAULT 0;\n\
    DECLARE slow INT64 DEFAULT 0;\n\
    DECLARE soon INT64 DEFAULT 0;\n\
    DECLARE heard INT64 DEFAULT 0;\n\
    DECLARE both, sets INT64;\n\
    DECLARE off, armed, paced INT64 DEFAULT 0;\n\
    SET ticks = avenger.previous.ticks + 1 OPTIONS (every = 'frame');\n\
    SET off = avenger.previous.off + 1 OPTIONS (every = 'frame', enabled = ticks > 5);\n\
    SET armed = avenger.previous.armed + 1 OPTIONS (every = 1000, immediate = TRUE, enabled = ticks = 1);\n\
    SET paced = avenger.previous.paced + 1 OPTIONS (every = 500 + 500 * ticks);\n\
    SET slow = avenger.previous.slow + 1 OPTIONS (every = 1000);\n\
    SET soon = avenger.previous.soon + 1 OPTIONS (every = 1000, immediate = TRUE);\n\
    SET heard = avenger.previous.heard + 1 OPTIONS (every = 1000);\n\
    SET both = slow * 10 + soon;\n\
    SET sets = IFNULL(avenger.previous.sets, 0) + (FROM STREAM_NEW(STREAM_CHANGES(heard)) |> AGGREGATE COUNT(*));\n\
    FROM one_row\n\
    |> SELECT\n\
        ticks,\n\
        slow,\n\
        soon,\n\
        heard,\n\
        both,\n\
        sets,\n\
        avenger.previous.slow AS slow_was,\n\
        avenger.previous.soon AS soon_was,\n\
        off,\n\
        armed,\n\
        paced";

/// Tables of each kind of first run: of each frame, of a period, of a period with
/// `immediate`, of each frame with a condition that is false, and of a period with
/// `immediate` and a condition that is true.
const FIRST_TABLES: &str = "CREATE TABLE ticks (n INT64) OPTIONS (every = 'frame') AS (\n\
        FROM one_row |> SELECT 1 AS n\n\
    );\n\
    CREATE TABLE slow (n INT64) OPTIONS (every = 1000) AS (\n\
        FROM one_row |> SELECT 2 AS n\n\
    );\n\
    CREATE TABLE soon (n INT64) OPTIONS (every = 1000, immediate = TRUE) AS (\n\
        FROM one_row |> SELECT 3 AS n\n\
    );\n\
    CREATE TABLE off (n INT64)\n\
    OPTIONS (every = 'frame', enabled = (FROM ticks |> AGGREGATE count(*)) > 5) AS (\n\
        FROM one_row |> SELECT 4 AS n\n\
    );\n\
    CREATE TABLE armed (n INT64)\n\
    OPTIONS (\n\
        every = 1000,\n\
        immediate = TRUE,\n\
        enabled = (FROM ticks |> AGGREGATE count(*)) = 1\n\
    ) AS (\n\
        FROM one_row |> SELECT 5 AS n\n\
    );\n\
    FROM ticks\n\
    |> UNION ALL (FROM slow)\n\
    |> UNION ALL (FROM soon)\n\
    |> UNION ALL (FROM off)\n\
    |> UNION ALL (FROM armed)\n\
    |> ORDER BY n";

/// A run that happens once is the first tick of a graph: it runs the statements of each frame
/// and those with `immediate`, and a statement of a period waits, so its variable keeps the
/// value before it, its table has no row, and it writes no row of the events. A statement
/// whose condition is false does not run, and a period of an expression waits as a period of
/// a literal does. The first run
/// of a graph gives the same rows, and so does its first tick, for the live graph, the graph
/// baked, and the graph of the file. The statement of a period then first runs one period
/// after the first tick.
#[tokio::test]
async fn a_run_that_happens_once_is_the_first_tick_of_a_graph() {
    let (_root, project) = one_partition().await;
    let header = "ticks,slow,soon,heard,both,sets,slow_was,soon_was,off,armed,paced";
    let sets = table(header, &["1,0,1,0,1,0,0,0,0,1,0"]);
    let later = table(header, &["3,1,2,1,12,1,0,1,0,1,1"]);
    let tables = (
        table("n", &["1", "3", "5"]),
        table("n", &["1", "2", "3", "5"]),
    );
    for (text, first, later) in [
        (FIRST_SETS, &sets, &later),
        (FIRST_TABLES, &tables.0, &tables.1),
    ] {
        let queries = [project.run_chart(CHART, text).await.unwrap()];
        let once = queries[0].collect().await.unwrap();
        assert_eq!(&pretty_format_batches(&once).unwrap().to_string(), first);
        // The start of a graph by its first run.
        for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
            assert_eq!(&first_rows(graph).await, first, "{kind}");
        }
        // The start by the first tick, which starts the periods.
        for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
            assert!(tick(graph, 5).await, "{kind}");
            assert_eq!(&first_rows(graph).await, first, "{kind}");
            // A tick before the end of the periods runs the statements of each frame.
            tick(graph, 1004).await;
            assert!(tick(graph, 1005).await, "{kind}");
            assert_eq!(&first_rows(graph).await, later, "{kind}");
            assert_eq!(graph.fallbacks(), Vec::<String>::new(), "{kind}");
        }
    }
}

/// A statement with a schedule that reads `NEW_EVENTS(avenger.events)` reads the events since its own
/// last tick, a table and a `SET` each from its own place in the log, and its first tick reads
/// every event so far. A frame of events runs no statement.
#[tokio::test]
async fn a_statement_with_a_schedule_reads_the_events_since_its_last_tick() {
    let text = "DECLARE clicks INT64 DEFAULT 0;\n\
                SET clicks = avenger.previous.clicks \
                + (FROM STREAM_NEW(avenger.events) |> WHERE type = 'click' |> AGGREGATE COUNT(*)) \
                OPTIONS (every = 500);\n\
                CREATE TABLE marks (id INT64, kind STRING) OPTIONS (every = 'frame') AS (\n\
                    FROM avenger.previous.marks\n\
                    |> UNION ALL (\n\
                        FROM STREAM_NEW(avenger.events)\n\
                        |> WHERE type = 'click'\n\
                        |> SELECT seq AS id, type AS kind\n\
                    )\n\
                );\n\
                FROM one_row\n\
                |> SELECT (FROM marks |> AGGREGATE COUNT(*)) AS marks, clicks";
    let header = "marks,clicks";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        assert!(graph.reads_events(), "{kind}");
        assert_eq!(first_rows(graph).await, table(header, &["0,0"]), "{kind}");
        // Two clicks: no statement runs for their frames.
        for frame in clicks(&["a"]) {
            graph
                .update(
                    vec![frame],
                    None,
                    false,
                    &Default::default(),
                    &Default::default(),
                )
                .await
                .unwrap();
        }
        assert_eq!(first_rows(graph).await, table(header, &["0,0"]), "{kind}");
        // The table reads the two clicks at its tick, and reads them once.
        assert!(tick(graph, 0).await, "{kind}");
        assert_eq!(first_rows(graph).await, table(header, &["2,0"]), "{kind}");
        assert!(!tick(graph, 16).await, "{kind}");
        assert_eq!(first_rows(graph).await, table(header, &["2,0"]), "{kind}");
        // The SET reads them at the tick where its period ends.
        assert!(tick(graph, 500).await, "{kind}");
        assert_eq!(first_rows(graph).await, table(header, &["2,2"]), "{kind}");
        assert!(!tick(graph, 516).await, "{kind}");
        // One more click, and a tick where both are due.
        graph
            .update(
                vec![clicks(&[]).remove(0)],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        assert!(tick(graph, 1000).await, "{kind}");
        assert_eq!(first_rows(graph).await, table(header, &["3,3"]), "{kind}");
        assert_eq!(graph.fallbacks(), Vec::<String>::new(), "{kind}");
    }
}

/// Only committed rows with compatible columns survive an edit.
#[tokio::test]
async fn a_graph_starts_from_the_rows_that_the_graph_before_it_held() {
    let script = |columns: &str, select: &str| {
        format!(
            "CREATE TABLE marks ({columns}) OPTIONS (every = 'frame') AS (\n\
                 FROM avenger.previous.marks\n\
                 |> UNION ALL (FROM STREAM_NEW(avenger.events) |> WHERE type = 'click' |> SELECT {select})\n\
             );\n\
             FROM marks |> AGGREGATE COUNT(*) AS marks"
        )
    };
    let text = script("id INT64", "seq AS id");
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, &text).await.unwrap()];
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    for frame in clicks(&["a"]) {
        graph
            .update(
                vec![frame],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
    }
    tick(&graph, 0).await;
    assert_eq!(first_rows(&graph).await, table("marks", &["2"]));

    // The last click is waiting for the next frame when the edit arrives.
    deliver_input(&graph, clicks(&[]).remove(0)).await.unwrap();
    let kept = graph.scheduled().await;
    let queries = [project.run_chart(CHART, &text).await.unwrap()];
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    graph.set_scheduled(&kept).await;
    // An unread click is dropped. Committed rows remain.
    assert_eq!(first_rows(&graph).await, table("marks", &["2"]));
    tick(&graph, 1).await;
    assert_eq!(first_rows(&graph).await, table("marks", &["2"]));
    assert!(!tick(&graph, 2).await);

    // A different schema starts an empty table. A click between the
    // rebuild and the first host frame still belongs to the new reader.
    let text = script("id INT64, kind STRING", "seq AS id, type AS kind");
    let queries = [project.run_chart(CHART, &text).await.unwrap()];
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    graph.set_scheduled(&kept).await;
    assert_eq!(first_rows(&graph).await, table("marks", &["0"]));
    graph
        .update(
            clicks(&[]),
            None,
            false,
            &Default::default(),
            &Default::default(),
        )
        .await
        .unwrap();
    tick(&graph, 0).await;
    assert_eq!(first_rows(&graph).await, table("marks", &["1"]));
}

/// A query that reads the events and a table with a schedule follows both: the frames of the
/// events, and the ticks of the table.
#[tokio::test]
async fn a_query_that_reads_the_events_and_a_table_with_a_schedule_follows_both() {
    let text = STEPS.replace(
        "FROM steps |> SELECT n |> ORDER BY n",
         "DECLARE hits INT64 DEFAULT 0; SET hits=avenger.previous.hits+(FROM STREAM_NEW(avenger.events) |> WHERE type='click' |> AGGREGATE COUNT(*));
          FROM one_row |> SELECT hits AS clicks,
             (FROM steps |> AGGREGATE COUNT(*)) AS steps",
    );
    let header = "clicks,steps";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, &text).await.unwrap()];
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        assert_eq!(first_rows(graph).await, table(header, &["0,0"]), "{kind}");
        assert!(!tick(graph, 0).await, "{kind}");
        for frame in clicks(&["a"]) {
            graph
                .update(
                    vec![frame],
                    None,
                    false,
                    &Default::default(),
                    &Default::default(),
                )
                .await
                .unwrap();
        }
        assert_eq!(first_rows(graph).await, table(header, &["2,0"]), "{kind}");
        assert!(tick(graph, 1000).await, "{kind}");
        assert_eq!(first_rows(graph).await, table(header, &["2,1"]), "{kind}");
        graph
            .update(
                vec![clicks(&[]).remove(0)],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        assert_eq!(first_rows(graph).await, table(header, &["3,1"]), "{kind}");
    }
}

/// A statement that fails ends its tick with its error: its table keeps the rows that it
/// held, the statements after it do not run, and the statements before it keep their new
/// values. The next tick runs every statement again.
#[tokio::test]
async fn a_statement_that_fails_ends_its_tick_and_keeps_what_ran_before_it() {
    let text = "DECLARE a INT64 DEFAULT 0;\n\
                DECLARE b INT64 DEFAULT 0;\n\
                SET a = avenger.previous.a + 1 OPTIONS (every = 'frame');\n\
                CREATE TABLE steps (n INT64) OPTIONS (every = 'frame') AS (\n\
                    FROM one_row |> SELECT DIV(12, 3 - a) AS n\n\
                );\n\
                SET b = avenger.previous.b + 1 OPTIONS (every = 'frame');\n\
                FROM steps |> SELECT n, a, b";
    let header = "n,a,b";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        assert_eq!(first_rows(graph).await, table(header, &["6,1,1"]), "{kind}");
        assert!(tick(graph, 0).await, "{kind}");
        assert_eq!(
            first_rows(graph).await,
            table(header, &["12,2,2"]),
            "{kind}"
        );
        // The table divides by zero.
        let (clauses, values) = (Default::default(), Default::default());
        let failed = (graph.tick(Duration::from_millis(16), &clauses, &values)).await;
        assert!(failed.is_err(), "{kind}");
        assert_eq!(scheduled(graph, "a"), ScalarValue::from(3_i64));
        assert_eq!(scheduled(graph, "b"), ScalarValue::from(2_i64));
        assert!(graph.run(&clauses, &values, None).await.is_err(), "{kind}");
        assert!(tick(graph, 32).await, "{kind}");
        assert_eq!(
            first_rows(graph).await,
            table(header, &["-12,4,3"]),
            "{kind}"
        );
    }
}

/// The time where `graph` next wants a tick, in milliseconds, or `None` for a tick at each
/// frame.
fn next_at(graph: &avenger_query_graph::chart_graph::ChartGraph) -> Option<u64> {
    use avenger_query_graph::chart_graph::NextTick;
    match graph.next_tick().expect("a statement on a schedule") {
        NextTick::Frame => None,
        NextTick::At(at) => Some(at.as_millis() as u64),
    }
}

/// A period whose `every` is an expression takes its length when it starts, and keeps it
/// until it ends: in the tick where the statement is enabled, at the place of the statement,
/// and after each run, with the value of that run. So a statement sets the length of its own
/// next period, and a change of what the expression reads takes effect at the next run. The
/// live graph, the graph baked, and the graph of the file do the same.
#[tokio::test]
async fn a_period_of_an_expression_takes_its_length_when_it_starts() {
    let text = "DECLARE wait INT64 DEFAULT 100;\n\
                DECLARE n INT64 DEFAULT 0;\n\
                SET wait = avenger.previous.wait + 100 OPTIONS (every = avenger.previous.wait);\n\
                SET n = avenger.previous.n + 1 OPTIONS (every = wait * 2);\n\
                FROM one_row |> SELECT wait, n";
    let header = "wait,n";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    // A run that happens once is the first tick, where both statements wait.
    let once = queries[0].collect().await.unwrap();
    let once = pretty_format_batches(&once).unwrap().to_string();
    assert_eq!(once, table(header, &["100,0"]));
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        // No period has a length before the first tick.
        assert_eq!(next_at(graph), None, "{kind}");
        // The start, which a run is, has no time: each period takes its length, and starts
        // at the first tick with a time.
        assert_eq!(first_rows(graph).await, table(header, &["100,0"]), "{kind}");
        assert_eq!(next_at(graph), Some(0), "{kind}");
        assert!(!tick(graph, 0).await, "{kind}");
        assert_eq!(next_at(graph), Some(100), "{kind}");
        assert!(!tick(graph, 99).await, "{kind}");
        // `wait` runs, and its next period reads `avenger.previous.wait` (100 -> due at 200).
        // The period of `n` keeps the length of its start, 200.
        assert!(tick(graph, 100).await, "{kind}");
        assert_eq!(first_rows(graph).await, table(header, &["200,0"]), "{kind}");
        assert_eq!(next_at(graph), Some(200), "{kind}");
        // Both run at 200: `wait` first (wait=300, prev=200 -> due at 400), so the next period
        // of `n` reads `wait`'s new value (300 * 2 = 600 -> due at 800).
        assert!(tick(graph, 200).await, "{kind}");
        assert_eq!(first_rows(graph).await, table(header, &["300,1"]), "{kind}");
        assert_eq!(next_at(graph), Some(400), "{kind}");
        assert!(!tick(graph, 399).await, "{kind}");
        assert!(tick(graph, 400).await, "{kind}");
        assert_eq!(first_rows(graph).await, table(header, &["400,1"]), "{kind}");
        assert_eq!(next_at(graph), Some(700), "{kind}");
        assert!(tick(graph, 700).await, "{kind}");
        assert_eq!(first_rows(graph).await, table(header, &["500,1"]), "{kind}");
        assert_eq!(next_at(graph), Some(800), "{kind}");
        assert!(tick(graph, 800).await, "{kind}");
        assert_eq!(first_rows(graph).await, table(header, &["500,2"]), "{kind}");
        assert_eq!(graph.fallbacks(), Vec::<String>::new(), "{kind}");
    }
}

/// A chance in `every` gives one length for each period: the graph computes the expression
/// once when the period starts, and again after the run that ends it.
#[tokio::test]
async fn a_chance_in_a_period_gives_one_length_for_each_period() {
    let text = "DECLARE n INT64 DEFAULT 0;\n\
                SET n = avenger.previous.n + 1 OPTIONS (every = CAST(100 + rand() * 900 AS INT64));\n\
                FROM one_row |> SELECT n";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        assert!(!tick(graph, 0).await, "{kind}");
        let mut start = 0;
        let mut lengths = Vec::new();
        for n in 1..=6_i64 {
            let ends = next_at(graph).expect("a period with a length");
            let length = ends - start;
            assert!((100..=1000).contains(&length), "{kind}: {length}");
            // The period keeps its length through the ticks before its end.
            assert!(!tick(graph, ends - 1).await, "{kind}");
            assert_eq!(next_at(graph), Some(ends), "{kind}");
            assert!(tick(graph, ends).await, "{kind}");
            assert_eq!(scheduled(graph, "n"), ScalarValue::from(n), "{kind}");
            lengths.push(length);
            start = ends;
        }
        lengths.dedup();
        assert!(lengths.len() > 1, "{kind}: one length for six periods");
    }
}

/// A null period starts no period: the statement does not run, the graph wants a tick at each
/// frame, and each tick computes `every` again. The period starts in the tick where `every`
/// gives a number, and the graph then wants its tick at the end of a period.
#[tokio::test]
async fn a_null_period_starts_no_period_until_it_gives_a_number() {
    let text = "DECLARE go INT64 DEFAULT 0;\n\
                DECLARE n INT64 DEFAULT 0;\n\
                SET go = avenger.previous.go + 1 OPTIONS (every = 50);\n\
                SET n = avenger.previous.n + 1 OPTIONS (every = IF(go >= 2, 100, NULL));\n\
                FROM one_row |> SELECT go, n";
    let header = "go,n";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        assert!(!tick(graph, 0).await, "{kind}");
        assert_eq!(next_at(graph), None, "{kind}");
        // A tick between two runs of `go` computes `every` again, and runs nothing.
        assert!(!tick(graph, 10).await, "{kind}");
        assert!(tick(graph, 50).await, "{kind}");
        assert_eq!(first_rows(graph).await, table(header, &["1,0"]), "{kind}");
        assert_eq!(next_at(graph), None, "{kind}");
        // `go` is 2: the period of `n` starts here, at 100.
        assert!(tick(graph, 100).await, "{kind}");
        assert_eq!(first_rows(graph).await, table(header, &["2,0"]), "{kind}");
        assert_eq!(next_at(graph), Some(150), "{kind}");
        assert!(tick(graph, 150).await, "{kind}");
        assert!(!tick(graph, 199).await, "{kind}");
        assert!(tick(graph, 200).await, "{kind}");
        assert_eq!(first_rows(graph).await, table(header, &["4,1"]), "{kind}");
        assert_eq!(next_at(graph), Some(250), "{kind}");
        assert!(tick(graph, 300).await, "{kind}");
        assert_eq!(first_rows(graph).await, table(header, &["5,2"]), "{kind}");
    }
}

/// A period of zero or less is an error, which ends its tick as a statement that fails does:
/// the statement keeps what its run gave it, the statements above it keep their results,
/// and the statements below it do not run. No period starts, so the graph wants a tick at
/// each frame and computes `every` again at each, and the statement goes on when `every`
/// gives a number more than 0.
#[tokio::test]
async fn a_period_of_zero_ends_its_tick_with_an_error_until_it_gives_a_length() {
    let text = "DECLARE a INT64 DEFAULT 0;\n\
                DECLARE n INT64 DEFAULT 0;\n\
                DECLARE b INT64 DEFAULT 0;\n\
                SET a = avenger.previous.a + 1 OPTIONS (every = 100, immediate = TRUE);\n\
                SET n = avenger.previous.n + 1 OPTIONS (every = IF(a = 3, 0, 200));\n\
                SET b = avenger.previous.b + 1 OPTIONS (every = 100, immediate = TRUE);\n\
                FROM one_row |> SELECT a, n, b";
    let header = "a,n,b";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        let (clauses, values) = (Default::default(), Default::default());
        let failed = |at: u64| graph.tick(Duration::from_millis(at), &clauses, &values);
        assert!(tick(graph, 0).await, "{kind}");
        assert_eq!(first_rows(graph).await, table(header, &["1,0,1"]), "{kind}");
        assert!(tick(graph, 100).await, "{kind}");
        assert_eq!(first_rows(graph).await, table(header, &["2,0,2"]), "{kind}");
        // `n` runs, and its next period has no length.
        let error = failed(200).await.unwrap_err().to_string();
        assert!(
            error.contains("`every` of the statement of `n` gave 0"),
            "{kind}: {error}"
        );
        assert_eq!(scheduled(graph, "a"), ScalarValue::from(3_i64));
        assert_eq!(scheduled(graph, "n"), ScalarValue::from(1_i64));
        assert_eq!(scheduled(graph, "b"), ScalarValue::from(2_i64));
        assert!(graph.run(&clauses, &values, None).await.is_err(), "{kind}");
        assert_eq!(next_at(graph), None, "{kind}");
        // The next tick computes `every` again, at the place of the statement.
        assert!(failed(250).await.is_err(), "{kind}");
        assert_eq!(scheduled(graph, "a"), ScalarValue::from(3_i64));
        assert_eq!(scheduled(graph, "n"), ScalarValue::from(1_i64));
        assert_eq!(scheduled(graph, "b"), ScalarValue::from(2_i64));
        assert!(graph.run(&clauses, &values, None).await.is_err(), "{kind}");
        // `a` is 4: the period of `n` starts here, and `b` runs, which was due.
        assert!(tick(graph, 300).await, "{kind}");
        assert_eq!(first_rows(graph).await, table(header, &["4,1,3"]), "{kind}");
        assert_eq!(next_at(graph), Some(400), "{kind}");
        assert!(tick(graph, 400).await, "{kind}");
        assert_eq!(first_rows(graph).await, table(header, &["5,1,4"]), "{kind}");
        assert!(tick(graph, 500).await, "{kind}");
        assert_eq!(first_rows(graph).await, table(header, &["6,2,5"]), "{kind}");
    }
}

/// The period of a table is an expression too, which reads the rows that the table holds:
/// after a run, those of that run.
#[tokio::test]
async fn the_period_of_a_table_reads_the_rows_of_its_run() {
    let text = "CREATE TABLE steps (n INT64)\n\
                OPTIONS (every = (FROM avenger.previous.steps |> AGGREGATE 100 * (count(*) + 1)), immediate = TRUE) AS (\n\
                    FROM avenger.previous.steps\n\
                    |> SELECT n + 1 AS n\n\
                    |> UNION ALL (FROM one_row |> SELECT 0 AS n)\n\
                    |> WHERE n < 5\n\
                );\n\
                FROM steps |> AGGREGATE count(*) AS n";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    // A run that happens once runs the statement for its `immediate`.
    let once = queries[0].collect().await.unwrap();
    let once = pretty_format_batches(&once).unwrap().to_string();
    assert_eq!(once, table("n", &["1"]));
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        assert!(tick(graph, 0).await, "{kind}");
        assert_eq!(first_rows(graph).await, table("n", &["1"]), "{kind}");
        assert_eq!(next_at(graph), Some(100), "{kind}");
        assert!(tick(graph, 100).await, "{kind}");
        assert_eq!(first_rows(graph).await, table("n", &["2"]), "{kind}");
        assert_eq!(next_at(graph), Some(300), "{kind}");
        assert!(!tick(graph, 299).await, "{kind}");
        assert!(tick(graph, 300).await, "{kind}");
        assert_eq!(first_rows(graph).await, table("n", &["3"]), "{kind}");
        assert_eq!(next_at(graph), Some(600), "{kind}");
    }
}

/// A statement runs only while its condition `enabled` is true, which each tick computes at
/// the place of the statement. While the condition is false, the variable keeps its value, and
/// its plain name and `avenger.previous` give the same. A period starts in the tick where the
/// condition turns true, and starts again after it was false: the time that passed before is
/// not kept. The graph wants a tick at each frame.
#[tokio::test]
async fn a_statement_runs_while_its_condition_holds_and_its_period_starts_when_it_turns_true() {
    let text = "DECLARE beat INT64 DEFAULT 0;\n\
                DECLARE n INT64 DEFAULT 0;\n\
                SET beat = avenger.previous.beat + 1 OPTIONS (every = 100);\n\
                SET n = avenger.previous.n + 1 OPTIONS (every = 30, enabled = beat IN (2, 3) OR beat >= 6);\n\
                FROM one_row |> SELECT beat, n, avenger.previous.n AS was";
    let header = "beat,n,was";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        let steps: &[(u64, &str)] = &[
            (0, "0,0,0"),
            (100, "1,0,0"),
            // The condition turns true: the period starts here, and the statement waits.
            (200, "2,0,0"),
            (229, "2,0,0"),
            (230, "2,1,0"),
            (260, "2,2,1"),
            // A tick that comes late: the next period starts where the run was due, at 290.
            (300, "3,3,2"),
            (319, "3,3,3"),
            (320, "3,4,3"),
            // The condition is false: the variable keeps its value, under both names.
            (400, "4,4,4"),
            (450, "4,4,4"),
            (500, "5,4,4"),
            // True again: a period starts again, and the time before 400 is not kept.
            (600, "6,4,4"),
            (629, "6,4,4"),
            (630, "6,5,4"),
        ];
        for (at, row) in steps {
            let (clauses, values) = (Default::default(), Default::default());
            let at = Duration::from_millis(*at);
            graph.tick(at, &clauses, &values).await.unwrap();
            assert_eq!(
                first_rows(graph).await,
                table(header, &[row]),
                "{kind} {at:?}"
            );
            assert_eq!(next_at(graph), None, "{kind}");
        }
        assert_eq!(graph.fallbacks(), Vec::<String>::new(), "{kind}");
    }
}

/// The place of a statement decides how new its condition is. A statement below the `SET` of
/// a state reads the value of this tick, so it runs in the tick where the state changes. A
/// statement above it reads the value of the tick before, as `avenger.previous`, and runs one
/// tick later. With `immediate`, each runs in the tick that enables it.
#[tokio::test]
async fn a_statement_below_the_set_of_a_state_runs_in_the_tick_where_the_state_changes() {
    let text = "DECLARE state, above, below INT64 DEFAULT 0;\n\
                SET above = avenger.previous.above + 1\n\
                OPTIONS (every = 1000, immediate = TRUE, enabled = avenger.previous.state = 1);\n\
                SET state = avenger.previous.state + 1 OPTIONS (every = 100);\n\
                SET below = avenger.previous.below + 1 OPTIONS (every = 1000, immediate = TRUE, enabled = state = 1);\n\
                FROM one_row |> SELECT state, above, below";
    let header = "state,above,below";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        for (at, row) in [
            (0, "0,0,0"),
            (100, "1,0,1"),
            (116, "1,1,1"),
            (200, "2,1,1"),
            (216, "2,1,1"),
        ] {
            tick(graph, at).await;
            assert_eq!(
                first_rows(graph).await,
                table(header, &[row]),
                "{kind} {at}"
            );
        }
    }
}

/// A condition that reads the variable of its own statement reads the value that the
/// variable holds, so `enabled = NOT done` on the `SET` of `done` is a statement that runs
/// once, one period after the first tick.
#[tokio::test]
async fn a_statement_that_ends_its_own_condition_runs_once() {
    let text = "DECLARE done BOOL DEFAULT FALSE;\n\
                DECLARE runs INT64 DEFAULT 0;\n\
                SET (done, runs) = (TRUE, avenger.previous.runs + 1) OPTIONS (every = 100, enabled = NOT avenger.previous.done);\n\
                FROM one_row |> SELECT IF(done, 1, 0) AS done, runs";
    let header = "done,runs";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        for (at, row) in [
            (0, "0,0"),
            (99, "0,0"),
            (100, "1,1"),
            (200, "1,1"),
            (1000, "1,1"),
        ] {
            tick(graph, at).await;
            assert_eq!(
                first_rows(graph).await,
                table(header, &[row]),
                "{kind} {at}"
            );
        }
    }
}

/// A period that must change before it ends is two statements, each with its period, which
/// one state enables in turn: the fall of a piece is slow, and fast from the moment where
/// the state changes. The fast timer first runs one period after that moment, and does not
/// wait for the end of the slow period.
#[tokio::test]
async fn two_timers_that_a_state_enables_in_turn_change_the_period_at_once() {
    let text = "DECLARE fast BOOL DEFAULT FALSE;\n\
                DECLARE slow_falls, fast_falls INT64 DEFAULT 0;\n\
                SET fast = NOT avenger.previous.fast OPTIONS (every = 2500);\n\
                SET slow_falls = avenger.previous.slow_falls + 1 OPTIONS (every = 1000, enabled = NOT fast);\n\
                SET fast_falls = avenger.previous.fast_falls + 1 OPTIONS (every = 10, enabled = fast);\n\
                FROM one_row\n\
                |> SELECT\n\
                    slow_falls,\n\
                    fast_falls,\n\
                    IF(\n\
                        slow_falls != avenger.previous.slow_falls\n\
                        OR fast_falls != avenger.previous.fast_falls,\n\
                        1,\n\
                        0\n\
                    ) AS fell";
    let header = "slow_falls,fast_falls,fell";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        for (at, row) in [
            (0, "0,0,0"),
            (1000, "1,0,1"),
            (1016, "1,0,0"),
            (2000, "2,0,1"),
            // The state changes: the slow timer stops, and the fast period starts here.
            (2500, "2,0,0"),
            (2509, "2,0,0"),
            (2510, "2,1,1"),
            (2520, "2,2,1"),
            // The state changes back: the slow period starts again, at 5000.
            (5000, "2,2,0"),
            (5999, "2,2,0"),
            (6000, "3,2,1"),
        ] {
            tick(graph, at).await;
            assert_eq!(
                first_rows(graph).await,
                table(header, &[row]),
                "{kind} {at}"
            );
        }
    }
}

/// A statement does not get the events that arrived while it was not enabled. In the tick
/// that enables it, a statement with `immediate` reads the events that its host pushed for
/// that tick, as the click that enables it, and none from before.
#[tokio::test]
async fn a_statement_that_a_click_enables_reads_that_click_and_none_from_before() {
    let text = "DECLARE seen INT64 DEFAULT 0; DECLARE presses INT64 DEFAULT 0;
                SET presses=avenger.previous.presses+(FROM STREAM_NEW(avenger.events) |> WHERE type='click' |> AGGREGATE COUNT(*));
                SET seen = avenger.previous.seen\n\
                    + (FROM STREAM_NEW(avenger.events) |> WHERE type = 'click' |> AGGREGATE COUNT(*))\n\
                OPTIONS (\n\
                    every = 1000,\n\
                    immediate = TRUE,\n\
                enabled = presses >= 3
                );\n\
                FROM one_row |> SELECT seen";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        // Two clicks, before the statement is enabled.
        for frame in clicks(&["a"]) {
            graph
                .update(
                    vec![frame],
                    None,
                    false,
                    &Default::default(),
                    &Default::default(),
                )
                .await
                .unwrap();
        }
        tick(graph, 0).await;
        tick(graph, 16).await;
        assert_eq!(first_rows(graph).await, table("seen", &["0"]), "{kind}");
        // The third click enables the statement, which reads it in this tick.
        graph
            .update(
                vec![clicks(&[]).remove(0)],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        assert!(tick(graph, 32).await, "{kind}");
        assert_eq!(first_rows(graph).await, table("seen", &["1"]), "{kind}");
        // The statement then reads the events since its last run, at the end of its period.
        graph
            .update(
                vec![clicks(&[]).remove(0)],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        tick(graph, 48).await;
        assert_eq!(first_rows(graph).await, table("seen", &["1"]), "{kind}");
        graph
            .update(
                vec![clicks(&[]).remove(0)],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        assert!(tick(graph, 1032).await, "{kind}");
        assert_eq!(first_rows(graph).await, table("seen", &["3"]), "{kind}");
        assert_eq!(graph.fallbacks(), Vec::<String>::new(), "{kind}");
    }
}

/// A variable and a table that only a condition reads are parts of the script of each query:
/// a run that happens once computes them, and so does a graph, of one query and of the cells
/// of a document.
#[tokio::test]
async fn a_condition_reads_a_variable_and_a_table_that_nothing_else_reads() {
    let shared = "DECLARE beat INT64 DEFAULT 0;\n\
                  DECLARE half INT64;\n\
                  DECLARE n INT64 DEFAULT 0;\n\
                  SET beat = avenger.previous.beat + 1 OPTIONS (every = 'frame');\n\
                  SET half = DIV(beat, 2);\n\
                  CREATE TABLE gate (x INT64) OPTIONS (every = 'frame') AS (\n\
                      FROM one_row |> SELECT 1 AS x\n\
                  );\n\
                  SET n = avenger.previous.n + 1\n\
                  OPTIONS (\n\
                      every = 'frame',\n\
                      enabled = half >= 1 AND (FROM gate |> AGGREGATE COUNT(*)) > 0\n\
                  );\n";
    let texts = [
        format!("{shared}FROM one_row |> SELECT n"),
        format!("{shared}FROM one_row |> SELECT n * 10 AS n"),
    ];
    let (_root, project) = one_partition().await;
    let mut queries = Vec::new();
    for text in &texts {
        queries.push(project.run_chart(CHART, text).await.unwrap());
    }
    // The first tick: `half` is 0, so the statement is not enabled.
    let once = queries[0].collect().await.unwrap();
    let once = pretty_format_batches(&once).unwrap().to_string();
    assert_eq!(once, table("n", &["0"]));
    let rows = |graph: avenger_query_graph::chart_graph::ChartGraph| async move {
        let (clauses, values) = (Default::default(), Default::default());
        let batches = graph.run(&clauses, &values, None).await.unwrap();
        (batches.iter())
            .map(|batches| pretty_format_batches(batches).unwrap().to_string())
            .collect::<Vec<_>>()
    };
    for (kind, graph) in three_graphs(&queries[..1]).await.iter().enumerate() {
        for (at, row) in [(0, "0"), (16, "1"), (32, "2")] {
            tick(graph, at).await;
            assert_eq!(first_rows(graph).await, table("n", &[row]), "{kind} {at}");
        }
    }
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        for (at, row) in [(0, ["0", "0"]), (16, ["1", "10"]), (32, ["2", "20"])] {
            tick(graph, at).await;
            let expected = row.map(|row| table("n", &[row]));
            assert_eq!(rows(graph.clone()).await, expected, "{kind} {at}");
        }
    }
}

/// A statement with `immediate` runs in each tick where its condition turns true: at the
/// first time, and again after the condition was false.
#[tokio::test]
async fn an_immediate_statement_runs_each_time_its_condition_turns_true() {
    let text = "DECLARE beat, moves INT64 DEFAULT 0;\n\
                SET beat = avenger.previous.beat + 1 OPTIONS (every = 'frame');\n\
                SET moves = avenger.previous.moves + 1\n\
                OPTIONS (every = 100, immediate = TRUE, enabled = MOD(DIV(beat, 2), 2) = 1);\n\
                FROM one_row |> SELECT beat, moves";
    let header = "beat,moves";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        for (at, row) in [
            (0, "1,0"),
            // True at the beats 2 and 3: a run at the first of them, and none 16 ms later.
            (16, "2,1"),
            (32, "3,1"),
            (48, "4,1"),
            (64, "5,1"),
            // True again at the beats 6 and 7: a run at once, though the period of the
            // first time would end at 116.
            (80, "6,2"),
            (96, "7,2"),
        ] {
            tick(graph, at).await;
            assert_eq!(
                first_rows(graph).await,
                table(header, &[row]),
                "{kind} {at}"
            );
        }
    }
}

/// A condition that gives a null counts as false, in a tick and in a run that happens once.
#[tokio::test]
async fn a_null_condition_counts_as_false() {
    let text = "DECLARE beat, n INT64 DEFAULT 0;\n\
                DECLARE gate BOOL;\n\
                SET beat = avenger.previous.beat + 1 OPTIONS (every = 'frame');\n\
                SET gate = IF(beat >= 3, TRUE, NULL);\n\
                SET n = avenger.previous.n + 1 OPTIONS (every = 'frame', enabled = gate);\n\
                FROM one_row |> SELECT beat, n";
    let header = "beat,n";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let once = queries[0].collect().await.unwrap();
    let once = pretty_format_batches(&once).unwrap().to_string();
    assert_eq!(once, table(header, &["1,0"]));
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        for (at, row) in [(0, "1,0"), (16, "2,0"), (32, "3,1"), (48, "4,2")] {
            tick(graph, at).await;
            assert_eq!(
                first_rows(graph).await,
                table(header, &[row]),
                "{kind} {at}"
            );
        }
    }
}

/// A condition that fails is a statement that fails: the tick ends there with the error, the
/// statement keeps its value, the statements above it keep their new values, and the
/// statements below it do not run. The next tick computes the condition again.
#[tokio::test]
async fn a_condition_that_fails_ends_its_tick_and_keeps_what_ran_before_it() {
    let text = "DECLARE a, n, b INT64 DEFAULT 0;\n\
                SET a = avenger.previous.a + 1 OPTIONS (every = 'frame');\n\
                SET n = avenger.previous.n + 1 OPTIONS (every = 'frame', enabled = DIV(12, 3 - a) != 0);\n\
                SET b = avenger.previous.b + 1 OPTIONS (every = 'frame');\n\
                FROM one_row |> SELECT a, n, b";
    let header = "a,n,b";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for (kind, graph) in three_graphs(&queries).await.iter().enumerate() {
        tick(graph, 0).await;
        tick(graph, 16).await;
        assert_eq!(first_rows(graph).await, table(header, &["2,2,2"]), "{kind}");
        // The condition divides by zero.
        let (clauses, values) = (Default::default(), Default::default());
        let failed = (graph.tick(Duration::from_millis(32), &clauses, &values)).await;
        assert!(failed.is_err(), "{kind}");
        assert_eq!(scheduled(graph, "a"), ScalarValue::from(3_i64));
        assert_eq!(scheduled(graph, "n"), ScalarValue::from(2_i64));
        assert_eq!(scheduled(graph, "b"), ScalarValue::from(2_i64));
        assert!(graph.run(&clauses, &values, None).await.is_err(), "{kind}");
        assert!(tick(graph, 48).await, "{kind}");
        assert_eq!(first_rows(graph).await, table(header, &["4,3,3"]), "{kind}");
    }
}

/// The script sees the public ID. A private part handles only its own keys.
#[tokio::test]
async fn focus_private_part_receives_its_own_keys_and_local_marks() {
    use avenger_chart::events::{frame, types, Event};
    let text = "DECLARE lo_n INT64 DEFAULT 0 WITH STREAM;
DECLARE hi_n INT64 DEFAULT 0 WITH STREAM;
DECLARE picked STRING WITH STREAM;
DECLARE k INT64 DEFAULT 0 WITH STREAM;
DECLARE last STRING;
CREATE COMPONENT knob(
    clicks INT64 NOT AGGREGATE,
    OUT on_click STREAM (value INT64),
    keys INT64 DEFAULT 0 NOT AGGREGATE,
    OUT on_key STREAM (value INT64) DEFAULT NULL
)
OPTIONS (focusable = TRUE)
BEGIN
    INSERT INTO on_click
    FROM STREAM_NEW(avenger.events)
    |> WHERE type = 'click' AND mark_id = 'thumb'
    |> AGGREGATE COUNT(*) AS delta
    |> WHERE delta > 0
    |> SELECT IFNULL(avenger.previous.clicks, 0) + delta AS value;
    INSERT INTO on_key
    FROM STREAM_NEW(avenger.events)
    |> WHERE focused = '.' AND type = 'key_press'
    |> AGGREGATE COUNT(*) AS delta
    |> WHERE delta > 0
    |> SELECT IFNULL(avenger.previous.keys, 0) + delta AS value;
    FROM one_row
    |> AGGREGATE mark_rect(x => value(0), x2 => value(1), y => value(0), y2 => value(1), id => 'thumb') AS chart;
END;
CREATE COMPONENT span(
    lo INT64 NOT AGGREGATE,
    OUT on_lo STREAM (value INT64),
    hi INT64 NOT AGGREGATE,
    OUT on_hi STREAM (value INT64),
    OUT on_part STREAM (value STRING),
    keys INT64 NOT AGGREGATE,
    OUT on_keys STREAM (value INT64)
)
OPTIONS (focusable = TRUE)
BEGIN
    INSERT INTO on_part
    FROM STREAM_NEW(avenger.events)
    |> WHERE type = 'click'
    |> ORDER BY seq DESC
    |> LIMIT 1
    |> SELECT mark_id AS value;
    FROM one_row
    |> SELECT hconcat(knob(lo, &on_lo, keys, &on_keys, id => 'lo'), knob(hi, &on_hi, id => 'hi')) AS chart;
END;
SET last = IFNULL((FROM STREAM_NEW(avenger.events) |> WHERE type = 'click' |> ORDER BY seq DESC |> LIMIT 1 |> SELECT mark_id), avenger.previous.last);
FROM one_row
|> SELECT FORMAT('%d %d %s %s %d', IFNULL(lo_n, 0), IFNULL(hi_n, 0), IFNULL(picked, 'none'), IFNULL(last, 'none'), IFNULL(k, 0)) AS counts
|> AGGREGATE vconcat(
    span(lo_n, &lo_n, hi_n, &hi_n, &picked, k, &k, id => 'r'),
    mark_text(x => value(0.5), y => value(0.5), text => counts, id => 'result'),
) AS chart";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for graph in three_graphs(&queries).await {
        let counts = |bytes: Vec<u8>| mark_field(&bytes, "result", "counts");
        assert_eq!(counts(first_chart(&graph).await), "0 0 none none 0");
        for frame in clicks_on("r.lo.thumb", 2) {
            graph
                .update(
                    vec![frame],
                    None,
                    false,
                    &Default::default(),
                    &Default::default(),
                )
                .await
                .unwrap();
        }
        assert_eq!(counts(first_chart(&graph).await), "2 0 lo r 0");
        let key = Event {
            ts: 10 * 16_667,
            ty: types::KEY_PRESS.to_string(),
            key: Some("ArrowRight".to_string()),
            focused: Some("r.lo".to_string()),
            ..Event::default()
        };
        // A repeat from a previous owner remains in the log for the script.
        // Only the fresh press reaches the knob, including after graph decoding.
        let canceled = Event {
            canceled_key: true,
            ..key.clone()
        };
        graph
            .update(
                vec![frame(&[canceled, key])],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        assert_eq!(counts(first_chart(&graph).await), "2 0 lo r 1");
    }
}

/// The live graph of a chart of `events` whose plot holds the `sliders.value_slider` component
/// `mass` over `least`, which starts at 2, with the arguments `args`.
async fn slider_graph(args: &str) -> avenger_query_graph::chart_graph::ChartGraph {
    let module = include_str!("../../examples/quarto-events/modules/sliders.av.sql");
    let text = format!(
        "IMPORT MODULE observed.*; DECLARE least FLOAT64 DEFAULT 2 WITH STREAM;
IMPORT MODULE sliders;
FROM events
|> AGGREGATE mark_bar(
    x => k,
    y => SUM(v),
    controls => [sliders.value_slider(least, &least, CAST(v AS FLOAT64), {args}, id => 'mass')],
   ) AS chart"
    );
    let (root, mut project) = one_partition().await;
    write(root.path(), "modules/sliders.av.sql", module);
    project.reload_all().await.unwrap();
    let queries = [project.run_chart(CHART, &text).await.unwrap()];
    ChartQuery::chart_graph_of(&queries).unwrap()
}

/// The text of the column `column` in the first row of the layer of the mark `mark` of `bytes`.
fn mark_field(bytes: &[u8], mark: &str, column: &str) -> String {
    use datafusion::arrow::util::display::array_value_to_string as text;
    let chart = avenger_chart::Chart::from_bytes(bytes.to_vec()).unwrap();
    let resolved = chart.resolve();
    let layer = (resolved.tree.layers.iter())
        .find(|layer| layer.identity.name() == mark)
        .unwrap_or_else(|| panic!("the mark {mark}"));
    let values = (layer.table.column_by_name(column))
        .unwrap_or_else(|| panic!("{column} in {:?}", layer.table.schema()));
    text(values, 0).unwrap()
}

fn slider_field(bytes: &[u8], mark: &str, column: &str) -> String {
    mark_field(bytes, &format!("mass.{mark}"), column)
}

type DomainTexts = Vec<Option<Vec<Option<String>>>>;

struct SliderEvents {
    seq: i64,
    domain: [f64; 2],
}

impl SliderEvents {
    fn new(domain: [f64; 2]) -> Self {
        Self { seq: 0, domain }
    }

    fn event(&mut self, ty: &str) -> avenger_chart::events::Event {
        self.seq += 1;
        avenger_chart::events::Event {
            ts: self.seq * 16_667,
            ty: ty.to_string(),
            ..Default::default()
        }
    }

    fn domains(&self) -> (Vec<Option<String>>, DomainTexts) {
        let domain = self.domain.map(|end| Some(format!("{end:?}"))).to_vec();
        (
            vec![Some("mass.track".to_string())],
            vec![Some(domain), None],
        )
    }

    fn key(&mut self, key: &str, focused: &str) -> avenger_chart::events::Event {
        let (domain_marks, domain_texts) = match focused == "mass" {
            true => self.domains(),
            false => Default::default(),
        };
        avenger_chart::events::Event {
            key: Some(key.to_string()),
            focused: Some(focused.to_string()),
            domain_marks,
            domain_texts,
            ..self.event(avenger_chart::events::types::KEY_PRESS)
        }
    }

    fn pointer(&mut self, ty: &str, x: f64, mark: Option<&str>) -> avenger_chart::events::Event {
        let (domain_marks, domain_texts) = self.domains();
        avenger_chart::events::Event {
            button: (ty != avenger_chart::events::types::CURSOR_MOVED).then(|| "left".to_string()),
            px: Some(42.0),
            py: Some(300.0),
            mark_id: mark.map(|mark| format!("mass.{mark}")),
            instance: mark.map(|_| 0),
            plot_marks: vec![Some("mass.track".to_string())],
            inverted_texts: vec![Some(format!("{x:?}")), Some("0.5".to_string())],
            domain_marks,
            domain_texts,
            ..self.event(ty)
        }
    }

    fn press(&mut self, x: f64, mark: &str) -> avenger_chart::events::Event {
        self.pointer(avenger_chart::events::types::MOUSE_DOWN, x, Some(mark))
    }

    fn move_to(&mut self, x: f64) -> avenger_chart::events::Event {
        self.pointer(avenger_chart::events::types::CURSOR_MOVED, x, None)
    }

    fn release(&mut self, x: f64) -> avenger_chart::events::Event {
        self.pointer(avenger_chart::events::types::MOUSE_UP, x, None)
    }
}

async fn push_slider(
    graph: &avenger_query_graph::chart_graph::ChartGraph,
    frames: Vec<Vec<avenger_chart::events::Event>>,
    expected: &[f64],
) {
    assert_eq!(frames.len(), expected.len());
    for (index, (events, expected)) in frames.into_iter().zip(expected).enumerate() {
        deliver_input(graph, avenger_chart::events::frame(&events))
            .await
            .unwrap();
        let at: f64 = slider_field(&first_chart(graph).await, "thumb", "thumb_at")
            .parse()
            .unwrap();
        assert!(
            (at - expected).abs() < 1e-6,
            "frame {index}: {at} for {expected}"
        );
    }
    assert_eq!(graph.fallbacks(), Vec::<String>::new());
}

async fn reload_graph(
    old: &avenger_query_graph::chart_graph::ChartGraph,
    next: &avenger_query_graph::chart_graph::ChartGraph,
) {
    use avenger_chart::events::{frame, types, Event};
    next.set_scheduled(&old.scheduled().await).await;
    deliver_input(
        next,
        frame(&[Event {
            ty: types::RELOAD.into(),
            ..Default::default()
        }]),
    )
    .await
    .unwrap();
    assert!(next.stream_errors().is_empty());
}

#[tokio::test]
async fn a_slider_ends_a_drag_at_its_current_value_on_reload() {
    use avenger_chart::events::types;
    let args = "step => 1, domain => [0.0, 10.0]";
    let old = slider_graph(args).await;
    let mut e = SliderEvents::new([0.0, 10.0]);
    push_slider(
        &old,
        vec![vec![
            e.press(3.0, "thumb"),
            e.pointer(types::CURSOR_MOVED, 5.0, Some("thumb")),
        ]],
        &[5.0],
    )
    .await;
    let next = slider_graph(args).await;
    reload_graph(&old, &next).await;
    assert_eq!(scheduled(&next, "mass.hovered"), ScalarValue::from(false));
    assert_eq!(scheduled(&next, "mass.dragging"), ScalarValue::from(false));
    push_slider(
        &next,
        vec![
            vec![e.move_to(8.0), e.release(8.0)],
            vec![e.key("ArrowRight", "mass")],
        ],
        &[5.0, 6.0],
    )
    .await;
}

#[tokio::test]
async fn the_keys_of_a_focused_slider_step_its_value_inside_its_domain_at_each_press() {
    let graph = slider_graph("step => 1, domain => [0.0, 10.0], readout => TRUE").await;
    let mut events = SliderEvents::new([0.0, 10.0]);
    assert_eq!(
        slider_field(&first_chart(&graph).await, "thumb", "thumb_at"),
        "2.0"
    );
    let right = |events: &mut SliderEvents| events.key("ArrowRight", "mass");
    let frames = vec![
        vec![right(&mut events)],
        vec![events.key("ArrowRight", "other")],
        vec![events.press(4.2, "track"), events.release(4.2)],
        (0..3).map(|_| right(&mut events)).collect(),
        {
            let mut past: Vec<_> = (0..10).map(|_| right(&mut events)).collect();
            past.push(events.key("ArrowLeft", "mass"));
            past
        },
        vec![events.key("PageDown", "mass")],
        vec![events.key("End", "mass")],
        vec![
            events.key("PageDown", "mass"),
            events.key("ArrowUp", "mass"),
        ],
        vec![events.key("Home", "mass"), events.key("ArrowDown", "mass")],
    ];
    push_slider(
        &graph,
        frames,
        &[3.0, 3.0, 4.0, 7.0, 9.0, 0.0, 10.0, 1.0, 0.0],
    )
    .await;
    assert_eq!(
        slider_field(&first_chart(&graph).await, "readout", "readout_text"),
        "0"
    );
}

#[tokio::test]
async fn a_drag_of_a_slider_snaps_from_its_start_and_escape_restores_the_value_before_it() {
    use avenger_chart::events::types;
    let graph = slider_graph("step => 1, domain => [0.5, 10.0]").await;
    let mut events = SliderEvents::new([0.5, 10.0]);
    let mut cancel = events.event(types::MOUSE_CANCEL);
    cancel.button = Some("left".to_string());
    let frames = vec![
        vec![events.press(2.2, "thumb")],
        vec![events.move_to(6.9)],
        vec![events.release(6.9)],
        // A non-Escape key press mid-drag does not terminate the drag, and Escape still cancels it.
        vec![
            events.press(1.2, "track"),
            events.key("Shift", "mass"),
            events.move_to(3.1),
        ],
        vec![events.key("Escape", "mass"), events.move_to(9.0)],
        vec![events.release(9.0)],
        vec![events.press(4.0, "track"), events.move_to(5.0), cancel],
        vec![events.key("End", "mass"), events.key("ArrowLeft", "mass")],
    ];
    push_slider(&graph, frames, &[2.5, 6.5, 6.5, 3.5, 6.5, 6.5, 6.5, 9.5]).await;
}

#[tokio::test]
async fn a_slider_without_a_step_moves_its_keys_by_a_hundredth_of_its_domain() {
    let graph = slider_graph("domain => [0.0, 10.0]").await;
    let mut events = SliderEvents::new([0.0, 10.0]);
    let frames = vec![
        vec![events.press(4.37, "track"), events.release(4.37)],
        vec![events.key("ArrowRight", "mass")],
        vec![events.key("PageUp", "mass")],
        vec![events.key("End", "mass"), events.key("ArrowRight", "mass")],
    ];
    push_slider(&graph, frames, &[4.37, 4.47, 5.47, 10.0]).await;
}

#[tokio::test]
async fn a_slider_with_a_degenerate_domain_does_not_produce_nan() {
    let graph = slider_graph("domain => [5.0, 5.0], readout => TRUE").await;
    let mut events = SliderEvents::new([5.0, 5.0]);
    let frames = vec![
        vec![events.press(5.0, "track"), events.release(5.0)],
        vec![events.key("ArrowRight", "mass")],
    ];
    push_slider(&graph, frames, &[5.0, 5.0]).await;
    assert_eq!(
        slider_field(&first_chart(&graph).await, "readout", "readout_text"),
        "5"
    );
}

#[tokio::test]
async fn the_thumb_of_a_slider_shades_for_the_pointer_and_rings_for_the_keyboard_focus() {
    use avenger_chart::events::types;
    let graph = slider_graph("step => 1, domain => [0.0, 10.0]").await;
    let mut events = SliderEvents::new([0.0, 10.0]);
    let mut over = events.move_to(2.0);
    over.mark_id = Some("mass.thumb".to_string());
    let mut tab = events.event(types::FOCUS);
    tab.mark_id = Some("mass".to_string());
    tab.key = Some("Tab".to_string());
    let mut blur = events.event(types::BLUR);
    blur.mark_id = Some("mass".to_string());
    let mut pressed = events.event(types::FOCUS);
    pressed.mark_id = Some("mass".to_string());
    let left = events.event(types::CURSOR_LEFT);
    let steps = [
        (vec![over], "#ebedf2", "0.0"),
        (vec![left], "#f7f7fa", "0.0"),
        (vec![tab], "#f7f7fa", "1.0"),
        (
            vec![events.press(3.0, "thumb"), pressed.clone()],
            "#dbdee6",
            "0.0",
        ),
        (vec![events.release(3.0)], "#f7f7fa", "0.0"),
        (vec![blur], "#f7f7fa", "0.0"),
        (vec![pressed, events.press(3.0, "thumb")], "#dbdee6", "0.0"),
        (vec![events.release(3.0)], "#f7f7fa", "0.0"),
        (vec![events.key("Shift", "mass")], "#f7f7fa", "0.0"),
        (vec![events.key("ArrowRight", "mass")], "#f7f7fa", "1.0"),
    ];
    for (index, (frame, shade, ring)) in steps.into_iter().enumerate() {
        deliver_input(&graph, avenger_chart::events::frame(&frame))
            .await
            .unwrap();
        let chart = first_chart(&graph).await;
        assert_eq!(
            slider_field(&chart, "thumb", "shade"),
            shade,
            "frame {index}"
        );
        assert_eq!(
            slider_field(&chart, "ring", "ring_opacity"),
            ring,
            "frame {index}"
        );
    }
    assert_eq!(graph.fallbacks(), Vec::<String>::new());
}

#[tokio::test]
async fn a_press_that_a_drag_of_a_slider_does_not_take_ends_the_drag_and_keeps_its_value() {
    use avenger_chart::events::types;
    let graph = slider_graph("step => 1, domain => [0.0, 10.0]").await;
    let mut events = SliderEvents::new([0.0, 10.0]);
    // A press of another button, away from the slider.
    let mut elsewhere = events.event(types::MOUSE_DOWN);
    elsewhere.button = Some("right".to_string());
    let steps = [
        (vec![events.press(3.0, "thumb")], 3.0, "#dbdee6"),
        (vec![elsewhere], 3.0, "#f7f7fa"),
        (vec![events.move_to(7.0)], 3.0, "#f7f7fa"),
        (vec![events.press(5.0, "track")], 5.0, "#dbdee6"),
        // A press on the slider with no release of the press before it starts a drag of its own.
        (vec![events.press(8.0, "track")], 8.0, "#dbdee6"),
        (vec![events.move_to(6.0)], 6.0, "#dbdee6"),
        (vec![events.release(6.0)], 6.0, "#f7f7fa"),
    ];
    for (index, (frame, at, shade)) in steps.into_iter().enumerate() {
        deliver_input(&graph, avenger_chart::events::frame(&frame))
            .await
            .unwrap();
        let chart = first_chart(&graph).await;
        assert_eq!(
            slider_field(&chart, "thumb", "thumb_at"),
            format!("{at:?}"),
            "frame {index}"
        );
        assert_eq!(
            slider_field(&chart, "thumb", "shade"),
            shade,
            "frame {index}"
        );
    }
    assert_eq!(graph.fallbacks(), Vec::<String>::new());
}

/// Each private knob handles its own keys and clamps at every step.
#[tokio::test]
async fn range_stepper_routes_keys_to_the_focused_knob() {
    use avenger_chart::events::{frame, types, Event};
    let module = include_str!("../../examples/quarto-events/modules/steppers.av.sql");
    let text = "DECLARE lightest FLOAT64 DEFAULT 2700 WITH STREAM;
DECLARE heaviest FLOAT64 DEFAULT 6300 WITH STREAM;
IMPORT MODULE steppers;
FROM one_row
|> SELECT FORMAT('ends %.0f %.0f', IFNULL(lightest, 0), IFNULL(heaviest, 0)) AS ends
|> AGGREGATE vconcat(
    steppers.range_stepper(lightest, &lightest, heaviest, &heaviest, 100, 2700, 6300, 'From', 'To', id => 'weights'),
    mark_text(x => value(0.5), y => value(0.5), text => ANY_VALUE(ends)),
) AS chart";
    let (root, mut project) = one_partition().await;
    write(root.path(), "modules/steppers.av.sql", module);
    project.reload_all().await.unwrap();
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    // A page gets the same held-key feedback as the native chart.
    let session = avenger_sql::bake::baked_session().unwrap();
    let encoded = encode(&queries).await;
    let decoded =
        avenger_query_graph::chart_graph::ChartGraph::decode(&encoded.bytes, &session.state())
            .unwrap();
    let page = avenger_chart::Chart::from_bytes(first_chart(&decoded).await).unwrap();
    let resolved = page.resolve();
    let knobs = resolved
        .tree
        .boxes
        .iter()
        .filter_map(|b| match b.node {
            avenger_chart::proto::node::Node::Component(c) => {
                c.scope.as_ref().filter(|s| s.type_name == "knob")
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(knobs.len(), 2);
    for knob in knobs {
        let keys = knob
            .activation_keys
            .iter()
            .map(String::as_str)
            .collect::<std::collections::BTreeSet<_>>();
        assert_eq!(
            keys,
            ["ArrowUp", "ArrowRight", "ArrowDown", "ArrowLeft"].into()
        );
    }
    let ends = |bytes: Vec<u8>| {
        let chart = avenger_chart::Chart::from_bytes(bytes).unwrap();
        (chart.tables().iter())
            .map(|table| {
                datafusion::arrow::util::pretty::pretty_format_batches(std::slice::from_ref(table))
                    .unwrap()
                    .to_string()
            })
            .find_map(|text| {
                let at = text.find("ends ")?;
                Some(text[at..].split(" |").next()?.trim().to_string())
            })
    };
    let key = |knob: &str, name: &str, at: i64| {
        frame(&[Event {
            ts: at * 16_667,
            ty: types::KEY_PRESS.to_string(),
            key: Some(name.to_string()),
            focused: Some(format!("weights.{knob}")),
            ..Event::default()
        }])
    };
    assert_eq!(
        ends(first_chart(&graph).await).as_deref(),
        Some("ends 2700 6300")
    );
    // Pressing ArrowLeft past `low` clamps immediately, so one ArrowRight moves to 2800.
    deliver_input(&graph, key("lo", "ArrowLeft", 80))
        .await
        .unwrap();
    deliver_input(&graph, key("lo", "ArrowLeft", 90))
        .await
        .unwrap();
    assert_eq!(
        ends(first_chart(&graph).await).as_deref(),
        Some("ends 2700 6300")
    );
    deliver_input(&graph, key("lo", "ArrowRight", 100))
        .await
        .unwrap();
    assert_eq!(
        ends(first_chart(&graph).await).as_deref(),
        Some("ends 2800 6300")
    );
    let click = Event {
        ts: 200 * 16_667,
        ty: types::CLICK.to_string(),
        px: Some(10.0),
        py: Some(10.0),
        mark_id: Some("weights.hi.down".to_string()),
        focused: Some("weights.hi".to_string()),
        instance: Some(0),
        plot_marks: vec![Some("weights.hi.down".to_string())],
        ..Event::default()
    };
    deliver_input(&graph, frame(&[click])).await.unwrap();
    assert_eq!(
        ends(first_chart(&graph).await).as_deref(),
        Some("ends 2800 6200")
    );
    deliver_input(&graph, key("hi", "ArrowLeft", 300))
        .await
        .unwrap();
    assert_eq!(
        ends(first_chart(&graph).await).as_deref(),
        Some("ends 2800 6100")
    );
    assert_eq!(graph.fallbacks(), Vec::<String>::new());
}

#[tokio::test]
async fn standard_crosshair_tracks_hover_and_toggles_pin_on_click() {
    use avenger_chart::events::{frame, types, Event};
    let text = "DECLARE cx FLOAT64 WITH STREAM;
DECLARE cy FLOAT64 WITH STREAM;
IMPORT MODULE avenger.tools;
FROM UNNEST([STRUCT(10.0 AS a, 20.0 AS b), STRUCT(50.0, 80.0)])
|> EXTEND FORMAT('at %s %s', IFNULL(FORMAT('%.1f', cx), 'none'), IFNULL(FORMAT('%.1f', cy), 'none')) AS readout
|> AGGREGATE vconcat(
    mark_symbol(
        x => a,
        y => b,
        tools => [tools.crosshair(&cx, &cy, id => 'inspect')],
    ),
    mark_text(
        x => value(0.5),
        y => value(0.5),
        text => ANY_VALUE(readout),
    ),
) AS chart";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    let readout = |bytes: Vec<u8>| {
        let chart = avenger_chart::Chart::from_bytes(bytes).unwrap();
        (chart.tables().iter())
            .map(|table| {
                datafusion::arrow::util::pretty::pretty_format_batches(std::slice::from_ref(table))
                    .unwrap()
                    .to_string()
            })
            .find_map(|table| {
                let at = table.find("at ")?;
                Some(table[at..].split(" |").next()?.trim().to_string())
            })
    };
    let mut seq = 0i64;
    let pointer = |seq: &mut i64, ty: &str, x: Option<f64>, y: Option<f64>| {
        *seq += 1;
        Event {
            ts: *seq * 16_667,
            ty: ty.to_string(),
            button: (ty == types::CLICK).then(|| "left".to_string()),
            px: x.map(|_| 100.0),
            py: y.map(|_| 100.0),
            plot_marks: match (x, y) {
                (Some(_), Some(_)) => vec![Some("inspect.probe".to_string())],
                _ => Vec::new(),
            },
            inverted_texts: match (x, y) {
                (Some(x), Some(y)) => vec![Some(format!("{x:?}")), Some(format!("{y:?}"))],
                _ => Vec::new(),
            },
            ..Event::default()
        }
    };

    // Initially inactive.
    assert_eq!(
        readout(first_chart(&graph).await).as_deref(),
        Some("at none none")
    );
    // Hover moves the crosshair live.
    deliver_input(
        &graph,
        frame(&[pointer(
            &mut seq,
            types::CURSOR_MOVED,
            Some(22.5),
            Some(45.0),
        )]),
    )
    .await
    .unwrap();
    assert_eq!(
        readout(first_chart(&graph).await).as_deref(),
        Some("at 22.5 45.0")
    );
    let reloaded =
        ChartQuery::chart_graph_of(&[project.run_chart(CHART, text).await.unwrap()]).unwrap();
    reload_graph(&graph, &reloaded).await;
    assert_eq!(
        readout(first_chart(&reloaded).await).as_deref(),
        Some("at none none")
    );
    // Leaving the plot clears an unpinned crosshair.
    deliver_input(
        &graph,
        frame(&[pointer(&mut seq, types::CURSOR_LEFT, None, None)]),
    )
    .await
    .unwrap();
    assert_eq!(
        readout(first_chart(&graph).await).as_deref(),
        Some("at none none")
    );
    // Left click pins at the clicked coordinate; moving or leaving keeps the pin.
    deliver_input(
        &graph,
        frame(&[pointer(&mut seq, types::CLICK, Some(30.0), Some(60.0))]),
    )
    .await
    .unwrap();
    assert_eq!(
        readout(first_chart(&graph).await).as_deref(),
        Some("at 30.0 60.0")
    );
    deliver_input(
        &graph,
        frame(&[pointer(
            &mut seq,
            types::CURSOR_MOVED,
            Some(40.0),
            Some(70.0),
        )]),
    )
    .await
    .unwrap();
    assert_eq!(
        readout(first_chart(&graph).await).as_deref(),
        Some("at 30.0 60.0")
    );
    deliver_input(
        &graph,
        frame(&[pointer(&mut seq, types::CURSOR_LEFT, None, None)]),
    )
    .await
    .unwrap();
    assert_eq!(
        readout(first_chart(&graph).await).as_deref(),
        Some("at 30.0 60.0")
    );
    // Second left click unpins and resumes live hover.
    deliver_input(
        &graph,
        frame(&[
            pointer(&mut seq, types::CURSOR_MOVED, Some(15.0), Some(25.0)),
            pointer(&mut seq, types::CLICK, Some(15.0), Some(25.0)),
        ]),
    )
    .await
    .unwrap();
    assert_eq!(
        readout(first_chart(&graph).await).as_deref(),
        Some("at 15.0 25.0")
    );
    deliver_input(
        &graph,
        frame(&[pointer(
            &mut seq,
            types::CURSOR_MOVED,
            Some(18.0),
            Some(28.0),
        )]),
    )
    .await
    .unwrap();
    assert_eq!(
        readout(first_chart(&graph).await).as_deref(),
        Some("at 18.0 28.0")
    );
    assert_eq!(graph.fallbacks(), Vec::<String>::new());
}

#[tokio::test]
async fn reloading_playback_keeps_the_deadline_and_ends_a_scrub() {
    use avenger_chart::events::{frame, types};
    let text = "DECLARE yr FLOAT64 DEFAULT 10 WITH STREAM;
        IMPORT MODULE avenger.controls;
        FROM UNNEST([10.0, 30.0]) AS col_yr
        |> AGGREGATE controls.playback(yr, &yr, col_yr, step => 5, every => 200, id => 'mass') AS chart";
    let (_root, project) = one_partition().await;
    let build = || async {
        ChartQuery::chart_graph_of(&[project.run_chart(CHART, text).await.unwrap()]).unwrap()
    };
    let mut e = SliderEvents::new([10.0, 30.0]);
    let old = build().await;
    deliver_input(&old, frame(&[e.key("Space", "mass")]))
        .await
        .unwrap();
    tick(&old, 1000).await;
    let playing = build().await;
    reload_graph(&old, &playing).await;
    assert_eq!(scheduled(&playing, "mass.ring"), ScalarValue::from(false));
    tick(&playing, 1199).await;
    assert_eq!(scheduled(&playing, "yr"), ScalarValue::from(10.0));
    tick(&playing, 1200).await;
    assert_eq!(scheduled(&playing, "yr"), ScalarValue::from(15.0));

    deliver_input(
        &playing,
        frame(&[
            e.press(17.0, "track"),
            e.pointer(types::CURSOR_MOVED, 22.0, Some("thumb")),
        ]),
    )
    .await
    .unwrap();
    assert_eq!(
        scheduled(&playing, "mass.dragging"),
        ScalarValue::from(true)
    );
    assert_eq!(scheduled(&playing, "mass.hovered").to_string(), "thumb");
    let paused = build().await;
    reload_graph(&playing, &paused).await;
    assert_eq!(
        scheduled(&paused, "mass.dragging"),
        ScalarValue::from(false)
    );
    assert_eq!(scheduled(&paused, "mass.hovered").to_string(), "");
    assert_eq!(scheduled(&paused, "mass.playing"), ScalarValue::from(false));
    deliver_input(&paused, frame(&[e.move_to(30.0), e.release(30.0)]))
        .await
        .unwrap();
    assert_eq!(scheduled(&paused, "yr"), ScalarValue::from(20.0));
    deliver_input(&paused, frame(&[e.key("ArrowRight", "mass")]))
        .await
        .unwrap();
    assert_eq!(scheduled(&paused, "yr"), ScalarValue::from(25.0));
}

#[tokio::test]
async fn standard_playback_scrubs_steps_and_ticks_with_loop_and_auto_pause() {
    use avenger_chart::events::{frame, types, Event};
    let make_script = |options: &str| {
        format!(
            "DECLARE yr FLOAT64 DEFAULT 10 WITH STREAM;
IMPORT MODULE avenger.controls;
FROM UNNEST([10.0, 30.0]) AS col_yr
|> EXTEND FORMAT('yr %.1f', yr) AS shown
|> AGGREGATE vconcat(
    controls.playback(yr, &yr, col_yr, {options}, id => 'play'),
    mark_text(x => value(0.5), y => value(0.5), text => ANY_VALUE(shown)),
) AS chart"
        )
    };
    let read_yr = |bytes: Vec<u8>| {
        let chart = avenger_chart::Chart::from_bytes(bytes).unwrap();
        (chart.tables().iter())
            .map(|table| {
                datafusion::arrow::util::pretty::pretty_format_batches(std::slice::from_ref(table))
                    .unwrap()
                    .to_string()
            })
            .find_map(|table| {
                let at = table.find("yr ")?;
                Some(table[at..].split(" |").next()?.trim().to_string())
            })
    };
    let make_events = |domain: [f64; 2]| {
        let seq = 0i64;
        let domains = move || {
            let d = domain.map(|end| Some(format!("{end:?}"))).to_vec();
            (vec![Some("play.track".to_string())], vec![Some(d), None])
        };
        let click = move |seq: &mut i64, mark: &str| {
            *seq += 1;
            let (domain_marks, domain_texts) = domains();
            Event {
                ts: *seq * 16_667,
                ty: types::CLICK.to_string(),
                button: Some("left".to_string()),
                px: Some(50.0),
                py: Some(20.0),
                mark_id: Some(format!("play.{mark}")),
                instance: Some(0),
                plot_marks: vec![Some("play.track".to_string())],
                inverted_texts: vec![Some("10.0".to_string()), Some("0.5".to_string())],
                domain_marks,
                domain_texts,
                ..Event::default()
            }
        };
        (seq, click)
    };

    // 1) Looping playback with column-fitted domain (no explicit `domain` argument).
    let (_root, project) = one_partition().await;
    let text = make_script("step => 5, every => 200, loop => TRUE");
    let queries = [project.run_chart(CHART, &text).await.unwrap()];
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    let (mut seq, click) = make_events([10.0, 30.0]);
    let domains = || {
        let d = [10.0_f64, 30.0]
            .map(|end| Some(format!("{end:?}")))
            .to_vec();
        (vec![Some("play.track".to_string())], vec![Some(d), None])
    };
    let key = |seq: &mut i64, name: &str| {
        *seq += 1;
        let (domain_marks, domain_texts) = domains();
        Event {
            ts: *seq * 16_667,
            ty: types::KEY_PRESS.to_string(),
            key: Some(name.to_string()),
            focused: Some("play".to_string()),
            domain_marks,
            domain_texts,
            ..Event::default()
        }
    };
    let track_event = |seq: &mut i64, ty: &str, x: f64, mark: Option<&str>| {
        *seq += 1;
        let (domain_marks, domain_texts) = domains();
        Event {
            ts: *seq * 16_667,
            ty: ty.to_string(),
            button: (ty != types::CURSOR_MOVED).then(|| "left".to_string()),
            px: Some(80.0),
            py: Some(20.0),
            mark_id: mark.map(|m| format!("play.{m}")),
            instance: mark.map(|_| 0),
            plot_marks: vec![Some("play.track".to_string())],
            inverted_texts: vec![Some(format!("{x:?}")), Some("0.5".to_string())],
            domain_marks,
            domain_texts,
            ..Event::default()
        }
    };

    assert_eq!(
        read_yr(first_chart(&graph).await).as_deref(),
        Some("yr 10.0")
    );
    // Timer is disabled while paused.
    assert!(!tick(&graph, 500).await);
    // Step buttons move by `step`.
    deliver_input(&graph, frame(&[click(&mut seq, "next")]))
        .await
        .unwrap();
    assert_eq!(
        read_yr(first_chart(&graph).await).as_deref(),
        Some("yr 15.0")
    );
    deliver_input(&graph, frame(&[click(&mut seq, "prev")]))
        .await
        .unwrap();
    assert_eq!(
        read_yr(first_chart(&graph).await).as_deref(),
        Some("yr 10.0")
    );
    // Play arms the timer on the next host frame; subsequent ticks advance and wrap past 30 back to 10.
    deliver_input(&graph, frame(&[click(&mut seq, "play")]))
        .await
        .unwrap();
    assert!(!tick(&graph, 1000).await);
    let expected = ["yr 15.0", "yr 20.0", "yr 25.0", "yr 30.0", "yr 10.0"];
    for (i, want) in expected.iter().enumerate() {
        assert!(tick(&graph, 1000 + (i as u64 + 1) * 200).await);
        assert_eq!(read_yr(first_chart(&graph).await).as_deref(), Some(*want));
    }
    // Space pauses playback.
    deliver_input(&graph, frame(&[key(&mut seq, "Space")]))
        .await
        .unwrap();
    assert_eq!(
        read_yr(first_chart(&graph).await).as_deref(),
        Some("yr 10.0")
    );
    assert!(!tick(&graph, 5000).await);
    // Drag on track snaps to nearest step; Escape cancels drag.
    deliver_input(
        &graph,
        frame(&[
            track_event(&mut seq, types::MOUSE_DOWN, 22.0, Some("track")),
            track_event(&mut seq, types::MOUSE_UP, 22.0, None),
        ]),
    )
    .await
    .unwrap();
    assert_eq!(
        read_yr(first_chart(&graph).await).as_deref(),
        Some("yr 20.0")
    );
    deliver_input(
        &graph,
        frame(&[
            track_event(&mut seq, types::MOUSE_DOWN, 29.0, Some("track")),
            key(&mut seq, "Escape"),
            track_event(&mut seq, types::MOUSE_UP, 29.0, None),
        ]),
    )
    .await
    .unwrap();
    assert_eq!(
        read_yr(first_chart(&graph).await).as_deref(),
        Some("yr 20.0")
    );
    // Home / End / Arrow keys.
    deliver_input(&graph, frame(&[key(&mut seq, "End")]))
        .await
        .unwrap();
    assert_eq!(
        read_yr(first_chart(&graph).await).as_deref(),
        Some("yr 30.0")
    );
    deliver_input(&graph, frame(&[key(&mut seq, "Home")]))
        .await
        .unwrap();
    assert_eq!(
        read_yr(first_chart(&graph).await).as_deref(),
        Some("yr 10.0")
    );
    assert_eq!(graph.fallbacks(), Vec::<String>::new());

    // 2) Non-looping playback pauses at the end and restarts from `low` on the next Play click.
    let text_once = make_script("step => 10, domain => [10.0, 30.0], every => 200, loop => FALSE");
    let queries_once = [project.run_chart(CHART, &text_once).await.unwrap()];
    let graph_once = ChartQuery::chart_graph_of(&queries_once).unwrap();
    let (mut seq2, click2) = make_events([10.0, 30.0]);
    deliver_input(&graph_once, frame(&[click2(&mut seq2, "play")]))
        .await
        .unwrap();
    assert!(!tick(&graph_once, 100).await);
    assert!(tick(&graph_once, 300).await);
    assert_eq!(
        read_yr(first_chart(&graph_once).await).as_deref(),
        Some("yr 20.0")
    );
    assert!(tick(&graph_once, 500).await);
    assert_eq!(
        read_yr(first_chart(&graph_once).await).as_deref(),
        Some("yr 30.0")
    );
    // Auto-paused at 30: timer no longer fires.
    assert!(!tick(&graph_once, 900).await);
    // Clicking Play while parked at 30 restarts at 10 and resumes playing.
    deliver_input(&graph_once, frame(&[click2(&mut seq2, "play")]))
        .await
        .unwrap();
    assert_eq!(
        read_yr(first_chart(&graph_once).await).as_deref(),
        Some("yr 10.0")
    );
    assert!(!tick(&graph_once, 1000).await);
    assert!(tick(&graph_once, 1200).await);
    assert_eq!(
        read_yr(first_chart(&graph_once).await).as_deref(),
        Some("yr 20.0")
    );
    assert_eq!(graph_once.fallbacks(), Vec::<String>::new());
}

#[tokio::test]
async fn input_changes_replace_rows_in_statement_order_without_a_timer() {
    let (_root, project) = one_partition().await;
    let text = "IMPORT MODULE fixture.*; IMPORT MODULE avenger.controls.text_input;
        DECLARE bins STRING DEFAULT '4' WITH STREAM;
        CREATE TABLE fixed AS (FROM host |> AGGREGATE SUM(v) AS total);
        CREATE TABLE a AS (FROM fixed |> SELECT total+CAST(bins AS INT64) AS n);
        CREATE TABLE b AS (FROM a |> SELECT n*2 AS x);
        FROM b;
        FROM one_row |> SELECT text_input(bins, &bins, id => 'bins') AS controls";
    let parts = query_parts(text);
    let queries = project
        .run_parts(CHART, text, &parts, &Overrides::new())
        .await
        .unwrap();
    let encoded = encode(&queries).await;
    let output = Path::new(env!("CARGO_MANIFEST_DIR")).join("../avenger-query-graph/tests/output");
    std::fs::create_dir_all(&output).unwrap();
    std::fs::write(output.join("held.graph"), &encoded.bytes).unwrap();
    let file = avenger_query_graph::proto::ChartGraphFile::from_bytes(&encoded.bytes).unwrap();
    assert_eq!(
        file.scheduled
            .iter()
            .map(|s| s.name.as_str())
            .collect::<Vec<_>>(),
        ["a", "b"]
    );
    assert!(file
        .scheduled
        .iter()
        .all(|s| s.on_change && s.plan.is_some() && s.first_ipc.is_some()));
    for graph in three_graphs(&queries).await {
        assert_eq!(graph.next_tick(), None);
        let mut first = None;
        for (step, n) in [4i64, 8, 4].into_iter().enumerate() {
            if step > 0 {
                deliver_input(&graph, text_edit("bins", &n.to_string()))
                    .await
                    .unwrap();
            }
            let batches = graph
                .run(&Default::default(), &Default::default(), None)
                .await
                .unwrap();
            let x = ScalarValue::try_from_array(batches[0][0].column(0), 0).unwrap();
            let ScalarValue::Int64(Some(x)) = x else {
                panic!("{x:?}")
            };
            assert_eq!(x, *first.get_or_insert(x) + (n - 4) * 2);
        }
    }
}

#[tokio::test]
async fn a_baked_table_keeps_its_initial_draw_until_its_own_input_changes() {
    use avenger_query_graph::chart_graph::ChartGraph;
    async fn draw(
        graph: &ChartGraph,
        bins: i64,
        other: i64,
        emit: bool,
    ) -> (ScalarValue, ScalarValue) {
        if emit {
            deliver_input(graph, text_edit("bins", &bins.to_string()))
                .await
                .unwrap();
            deliver_input(graph, text_edit("other", &other.to_string()))
                .await
                .unwrap();
        }
        let rows = graph
            .run(&Default::default(), &Default::default(), None)
            .await
            .unwrap();
        let get = |i| ScalarValue::try_from_array(rows[0][0].column(i), 0).unwrap();
        assert_eq!(get(2), ScalarValue::Int64(Some(other)));
        assert_eq!(get(3), ScalarValue::Int64(Some(bins)));
        (get(0), get(1))
    }

    let (_root, project) = one_partition().await;
    let text = "IMPORT MODULE avenger.controls.text_input;
                DECLARE bins STRING DEFAULT '4' WITH STREAM;
                DECLARE other STRING DEFAULT '4' WITH STREAM;
                CREATE TABLE fixed AS (FROM one_row |> SELECT RAND() AS original);
                CREATE TABLE changing AS (FROM fixed |> SELECT original, RAND() AS draw, CAST(bins AS INT64) AS n);
                FROM changing |> SELECT original, draw, CAST(other AS INT64) AS unrelated, n;
                FROM one_row |> SELECT text_input(bins, &bins, id => 'bins') AS controls;
                FROM one_row |> SELECT text_input(other, &other, id => 'other') AS controls";
    let parts = query_parts(text);
    let queries = project
        .run_parts(CHART, text, &parts, &Overrides::new())
        .await
        .unwrap();
    let graphs = three_graphs(&queries).await;
    // Baking starts a fresh graph with its own random draws. Compare the
    // baked and decoded graphs to the exact rows shipped for the first draw.
    let encoded = graphs[1].encode().await.unwrap();
    let file = avenger_query_graph::proto::ChartGraphFile::from_bytes(&encoded.bytes).unwrap();
    let ipc = &file.charts[0].first.as_ref().unwrap().ipc;
    let batch = datafusion::arrow::ipc::reader::StreamReader::try_new(ipc.as_slice(), None)
        .unwrap()
        .next()
        .unwrap()
        .unwrap();
    let saved = |i| ScalarValue::try_from_array(batch.column(i), 0).unwrap();
    for (index, graph) in graphs.iter().enumerate() {
        let first = if index == 0 {
            draw(graph, 4, 4, false).await
        } else {
            (saved(0), saved(1))
        };
        assert_eq!(draw(graph, 4, 6, true).await, first, "graph {index}");
        let changed = draw(graph, 8, 6, true).await;
        assert_eq!(changed.0, first.0);
        assert_eq!(draw(graph, 8, 4, true).await, changed);
    }
    // Re-encoding an interactive graph must describe the original draw.
    let moved = graphs[1].encode().await.unwrap();
    let after = avenger_query_graph::proto::ChartGraphFile::from_bytes(&moved.bytes).unwrap();
    assert_eq!(after.scheduled[0].first_ipc, file.scheduled[0].first_ipc);
}

#[tokio::test]
async fn a_volatile_table_keeps_its_rows_for_all_readers_and_repeated_runs() {
    let (_root, project) = one_partition().await;
    let text = "CREATE TABLE r AS (FROM one_row |> SELECT RAND() AS n);
                FROM r AS a JOIN r AS b ON a.n = b.n |> SELECT a.n AS n";
    let query = project.run_chart(CHART, text).await.unwrap();
    let encoded = encode(std::slice::from_ref(&query)).await;
    let file = avenger_query_graph::proto::ChartGraphFile::from_bytes(&encoded.bytes).unwrap();
    assert!(file.tables.is_empty() && file.scheduled.is_empty());
    assert_eq!(encoded.plans, 0);
    let graphs = three_graphs(&[query]).await;
    for graph in &graphs {
        let first = first_rows(graph).await;
        assert!(first.contains("0."), "{first}");
        assert_eq!(first, first_rows(graph).await);
    }
    assert_eq!(first_rows(&graphs[1]).await, first_rows(&graphs[2]).await);
}

#[tokio::test]
async fn a_selection_read_only_in_a_table_invalidates_its_readers() {
    check_selection_change(
        "CREATE TABLE counted AS (FROM selected_rows |> AGGREGATE COUNT(*) AS n);",
    )
    .await;
}

#[tokio::test]
async fn a_selection_change_reaches_an_assignment_between_two_tables() {
    check_selection_change(
        "SET total = (FROM selected_rows |> AGGREGATE COUNT(*));
        CREATE TABLE counted AS (FROM one_row |> SELECT total AS n);",
    )
    .await;
}

async fn check_selection_change(definition: &str) {
    let (_root, project) = one_partition().await;
    let query = project
        .run_chart(
            CHART,
            &format!(
                "IMPORT MODULE fixture.*; DECLARE brush SELECTION;
        DECLARE total INT64;
        CREATE TABLE selected_rows AS (FROM host |> WHERE brush);
        {definition}
        FROM counted"
            ),
        )
        .await
        .unwrap();
    assert!(query.reads().contains("brush"));
    let graphs = three_graphs(std::slice::from_ref(&query)).await;
    let mut selected = query.clone();
    for (low, high, n) in [(1, 1, 1), (1, 3, 3), (1, 1, 1)] {
        let clauses = std::collections::BTreeMap::from([("brush".to_string(), brushed(low, high))]);
        selected = selected.with_clauses(&clauses).await.unwrap();
        let expected = table("n", &[&n.to_string()]);
        assert_eq!(
            pretty_format_batches(&selected.collect().await.unwrap())
                .unwrap()
                .to_string(),
            expected
        );
        for graph in &graphs {
            assert!(graph.reads().contains("brush"));
            let batches = graph
                .run(&clauses, &Default::default(), None)
                .await
                .unwrap();
            assert_eq!(
                pretty_format_batches(&batches[0]).unwrap().to_string(),
                expected
            );
        }
    }
}

#[tokio::test]
async fn a_table_above_a_timer_reads_its_previous_rows_after_baking() {
    let (_root, project) = one_partition().await;
    let text = "CREATE TABLE prior_rows AS (
                    FROM avenger.previous.steps |> AGGREGATE COUNT(*) AS total
                );
                CREATE TABLE steps (n INT64) OPTIONS (every = 1000) AS (
                    FROM one_row |> SELECT 3 AS n
                );
                FROM prior_rows";
    let query = project.run_chart(CHART, text).await.unwrap();
    for graph in three_graphs(&[query]).await {
        tick(&graph, 0).await;
        tick(&graph, 1000).await;
        assert_eq!(first_rows(&graph).await, table("total", &["0"]));
        tick(&graph, 2000).await;
        assert_eq!(first_rows(&graph).await, table("total", &["1"]));
        assert!(graph.fallbacks().is_empty());
    }
}

#[tokio::test]
async fn linked_outputs_share_one_volatile_result_at_its_statement() {
    let (_root, project) = one_partition().await;
    let text = "DECLARE x INT64 DEFAULT 0;
                DECLARE y INT64 DEFAULT 0;
                SET x = 7;
                CREATE TABLE saved AS (FROM one_row |> SELECT x AS was, RAND() AS sample);
                SET y = x + 6;";
    let mut queries = Vec::new();
    for query in [
        "FROM one_row |> SELECT y AS later",
        "FROM saved",
        "FROM saved |> SELECT sample",
    ] {
        queries.push(
            project
                .run_chart(CHART, &format!("{text} {query}"))
                .await
                .unwrap(),
        );
    }
    for graph in three_graphs(&queries).await {
        let mut last = None;
        for at in [0, 1000] {
            tick(&graph, at).await;
            let rows = graph
                .run(&Default::default(), &Default::default(), None)
                .await
                .unwrap();
            let scalar = |output: usize, column: usize| {
                ScalarValue::try_from_array(rows[output][0].column(column), 0).unwrap()
            };
            assert_eq!(scalar(0, 0), ScalarValue::Int64(Some(13)));
            assert_eq!(scalar(1, 0), ScalarValue::Int64(Some(7)));
            assert_eq!(scalar(1, 1), scalar(2, 0));
            assert_eq!(scalar(1, 1), *last.get_or_insert_with(|| scalar(1, 1)));
        }
    }
}

#[tokio::test]
async fn a_failed_table_run_does_not_install_the_failed_inputs() {
    let (_root, project) = one_partition().await;
    let text = "IMPORT MODULE avenger.controls.text_input;
              DECLARE bins STRING DEFAULT '4' WITH STREAM;
              CREATE TABLE results AS (FROM one_row |> SELECT DIV(12, CAST(bins AS INT64)) AS value);
              FROM results;
              FROM one_row |> SELECT text_input(bins, &bins, id => 'bins') AS controls";
    let parts = query_parts(text);
    let queries = project
        .run_parts(CHART, text, &parts, &Overrides::new())
        .await
        .unwrap();
    for graph in three_graphs(&queries).await {
        for (step, bins) in [4, 0, 0, 3, 4].into_iter().enumerate() {
            if step > 0 {
                let res = deliver_input(&graph, text_edit("bins", &bins.to_string())).await;
                if bins == 0 {
                    assert!(res.is_err());
                    continue;
                }
                res.unwrap();
            }
            let rows = graph
                .run(&Default::default(), &Default::default(), None)
                .await
                .unwrap();
            assert_eq!(
                ScalarValue::try_from_array(rows[0][0].column(0), 0).unwrap(),
                ScalarValue::Int64(Some(12 / bins))
            );
        }
    }
}

#[tokio::test]
async fn a_file_change_refreshes_only_tables_that_read_the_changed_rows() {
    let (root, project, _) = project().await;
    let text="IMPORT MODULE geo.*; CREATE TABLE local_regions AS (FROM regions |> SELECT region);
              CREATE TABLE sample AS (FROM local_regions |> AGGREGATE COUNT(*) AS count_regions |> EXTEND RAND() AS draw);
              FROM sample";
    let graph = project
        .run_chart(CHART, text)
        .await
        .unwrap()
        .chart_graph()
        .unwrap();
    let original = first_rows(&graph).await;
    assert_eq!(original, first_rows(&graph).await);
    write(
        root.path(),
        "data/regions.csv",
        "region,name\neast,Eastern\nwest,West\n",
    );
    assert_eq!(original, first_rows(&graph).await);
    write(
        root.path(),
        "data/regions.csv",
        "region,name\neast,Eastern\nwest,West\nnorth,North\n",
    );
    let rows = graph
        .run(&Default::default(), &Default::default(), None)
        .await
        .unwrap();
    assert_eq!(
        ScalarValue::try_from_array(rows[0][0].column(0), 0).unwrap(),
        ScalarValue::from(3_i64)
    );
}

#[tokio::test]
async fn wheel_travel_accumulates_live_and_in_a_baked_graph() {
    use avenger_chart::events::{frame, types, Event};
    let text = "DECLARE dy FLOAT64 DEFAULT 0.0;
                SET dy = (FROM STREAM_NEW(avenger.events)
                          |> AGGREGATE IFNULL(SUM(wheel_y), 0.0)) OPTIONS (every = 500);
                DECLARE total FLOAT64 DEFAULT 0;
                SET total = avenger.previous.total + (FROM STREAM_NEW(avenger.events) |> WHERE type='mouse_wheel' AND NOT shift |> AGGREGATE IFNULL(SUM(wheel_x),0.0));
                FROM one_row
                |> SELECT CAST(4 * total AS INT64) AS quarters, CAST(4 * dy AS INT64) AS recent";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let expected = |row| table("quarters,recent", &[row]);
    for graph in three_graphs(&queries).await {
        assert_eq!(first_rows(&graph).await, expected("0,0"));
        tick(&graph, 0).await;
        for (at, x, y, shift, before, after) in [
            (500, -0.5, 1.0, false, "-2,0", "-2,4"),
            (1000, 1.0, 0.5, true, "-2,4", "-2,2"),
            (1500, 0.25, -0.25, false, "-1,2", "-1,-1"),
        ] {
            graph
                .update(
                    vec![frame(&[Event {
                        ty: types::MOUSE_WHEEL.into(),
                        wheel_x: Some(x),
                        wheel_y: Some(y),
                        shift,
                        ..Default::default()
                    }])],
                    None,
                    false,
                    &Default::default(),
                    &Default::default(),
                )
                .await
                .unwrap();
            assert_eq!(first_rows(&graph).await, expected(before));
            tick(&graph, at).await;
            assert_eq!(first_rows(&graph).await, expected(after));
        }
        tick(&graph, 2000).await;
        assert_eq!(first_rows(&graph).await, expected("-1,0"));
        assert!(graph.fallbacks().is_empty());
    }
}

#[tokio::test]
async fn scheduled_struct_updates_generate_a_fresh_uuid_in_each_graph() {
    let text = "DECLARE state STRUCT<id STRING, fp INT64> DEFAULT ('hello world', 0);
SET state = REPLACE_FIELDS(avenger.previous.state, GENERATE_UUID() AS id, FARM_FINGERPRINT(avenger.previous.state.id) AS fp)
    OPTIONS (every = 1000);
FROM one_row |> SELECT state.id AS id, state.fp AS fp";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for graph in three_graphs(&queries).await.iter() {
        let read = || async {
            let batches = graph
                .run(&Default::default(), &Default::default(), None)
                .await
                .unwrap();
            let row = &batches[0][0];
            (
                ScalarValue::try_from_array(row.column(0), 0)
                    .unwrap()
                    .to_string(),
                ScalarValue::try_from_array(row.column(1), 0).unwrap(),
            )
        };
        assert_eq!(read().await.0, "hello world");
        assert!(!tick(graph, 0).await);
        assert!(tick(graph, 1000).await);
        let first = read().await;
        assert_eq!(first.0.len(), 36);
        assert_eq!(first.1, ScalarValue::from(6381520714923946011_i64));
        assert_eq!(read().await, first);
        assert!(tick(graph, 2000).await);
        let second = read().await;
        assert_eq!(second.0.len(), 36);
        assert_ne!(first.0, second.0);
        assert_ne!(first.1, second.1);
        assert!(graph.fallbacks().is_empty());
    }
}

#[tokio::test]
async fn text_input_binds_both_variables_in_a_live_or_saved_graph() {
    use avenger_chart::events::{frame, types, Event};
    let (_root, project) = one_partition().await;
    let head = "IMPORT MODULE avenger.controls.*;
                CREATE STREAM submits (value STRING);
                DECLARE guess STRING DEFAULT '' WITH STREAM;
                DECLARE attempts INT64 DEFAULT 0;
                SET attempts = STREAM_REDUCE(submits, avenger.previous.attempts, (s, _) -> s + 1);";
    let field =
        "text_input(guess, &guess, on_submit => &submits, update => 'submit', id => 'field')";
    let label = |expr: &str| format!("mark_text(x => value(0.5), y => value(0.5), text => {expr})");
    let both = label("CONCAT(guess, CAST(attempts AS STRING))");
    for cells in [
        vec![
            field.to_owned(),
            label("guess"),
            label("CAST(attempts AS STRING)"),
        ],
        vec![format!("hconcat({field},{both})")],
    ] {
        let statements: Vec<_> = cells
            .iter()
            .map(|expr| {
                if expr == field {
                    format!("FROM one_row |> SELECT {expr} AS chart")
                } else {
                    format!("FROM one_row |> AGGREGATE {expr} AS chart")
                }
            })
            .collect();
        let script = format!("{head} {}", statements.join(";\n"));
        let parts = query_parts(&script);
        let queries = project
            .run_parts(CHART, &script, &parts, &Overrides::new())
            .await
            .unwrap();
        let graphs = three_graphs(&queries).await;
        if queries.len() == 3 {
            let output =
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../avenger-query-graph/tests/output");
            std::fs::create_dir_all(&output).unwrap();
            std::fs::write(
                output.join("text-input.graph"),
                graphs[1].encode().await.unwrap().bytes,
            )
            .unwrap();
        }
        let initial = native_charts(&queries).await;
        for graph in graphs {
            assert_eq!(scheduled(&graph, "attempts"), ScalarValue::from(0_i64));
            let mut previous = initial.clone();
            for n in [1_i64, 2, 3] {
                let submit = frame(&[Event {
                    ty: types::SUBMIT.into(),
                    mark_id: Some("field.editor".into()),
                    key_texts: vec![Some("apple".into())],
                    ..Default::default()
                }]);
                deliver_input(&graph, submit).await.unwrap();
                assert_eq!(scheduled(&graph, "attempts"), ScalarValue::from(n));
                let result = graph
                    .run(&Default::default(), &Default::default(), None)
                    .await
                    .unwrap();
                let now: Vec<_> = result.iter().map(|b| chart_bytes(b)).collect();
                assert_ne!(now.last(), previous.last());
                if now.len() == 3 {
                    assert_eq!(!charts_equivalent(&now[1], &previous[1]), n == 1);
                }
                previous = now;
            }
        }
    }
}

#[tokio::test]
async fn text_input_in_a_form_and_a_lifted_guide_survives_baking() {
    use avenger_chart::proto::node::Node;
    let (_root, project) = one_partition().await;
    for body in [
        "FROM one_row |> SELECT layout(item(text_input(search, &search, id => 'query', title => '', classes => ['filter']), flex_grow => 1), checkbox(exact, &exact, label => 'Exact')) AS chart",
        "FROM UNNEST([1,2,3]) AS n |> WHERE FALSE |> AGGREGATE mark_bar(x => bin(n), y => COUNT(*), controls => [text_input(search, &search, id => 'query', classes => ['filter'])]) AS chart"
    ] {
        let sql=format!("IMPORT MODULE avenger.controls.*; DECLARE search STRING DEFAULT '' WITH STREAM; DECLARE exact BOOL DEFAULT FALSE WITH STREAM; {body}");
        let query=project.run_chart(CHART,&sql).await.unwrap();
        for graph in three_graphs(&[query]).await {
            let chart=avenger_chart::Chart::from_bytes(first_chart(&graph).await).unwrap();
            let resolved=chart.resolve();
            let inputs: Vec<_> = resolved
                .tree
                .boxes
                .iter()
                .filter(|b| matches!(b.node, Node::Layout(l) if l.text_input.is_some()))
                .collect();
            assert_eq!(inputs.len(), 1);
            let scope=resolved.tree.boxes.iter().find_map(|b|match b.node{
                Node::Component(c)=>c.scope.as_ref().filter(|s|s.id=="query"),_=>None
            }).unwrap();
            assert_eq!(scope.module.as_deref(),Some("avenger.controls"));
            assert_eq!(scope.type_name,"text_input");
            assert_eq!(scope.classes,["filter"]);
        }
    }
}

#[tokio::test]
async fn input_driven_previous_reads_never_schedule_work() {
    let text = "IMPORT MODULE fixture.*;
        DECLARE x, delta, runs, initial INT64 DEFAULT 0;
        SET x = avenger.previous.x + (FROM STREAM_NEW(avenger.events) |> WHERE type='click' |> AGGREGATE COUNT(*));
        SET (delta, runs) = (x - avenger.previous.x, avenger.previous.runs + 1);
        SET initial = avenger.previous.x;
        FROM host |> WHERE v <= x + delta + runs + initial |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for graph in three_graphs(&queries).await {
        assert!(graph.has_input_statements());
        assert_eq!(graph.next_tick(), None);
        let state = || ["x", "delta", "runs", "initial"].map(|name| scheduled(&graph, name));
        first_chart(&graph).await;
        assert_eq!(state(), [0_i64, 0, 1, 0].map(ScalarValue::from));
        let frames = clicks(&["a"]);
        for (batch, expected) in [
            (vec![frames[2].clone()], [1_i64, 1, 2, 0]),
            (vec![frames[0].clone()], [1, 1, 2, 0]),
            (frames.clone(), [3, 2, 3, 0]),
        ] {
            graph
                .update(batch, None, true, &Default::default(), &Default::default())
                .await
                .unwrap();
            assert_eq!(state(), expected.map(ScalarValue::from));
            first_chart(&graph).await;
            assert!(!tick(&graph, 100).await);
            assert_eq!(state(), expected.map(ScalarValue::from));
        }
    }
}

#[tokio::test]
async fn input_driven_tables_use_the_same_snapshot_as_later_writers() {
    let text = "IMPORT MODULE fixture.*;
        DECLARE started BOOL DEFAULT FALSE;
        DECLARE n INT64 DEFAULT 0;
        CREATE TABLE items (i INT64) AS (
            FROM avenger.previous.items
            |> UNION ALL (FROM one_row |> WHERE NOT avenger.previous.started |> SELECT 1 AS i)
            |> UNION ALL (FROM STREAM_NEW(avenger.events) |> WHERE type='click' |> SELECT 2 AS i)
        );
        SET n = (FROM items |> AGGREGATE COUNT(*)) + 0 * avenger.previous.n;
        SET started = TRUE;
        FROM host |> WHERE v <= n |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for graph in three_graphs(&queries).await {
        first_chart(&graph).await;
        assert_eq!(scheduled(&graph, "n"), ScalarValue::from(1_i64));
        assert_eq!(graph.next_tick(), None);
        for n in [2_i64, 3] {
            assert!(graph
                .update(
                    clicks(&[]),
                    None,
                    true,
                    &Default::default(),
                    &Default::default()
                )
                .await
                .unwrap());
            assert_eq!(scheduled(&graph, "n"), ScalarValue::from(n));
        }
    }
}

#[tokio::test]
async fn input_driven_reload_adopts_state_once_and_detects_an_edited_definition() {
    let text = "IMPORT MODULE fixture.*;
        DECLARE n INT64 DEFAULT 0;
        SET n = avenger.previous.n + 1;
        FROM host |> WHERE v <= n |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart";
    let (_root, project) = one_partition().await;
    let mut kept = Default::default();
    for (step, expected) in [(1, 1_i64), (1, 1), (2, 3)] {
        let sql = text.replace("+ 1", &format!("+ {step}"));
        let queries = [project.run_chart(CHART, &sql).await.unwrap()];
        let graph = ChartQuery::chart_graph_of(&queries).unwrap();
        graph.set_scheduled(&kept).await;
        first_chart(&graph).await;
        assert_eq!(scheduled(&graph, "n"), ScalarValue::from(expected));
        kept = graph.scheduled().await;
    }
}

#[tokio::test]
async fn input_driven_mixed_clocks_only_advance_on_their_own_dependencies() {
    let text = "IMPORT MODULE fixture.*;
        DECLARE time_step, n, old_time, total INT64 DEFAULT 0;
        SET time_step = avenger.previous.time_step + 1 OPTIONS(every=100);
        SET n = avenger.previous.n + (FROM STREAM_NEW(avenger.events) |> AGGREGATE COUNT(*));
        SET old_time = avenger.previous.time_step + 0 * n + 0 * avenger.previous.old_time;
        SET total = time_step + avenger.previous.total;
        FROM host |> WHERE v <= n + total + old_time |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for graph in three_graphs(&queries).await {
        tick(&graph, 0).await;
        tick(&graph, 100).await;
        for i in [1_i64, 2] {
            graph
                .update(
                    clicks(&[]),
                    None,
                    true,
                    &Default::default(),
                    &Default::default(),
                )
                .await
                .unwrap();
            assert_eq!(scheduled(&graph, "total"), ScalarValue::from(1_i64));
            assert_eq!(scheduled(&graph, "old_time"), ScalarValue::from(0_i64));
            assert_eq!(scheduled(&graph, "n"), ScalarValue::from(i));
        }
        tick(&graph, 200).await;
        assert_eq!(scheduled(&graph, "total"), ScalarValue::from(3_i64));
        assert_eq!(scheduled(&graph, "n"), ScalarValue::from(2_i64));
    }
}

#[tokio::test]
async fn input_driven_failure_retries_unread_events_without_replaying_the_prefix() {
    let text = "DECLARE a, b, c INT64 DEFAULT 0;
        SET a=avenger.previous.a+(FROM STREAM_NEW(avenger.events) |> AGGREGATE COUNT(*));
        SET b=avenger.previous.b+(FROM STREAM_NEW(avenger.events) |> AGGREGATE COUNT(*))+DIV(4,1-a);
        SET c=avenger.previous.c+(FROM STREAM_NEW(avenger.events) |> AGGREGATE COUNT(*));
        FROM one_row |> SELECT a,b,c";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for graph in three_graphs(&queries).await {
        first_rows(&graph).await;
        let state = || ["a", "b", "c"].map(|name| scheduled(&graph, name));
        for i in 1..=2 {
            let result = graph
                .update(
                    clicks(&[]),
                    None,
                    true,
                    &Default::default(),
                    &Default::default(),
                )
                .await;
            if i == 1 {
                assert!(result.is_err());
                assert_eq!(state(), [1_i64, 4, 0].map(ScalarValue::from));
                // A quiet poll retries the failed reader without replaying A.
                assert!(graph
                    .advance(None, false, &Default::default(), &Default::default())
                    .await
                    .is_err());
                assert_eq!(state(), [1_i64, 4, 0].map(ScalarValue::from));
            } else {
                assert!(result.unwrap());
                assert_eq!(state(), [2_i64, 2, 2].map(ScalarValue::from));
            }
        }
    }
}

#[tokio::test]
async fn input_driven_widget_changes_skip_equal_intermediates_and_supply_empty_deltas() {
    let text = "IMPORT MODULE fixture.*;
        IMPORT MODULE avenger.controls.text_input;
        DECLARE least STRING DEFAULT '0' WITH STREAM;
        DECLARE bucket, runs, last_delta INT64 DEFAULT 0;
        CREATE STREAM click_stream AS (FROM avenger.events |> WHERE type = 'click');
        SET bucket=DIV(CAST(least AS INT64),2);
        SET (runs,last_delta)=(avenger.previous.runs+1+bucket,(FROM STREAM_NEW(click_stream) |> AGGREGATE COUNT(*)));
        FROM one_row |> SELECT text_input(least, &least, id => 'least') AS controls;
        FROM one_row |> SELECT runs,last_delta";
    let (_root, project) = one_partition().await;
    let parts = query_parts(text);
    let queries = project
        .run_parts(CHART, text, &parts, &Overrides::new())
        .await
        .unwrap();
    for graph in three_graphs(&queries).await {
        first_rows(&graph).await;
        for (i, runs, delta) in [(0_i64, 2_i64, 1_i64), (1, 2, 1), (2, 4, 0), (3, 4, 0)] {
            let delivery = if i == 0 {
                clicks(&[])
            } else {
                vec![text_edit("least", &i.to_string())]
            };
            graph
                .update(
                    delivery,
                    None,
                    true,
                    &Default::default(),
                    &Default::default(),
                )
                .await
                .unwrap();
            assert_eq!(scheduled(&graph, "runs"), ScalarValue::from(runs));
            assert_eq!(scheduled(&graph, "last_delta"), ScalarValue::from(delta));
        }
    }
}

#[tokio::test]
async fn input_driven_component_instances_keep_independent_cursors() {
    let text="IMPORT MODULE fixture.*;
        DECLARE a INT64 WITH STREAM;
        DECLARE b INT64 WITH STREAM;
        CREATE COMPONENT ticker(OUT on_tick STREAM (value INT64), step INT64 NOT AGGREGATE) BEGIN
          DECLARE k INT64 DEFAULT 0;
          CREATE STREAM presses AS (FROM avenger.events |> WHERE type='click');
          SET k=avenger.previous.k + step * (FROM STREAM_NEW(presses) |> AGGREGATE COUNT(*));
          INSERT INTO on_tick FROM STREAM_NEW(STREAM_CHANGES(k)) |> SELECT value;
          FROM one_row |> AGGREGATE mark_text(x=>value(0.5),y=>value(0.5),text=>CAST(k AS STRING)) AS chart;
        END;
        FROM host |> WHERE v <= IFNULL(a,0)+IFNULL(b,0)
        |> AGGREGATE vconcat(ticker(&a,1,id=>'one'), ticker(&b,10,id=>'two'),mark_bar(x=>k,y=>SUM(v))) AS chart";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for graph in three_graphs(&queries).await {
        first_chart(&graph).await;
        graph
            .update(
                clicks(&[]),
                None,
                true,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        assert_eq!(scheduled(&graph, "one.k"), ScalarValue::from(1_i64));
        assert_eq!(scheduled(&graph, "two.k"), ScalarValue::from(10_i64));
    }
}

#[tokio::test]
async fn a_timer_samples_the_last_committed_input_even_without_a_new_gesture() {
    let text = "DECLARE x, sampled, fast INT64 DEFAULT 0;
        SET x=avenger.previous.x+(FROM STREAM_NEW(avenger.events) |> AGGREGATE COUNT(*));
        SET fast=avenger.previous.fast+1 OPTIONS(every=50);
        SET sampled=avenger.previous.x OPTIONS(every=100);
        FROM one_row |> SELECT x,sampled,fast,avenger.previous.x AS old_x";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for graph in three_graphs(&queries).await {
        tick(&graph, 0).await;
        graph
            .update(
                clicks(&[]),
                None,
                true,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        tick(&graph, 50).await;
        assert_eq!(
            first_rows(&graph).await,
            table("x,sampled,fast,old_x", &["1,0,1,0"])
        );
        tick(&graph, 100).await;
        assert_eq!(scheduled(&graph, "sampled"), ScalarValue::from(1_i64));
    }
}

#[tokio::test]
async fn input_driven_reload_detects_changes_to_a_current_table() {
    let (_root, project) = one_partition().await;
    let mut kept = Default::default();
    for (value, expected) in [(1, 1_i64), (1, 1), (2, 3)] {
        let sql = format!(
            "DECLARE n INT64 DEFAULT 0;
            CREATE TABLE source_values AS (FROM one_row |> SELECT {value} AS v);
            SET n=avenger.previous.n+(FROM source_values |> AGGREGATE MAX(v));
            FROM one_row |> SELECT n"
        );
        let queries = [project.run_chart(CHART, &sql).await.unwrap()];
        let graph = ChartQuery::chart_graph_of(&queries).unwrap();
        graph.set_scheduled(&kept).await;
        first_rows(&graph).await;
        assert_eq!(scheduled(&graph, "n"), ScalarValue::from(expected));
        kept = graph.scheduled().await;
    }
}

#[tokio::test]
async fn input_driven_snapshot_survives_unrelated_updates_and_reload() {
    let text = "DECLARE x INT64 DEFAULT 0;
        SET x=avenger.previous.x+1;
        FROM one_row |> SELECT x, avenger.previous.x AS old_x";
    let (_root, project) = one_partition().await;
    let mut kept = Default::default();
    for _ in 0..2 {
        let queries = [project.run_chart(CHART, text).await.unwrap()];
        let graph = ChartQuery::chart_graph_of(&queries).unwrap();
        graph.set_scheduled(&kept).await;
        assert_eq!(first_rows(&graph).await, table("x,old_x", &["1,0"]));
        assert!(!graph
            .advance(None, true, &Default::default(), &Default::default())
            .await
            .unwrap());
        assert_eq!(first_rows(&graph).await, table("x,old_x", &["1,0"]));
        kept = graph.scheduled().await;
    }
}

#[tokio::test]
async fn input_driven_mixed_snapshot_is_independent_of_timer_order() {
    let text = "DECLARE t, a, before_a, after_a INT64 DEFAULT 0;
        SET t=avenger.previous.t+1 OPTIONS(every=100);
        SET before_a=avenger.previous.a OPTIONS(every=100);
        SET a=t+avenger.previous.a;
        SET after_a=avenger.previous.a OPTIONS(every=100);
        FROM one_row |> SELECT a,before_a,after_a";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for graph in three_graphs(&queries).await {
        for at in [0, 100, 200] {
            tick(&graph, at).await;
        }
        for name in ["before_a", "after_a"] {
            assert_eq!(scheduled(&graph, name), ScalarValue::from(1_i64));
        }
    }
}

#[tokio::test]
async fn input_driven_reload_detects_an_edited_csv() {
    let (root, project) = one_partition().await;
    let text = "IMPORT MODULE observed.*;
        DECLARE n INT64 DEFAULT 0;
        SET n=avenger.previous.n+(FROM events |> AGGREGATE COUNT(*));
        FROM one_row |> SELECT n";
    let mut kept = Default::default();
    for expected in [6_i64, 6, 7] {
        if expected == 7 {
            write(root.path(), "data/events.csv", "k,v,d\na,1,2024-01-15\n");
        }
        let queries = [project.run_chart(CHART, text).await.unwrap()];
        let graph = ChartQuery::chart_graph_of(&queries).unwrap();
        graph.set_scheduled(&kept).await;
        first_rows(&graph).await;
        graph
            .advance(None, true, &Default::default(), &Default::default())
            .await
            .unwrap();
        assert_eq!(scheduled(&graph, "n"), ScalarValue::from(expected));
        kept = graph.scheduled().await;
    }
}

#[tokio::test]
async fn reload_keeps_committed_values_after_an_input_error() {
    let (_root, project) = one_partition().await;
    let text = "DECLARE a,b INT64 DEFAULT 0;
        SET a=(FROM STREAM_NEW(avenger.events) |> AGGREGATE COUNT(*));
        SET b=(FROM STREAM_NEW(avenger.events) |> AGGREGATE COUNT(*))+DIV(1,1-a);
        FROM one_row |> SELECT a,b";
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    assert!(graph
        .update(
            clicks(&[]),
            None,
            false,
            &Default::default(),
            &Default::default()
        )
        .await
        .is_err());
    let kept = graph.scheduled().await;
    // The first SET committed. The failed second SET still owns an unread row.
    assert_eq!(graph.unread_retention().unwrap().through, 0);
    let fixed = text.replace("+DIV(1,1-a)", "");
    let queries = [project.run_chart(CHART, &fixed).await.unwrap()];
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    graph.set_scheduled(&kept).await;
    assert_eq!(first_rows(&graph).await, table("a,b", &["1,0"]));
}

#[tokio::test]
async fn interval_families_survive_scheduling_and_encoding() {
    let text = "IMPORT MODULE fixture.*;
        DECLARE d INTERVAL DEFAULT INTERVAL 1 DAY;
        DECLARE m INTERVAL DEFAULT INTERVAL 0 MONTH;
        SET d = avenger.previous.d + INTERVAL 24 HOUR OPTIONS (every = 1000);
        SET m = avenger.previous.m + INTERVAL 1 MONTH OPTIONS (every = 1000);
        FROM UNNEST([STRUCT(d AS span,m AS age), NULL]) AS item
        |> WHERE item.span >= INTERVAL 1 DAY AND item.age >= INTERVAL 0 YEAR
        |> EXTEND DENSE_RANK() OVER(ORDER BY item.age) AS r
        |> AGGREGATE mark_text(text => CAST(item.span + item.age AS STRING), x => r) AS chart";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for graph in three_graphs(&queries).await {
        first_chart(&graph).await;
        assert!(!tick(&graph, 50).await);
        for n in 1..=2 {
            assert!(tick(&graph, 50 + 1000 * n).await);
            assert_eq!(
                scheduled(&graph, "d"),
                ScalarValue::DurationMicrosecond(Some((n as i64 + 1) * 86_400_000_000))
            );
            assert_eq!(
                scheduled(&graph, "m"),
                ScalarValue::IntervalYearMonth(Some(n as i32))
            );
            first_chart(&graph).await;
        }
        assert!(graph.fallbacks().is_empty());
    }
    let output = Path::new(env!("CARGO_MANIFEST_DIR")).join("../avenger-query-graph/tests/output");
    std::fs::create_dir_all(&output).unwrap();
    std::fs::write(output.join("intervals.graph"), encode(&queries).await.bytes).unwrap();
}

#[tokio::test]
async fn two_event_readers_observe_one_delivery_across_every_arrow_split() {
    use datafusion::arrow::compute::concat_batches;
    let text = "IMPORT MODULE fixture.*;
        DECLARE n, positions INT64 DEFAULT 0;
        SET n = avenger.previous.n + (FROM STREAM_NEW(avenger.events) |> WHERE type='click' |> AGGREGATE COUNT(*));
        SET positions = avenger.previous.positions + IFNULL((FROM STREAM_NEW(avenger.events) |> AGGREGATE SUM(seq)),0);
        FROM host |> WHERE v <= n + positions |> AGGREGATE mark_bar(x => k, y => SUM(v)) AS chart";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let input = clicks(&["a"]);
    let rows = concat_batches(&input[0].schema(), &input).unwrap();
    for graph in three_graphs(&queries).await {
        first_chart(&graph).await;
        for mask in 0..16 {
            // Five rows, four possible internal boundaries, one host update.
            let mut start = 0;
            let mut frames = vec![];
            for end in 1..=5 {
                if end == 5 || (mask & (1 << (end - 1))) != 0 {
                    frames.push(rows.slice(start, end - start));
                    start = end;
                }
            }
            graph
                .update(frames, None, true, &Default::default(), &Default::default())
                .await
                .unwrap();
            let picture = first_chart(&graph).await;
            assert_eq!(picture, first_chart(&graph).await);
            let count = i64::from(mask + 1);
            assert_eq!(scheduled(&graph, "n"), ScalarValue::from(2 * count));
            assert_eq!(
                scheduled(&graph, "positions"),
                ScalarValue::from(5 * count * (5 * count + 1) / 2)
            );
        }
    }
}

#[tokio::test]
async fn disabled_timer_releases_idle_deliveries_but_keeps_its_enabling_batch() {
    let text = "DECLARE n, seen INT64 DEFAULT 0;
        SET n = avenger.previous.n + (FROM STREAM_NEW(avenger.events) |> AGGREGATE COUNT(*));
        SET seen = IFNULL(avenger.previous.seen,0) + (FROM STREAM_NEW(avenger.events) |> AGGREGATE COUNT(*))
          OPTIONS (every=100, enabled=n>50);
        FROM one_row |> SELECT n,seen";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for graph in three_graphs(&queries).await {
        tick(&graph, 0).await;
        for i in 1..=50 {
            graph
                .update(
                    clicks(&[]),
                    None,
                    true,
                    &Default::default(),
                    &Default::default(),
                )
                .await
                .unwrap();
            let usage = graph.unread_retention().unwrap();
            assert_eq!((usage.through, usage.end, usage.bytes), (i, i, 0));
        }
        let mut input = clicks(&[]);
        input.extend(clicks(&[]));
        graph
            .update(input, None, false, &Default::default(), &Default::default())
            .await
            .unwrap();
        let usage = graph.unread_retention().unwrap();
        assert_eq!((usage.through, usage.end, usage.batches), (50, 52, 2));
        tick(&graph, 10).await;
        let usage = graph.unread_retention().unwrap();
        assert_eq!((usage.through, usage.end, usage.batches), (50, 52, 2));
        assert_eq!(scheduled(&graph, "seen"), ScalarValue::from(0_i64));
        tick(&graph, 110).await;
        assert_eq!(scheduled(&graph, "seen"), ScalarValue::from(2_i64));
        assert_eq!(graph.unread_retention().unwrap().bytes, 0);
    }
}

#[tokio::test]
async fn failed_tuple_keeps_its_entire_interval_until_both_values_commit() {
    let text = "DECLARE a,b INT64 DEFAULT 0;
        SET (a,b) = (FROM STREAM_NEW(avenger.events)
            |> AGGREGATE COUNT(*) AS c
            |> SELECT STRUCT(c AS a, DIV(6, 1 - c) AS b));
        FROM one_row |> SELECT a,b";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for graph in three_graphs(&queries).await {
        first_rows(&graph).await;
        for i in 1..=2 {
            let result = graph
                .update(
                    clicks(&[]),
                    None,
                    true,
                    &Default::default(),
                    &Default::default(),
                )
                .await;
            assert_eq!(result.is_err(), i == 1);
            let usage = graph.unread_retention().unwrap();
            assert_eq!(usage.through, if i == 1 { 0 } else { 2 });
            assert_eq!(
                scheduled(&graph, "b"),
                ScalarValue::from(if i == 1 { 6_i64 } else { -6 })
            );
            assert_eq!(usage.bytes > 0, i == 1);
            assert_eq!(
                scheduled(&graph, "a"),
                ScalarValue::from(if i == 1 { 0_i64 } else { 2 })
            );
        }
    }
}

#[tokio::test]
async fn an_immediate_write_is_visible_in_the_first_image_exactly_once() {
    let text = "CREATE STREAM pipe_events (v INT64);
        DECLARE pipe, received INT64 DEFAULT 0;
        SET pipe=avenger.previous.pipe+1 OPTIONS(every=1500,immediate=TRUE);
        INSERT INTO pipe_events OPTIONS(every=1500,immediate=TRUE) FROM one_row |> SELECT pipe AS v;
        SET received=avenger.previous.received + (FROM STREAM_NEW(pipe_events) |> AGGREGATE COUNT(*));
        FROM one_row |> SELECT pipe,received";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let expected = table("pipe,received", &["1,1"]);
    let page = queries[0]
        .frame()
        .clone()
        .limit(0, Some(1))
        .unwrap()
        .collect()
        .await
        .unwrap();
    assert_eq!(pretty_format_batches(&page).unwrap().to_string(), expected);
    for _ in 0..2 {
        assert_eq!(
            pretty_format_batches(&queries[0].collect().await.unwrap())
                .unwrap()
                .to_string(),
            expected
        );
    }
    for graph in three_graphs(&queries).await {
        assert_eq!(first_rows(&graph).await, expected);
        tick(&graph, 0).await;
        assert_eq!(first_rows(&graph).await, expected);
        assert_eq!(graph.stream_stats()[0].2.unwrap().end, 1);
        tick(&graph, 1500).await;
        assert_eq!(first_rows(&graph).await, table("pipe,received", &["2,2"]));
    }
}

#[tokio::test]
async fn timer_rows_get_one_input_walk_and_a_new_previous_snapshot() {
    let text = "DECLARE pulse,a,b,da,db,old_b INT64 DEFAULT 0;
        SET pulse=avenger.previous.pulse+1 OPTIONS(every=200);
        CREATE STREAM click_s AS (FROM avenger.events |> WHERE type='click' |> SELECT 'click' AS kind);
        CREATE STREAM pulse_s AS (FROM STREAM_CHANGES(pulse) |> SELECT 'set' AS kind);
        CREATE STREAM all_s AS (FROM STREAM_MERGE(click_s, pulse_s));
        SET a=avenger.previous.a+(FROM STREAM_NEW(all_s) |> AGGREGATE COUNT(*));
        SET da=a-avenger.previous.a + 0 * avenger.previous.da;
        SET old_b=avenger.previous.b + 0*a + 0*avenger.previous.old_b;
        SET b=avenger.previous.b+(FROM STREAM_NEW(avenger.events) |> WHERE type='click' |> AGGREGATE COUNT(*));
        SET db=b-avenger.previous.b + 0 * avenger.previous.db;
        FROM one_row |> SELECT a,b,da,db,old_b";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for graph in three_graphs(&queries).await {
        tick(&graph, 0).await;
        graph
            .update(
                clicks(&[]),
                Some(Duration::from_millis(200)),
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        assert_eq!(
            first_rows(&graph).await,
            table("a,b,da,db,old_b", &["2,1,2,1,0"])
        );
        assert_eq!(graph.unread_retention().unwrap().bytes, 0);
        tick(&graph, 400).await;
        assert_eq!(
            first_rows(&graph).await,
            table("a,b,da,db,old_b", &["3,1,1,1,1"])
        );
    }
}

#[tokio::test]
async fn a_valid_prefix_is_delivered_even_when_the_following_frame_is_malformed() {
    let text = "DECLARE n INT64 DEFAULT 0;
        SET n=avenger.previous.n+(FROM STREAM_NEW(avenger.events) |> AGGREGATE COUNT(*));
        FROM one_row |> SELECT n";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for graph in three_graphs(&queries).await {
        let mut frames = clicks(&[]);
        frames.push(frames[0].project(&[0]).unwrap());
        frames.extend(clicks(&[]));
        let none = Default::default();
        let vars = Default::default();
        assert!(graph
            .update(frames, None, false, &none, &vars)
            .await
            .is_err());
        assert_eq!(scheduled(&graph, "n"), ScalarValue::from(1_i64));
        assert!(!graph
            .update(vec![], None, false, &none, &vars)
            .await
            .unwrap());
        let a = graph.update(clicks(&[]), None, false, &none, &vars);
        let b = graph.update(clicks(&[]), None, false, &none, &vars);
        let (a, b) = tokio::join!(a, b);
        assert!(a.unwrap() && b.unwrap());
        assert_eq!(scheduled(&graph, "n"), ScalarValue::from(3_i64));
    }
}

#[tokio::test]
async fn a_stream_fault_in_an_accepted_prefix_blocks_its_reader_before_the_next_tick() {
    let text = "DECLARE n, stable, sibling INT64 DEFAULT 0;
        CREATE STREAM broken AS (
            FROM avenger.events |> SELECT CAST(type AS INT64) AS bad
        );
        SET stable = avenger.previous.stable + 1 + (FROM STREAM_NEW(broken) |> AGGREGATE COUNT(*))
            OPTIONS (every='frame');
        SET n = avenger.previous.n + (FROM STREAM_NEW(avenger.events) |> AGGREGATE COUNT(*));
        SET sibling = avenger.previous.sibling + 1 OPTIONS (every='frame');
        FROM one_row |> SELECT n, stable, sibling";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for graph in three_graphs(&queries).await {
        tick(&graph, 0).await;
        let stable = scheduled(&graph, "stable");
        let sibling = scheduled(&graph, "sibling");
        let mut frames = clicks(&[]);
        frames.push(frames[0].project(&[0]).unwrap());
        let result = graph
            .update(
                frames,
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await;
        assert!(result.is_err());
        assert_eq!(graph.stream_errors().len(), 1);
        assert_eq!(scheduled(&graph, "n"), ScalarValue::from(1_i64));
        tick(&graph, 1).await;
        assert_ne!(scheduled(&graph, "sibling"), sibling);
        assert_eq!(scheduled(&graph, "stable"), stable);
        assert_eq!(scheduled(&graph, "n"), ScalarValue::from(1_i64));
    }
}

#[tokio::test]
async fn committed_timer_rows_survive_a_failed_model_walk_and_a_quiet_retry() {
    let text = "DECLARE pulse, click_count, n, received INT64 DEFAULT 0;
        SET pulse=avenger.previous.pulse+1 OPTIONS(every=100);
        CREATE STREAM click_s AS (FROM avenger.events |> WHERE type='click' |> SELECT 'click' AS kind);
        CREATE STREAM pulse_s AS (FROM STREAM_CHANGES(pulse) |> SELECT 'pulse' AS kind);
        CREATE STREAM all_s AS (FROM STREAM_MERGE(click_s, pulse_s));
        SET click_count=avenger.previous.click_count+(FROM STREAM_NEW(avenger.events)
            |> WHERE type='click' |> AGGREGATE COUNT(*));
        SET n=avenger.previous.n+(FROM STREAM_NEW(all_s)
            |> AGGREGATE COUNT(*) + DIV(0, COUNT(*)-2));
        SET received=avenger.previous.received+(FROM STREAM_NEW(pulse_s)
            |> AGGREGATE COUNT(*));
        FROM one_row |> SELECT pulse,click_count,n,received";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for graph in three_graphs(&queries).await {
        let clauses = Default::default();
        let variables = Default::default();
        tick(&graph, 0).await;
        let delivery = graph
            .update(
                clicks(&[]),
                Some(Duration::from_millis(100)),
                false,
                &clauses,
                &variables,
            )
            .await;
        assert!(delivery.is_err());
        let all_s = || {
            graph
                .stream_stats()
                .into_iter()
                .find(|s| s.0 == "all_s")
                .and_then(|s| s.2)
                .unwrap()
        };
        assert_eq!(all_s().end, 2);
        assert!(graph.run(&clauses, &variables, None).await.is_err());
        assert!(graph
            .update(clicks(&[]), None, false, &clauses, &variables)
            .await
            .unwrap());
        assert_eq!(
            first_rows(&graph).await,
            table("pulse,click_count,n,received", &["1,2,3,1"])
        );
        assert_eq!(all_s().bytes, 0);
        assert!(!graph
            .update(vec![], None, false, &clauses, &variables)
            .await
            .unwrap());
        assert_eq!(all_s().end, 3);
    }
}

#[tokio::test]
async fn a_second_walk_failure_does_not_repeat_a_timer_or_an_earlier_reader() {
    let text = "DECLARE pulse, received, last_seen INT64 DEFAULT 0;
        SET pulse=avenger.previous.pulse+1 OPTIONS(every=100);
        CREATE STREAM click_s AS (FROM avenger.events |> WHERE type='click' |> SELECT 'click' AS kind);
        CREATE STREAM pulse_s AS (FROM STREAM_CHANGES(pulse) |> SELECT 'pulse' AS kind);
        CREATE STREAM all_s AS (FROM STREAM_MERGE(click_s, pulse_s));
        SET received=avenger.previous.received+(FROM STREAM_NEW(pulse_s)
            |> AGGREGATE COUNT(*));
        SET last_seen=avenger.previous.last_seen+(FROM STREAM_NEW(all_s)
            |> AGGREGATE COUNT(*) + DIV(0, COUNT(*)-1));
        FROM one_row |> SELECT pulse,received,last_seen";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for graph in three_graphs(&queries).await {
        let clauses = Default::default();
        let variables = Default::default();
        let all_s = || {
            graph
                .stream_stats()
                .into_iter()
                .find(|s| s.0 == "all_s")
                .and_then(|s| s.2)
                .unwrap()
        };
        tick(&graph, 0).await;
        assert!(graph
            .tick(Duration::from_millis(100), &clauses, &variables)
            .await
            .is_err());
        assert!(graph
            .advance(None, false, &clauses, &variables)
            .await
            .is_err());
        assert_eq!(scheduled(&graph, "pulse"), ScalarValue::from(1_i64));
        assert_eq!(scheduled(&graph, "received"), ScalarValue::from(1_i64));
        assert_eq!(all_s().end, 1);
        graph
            .update(clicks(&[]), None, false, &clauses, &variables)
            .await
            .unwrap();
        assert_eq!(
            first_rows(&graph).await,
            table("pulse,received,last_seen", &["1,1,2"])
        );
        assert_eq!(all_s().bytes, 0);
    }
}

#[tokio::test]
async fn timer_rows_snapshot_previous_tables_and_arm_a_reader_for_the_next_clock() {
    let text = "DECLARE pulse, received, seen INT64 DEFAULT 0;
        SET pulse=avenger.previous.pulse+1 OPTIONS(every=100);
        CREATE STREAM click_s AS (FROM avenger.events |> WHERE type='click' |> SELECT 'click' AS kind);
        CREATE STREAM pulse_s AS (FROM STREAM_CHANGES(pulse) |> SELECT 'pulse' AS kind);
        CREATE STREAM all_s AS (FROM STREAM_MERGE(click_s, pulse_s));
        CREATE TABLE items (i INT64) AS (
            FROM avenger.previous.items
            |> UNION ALL (FROM STREAM_NEW(all_s) |> SELECT seq AS i)
        );
        SET received=avenger.previous.received+(FROM STREAM_NEW(pulse_s)
            |> AGGREGATE COUNT(*));
        SET seen=(FROM STREAM_NEW(all_s) |> AGGREGATE COUNT(*))
            OPTIONS(every=1000,enabled=received>0,immediate=TRUE);
        FROM one_row |> SELECT
            (FROM items |> AGGREGATE COUNT(*)) AS n,
            (FROM avenger.previous.items |> AGGREGATE COUNT(*)) AS old_n,
            received, seen";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for graph in three_graphs(&queries).await {
        tick(&graph, 0).await;
        graph
            .update(
                clicks(&[]),
                Some(Duration::from_millis(100)),
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        assert_eq!(
            first_rows(&graph).await,
            table("n,old_n,received,seen", &["2,0,1,2"])
        );
        let all_s = graph
            .stream_stats()
            .into_iter()
            .find(|s| s.0 == "all_s")
            .and_then(|s| s.2)
            .unwrap();
        assert_eq!(all_s.bytes, 0);
        tick(&graph, 200).await;
        assert_eq!(
            first_rows(&graph).await,
            table("n,old_n,received,seen", &["3,2,2,2"])
        );
        tick(&graph, 1100).await;
        assert_eq!(scheduled(&graph, "seen"), ScalarValue::from(2_i64));
    }
}

#[tokio::test]
async fn event_stream_readers_share_production_and_consume_independently() {
    let text = "DECLARE n INT64 DEFAULT 0;
                CREATE STREAM presses AS (FROM avenger.events |> WHERE type = 'click');
                CREATE STREAM actions AS (FROM presses |> SELECT seq AS original);
                SET n = avenger.previous.n + (FROM STREAM_NEW(actions) |> AGGREGATE COUNT(*)) OPTIONS (every = 500);
                CREATE TABLE seen (id INT64) OPTIONS (every = 'frame') AS (
                    FROM avenger.previous.seen
                    |> UNION ALL (FROM STREAM_NEW(actions) |> SELECT original AS id)
                );
                FROM one_row |> SELECT n, (FROM seen |> AGGREGATE COUNT(*)) AS total";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for graph in three_graphs(&queries).await {
        assert!(graph.reads_events());
        assert!(graph.unread_retention().is_none());
        let expected = |row| table("n,total", &[row]);
        assert_eq!(first_rows(&graph).await, expected("0,0"));
        tick(&graph, 0).await;
        graph
            .update(
                clicks(&["a"]),
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        assert!(
            graph.stream_errors().is_empty(),
            "{:?}",
            graph.stream_errors()
        );
        tick(&graph, 10).await;
        assert_eq!(first_rows(&graph).await, expected("0,2"));
        tick(&graph, 500).await;
        assert_eq!(first_rows(&graph).await, expected("2,2"));
        let stats = graph.stream_stats();
        assert_eq!(stats.len(), 2);
        assert!(stats[0].2.is_none());
        assert!(stats[1].2.is_some());
        assert_eq!(stats[0].1, 1);
        assert_eq!(stats[1].1, 1);
    }
}

#[tokio::test]
async fn event_stream_failure_spares_siblings_and_lasts_until_reload() {
    let text = "DECLARE n INT64 DEFAULT 0;
                DECLARE held INT64 DEFAULT 7;
                CREATE STREAM broken AS (FROM avenger.events |> SELECT CAST(type AS INT64) AS id);
                CREATE STREAM ok AS (FROM avenger.events |> WHERE type = 'click' |> SELECT seq);
                SET held = (FROM STREAM_NEW(broken) |> AGGREGATE COUNT(*)) OPTIONS (every = 'frame');
                SET n = avenger.previous.n + (FROM STREAM_NEW(ok) |> AGGREGATE COUNT(*)) OPTIONS (every = 100);
                FROM one_row |> SELECT n, held";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for graph in three_graphs(&queries).await {
        tick(&graph, 0).await;
        for (time, expected) in [(100, "2,0"), (200, "4,0")] {
            graph
                .update(
                    clicks(&["a"]),
                    None,
                    false,
                    &Default::default(),
                    &Default::default(),
                )
                .await
                .unwrap();
            tick(&graph, time).await;
            assert_eq!(
                graph.stream_errors().len(),
                1,
                "{:?}",
                graph.stream_errors()
            );
            assert_eq!(first_rows(&graph).await, table("n,held", &[expected]));
        }
        assert_eq!(graph.stream_stats()[0].1, 1);
    }
    let old = ChartQuery::chart_graph_of(&queries).unwrap();
    tick(&old, 0).await;
    deliver_input(&old, clicks(&[]).remove(0)).await.unwrap();
    assert_eq!(old.stream_errors().len(), 1);
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let restored = ChartQuery::chart_graph_of(&queries).unwrap();
    restored.set_scheduled(&old.scheduled().await).await;
    assert!(restored.stream_errors().is_empty());
    assert_eq!(first_rows(&restored).await, first_rows(&old).await);
    tick(&restored, 100).await;
    assert_eq!(first_rows(&restored).await, table("n,held", &["0,0"]));
    deliver_input(&restored, clicks(&[]).remove(0))
        .await
        .unwrap();
    assert_eq!(restored.stream_errors().len(), 1);
}

#[tokio::test]
async fn event_stream_merge_preserves_rows_when_only_seq_is_present() {
    let text = "DECLARE n INT64 DEFAULT 0;
        CREATE STREAM clicks AS (FROM avenger.events |> WHERE type='click' |> SELECT seq);
        CREATE STREAM moves AS (FROM avenger.events |> WHERE type='cursor_moved' |> SELECT seq);
        CREATE STREAM both_kinds AS (FROM STREAM_MERGE(clicks, moves));
        SET n = IFNULL((FROM STREAM_NEW(both_kinds) |> AGGREGATE MAX(seq)), avenger.previous.n);
        FROM one_row |> SELECT n";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for graph in three_graphs(&queries).await {
        tick(&graph, 0).await;
        // One active input in the first delivery, then both in the second.
        deliver_input(&graph, clicks(&[]).remove(0)).await.unwrap();
        assert_eq!(first_rows(&graph).await, table("n", &["1"]));
        graph
            .update(
                clicks(&["a"]),
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        assert!(graph.stream_errors().is_empty());
        assert_eq!(first_rows(&graph).await, table("n", &["4"]));
    }
}

#[tokio::test]
async fn event_stream_merge_orders_by_host_and_promotes_missing_fields() {
    let text="CREATE STREAM a AS (FROM avenger.events |> WHERE type='click' |> SELECT 1 AS delta,seq AS origin);
              CREATE STREAM b AS (FROM avenger.events |> SELECT 2.5 AS Delta);
              CREATE STREAM c AS (FROM STREAM_MERGE(a,b) |> SELECT seq AS merged, delta, origin);
              CREATE TABLE result (id INT64, amount INT64, original INT64) OPTIONS (every='frame') AS (
                  FROM STREAM_NEW(c) |> SELECT merged,CAST(delta * 2 AS INT64),origin
              );
              FROM result |> ORDER BY id";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for graph in three_graphs(&queries).await {
        tick(&graph, 0).await;
        graph
            .update(
                clicks(&["x"]),
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        tick(&graph, 10).await;
        assert!(
            graph.stream_errors().is_empty(),
            "{:?}",
            graph.stream_errors()
        );
        assert_eq!(
            first_rows(&graph).await,
            table(
                "id,amount,original",
                &["1,5,", "2,5,", "3,5,", "4,2,4", "5,5,", "6,2,5", "7,5,"]
            )
        );
    }
}

#[tokio::test]
async fn event_stream_completed_matches_cross_batches_and_keep_publication_order() {
    let text="CREATE STREAM gestures AS (
        FROM avenger.events |> SELECT type,seq AS original
        |> MATCH_RECOGNIZE (
            MEASURES FIRST(press.original) AS began, LAST(release.original) AS ended
            PATTERN (press release)
            DEFINE press AS type='mouse_down', release AS type='mouse_up' AND PREV(type)='mouse_down'
        )
        |> EXTEND ended-began AS distance
    );
    CREATE TABLE seen (a INT64, b INT64, d INT64) OPTIONS(every='frame') AS (
       FROM STREAM_NEW(gestures) |> SELECT began,ended,distance
    );
    FROM seen |> ORDER BY a";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for graph in three_graphs(&queries).await {
        tick(&graph, 0).await;
        let frames = clicks(&["a", "b"]);
        graph
            .update(
                vec![frames[1].slice(0, 1)],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        tick(&graph, 10).await;
        graph
            .update(
                vec![frames[1].slice(1, 2), frames[3].clone()],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        tick(&graph, 20).await;
        assert!(
            graph.stream_errors().is_empty(),
            "{:?}",
            graph.stream_errors()
        );
        assert_eq!(
            first_rows(&graph).await,
            table("a,b,d", &["1,2,1", "4,5,1"])
        );
        graph
            .update(
                vec![frames[1].clone()],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        tick(&graph, 30).await;
        assert_eq!(first_rows(&graph).await, table("a,b,d", &["7,8,1"]));
    }
}

#[tokio::test]
async fn event_stream_completed_matches_report_sum_avg_countif_and_match_functions() {
    use avenger_chart::events::{frame, types, Event};
    let text = "CREATE STREAM drags AS (
        FROM avenger.events
        |> WHERE type IN ('mouse_down', 'cursor_moved', 'mouse_up', 'mouse_cancel')
        |> SELECT type, CAST(px AS INT64) AS x
        |> MATCH_RECOGNIZE(
            MEASURES
                MATCH_NUMBER() AS m,
                SUM(x) AS total,
                CAST(ROUND(AVG(x) * 10) AS INT64) AS avg10,
                COUNTIF(CLASSIFIER() = 'move') AS moves,
                IFNULL(SUM(move.x), -1) AS move_sum,
                IFNULL(CAST(ROUND(AVG(move.x) * 10) AS INT64), -1) AS move_avg10,
                COUNTIF(move.x > 0) AS move_pos,
                FIRST(CLASSIFIER()) AS first_c,
                LAST(CLASSIFIER()) AS last_c,
                MIN(MATCH_ROW_NUMBER()) AS r0,
                MAX(MATCH_ROW_NUMBER()) AS r1
            PATTERN (press move* (release | cancel))
            DEFINE
                press AS type = 'mouse_down',
                move AS type = 'cursor_moved',
                release AS type = 'mouse_up',
                cancel AS type = 'mouse_cancel'
        )
    );
    CREATE TABLE seen (m INT64, total INT64, avg10 INT64, moves INT64, move_sum INT64, move_avg10 INT64, move_pos INT64, end_kind INT64, r0 INT64, r1 INT64) OPTIONS(every='frame') AS (
        FROM avenger.previous.seen
        |> UNION ALL (
            FROM STREAM_NEW(drags)
            |> SELECT m, total, avg10, moves, move_sum, move_avg10, move_pos,
                CASE WHEN first_c = 'press' AND last_c = 'release' THEN 1
                     WHEN first_c = 'press' AND last_c = 'cancel' THEN 2
                     ELSE 0 END,
                r0, r1
        )
    );
    FROM seen |> ORDER BY m";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let mk = |ty: &str, px: Option<f64>| Event {
        ty: ty.into(),
        px,
        ..Event::default()
    };
    for graph in three_graphs(&queries).await {
        tick(&graph, 0).await;
        // Delivery 1: dropped move (row 1), then press(10) (row 2), move(20) (row 3) — match 1 still open.
        graph
            .update(
                vec![frame(&[
                    mk(types::CURSOR_MOVED, Some(99.0)),
                    mk(types::MOUSE_DOWN, Some(10.0)),
                    mk(types::CURSOR_MOVED, Some(20.0)),
                ])],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        tick(&graph, 1).await;
        // Delivery 2: release(30) (row 4) closes match 1 (total=60, avg=20.0, moves=1, move_sum=20, move_avg=20.0, move_pos=1, r=2..4);
        // then press(4) (row 5), cancel(NULL) (row 6) closes match 2 (0 move rows -> move_sum=NULL(-1), move_avg=NULL(-1), move_pos=0).
        graph
            .update(
                vec![frame(&[
                    mk(types::MOUSE_UP, Some(30.0)),
                    mk(types::MOUSE_DOWN, Some(4.0)),
                    mk(types::MOUSE_CANCEL, None),
                ])],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        tick(&graph, 2).await;
        assert!(
            graph.stream_errors().is_empty(),
            "{:?}",
            graph.stream_errors()
        );
        assert_eq!(
            first_rows(&graph).await,
            table(
                "m,total,avg10,moves,move_sum,move_avg10,move_pos,end_kind,r0,r1",
                &["1,60,200,1,20,200,1,1,2,4", "2,4,40,0,-1,-1,0,2,5,6"]
            )
        );
    }
}

#[tokio::test]
async fn event_stream_live_rows_emit_before_release_and_restart_on_a_second_press() {
    use avenger_chart::events::{frame, types, Event};
    let text="CREATE STREAM drags AS (
        FROM avenger.events |> SELECT type
        |> MATCH_RECOGNIZE(
            MEASURES CLASSIFIER() AS phase ALL ROWS PER MATCH
            PATTERN (press motion* (release | cancel)?)
            DEFINE press AS type='mouse_down', motion AS type='cursor_moved',
                release AS type='mouse_up', cancel AS type='mouse_cancel'
        )
    );
    CREATE TABLE seen (id INT64, label INT64) OPTIONS(every='frame') AS (
        FROM STREAM_NEW(drags) |> SELECT seq, CASE phase WHEN 'press' THEN 1 WHEN 'motion' THEN 2 WHEN 'release' THEN 3 ELSE 4 END
    );
    FROM seen |> ORDER BY id";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for graph in three_graphs(&queries).await {
        tick(&graph, 0).await;
        for (i, (event, expected)) in [
            (types::MOUSE_DOWN, "1,1"),
            (types::CURSOR_MOVED, "2,2"),
            (types::MOUSE_DOWN, "3,1"),
            (types::MOUSE_UP, "4,3"),
        ]
        .into_iter()
        .enumerate()
        {
            graph
                .update(
                    vec![frame(&[Event {
                        ty: event.into(),
                        ..Event::default()
                    }])],
                    None,
                    false,
                    &Default::default(),
                    &Default::default(),
                )
                .await
                .unwrap();
            tick(&graph, i as u64 + 1).await;
            assert!(
                graph.stream_errors().is_empty(),
                "{:?}",
                graph.stream_errors()
            );
            assert_eq!(first_rows(&graph).await, table("id,label", &[expected]));
        }
    }
}

#[tokio::test]
async fn event_stream_prev_offset_matches_across_single_row_and_batched_deliveries() {
    use avenger_chart::events::{frame, types, Event};
    // Exercises multiple offsets on the same column (`PREV(x, 1)` and `PREV(x, 3)`),
    // completed mode (`PREV(x, 2)`), and chunk sizes n=1, n=2 (offset 1 <= n < max_offset 3),
    // n=3 (n == offset), and full batch (n > max_offset).
    let text = "CREATE STREAM echoed AS (
        FROM avenger.events
        |> WHERE type = 'cursor_moved'
        |> SELECT CAST(px AS INT64) AS x
        |> MATCH_RECOGNIZE(
            MEASURES CLASSIFIER() AS phase ALL ROWS PER MATCH
            PATTERN (echo | step)
            DEFINE
                echo AS x = PREV(x, 3),
                step AS x = PREV(x, 1) + 1
        )
    );
    CREATE STREAM comp_echo AS (
        FROM avenger.events
        |> WHERE type = 'cursor_moved'
        |> SELECT CAST(px AS INT64) AS x
        |> MATCH_RECOGNIZE(
            MEASURES FIRST(x) AS fx, COUNT(*) AS n
            PATTERN (hit)
            DEFINE hit AS x = PREV(x, 2)
        )
    );
    CREATE TABLE seen (id INT64, x INT64, label INT64) OPTIONS(every='frame') AS (
        FROM avenger.previous.seen
        |> UNION ALL (
            FROM STREAM_NEW(echoed)
            |> SELECT seq, x, CASE phase WHEN 'echo' THEN 1 ELSE 2 END
        )
    );
    CREATE TABLE comp_seen (id INT64, fx INT64, n INT64) OPTIONS(every='frame') AS (
        FROM avenger.previous.comp_seen
        |> UNION ALL (FROM STREAM_NEW(comp_echo) |> SELECT seq, fx, n)
    );
    FROM seen
    |> EXTEND (FROM comp_seen |> AGGREGATE COUNT(*)) AS comp_hits
    |> ORDER BY id";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let xs = [10.0, 11.0, 20.0, 10.0, 11.0, 12.0, 10.0, 12.0];
    let mk = |px: f64| Event {
        ty: types::CURSOR_MOVED.into(),
        px: Some(px),
        ..Event::default()
    };
    // Rows:
    // 0: 10 (p1=NULL, p2=NULL, p3=NULL)
    // 1: 11 (p1=10 -> step=2)
    // 2: 20 (p1=11, p2=10, p3=NULL)
    // 3: 10 (p1=20, p2=11, p3=10 -> echo=1)
    // 4: 11 (p1=10 -> step, p3=11 -> echo=1 wins priority)
    // 5: 12 (p1=11 -> step=2, p2=10, p3=20)
    // 6: 10 (p1=12, p2=11, p3=10 -> echo=1)
    // 7: 12 (p1=10, p2=12 -> comp_echo hit #1, p3=11)
    let expected = table(
        "id,x,label,comp_hits",
        &["1,11,2,1", "2,10,1,1", "3,11,1,1", "4,12,2,1", "5,10,1,1"],
    );
    for chunks in [
        vec![xs.as_slice()],                              // full batch (n > max_offset)
        xs.chunks(1).collect(),                           // single-row deliveries (n < offset)
        vec![&xs[0..2], &xs[2..4], &xs[4..7], &xs[7..8]], // n=2 (offset 1 <= n < max_offset 3) & n=3 (n == offset)
    ] {
        let graph = ChartQuery::chart_graph_of(&queries).unwrap();
        tick(&graph, 0).await;
        for (i, chunk) in chunks.into_iter().enumerate() {
            let events: Vec<_> = chunk.iter().copied().map(mk).collect();
            graph
                .update(
                    vec![frame(&events)],
                    None,
                    false,
                    &Default::default(),
                    &Default::default(),
                )
                .await
                .unwrap();
            tick(&graph, i as u64 + 1).await;
        }
        assert!(
            graph.stream_errors().is_empty(),
            "{:?}",
            graph.stream_errors()
        );
        assert_eq!(first_rows(&graph).await, expected);
    }
}

#[tokio::test]
async fn event_stream_live_running_measures_across_deliveries_and_restarts() {
    use avenger_chart::events::{frame, types, Event};
    let text = "CREATE STREAM drags AS (
        FROM avenger.events
        |> WHERE type IN ('mouse_down', 'cursor_moved', 'mouse_up')
        |> SELECT type, CAST(px AS INT64) AS x
        |> MATCH_RECOGNIZE(
            MEASURES
                CLASSIFIER() AS c,
                FIRST(CLASSIFIER()) AS fc,
                MATCH_NUMBER() AS m,
                MATCH_ROW_NUMBER() AS r,
                FIRST(x) AS fx,
                LAST(x) AS lx,
                COUNT(*) AS n,
                COUNT(move.x) AS nmx,
                COUNTIF(CLASSIFIER() = 'move') AS nm,
                MAX(move.x) AS maxm,
                SUM(x) AS total,
                CAST(ROUND(AVG(x) * 10) AS INT64) AS avg10,
                LAST(x) - FIRST(x) AS dx
            ALL ROWS PER MATCH
            PATTERN (press move* release?)
            DEFINE
                press AS type = 'mouse_down',
                move AS type = 'cursor_moved',
                release AS type = 'mouse_up'
        )
    );
    CREATE TABLE seen (
        id INT64, c STRING, fc STRING, m INT64, r INT64,
        fx INT64, lx INT64, n INT64, nmx INT64, nm INT64,
        maxm INT64, total INT64, avg10 INT64, dx INT64
    ) OPTIONS(every='frame') AS (
        FROM avenger.previous.seen
        |> UNION ALL (
            FROM STREAM_NEW(drags)
            |> SELECT seq, c, fc, m, r, fx, lx, n, nmx, nm, maxm, total, avg10, dx
        )
    );
    FROM seen |> ORDER BY id";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let mk = |ty: &str, px: Option<f64>| Event {
        ty: ty.into(),
        px,
        ..Event::default()
    };
    for graph in three_graphs(&queries).await {
        tick(&graph, 0).await;
        // Delivery 1: start match 1 with NULL x (row 1)
        graph
            .update(
                vec![frame(&[mk(types::MOUSE_DOWN, None)])],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        tick(&graph, 1).await;
        // Delivery 2: move with x=10 (row 2), move with NULL x (row 3) — match 1 stays open
        graph
            .update(
                vec![frame(&[
                    mk(types::CURSOR_MOVED, Some(10.0)),
                    mk(types::CURSOR_MOVED, None),
                ])],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        tick(&graph, 2).await;
        // Delivery 3: move with x=20 (row 4), release with x=30 (row 5, closes match 1),
        // dropped move (row 6), match 2: press(5) (row 7), release(15) (row 8),
        // match 3: press(4) (row 9), move(8) (row 10),
        // immediate open-match abort & restart into match 4: press(2) (row 11)
        graph
            .update(
                vec![frame(&[
                    mk(types::CURSOR_MOVED, Some(20.0)),
                    mk(types::MOUSE_UP, Some(30.0)),
                    mk(types::CURSOR_MOVED, Some(999.0)),
                    mk(types::MOUSE_DOWN, Some(5.0)),
                    mk(types::MOUSE_UP, Some(15.0)),
                    mk(types::MOUSE_DOWN, Some(4.0)),
                    mk(types::CURSOR_MOVED, Some(8.0)),
                    mk(types::MOUSE_DOWN, Some(2.0)),
                ])],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        tick(&graph, 3).await;
        assert!(
            graph.stream_errors().is_empty(),
            "{:?}",
            graph.stream_errors()
        );
        let batches = graph
            .run(&Default::default(), &Default::default(), None)
            .await
            .unwrap();
        let actual = arrow::util::pretty::pretty_format_batches(&batches[0])
            .unwrap()
            .to_string();
        assert_eq!(
            actual,
            "\
+----+---------+-------+---+----+----+----+---+-----+----+------+-------+-------+----+
| id | c       | fc    | m | r  | fx | lx | n | nmx | nm | maxm | total | avg10 | dx |
+----+---------+-------+---+----+----+----+---+-----+----+------+-------+-------+----+
| 1  | press   | press | 1 | 1  |    |    | 1 | 0   | 0  |      |       |       |    |
| 2  | move    | press | 1 | 2  | 10 | 10 | 2 | 1   | 1  | 10   | 10    | 100   | 0  |
| 3  | move    | press | 1 | 3  | 10 | 10 | 3 | 1   | 2  | 10   | 10    | 100   | 0  |
| 4  | move    | press | 1 | 4  | 10 | 20 | 4 | 2   | 3  | 20   | 30    | 150   | 10 |
| 5  | release | press | 1 | 5  | 10 | 30 | 5 | 2   | 3  | 20   | 60    | 200   | 20 |
| 6  | press   | press | 2 | 7  | 5  | 5  | 1 | 0   | 0  |      | 5     | 50    | 0  |
| 7  | release | press | 2 | 8  | 5  | 15 | 2 | 0   | 0  |      | 20    | 100   | 10 |
| 8  | press   | press | 3 | 9  | 4  | 4  | 1 | 0   | 0  |      | 4     | 40    | 0  |
| 9  | move    | press | 3 | 10 | 4  | 8  | 2 | 1   | 1  | 8    | 12    | 60    | 4  |
| 10 | press   | press | 4 | 11 | 2  | 2  | 1 | 0   | 0  |      | 2     | 20    | 0  |
+----+---------+-------+---+----+----+----+---+-----+----+------+-------+-------+----+"
        );
    }
}

#[tokio::test]
async fn event_stream_live_last_row_agrees_with_completed_match() {
    use avenger_chart::events::{frame, types, Event};
    let measures = "
        MATCH_NUMBER() AS m,
        FIRST(CLASSIFIER()) AS fc,
        LAST(CLASSIFIER()) AS lc,
        MIN(MATCH_ROW_NUMBER()) AS r0,
        MAX(MATCH_ROW_NUMBER()) AS r1,
        FIRST(x) AS fx,
        LAST(x) AS lx,
        COUNT(*) AS n,
        COUNT(move.x) AS nmx,
        COUNTIF(CLASSIFIER() = 'move') AS nm,
        MIN(x) AS lo,
        MAX(move.x) AS hi,
        SUM(x) AS total,
        CAST(ROUND(AVG(x) * 100) AS INT64) AS avg100,
        LAST(x) - FIRST(x) AS dx";
    let text = format!(
        "CREATE STREAM completed AS (
            FROM avenger.events
            |> WHERE type IN ('mouse_down', 'cursor_moved', 'mouse_up', 'mouse_cancel')
            |> SELECT type, CAST(px AS INT64) AS x
            |> MATCH_RECOGNIZE(
                MEASURES {measures}
                PATTERN (press move* (release | cancel)?)
                DEFINE
                    press AS type = 'mouse_down',
                    move AS type = 'cursor_moved',
                    release AS type = 'mouse_up',
                    cancel AS type = 'mouse_cancel'
            )
        );
        CREATE STREAM live AS (
            FROM avenger.events
            |> WHERE type IN ('mouse_down', 'cursor_moved', 'mouse_up', 'mouse_cancel')
            |> SELECT type, CAST(px AS INT64) AS x
            |> MATCH_RECOGNIZE(
                MEASURES {measures}
                ALL ROWS PER MATCH
                PATTERN (press move* (release | cancel)?)
                DEFINE
                    press AS type = 'mouse_down',
                    move AS type = 'cursor_moved',
                    release AS type = 'mouse_up',
                    cancel AS type = 'mouse_cancel'
            )
        );
        CREATE TABLE comp_rows (
            m INT64, fc STRING, lc STRING, r0 INT64, r1 INT64,
            fx INT64, lx INT64, n INT64, nmx INT64, nm INT64,
            lo INT64, hi INT64, total INT64, avg100 INT64, dx INT64
        ) OPTIONS(every='frame') AS (
            FROM avenger.previous.comp_rows
            |> UNION ALL (FROM STREAM_NEW(completed) |> SELECT m, fc, lc, r0, r1, fx, lx, n, nmx, nm, lo, hi, total, avg100, dx)
        );
        CREATE TABLE live_rows (
            id INT64, m INT64, fc STRING, lc STRING, r0 INT64, r1 INT64,
            fx INT64, lx INT64, n INT64, nmx INT64, nm INT64,
            lo INT64, hi INT64, total INT64, avg100 INT64, dx INT64
        ) OPTIONS(every='frame') AS (
            FROM avenger.previous.live_rows
            |> UNION ALL (FROM STREAM_NEW(live) |> SELECT seq, m, fc, lc, r0, r1, fx, lx, n, nmx, nm, lo, hi, total, avg100, dx)
        );
        FROM comp_rows AS c
        |> FULL OUTER JOIN (
            FROM live_rows
            |> EXTEND ROW_NUMBER() OVER (PARTITION BY m ORDER BY id DESC) AS rn
            |> WHERE rn = 1
        ) AS l USING (m)
        |> WHERE c.m IS NULL OR l.m IS NULL
           OR c.fc IS DISTINCT FROM l.fc OR c.lc IS DISTINCT FROM l.lc
           OR c.r0 IS DISTINCT FROM l.r0 OR c.r1 IS DISTINCT FROM l.r1
           OR c.fx IS DISTINCT FROM l.fx OR c.lx IS DISTINCT FROM l.lx
           OR c.n IS DISTINCT FROM l.n OR c.nmx IS DISTINCT FROM l.nmx OR c.nm IS DISTINCT FROM l.nm
           OR c.lo IS DISTINCT FROM l.lo OR c.hi IS DISTINCT FROM l.hi
           OR c.total IS DISTINCT FROM l.total OR c.avg100 IS DISTINCT FROM l.avg100
           OR c.dx IS DISTINCT FROM l.dx
        |> AGGREGATE COUNT(*) AS mismatches
        |> EXTEND (FROM comp_rows |> AGGREGATE COUNT(*)) AS settled"
    );
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, &text).await.unwrap()];
    let mk = |ty: &str, px: Option<f64>| Event {
        ty: ty.into(),
        px,
        ..Event::default()
    };
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    tick(&graph, 0).await;
    // Match 1: press(NULL), move(10), move(NULL), move(25), release(30)
    // Dropped move(99)
    // Match 2: press(5), move(15), cancel(NULL)
    // Match 3: press(7), release(7) (closed by explicit release so completed settles all 3)
    for (i, batch) in [
        vec![
            mk(types::MOUSE_DOWN, None),
            mk(types::CURSOR_MOVED, Some(10.0)),
        ],
        vec![
            mk(types::CURSOR_MOVED, None),
            mk(types::CURSOR_MOVED, Some(25.0)),
            mk(types::MOUSE_UP, Some(30.0)),
            mk(types::CURSOR_MOVED, Some(99.0)),
        ],
        vec![
            mk(types::MOUSE_DOWN, Some(5.0)),
            mk(types::CURSOR_MOVED, Some(15.0)),
            mk(types::MOUSE_CANCEL, None),
            mk(types::MOUSE_DOWN, Some(7.0)),
            mk(types::MOUSE_UP, Some(7.0)),
        ],
    ]
    .into_iter()
    .enumerate()
    {
        graph
            .update(
                vec![frame(&batch)],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        tick(&graph, i as u64 + 1).await;
    }
    assert!(
        graph.stream_errors().is_empty(),
        "{:?}",
        graph.stream_errors()
    );
    assert_eq!(
        first_rows(&graph).await,
        table("mismatches,settled", &["0,3"])
    );
}

#[tokio::test]
async fn event_stream_partition_by_matches_batch_for_live_completed_prev_and_complex_keys() {
    use avenger_chart::events::{frame, types, Event};

    let measures = "
        MATCH_NUMBER() AS m,
        FIRST(CLASSIFIER()) AS fc,
        LAST(CLASSIFIER()) AS lc,
        MIN(MATCH_ROW_NUMBER()) AS r0,
        MAX(MATCH_ROW_NUMBER()) AS r1,
        FIRST(x) AS fx,
        LAST(x) AS lx,
        COUNT(*) AS n,
        COUNT(move.x) AS nmx,
        COUNTIF(CLASSIFIER() = 'move') AS nm,
        MIN(x) AS lo,
        MAX(move.x) AS hi,
        SUM(x) AS total,
        CAST(ROUND(AVG(x) * 100) AS INT64) AS avg100";

    // 1. Multi-column + expression + NULL + STRUCT + ARRAY + finite/NaN FLOAT64 keys,
    //    plus PREV(x, 1) and PREV(x, 3) zero cross-partition bleed, compared directly
    //    against batch MATCH_RECOGNIZE on the exact same recorded event rows.
    let text = format!(
        "CREATE STREAM completed AS (
            FROM avenger.events
            |> WHERE type IN ('mouse_down', 'cursor_moved', 'mouse_up', 'mouse_cancel')
            |> EXTEND
                LOWER(key) AS lk,
                CAST(py AS INT64) AS g,
                CAST(px AS INT64) AS x
            |> SELECT type, lk, g, x
            |> MATCH_RECOGNIZE(
                PARTITION BY lk, g
                MEASURES {measures}, IFNULL(UPPER(lk), '<null>') AS up_k
                PATTERN (press move* (release | cancel)?)
                DEFINE
                    press AS type = 'mouse_down',
                    move AS type = 'cursor_moved' AND (PREV(x, 1) IS NULL OR x >= PREV(x, 1) OR x = PREV(x, 3)),
                    release AS type = 'mouse_up',
                    cancel AS type = 'mouse_cancel'
            )
        );
        CREATE STREAM live AS (
            FROM avenger.events
            |> WHERE type IN ('mouse_down', 'cursor_moved', 'mouse_up', 'mouse_cancel')
            |> EXTEND
                CAST(py AS INT64) AS g,
                CAST(px AS INT64) AS x
            |> SELECT type, key, g, x
            |> MATCH_RECOGNIZE(
                PARTITION BY LOWER(key), g
                MEASURES {measures}
                ALL ROWS PER MATCH
                PATTERN (press move* (release | cancel)?)
                DEFINE
                    press AS type = 'mouse_down',
                    move AS type = 'cursor_moved' AND (PREV(x, 1) IS NULL OR x >= PREV(x, 1) OR x = PREV(x, 3)),
                    release AS type = 'mouse_up',
                    cancel AS type = 'mouse_cancel'
            )
            |> EXTEND LOWER(key) AS lk
        );
        CREATE STREAM struct_part AS (
            FROM avenger.events
            |> WHERE type IN ('mouse_down', 'mouse_up')
            |> EXTEND STRUCT(LOWER(key) AS k, CAST(py AS INT64) AS g) AS sk, CAST(px AS INT64) AS x
            |> SELECT type, sk, x
            |> MATCH_RECOGNIZE(
                PARTITION BY sk
                MEASURES MATCH_NUMBER() AS m, SUM(x) AS total
                PATTERN (press release)
                DEFINE press AS type = 'mouse_down', release AS type = 'mouse_up'
            )
        );
        CREATE STREAM array_part AS (
            FROM avenger.events
            |> WHERE type IN ('mouse_down', 'mouse_up')
            |> EXTEND [LOWER(key)] AS ak, CAST(px AS INT64) AS x
            |> SELECT type, ak, x
            |> MATCH_RECOGNIZE(
                PARTITION BY ak
                MEASURES MATCH_NUMBER() AS m, SUM(x) AS total
                PATTERN (press release)
                DEFINE press AS type = 'mouse_down', release AS type = 'mouse_up'
            )
        );
        CREATE TABLE raw_events (id INT64, lk STRING, g INT64, type STRING, x INT64) OPTIONS(every='frame') AS (
            FROM avenger.previous.raw_events
            |> UNION ALL (
                FROM STREAM_NEW(avenger.events)
                |> WHERE type IN ('mouse_down', 'cursor_moved', 'mouse_up', 'mouse_cancel')
                |> SELECT seq, LOWER(key), CAST(py AS INT64), type, CAST(px AS INT64)
            )
        );
        CREATE TABLE comp_rows (
            lk STRING, g INT64, m INT64, fc STRING, lc STRING, r0 INT64, r1 INT64,
            fx INT64, lx INT64, n INT64, nmx INT64, nm INT64,
            lo INT64, hi INT64, total INT64, avg100 INT64, up_k STRING
        ) OPTIONS(every='frame') AS (
            FROM avenger.previous.comp_rows
            |> UNION ALL (
                FROM STREAM_NEW(completed)
                |> SELECT lk, g, m, fc, lc, r0, r1, fx, lx, n, nmx, nm, lo, hi, total, avg100, up_k
            )
        );
        CREATE TABLE live_rows (
            id INT64, lk STRING, g INT64, m INT64, fc STRING, lc STRING, r0 INT64, r1 INT64,
            fx INT64, lx INT64, n INT64, nmx INT64, nm INT64,
            lo INT64, hi INT64, total INT64, avg100 INT64
        ) OPTIONS(every='frame') AS (
            FROM avenger.previous.live_rows
            |> UNION ALL (
                FROM STREAM_NEW(live)
                |> SELECT seq, lk, g, m, fc, lc, r0, r1, fx, lx, n, nmx, nm, lo, hi, total, avg100
            )
        );
        CREATE TABLE struct_rows (k STRING, g INT64, m INT64, total INT64) OPTIONS(every='frame') AS (
            FROM avenger.previous.struct_rows
            |> UNION ALL (FROM STREAM_NEW(struct_part) |> SELECT sk.k, sk.g, m, total)
        );
        CREATE TABLE array_rows (m INT64, total INT64) OPTIONS(every='frame') AS (
            FROM avenger.previous.array_rows
            |> UNION ALL (FROM STREAM_NEW(array_part) |> SELECT m, total)
        );
        FROM one_row
        |> WITH batch_mr AS (
            FROM raw_events
            |> MATCH_RECOGNIZE(
                PARTITION BY lk, g
                ORDER BY id
                MEASURES {measures}, IFNULL(UPPER(lk), '<null>') AS up_k
                PATTERN (press move* (release | cancel)?)
                DEFINE
                    press AS type = 'mouse_down',
                    move AS type = 'cursor_moved' AND (PREV(x, 1) IS NULL OR x >= PREV(x, 1) OR x = PREV(x, 3)),
                    release AS type = 'mouse_up',
                    cancel AS type = 'mouse_cancel'
            )
        ),
        live_last AS (
            FROM live_rows
            |> EXTEND ROW_NUMBER() OVER (PARTITION BY lk, g, m ORDER BY id DESC) AS rn
            |> WHERE rn = 1
        ),
        comp_diff AS (
            FROM batch_mr AS b
            |> FULL OUTER JOIN comp_rows AS c
               ON b.lk IS NOT DISTINCT FROM c.lk AND b.g IS NOT DISTINCT FROM c.g AND b.m = c.m
            |> WHERE b.m IS NULL OR c.m IS NULL
               OR b.fc IS DISTINCT FROM c.fc OR b.lc IS DISTINCT FROM c.lc
               OR b.r0 IS DISTINCT FROM c.r0 OR b.r1 IS DISTINCT FROM c.r1
               OR b.fx IS DISTINCT FROM c.fx OR b.lx IS DISTINCT FROM c.lx
               OR b.n IS DISTINCT FROM c.n OR b.nmx IS DISTINCT FROM c.nmx OR b.nm IS DISTINCT FROM c.nm
               OR b.lo IS DISTINCT FROM c.lo OR b.hi IS DISTINCT FROM c.hi
               OR b.total IS DISTINCT FROM c.total OR b.avg100 IS DISTINCT FROM c.avg100
               OR b.up_k IS DISTINCT FROM c.up_k
            |> AGGREGATE COUNT(*) AS n
        ),
        live_diff AS (
            FROM batch_mr AS b
            |> FULL OUTER JOIN live_last AS l
               ON b.lk IS NOT DISTINCT FROM l.lk AND b.g IS NOT DISTINCT FROM l.g AND b.m = l.m
            |> WHERE b.m IS NULL OR l.m IS NULL
               OR b.fc IS DISTINCT FROM l.fc OR b.lc IS DISTINCT FROM l.lc
               OR b.r0 IS DISTINCT FROM l.r0 OR b.r1 IS DISTINCT FROM l.r1
               OR b.fx IS DISTINCT FROM l.fx OR b.lx IS DISTINCT FROM l.lx
               OR b.n IS DISTINCT FROM l.n OR b.nmx IS DISTINCT FROM l.nmx OR b.nm IS DISTINCT FROM l.nm
               OR b.lo IS DISTINCT FROM l.lo OR b.hi IS DISTINCT FROM l.hi
               OR b.total IS DISTINCT FROM l.total OR b.avg100 IS DISTINCT FROM l.avg100
            |> AGGREGATE COUNT(*) AS n
        )
        |> SELECT
            (FROM comp_diff |> SELECT n) AS comp_mismatches,
            (FROM live_diff |> SELECT n) AS live_mismatches,
            (FROM comp_rows |> AGGREGATE COUNT(*)) AS settled,
            (FROM struct_rows |> AGGREGATE COUNT(*)) AS struct_matches,
            (FROM array_rows |> AGGREGATE COUNT(*)) AS array_matches"
    );
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, &text).await.unwrap()];
    let mk = |key: Option<&str>, g: Option<f64>, ty: &str, px: Option<f64>| Event {
        ty: ty.into(),
        key: key.map(str::to_owned),
        px,
        py: g,
        ..Event::default()
    };
    // Interleaved partitions: ('a', 1) [mixed case 'A'/'a'], ('a', 2), ('b', 1), (NULL, NULL).
    // Include dropped moves (where x < PREV(x, 1) and != PREV(x, 3)) and an echo matching PREV(x, 3).
    let batches = [
        vec![
            mk(Some("A"), Some(1.0), types::MOUSE_DOWN, Some(10.0)),
            mk(None, None, types::MOUSE_DOWN, None),
            mk(Some("b"), Some(1.0), types::MOUSE_DOWN, Some(50.0)),
            mk(Some("a"), Some(1.0), types::CURSOR_MOVED, Some(20.0)),
            mk(Some("A"), Some(2.0), types::MOUSE_DOWN, Some(100.0)),
        ],
        vec![
            mk(None, None, types::CURSOR_MOVED, Some(5.0)),
            mk(Some("a"), Some(1.0), types::CURSOR_MOVED, Some(30.0)),
            // For ('a', 1): PREV(x,1)=30, PREV(x,3)=10 -> x=10 matches PREV(x,3)!
            mk(Some("A"), Some(1.0), types::CURSOR_MOVED, Some(10.0)),
            // For ('b', 1): x=1 < PREV(x,1)=50 -> move fails, aborts open match!
            mk(Some("b"), Some(1.0), types::CURSOR_MOVED, Some(1.0)),
            mk(Some("a"), Some(1.0), types::MOUSE_UP, Some(40.0)),
        ],
        vec![
            mk(None, None, types::MOUSE_UP, Some(15.0)),
            mk(Some("A"), Some(2.0), types::MOUSE_CANCEL, Some(110.0)),
            mk(Some("a"), Some(1.0), types::MOUSE_DOWN, Some(7.0)),
            mk(Some("a"), Some(1.0), types::MOUSE_UP, Some(9.0)),
            mk(Some("b"), Some(1.0), types::MOUSE_DOWN, Some(3.0)),
            mk(Some("b"), Some(1.0), types::MOUSE_UP, Some(6.0)),
        ],
    ];
    for graph in three_graphs(&queries).await {
        tick(&graph, 0).await;
        for (i, batch) in batches.iter().enumerate() {
            graph
                .update(
                    vec![frame(batch)],
                    None,
                    false,
                    &Default::default(),
                    &Default::default(),
                )
                .await
                .unwrap();
            tick(&graph, i as u64 + 1).await;
        }
        assert!(
            graph.stream_errors().is_empty(),
            "{:?}",
            graph.stream_errors()
        );
        assert_eq!(
            first_rows(&graph).await,
            table(
                "comp_mismatches,live_mismatches,settled,struct_matches,array_matches",
                &["0,0,6,4,4"]
            )
        );
    }

    // 2. PREV(x, 16) isolation across two interleaved partitions + FLOAT64 NaN / -0.0 / +0.0 keys.
    let prev16_and_float = "
        CREATE STREAM prev16 AS (
            FROM avenger.events
            |> WHERE type = 'cursor_moved'
            |> SELECT key, CAST(px AS INT64) AS x
            |> MATCH_RECOGNIZE(
                PARTITION BY key
                MEASURES MATCH_NUMBER() AS m, MATCH_ROW_NUMBER() AS r
                ALL ROWS PER MATCH
                PATTERN (echo)
                DEFINE echo AS x = PREV(x, 16)
            )
        );
        CREATE STREAM float_live AS (
            FROM avenger.events
            |> WHERE type IN ('mouse_down', 'mouse_up')
            |> SELECT type, px, CAST(py AS INT64) AS y
            |> MATCH_RECOGNIZE(
                PARTITION BY px
                MEASURES CLASSIFIER() AS c, MATCH_NUMBER() AS m, SUM(y) AS total
                ALL ROWS PER MATCH
                PATTERN (press release?)
                DEFINE press AS type = 'mouse_down', release AS type = 'mouse_up'
            )
        );
        CREATE STREAM float_comp AS (
            FROM avenger.events
            |> WHERE type IN ('mouse_down', 'mouse_up')
            |> SELECT type, px, CAST(py AS INT64) AS y
            |> MATCH_RECOGNIZE(
                PARTITION BY px
                MEASURES MATCH_NUMBER() AS m, SUM(y) AS total
                PATTERN (press release)
                DEFINE press AS type = 'mouse_down', release AS type = 'mouse_up'
            )
        );
        CREATE TABLE prev_hits (k STRING, x INT64, m INT64, r INT64) OPTIONS(every='frame') AS (
            FROM avenger.previous.prev_hits
            |> UNION ALL (FROM STREAM_NEW(prev16) |> SELECT key, x, m, r)
        );
        CREATE TABLE fl_live (id INT64, c STRING, m INT64, total INT64) OPTIONS(every='frame') AS (
            FROM avenger.previous.fl_live
            |> UNION ALL (FROM STREAM_NEW(float_live) |> SELECT seq, c, m, total)
        );
        CREATE TABLE fl_comp (id INT64, m INT64, total INT64) OPTIONS(every='frame') AS (
            FROM avenger.previous.fl_comp
            |> UNION ALL (FROM STREAM_NEW(float_comp) |> SELECT seq, m, total)
        );
        FROM one_row
        |> SELECT
            (FROM prev_hits |> AGGREGATE STRING_AGG(CONCAT(k, ':', CAST(x AS STRING), '@', CAST(r AS STRING)), '|' ORDER BY k, r)) AS p16,
            (FROM fl_live |> WHERE c = 'release' |> AGGREGATE STRING_AGG(CONCAT(CAST(m AS STRING), ':', CAST(total AS STRING)), '|' ORDER BY id)) AS fl,
            (FROM fl_comp |> AGGREGATE STRING_AGG(CONCAT(CAST(m AS STRING), ':', CAST(total AS STRING)), '|' ORDER BY id)) AS fc";
    let queries2 = [project.run_chart(CHART, prev16_and_float).await.unwrap()];
    let mut evs = Vec::new();
    // Feed 17 interleaved cursor_moved rows for A (vals 100..115, then 100 -> matches PREV(x,16))
    // and B (vals 100..115 shifted by 1000 except B[0]=100 to catch any cross-partition bleed).
    for i in 0..17 {
        let a_val = if i == 16 { 100 } else { 100 + i };
        let b_val = if i == 16 { 200 } else { 200 + i };
        evs.push(Event {
            ty: types::CURSOR_MOVED.into(),
            key: Some("A".into()),
            px: Some(a_val as f64),
            ..Event::default()
        });
        evs.push(Event {
            ty: types::CURSOR_MOVED.into(),
            key: Some("B".into()),
            px: Some(b_val as f64),
            ..Event::default()
        });
    }
    // Float64 keys: +0.0, -0.0, NaN, and NULL — each opens then closes independently (all m=1).
    let fmk = |ty: &str, px: Option<f64>, py: f64| Event {
        ty: ty.into(),
        px,
        py: Some(py),
        ..Event::default()
    };
    evs.extend([
        fmk(types::MOUSE_DOWN, Some(0.0_f64), 10.0),
        fmk(types::MOUSE_DOWN, Some(-0.0_f64), 20.0),
        fmk(types::MOUSE_DOWN, Some(f64::NAN), 30.0),
        fmk(types::MOUSE_DOWN, None, 40.0),
        fmk(types::MOUSE_UP, Some(-0.0_f64), 2.0),
        fmk(types::MOUSE_UP, Some(0.0_f64), 1.0),
        fmk(types::MOUSE_UP, Some(f64::NAN), 3.0),
        fmk(types::MOUSE_UP, None, 4.0),
    ]);
    for graph in three_graphs(&queries2).await {
        tick(&graph, 0).await;
        graph
            .update(
                vec![frame(&evs)],
                None,
                false,
                &Default::default(),
                &Default::default(),
            )
            .await
            .unwrap();
        tick(&graph, 1).await;
        assert!(
            graph.stream_errors().is_empty(),
            "{:?}",
            graph.stream_errors()
        );
        assert_eq!(
            first_rows(&graph).await,
            "\
+-------------------+---------------------+---------------------+
| p16               | fl                  | fc                  |
+-------------------+---------------------+---------------------+
| A:100@17|B:200@17 | 1:22|1:11|1:33|1:44 | 1:22|1:11|1:33|1:44 |
+-------------------+---------------------+---------------------+"
        );
    }
}

#[tokio::test]
async fn event_stream_partition_by_chronological_order_chunking_and_multi_settle() {
    use avenger_chart::events::{frame, types, Event};
    let text = "
        CREATE STREAM live_order AS (
            FROM avenger.events
            |> WHERE type IN ('key_press', 'key_release')
            |> SELECT key, type
            |> MATCH_RECOGNIZE(
                PARTITION BY key
                MEASURES CLASSIFIER() AS phase, MATCH_NUMBER() AS m
                ALL ROWS PER MATCH
                PATTERN (press release?)
                DEFINE press AS type = 'key_press', release AS type = 'key_release'
            )
        );
        CREATE STREAM comp_order AS (
            FROM avenger.events
            |> WHERE type IN ('key_press', 'key_release')
            |> SELECT key, type, CAST(px AS INT64) AS x
            |> MATCH_RECOGNIZE(
                PARTITION BY key
                MEASURES MATCH_NUMBER() AS m, SUM(x) AS total
                PATTERN (press release)
                DEFINE press AS type = 'key_press', release AS type = 'key_release'
            )
        );
        CREATE STREAM multi_settle AS (
            FROM avenger.events
            |> WHERE type = 'cursor_moved'
            |> SELECT key, CAST(px AS INT64) AS x
            |> MATCH_RECOGNIZE(
                PARTITION BY key
                MEASURES MATCH_NUMBER() AS m, FIRST(x) AS fx
                PATTERN (a b c | a)
                DEFINE a AS x > 0, b AS x = -1, c AS x = -2
            )
        );
        CREATE TABLE live_seen (id INT64, s STRING) OPTIONS(every='frame') AS (
            FROM avenger.previous.live_seen
            |> UNION ALL (FROM STREAM_NEW(live_order) |> SELECT seq, CONCAT(key, ':', phase, '#', CAST(m AS STRING)))
        );
        CREATE TABLE comp_seen (id INT64, s STRING) OPTIONS(every='frame') AS (
            FROM avenger.previous.comp_seen
            |> UNION ALL (FROM STREAM_NEW(comp_order) |> SELECT seq, CONCAT(key, '#', CAST(m AS STRING), '=', CAST(total AS STRING)))
        );
        CREATE TABLE ms_seen (id INT64, s STRING) OPTIONS(every='frame') AS (
            FROM avenger.previous.ms_seen
            |> UNION ALL (FROM STREAM_NEW(multi_settle) |> SELECT seq, CONCAT(key, '#', CAST(m AS STRING), '=', CAST(fx AS STRING)))
        );
        FROM one_row
        |> SELECT
            (FROM live_seen |> AGGREGATE STRING_AGG(s, '|' ORDER BY id)) AS live_seq,
            (FROM comp_seen |> AGGREGATE STRING_AGG(s, '|' ORDER BY id)) AS comp_seq,
            (FROM ms_seen |> AGGREGATE STRING_AGG(s, '|' ORDER BY id)) AS ms_seq";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let mk = |key: &str, ty: &str, px: f64| Event {
        ty: ty.into(),
        key: Some(key.into()),
        px: Some(px),
        ..Event::default()
    };
    // Key sequence:
    // 1. A completes match #1 (1+2=3)
    // 2. A opens match #2 (10), B opens match #1 (100)
    // 3. A settles match #2 (10+20=30) BEFORE B settles match #1 (100+200=300)
    // Multi-settle sequence:
    // P: x=10, x=20, x=0 -> row x=0 settles BOTH P#1=10 and P#2=20 on the same row!
    let all_events = vec![
        mk("A", types::KEY_PRESS, 1.0),
        mk("A", types::KEY_RELEASE, 2.0),
        mk("A", types::KEY_PRESS, 10.0),
        mk("B", types::KEY_PRESS, 100.0),
        mk("A", types::KEY_RELEASE, 20.0),
        mk("B", types::KEY_RELEASE, 200.0),
        mk("P", types::CURSOR_MOVED, 10.0),
        mk("Q", types::CURSOR_MOVED, 50.0),
        mk("P", types::CURSOR_MOVED, 20.0),
        mk("P", types::CURSOR_MOVED, 0.0),
        mk("Q", types::CURSOR_MOVED, 0.0),
    ];
    let expected = "\
+-------------------------------------------------------------------+----------------------+----------------------+
| live_seq                                                          | comp_seq             | ms_seq               |
+-------------------------------------------------------------------+----------------------+----------------------+
| A:press#1|A:release#1|A:press#2|B:press#1|A:release#2|B:release#1 | A#1=3|A#2=30|B#1=300 | P#1=10|P#2=20|Q#1=50 |
+-------------------------------------------------------------------+----------------------+----------------------+";
    for chunk_size in [1usize, 2, all_events.len()] {
        for graph in three_graphs(&queries).await {
            tick(&graph, 0).await;
            for (i, chunk) in all_events.chunks(chunk_size).enumerate() {
                graph
                    .update(
                        vec![frame(chunk)],
                        None,
                        false,
                        &Default::default(),
                        &Default::default(),
                    )
                    .await
                    .unwrap();
                tick(&graph, i as u64 + 1).await;
            }
            assert!(
                graph.stream_errors().is_empty(),
                "{:?}",
                graph.stream_errors()
            );
            assert_eq!(
                first_rows(&graph).await,
                expected,
                "chunk_size={chunk_size}"
            );
        }
    }
}

#[tokio::test]
async fn event_stream_partition_by_reload_resets_all_partitions() {
    use avenger_chart::events::{frame, types, Event};
    let script = "
        CREATE STREAM live_holds AS (
            FROM avenger.events
            |> WHERE type IN ('key_press', 'key_release')
            |> SELECT key, type
            |> MATCH_RECOGNIZE(
                PARTITION BY key
                MEASURES CLASSIFIER() AS phase, MATCH_NUMBER() AS m
                ALL ROWS PER MATCH
                PATTERN (press release?)
                DEFINE press AS type = 'key_press', release AS type = 'key_release'
            )
        );
        CREATE STREAM comp_holds AS (
            FROM avenger.events
            |> WHERE type IN ('key_press', 'key_release')
            |> SELECT key, type
            |> MATCH_RECOGNIZE(
                PARTITION BY key
                MEASURES MATCH_NUMBER() AS m
                PATTERN (press release)
                DEFINE press AS type = 'key_press', release AS type = 'key_release'
            )
        );
        CREATE TABLE live_out (id INT64, s STRING) OPTIONS(every='frame') AS (
            FROM avenger.previous.live_out
            |> UNION ALL (FROM STREAM_NEW(live_holds) |> SELECT seq, CONCAT(key, ':', phase, '#', CAST(m AS STRING)))
        );
        CREATE TABLE comp_out (id INT64, s STRING) OPTIONS(every='frame') AS (
            FROM avenger.previous.comp_out
            |> UNION ALL (FROM STREAM_NEW(comp_holds) |> SELECT seq, CONCAT(key, '#', CAST(m AS STRING)))
        );
        FROM one_row
        |> SELECT
            (FROM live_out |> AGGREGATE STRING_AGG(s, '|' ORDER BY id)) AS l,
            (FROM comp_out |> AGGREGATE STRING_AGG(s, '|' ORDER BY id)) AS c";
    let (_root, project) = one_partition().await;
    let mk = |key: &str, ty: &str| Event {
        ty: ty.into(),
        key: Some(key.into()),
        ..Event::default()
    };
    let old =
        ChartQuery::chart_graph_of(&[project.run_chart(CHART, script).await.unwrap()]).unwrap();
    tick(&old, 0).await;
    // Complete A#1, leave A#2 and B#1 open before reload.
    deliver_input(
        &old,
        frame(&[
            mk("A", types::KEY_PRESS),
            mk("A", types::KEY_RELEASE),
            mk("A", types::KEY_PRESS),
            mk("B", types::KEY_PRESS),
        ]),
    )
    .await
    .unwrap();
    tick(&old, 1).await;

    let edit = format!("{script} |> WHERE TRUE");
    let next =
        ChartQuery::chart_graph_of(&[project.run_chart(CHART, &edit).await.unwrap()]).unwrap();
    reload_graph(&old, &next).await;

    // Releases for pre-reload open holds do not match; fresh presses restart at #1 per partition.
    deliver_input(
        &next,
        frame(&[
            mk("A", types::KEY_RELEASE),
            mk("B", types::KEY_RELEASE),
            mk("A", types::KEY_PRESS),
            mk("B", types::KEY_PRESS),
            mk("A", types::KEY_RELEASE),
            mk("B", types::KEY_RELEASE),
        ]),
    )
    .await
    .unwrap();
    tick(&next, 2).await;
    assert!(
        next.stream_errors().is_empty(),
        "{:?}",
        next.stream_errors()
    );
    assert_eq!(
        first_rows(&next).await,
        "\
+---------------------------------------------------------------------------------------+-------------+
| l                                                                                     | c           |
+---------------------------------------------------------------------------------------+-------------+
| A:press#1|A:release#1|A:press#2|B:press#1|A:press#1|B:press#1|A:release#1|B:release#1 | A#1|A#1|B#1 |
+---------------------------------------------------------------------------------------+-------------+"
    );
}

#[tokio::test]
async fn event_stream_partition_by_keyboard_mvi_controls() {
    use avenger_chart::events::{frame, types, Event};
    let text = "
        CREATE STREAM key_holds AS (
            FROM avenger.events
            |> WHERE type IN ('key_press', 'key_release')
            |> EXTEND
                CASE
                    WHEN key IN ('ArrowLeft', 'a', 'A') THEN 'left'
                    WHEN key IN ('ArrowRight', 'd', 'D') THEN 'right'
                    WHEN key IN ('Space', 'ArrowUp', 'w', 'W') THEN 'jump'
                    WHEN key IN ('r', 'R') THEN 'reset'
                END AS action
            |> WHERE action IS NOT NULL
            |> MATCH_RECOGNIZE(
                PARTITION BY action
                MEASURES
                    CLASSIFIER() AS phase,
                    MATCH_NUMBER() AS hold_id,
                    FIRST(ts) AS pressed_at,
                    timestamp_diff(LAST(ts), FIRST(ts), MILLISECOND) AS held_ms
                ALL ROWS PER MATCH
                PATTERN (press repeat* release?)
                DEFINE
                    press AS type = 'key_press',
                    repeat AS type = 'key_press',
                    release AS type = 'key_release'
            )
        );
        CREATE TABLE intents (
            id INT64, action STRING, phase STRING, hold_id INT64, held_ms INT64
        ) OPTIONS(every='frame') AS (
            FROM avenger.previous.intents
            |> UNION ALL (
                FROM STREAM_NEW(key_holds)
                |> SELECT seq, action, phase, hold_id, held_ms
            )
        );
        FROM intents |> ORDER BY id";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let kev = |ms: i64, key: &str, ty: &str| Event {
        ts: ms * 1_000,
        ty: ty.into(),
        key: Some(key.into()),
        ..Event::default()
    };
    let deliveries = [
        vec![
            kev(1000, "ArrowRight", types::KEY_PRESS),
            kev(1050, "ArrowRight", types::KEY_PRESS),
            kev(1060, "Space", types::KEY_PRESS),
        ],
        vec![
            kev(1120, "ArrowRight", types::KEY_PRESS),
            kev(1140, "Space", types::KEY_RELEASE),
            kev(1200, "ArrowRight", types::KEY_RELEASE),
            kev(1300, "d", types::KEY_PRESS),
            kev(1310, "r", types::KEY_PRESS),
        ],
    ];
    for graph in three_graphs(&queries).await {
        tick(&graph, 0).await;
        for (i, batch) in deliveries.iter().enumerate() {
            graph
                .update(
                    vec![frame(batch)],
                    None,
                    false,
                    &Default::default(),
                    &Default::default(),
                )
                .await
                .unwrap();
            tick(&graph, i as u64 + 1).await;
        }
        assert!(
            graph.stream_errors().is_empty(),
            "{:?}",
            graph.stream_errors()
        );
        assert_eq!(
            first_rows(&graph).await,
            "\
+----+--------+---------+---------+---------+
| id | action | phase   | hold_id | held_ms |
+----+--------+---------+---------+---------+
| 1  | right  | press   | 1       | 0       |
| 2  | right  | repeat  | 1       | 50      |
| 3  | jump   | press   | 1       | 0       |
| 4  | right  | repeat  | 1       | 120     |
| 5  | jump   | release | 1       | 80      |
| 6  | right  | release | 1       | 200     |
| 7  | right  | press   | 2       | 0       |
| 8  | reset  | press   | 1       | 0       |
+----+--------+---------+---------+---------+"
        );
    }
}

#[tokio::test]
async fn event_stream_partition_by_inside_grouped_component_panel() {
    use avenger_chart::events::{frame, types, Event};
    let text = "IMPORT MODULE fixture.*;
        CREATE COMPONENT key_panel(v INT64) BEGIN
            CREATE STREAM holds AS (
                FROM avenger.events
                |> WHERE type IN ('mouse_down', 'mouse_up')
                |> SELECT type, mark_id
                |> MATCH_RECOGNIZE(
                    PARTITION BY CASE WHEN mark_id = 'box' THEN 'hit' ELSE 'other' END
                    MEASURES
                        CONCAT(CLASSIFIER(), '#', CAST(MATCH_NUMBER() AS STRING)) AS note
                    ALL ROWS PER MATCH
                    PATTERN (press release?)
                    DEFINE press AS type = 'mouse_down', release AS type = 'mouse_up'
                )
            );
            CREATE STREAM comp_holds AS (
                FROM avenger.events
                |> WHERE type IN ('mouse_down', 'mouse_up')
                |> EXTEND CASE WHEN mark_id = 'box' THEN 'hit' ELSE 'other' END AS bucket
                |> SELECT type, bucket
                |> MATCH_RECOGNIZE(
                    PARTITION BY bucket
                    MEASURES
                        CONCAT(bucket, ':done#', CAST(MATCH_NUMBER() AS STRING)) AS done_note
                    PATTERN (press release)
                    DEFINE press AS type = 'mouse_down', release AS type = 'mouse_up'
                )
            );
            DECLARE last_note STRING DEFAULT 'idle';
            DECLARE last_done STRING DEFAULT 'none';
            SET last_note = IFNULL((
                FROM STREAM_NEW(holds)
                |> ORDER BY seq DESC
                |> LIMIT 1
                |> SELECT note
            ), avenger.previous.last_note);
            SET last_done = IFNULL((
                FROM STREAM_NEW(comp_holds)
                |> ORDER BY seq DESC
                |> LIMIT 1
                |> SELECT done_note
            ), avenger.previous.last_done);
            FROM GROUP ROWS
            |> AGGREGATE SUM(v) AS total
            |> SELECT CONCAT(CAST(total AS STRING), ':', last_note, '|', last_done) AS label
            |> AGGREGATE mark_text(text => label, id => 'box') AS chart;
        END;
        FROM host
        |> AGGREGATE key_panel(v, id => 'kp') AS chart GROUP BY k
        |> AGGREGATE facet_wrap(chart, k) AS chart";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    let mev = |mark_id: Option<&str>, ty: &str| Event {
        ty: ty.into(),
        mark_id: mark_id.map(str::to_owned),
        ..Event::default()
    };
    for graph in three_graphs(&queries).await {
        first_chart(&graph).await;
        deliver_input(
            &graph,
            frame(&[mev(None, types::MOUSE_DOWN), mev(None, types::MOUSE_UP)]),
        )
        .await
        .unwrap();
        assert!(
            graph.stream_errors().is_empty(),
            "{:?}",
            graph.stream_errors()
        );
        let chart = avenger_chart::Chart::from_bytes(first_chart(&graph).await).unwrap();
        let values = chart
            .tables()
            .iter()
            .map(|t| {
                pretty_format_batches(std::slice::from_ref(t))
                    .unwrap()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            values.contains("4:release#1|other:done#1")
                && values.contains("2:release#1|other:done#1"),
            "{values}"
        );
    }
}

#[tokio::test]
async fn event_stream_live_zero_agg_reload_and_measure_fault() {
    use avenger_chart::events::{frame, types, Event};
    let mk = |ty: &str, px: Option<f64>| Event {
        ty: ty.into(),
        px,
        ..Event::default()
    };

    // Zero-aggregate live measures (`MATCH_NUMBER()` and constant `1`) + mid-match reload reset.
    let reload_sql = "CREATE STREAM drags AS (
        FROM avenger.events
        |> WHERE type IN ('mouse_down', 'cursor_moved')
        |> SELECT type, CAST(px AS INT64) AS x
        |> MATCH_RECOGNIZE(
            MEASURES MATCH_NUMBER() AS m, 1 AS k, SUM(x) AS total
            ALL ROWS PER MATCH
            PATTERN (press move*)
            DEFINE press AS type = 'mouse_down', move AS type = 'cursor_moved'
        )
    );
    CREATE TABLE seen (id INT64, m INT64, k INT64, total INT64) OPTIONS(every='frame') AS (
        FROM avenger.previous.seen
        |> UNION ALL (FROM STREAM_NEW(drags) |> SELECT seq, m, k, total)
    );
    FROM seen |> ORDER BY id";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, reload_sql).await.unwrap()];
    let old = ChartQuery::chart_graph_of(&queries).unwrap();
    tick(&old, 0).await;
    old.update(
        vec![frame(&[
            mk(types::MOUSE_DOWN, Some(10.0)),
            mk(types::CURSOR_MOVED, Some(20.0)),
        ])],
        None,
        false,
        &Default::default(),
        &Default::default(),
    )
    .await
    .unwrap();
    tick(&old, 1).await;
    assert_eq!(
        first_rows(&old).await,
        table("id,m,k,total", &["1,1,1,10", "2,1,1,30"])
    );
    // Simulate reload: fresh graph restores scheduled state/sequences, starts new matcher with m=1.
    let reloaded = ChartQuery::chart_graph_of(&queries).unwrap();
    reloaded.set_scheduled(&old.scheduled().await).await;
    tick(&reloaded, 2).await;
    // A bare move after reload is dropped (open match did not survive), then press restarts m=1.
    reloaded
        .update(
            vec![frame(&[
                mk(types::CURSOR_MOVED, Some(99.0)),
                mk(types::MOUSE_DOWN, Some(7.0)),
            ])],
            None,
            false,
            &Default::default(),
            &Default::default(),
        )
        .await
        .unwrap();
    tick(&reloaded, 3).await;
    assert_eq!(
        first_rows(&reloaded).await,
        table("id,m,k,total", &["1,1,1,10", "2,1,1,30", "3,1,1,7"])
    );

    // Runtime fault inside a live measure blocks the stream without publishing partial rows.
    let fault_sql = "CREATE STREAM risky AS (
        FROM avenger.events
        |> WHERE type = 'mouse_down'
        |> SELECT CAST(px AS INT64) AS x
        |> MATCH_RECOGNIZE(
            MEASURES DIV(100, SUM(x)) AS ratio
            ALL ROWS PER MATCH
            PATTERN (press)
            DEFINE press AS TRUE
        )
    );
    CREATE TABLE seen (id INT64, ratio INT64) OPTIONS(every='frame') AS (
        FROM avenger.previous.seen
        |> UNION ALL (FROM STREAM_NEW(risky) |> SELECT seq, ratio)
    );
    FROM seen |> AGGREGATE COUNT(*) AS n";
    let queries = [project.run_chart(CHART, fault_sql).await.unwrap()];
    let graph = ChartQuery::chart_graph_of(&queries).unwrap();
    tick(&graph, 0).await;
    // Delivery 1: x=5 succeeds, then x=0 faults inside DIV(100, SUM(x)); whole delivery is dropped.
    graph
        .update(
            vec![frame(&[
                mk(types::MOUSE_DOWN, Some(5.0)),
                mk(types::MOUSE_DOWN, Some(0.0)),
            ])],
            None,
            false,
            &Default::default(),
            &Default::default(),
        )
        .await
        .unwrap();
    tick(&graph, 1).await;
    assert!(!graph.stream_errors().is_empty());
    assert_eq!(first_rows(&graph).await, table("n", &["0"]));
    // Subsequent valid delivery stays blocked until reload.
    graph
        .update(
            vec![frame(&[mk(types::MOUSE_DOWN, Some(2.0))])],
            None,
            false,
            &Default::default(),
            &Default::default(),
        )
        .await
        .unwrap();
    tick(&graph, 2).await;
    assert_eq!(first_rows(&graph).await, table("n", &["0"]));
}

// Run with cargo test --release -p avenger-sql-project --test chart_queries
// event_stream_controls -- --ignored --nocapture
#[tokio::test]
#[ignore = "timing fixture"]
async fn event_stream_controls() {
    use avenger_chart::events::{frame, types, Event};
    use std::{fmt::Write, time::Instant};
    for count in [2, 32, 128] {
        let mut script = String::new();
        for i in 0..count {
            for prefix in ["pointer", "button", "focused", "clock"] {
                writeln!(script, "DECLARE {prefix}{i} INT64 DEFAULT 0;").unwrap();
            }
        }
        for i in 0..count {
            writeln!(script,"
                CREATE STREAM hover{i} AS (
                    FROM avenger.events |> WHERE type='cursor_moved'
                    |> SELECT COALESCE(mark_id = 'track{i}',FALSE) AS hit
                    |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (edge)
                        DEFINE edge AS hit != IFNULL(PREV(hit),FALSE))
                );
                CREATE STREAM drag{i} AS (
                    FROM avenger.events |> WHERE type IN ('mouse_down','mouse_up','cursor_moved')
                    |> SELECT type,mark_id
                    |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (press motion* release?)
                        DEFINE press AS type='mouse_down' AND mark_id='track{i}',
                        motion AS type='cursor_moved', release AS type='mouse_up')
                );
                CREATE STREAM action{i} AS (FROM STREAM_MERGE(hover{i},drag{i}));
                CREATE STREAM taps{i} AS (FROM avenger.events |> WHERE type='click' AND mark_id='track{i}' |> SELECT seq);
                CREATE STREAM keys{i} AS (FROM avenger.events |> WHERE type='key_press' AND mark_id='track{i}' |> SELECT seq);
                CREATE STREAM ticks{i} AS (FROM avenger.events |> WHERE type='activate' AND mark_id='time{i}' |> SELECT seq);
            ").unwrap();
            for (prefix, source) in [
                ("pointer", "action"),
                ("button", "taps"),
                ("focused", "keys"),
                ("clock", "ticks"),
            ] {
                writeln!(script,"SET {prefix}{i}=avenger.previous.{prefix}{i}+(FROM STREAM_NEW({source}{i}) |> AGGREGATE COUNT(*));").unwrap();
            }
        }
        script.push_str("FROM one_row |> SELECT pointer0,button0,focused0,clock0");
        let (_root, project) = one_partition().await;
        let start = Instant::now();
        let queries = [project.run_chart(CHART, &script).await.unwrap()];
        let graph = ChartQuery::chart_graph_of(&queries).unwrap();
        first_rows(&graph).await;
        let cold = start.elapsed();
        let event = |ty: &str, target: Option<&str>| {
            frame(&[Event {
                ty: ty.into(),
                mark_id: target.map(str::to_owned),
                ..Default::default()
            }])
        };
        let mut elapsed = vec![];
        for _ in 0..100 {
            let outside = event(types::CURSOR_MOVED, None);
            let start = Instant::now();
            let changed = graph
                .update(
                    vec![outside],
                    None,
                    false,
                    &Default::default(),
                    &Default::default(),
                )
                .await
                .unwrap();
            elapsed.push(start.elapsed());
            assert!(!changed);
        }
        assert!(
            graph.stream_errors().is_empty(),
            "{:?}",
            graph.stream_errors()
        );
        let stats = graph.stream_stats();
        assert_eq!(stats.len(), 6 * count);
        assert_eq!(stats.iter().filter(|s| s.2.is_some()).count(), 4 * count);
        assert!(stats
            .iter()
            .filter_map(|s| s.2.as_ref())
            .all(|s| s.end == 0));
        elapsed.sort();
        let mut idle = vec![];
        for _ in 0..100 {
            let start = Instant::now();
            let changed = graph
                .update(
                    vec![],
                    None,
                    false,
                    &Default::default(),
                    &Default::default(),
                )
                .await
                .unwrap();
            idle.push(start.elapsed());
            assert!(!changed);
        }
        idle.sort();
        let start = Instant::now();
        for (ty, target) in [
            (types::CURSOR_MOVED, Some("track0")),
            (types::CURSOR_MOVED, Some("track0")),
            (types::MOUSE_DOWN, Some("track0")),
            (types::CURSOR_MOVED, None),
            (types::MOUSE_UP, None),
        ] {
            graph
                .update(
                    vec![event(ty, target)],
                    None,
                    false,
                    &Default::default(),
                    &Default::default(),
                )
                .await
                .unwrap();
        }
        assert_eq!(
            first_rows(&graph).await,
            table("pointer0,button0,focused0,clock0", &["5,0,0,0"]),
            "errors {:?}, stats {:?}, input {}",
            graph.stream_errors(),
            graph.stream_stats().get(..6),
            graph.has_input_statements()
        );
        let gesture = start.elapsed();
        assert!(graph.stream_errors().is_empty());
        let retained: usize = graph
            .stream_stats()
            .iter()
            .filter_map(|s| s.2.map(|r| r.bytes))
            .sum();
        assert_eq!(retained, 0, "the readers have consumed the gesture");
        eprintln!(
            "{count} controls, cold {cold:?}, idle {:?}, update median {:?} p95 {:?}, gesture to output {gesture:?}, unread {retained} bytes",
            idle[50], elapsed[50], elapsed[95]
        );
    }
}

#[tokio::test]
async fn event_stream_reload_drops_a_pending_press() {
    let script = "DECLARE n INT64 DEFAULT 0;
        CREATE STREAM pairs AS (FROM avenger.events |> MATCH_RECOGNIZE(
            MEASURES FIRST(seq) AS id PATTERN (press release)
            DEFINE press AS type='mouse_down', release AS type='mouse_up'));
        SET n=avenger.previous.n + (FROM STREAM_NEW(pairs) |> AGGREGATE COUNT(*)) OPTIONS(every='frame');
        FROM one_row |> SELECT n";
    let (_root, project) = one_partition().await;
    let old =
        ChartQuery::chart_graph_of(&[project.run_chart(CHART, script).await.unwrap()]).unwrap();
    tick(&old, 0).await;
    let frames = clicks(&["x"]);
    deliver_input(&old, frames[1].slice(0, 1)).await.unwrap();
    tick(&old, 10).await;
    let state = old.scheduled().await;
    let edit = format!("{script} |> WHERE TRUE");
    let query = project.run_chart(CHART, &edit).await.unwrap();
    let next = ChartQuery::chart_graph_of(&[query]).unwrap();
    next.set_scheduled(&state).await;
    // Even a presentation-only edit breaks the match. A fresh pair still works.
    deliver_input(&next, frames[1].slice(1, 1)).await.unwrap();
    tick(&next, 20).await;
    assert_eq!(first_rows(&next).await, table("n", &["0"]));
    deliver_input(&next, frames[1].slice(0, 2)).await.unwrap();
    tick(&next, 30).await;
    assert_eq!(first_rows(&next).await, table("n", &["1"]));
}

#[tokio::test]
async fn redrawing_a_reloaded_stream_does_not_tick_the_model() {
    let script = "DECLARE n INT64 DEFAULT 0;
        CREATE STREAM events AS (FROM avenger.events |> SELECT type);
        SET n=avenger.previous.n + 1 + (FROM STREAM_NEW(events) |> AGGREGATE COUNT(*)) OPTIONS(every='frame');
        FROM one_row |> SELECT n";
    let (_root, project) = one_partition().await;
    let old =
        ChartQuery::chart_graph_of(&[project.run_chart(CHART, script).await.unwrap()]).unwrap();
    assert_eq!(first_rows(&old).await, table("n", &["1"]));
    let state = old.scheduled().await;
    let edit = format!("{script} |> WHERE TRUE");
    let next =
        ChartQuery::chart_graph_of(&[project.run_chart(CHART, &edit).await.unwrap()]).unwrap();
    next.set_scheduled(&state).await;
    assert_eq!(first_rows(&next).await, table("n", &["1"]));
    tick(&next, 10).await;
    assert_eq!(first_rows(&next).await, table("n", &["2"]));
}

#[tokio::test]
async fn reload_continues_raw_merge_and_output_sequences_independently() {
    let text = "CREATE STREAM a AS (FROM avenger.events |> WHERE type = 'click' |> SELECT seq AS origin, type);
              CREATE STREAM b AS (FROM avenger.events |> SELECT seq AS origin, type);
              CREATE STREAM c AS (FROM STREAM_MERGE(a,b) |> WHERE type='click' |> SELECT seq AS merged, origin);
              CREATE TABLE hits (id INT64, at_merge INT64, at_host INT64) AS (
                  FROM avenger.previous.hits |> UNION ALL (FROM STREAM_NEW(c) |> SELECT seq, merged, origin)
              );
              FROM hits |> ORDER BY id";
    let (_root, project) = one_partition().await;
    let make = || async {
        ChartQuery::chart_graph_of(&[project.run_chart(CHART, text).await.unwrap()]).unwrap()
    };
    let old = make().await;
    tick(&old, 0).await;
    deliver_input(&old, clicks(&[]).remove(0)).await.unwrap();
    assert_eq!(
        first_rows(&old).await,
        table("id,at_merge,at_host", &["1,1,1", "2,2,1"])
    );
    let restored = make().await;
    // The reload row reaches the merge via b but c filters it out.
    reload_graph(&old, &restored).await;
    assert_eq!(
        first_rows(&restored).await,
        table("id,at_merge,at_host", &["1,1,1", "2,2,1"])
    );
    deliver_input(&restored, clicks(&[]).remove(0))
        .await
        .unwrap();
    let answer = first_rows(&restored).await;
    assert_eq!(
        answer,
        table("id,at_merge,at_host", &["1,1,1", "2,2,1", "3,4,3", "4,5,3"])
    );
}

// Exercise the example's actual private stream, forward mark reference and
// ordered reducer with a small, observable data source.
#[tokio::test]
async fn component_input_updates_choices_without_replaying_actions() {
    use avenger_chart::events::{frame, types, Event};
    let text = "IMPORT MODULE fixture.*;
        IMPORT MODULE avenger.controls.text_input; IMPORT MODULE avenger.controls.radio;
        DECLARE cutoff STRING DEFAULT '4' WITH STREAM;
        DECLARE chosen STRING DEFAULT 'a' WITH STREAM;
        FROM one_row |> SELECT text_input(cutoff, &cutoff, id => 'cutoff') AS control;
        FROM host |> WHERE v<=CAST(cutoff AS INT64) |> AGGREGATE radio(chosen, &chosen, k, id=>'picker') AS chart";
    let (_root, project, scans) = project().await;
    let parts = query_parts(text);
    let queries = project
        .run_parts(CHART, text, &parts, &Overrides::new())
        .await
        .unwrap();
    let click = |pos: usize, value: &str| Event {
        ty: types::CLICK.into(),
        mark_id: Some("picker.option".into()),
        button: Some("left".into()),
        instance: Some(0),
        key_texts: vec![Some(pos.to_string()), Some(format!(r#""{value}""#))],
        plot_marks: vec![Some("picker.option".into())],
        ..Default::default()
    };
    let key = |key: &str| Event {
        ty: types::KEY_PRESS.into(),
        key: Some(key.into()),
        focused: Some("picker".into()),
        ..Default::default()
    };
    let right = || key("ArrowRight");
    let left = || key("ArrowLeft");
    for graph in three_graphs(&queries).await {
        first_chart(&graph).await;
        let warm = scans.load(Ordering::SeqCst);
        let burst = [click(1, "b"), left(), left()];
        for split in 0..burst.len() {
            for part in [&burst[..split], &burst[split..]] {
                if !part.is_empty() {
                    deliver_input(&graph, frame(part)).await.unwrap();
                }
            }
            assert_eq!(scheduled(&graph, "chosen").to_string(), "c");
            deliver_input(&graph, frame(&[right()])).await.unwrap();
            assert_eq!(scheduled(&graph, "chosen").to_string(), "a");
        }
        assert_eq!(scans.load(Ordering::SeqCst), warm);
        let mut last_cutoff = 4;
        for (cutoff, actions, expected) in [
            (2, vec![click(2, "c")], "a"),
            (2, vec![click(1, "c")], "a"), // slot 1 now belongs to b
            (2, vec![left()], "b"),
            (0, vec![right()], "b"),
            (4, vec![], "b"),
            (1, vec![], "b"),
            (1, vec![right()], "a"),
            (4, vec![right(), right()], "c"),
            (2, vec![left()], "b"),
        ] {
            if cutoff != last_cutoff {
                deliver_input(&graph, text_edit("cutoff", &cutoff.to_string()))
                    .await
                    .unwrap();
                last_cutoff = cutoff;
            }
            if !actions.is_empty() {
                deliver_input(&graph, frame(&actions)).await.unwrap();
            }
            assert_eq!(
                scheduled(&graph, "chosen").to_string(),
                expected,
                "cutoff {cutoff}"
            );
        }
    }
}

#[tokio::test]
async fn component_input_splits_panels_in_live_and_saved_graphs() {
    let text = "IMPORT MODULE fixture.*;
        CREATE COMPONENT totals(v INT64) BEGIN
          CREATE VIEW available AS (FROM GROUP ROWS |> WHERE v>0);
          CREATE TABLE summary AS (FROM available |> AGGREGATE SUM(v) AS amount);
          FROM one_row |> WITH s AS (FROM summary |> AGGREGATE SUM(amount) AS n)
          |> CROSS JOIN s AS a |> CROSS JOIN s AS b |> SELECT FORMAT('total %d',LEAST(a.n,b.n)) AS label |> AGGREGATE mark_text(text=>label) AS chart;
        END;
        FROM host |> AGGREGATE totals(v,id=>'per_key') AS chart GROUP BY k
        |> AGGREGATE facet_wrap(chart,k) AS chart";
    let (_root, project) = one_partition().await;
    let queries = [project.run_chart(CHART, text).await.unwrap()];
    for graph in three_graphs(&queries).await {
        let chart = avenger_chart::Chart::from_bytes(first_chart(&graph).await).unwrap();
        let values = chart
            .tables()
            .iter()
            .map(|t| {
                pretty_format_batches(std::slice::from_ref(t))
                    .unwrap()
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            values.contains("total 4") && values.contains("total 2"),
            "{values}"
        );
    }
}

#[tokio::test]
async fn component_input_snaps_on_pointer_motion_and_domain_changes() {
    use avenger_chart::events::{frame, types, Event};
    let text = "IMPORT MODULE fixture.*;
        IMPORT MODULE avenger.controls.text_input;
        DECLARE cutoff STRING DEFAULT '4' WITH STREAM;
        CREATE TOOL snap(value_x FLOAT64) BEGIN
            DECLARE cursor_x FLOAT64 DEFAULT 1.0;
            DECLARE nearest FLOAT64;
            SET cursor_x=IFNULL((
                FROM STREAM_NEW(avenger.events)
                |> WHERE type='cursor_moved'
                |> ORDER BY seq DESC |> LIMIT 1
                |> SELECT inverted.probe.x
            ),avenger.previous.cursor_x);
            SET nearest=(
                FROM GROUP ROWS
                |> ORDER BY ABS(value_x-cursor_x),value_x
                |> LIMIT 1 |> SELECT value_x
            );
            FROM one_row
            |> SELECT IFNULL(FORMAT('snap %.1f',nearest),'empty') AS label
            |> AGGREGATE layer(
                mark_symbol(x=>0.0,y=>0.0,opacity=>0,interactive=>FALSE,id=>'probe'),
                mark_text(text=>label)
            ) AS chart;
        END;
        FROM one_row |> SELECT text_input(cutoff, &cutoff, id => 'cutoff') AS control;
        FROM host |> WHERE v<=CAST(cutoff AS INT64)
        |> AGGREGATE mark_symbol(x=>v*1.0,y=>v*1.0,tools=>[snap(v,id=>'tool')]) AS chart";
    let (_root, project) = one_partition().await;
    let parts = query_parts(text);
    let queries = project
        .run_parts(CHART, text, &parts, &Overrides::new())
        .await
        .unwrap();
    for graph in three_graphs(&queries).await {
        first_chart(&graph).await;
        let pointer = Event {
            ty: types::CURSOR_MOVED.into(),
            px: Some(20.0),
            py: Some(30.0),
            plot_marks: vec![Some("tool.probe".into())],
            inverted_texts: vec![Some("3.8".into()), Some("0.5".into())],
            ..Default::default()
        };
        deliver_input(&graph, frame(&[pointer])).await.unwrap();
        for (cutoff, expected) in [
            (4, "snap 4.0"),
            (2, "snap 2.0"),
            (0, "empty"),
            (3, "snap 3.0"),
        ] {
            deliver_input(&graph, text_edit("cutoff", &cutoff.to_string()))
                .await
                .unwrap();
            let data = graph
                .run(&Default::default(), &Default::default(), None)
                .await
                .unwrap();
            let chart = avenger_chart::Chart::from_bytes(chart_bytes(&data[1])).unwrap();
            let labels = chart
                .tables()
                .iter()
                .map(|t| {
                    pretty_format_batches(std::slice::from_ref(t))
                        .unwrap()
                        .to_string()
                })
                .collect::<Vec<_>>()
                .join(" ");
            assert!(labels.contains(expected), "{expected}: {labels}");
        }
    }
}

#[tokio::test]
async fn component_input_table_combines_current_rows_and_a_new_batch_on_reload() {
    let sql = |cutoff| {
        format!(
            "IMPORT MODULE fixture.*;
        CREATE COMPONENT totals(v INT64) BEGIN
            DECLARE hits INT64 DEFAULT 0;
            CREATE TABLE options_now(n INT64) AS (
                FROM GROUP ROWS |> AGGREGATE COUNT(*) AS n
            );
            SET hits=avenger.previous.hits + (FROM options_now |> SELECT n)
                * (FROM STREAM_NEW(avenger.events) |> WHERE type='click' |> AGGREGATE COUNT(*));
            FROM one_row |> AGGREGATE mark_text(text=>CAST(hits AS STRING)) AS chart;
        END;
        FROM host |> WHERE v<={cutoff} |> AGGREGATE totals(v,id=>'control') AS chart"
        )
    };
    let (_root, project) = one_partition().await;
    let old = project
        .run_chart(CHART, &sql(2))
        .await
        .unwrap()
        .chart_graph()
        .unwrap();
    let next = project
        .run_chart(CHART, &sql(3))
        .await
        .unwrap()
        .chart_graph()
        .unwrap();
    first_chart(&old).await;
    deliver_input(&old, clicks(&[]).remove(0)).await.unwrap();
    assert_eq!(scheduled(&old, "control.hits"), ScalarValue::from(2_i64));
    reload_graph(&old, &next).await;
    assert_eq!(scheduled(&next, "control.hits"), ScalarValue::from(2_i64));
    deliver_input(&next, clicks(&[]).remove(0)).await.unwrap();
    assert_eq!(scheduled(&next, "control.hits"), ScalarValue::from(5_i64));
}

#[tokio::test]
async fn component_input_links_output_readers_to_the_filtering_selection() {
    let (_root, project) = one_partition().await;
    let text = "IMPORT MODULE fixture.*; IMPORT MODULE avenger.tools.*;
        DECLARE pick SELECTION;
        DECLARE total INT64 WITH STREAM;
        CREATE COMPONENT counter(OUT on_total STREAM (value INT64), v INT64) BEGIN
            DECLARE h INT64;
            SET h=(FROM GROUP ROWS |> AGGREGATE COUNT(*));
            INSERT INTO on_total FROM STREAM_NEW(STREAM_CHANGES(h)) |> SELECT value;
            FROM one_row |> AGGREGATE mark_text(text=>CAST(h AS STRING)) AS chart;
        END;
        FROM host |> AGGREGATE mark_symbol(x=>v,y=>k,tools=>[select(&pick,type=>interval(channels=>['x']))]) AS chart;
        FROM host |> WHERE pick |> AGGREGATE counter(&total,v) AS chart;
        FROM one_row |> SELECT total";
    let queries = [
        "FROM host |> AGGREGATE mark_symbol",
        "FROM host |> WHERE pick",
        "FROM one_row |> SELECT total",
    ];
    assert!(connected(&project, text, &queries, queries[2])
        .await
        .contains(&0));
    // Adding an event source promotes the SET to an input-driven schedule.
    let with_events = text.replace(
        "SET h=",
        "SET h=(FROM STREAM_NEW(avenger.events) |> AGGREGATE COUNT(*)) + ",
    );
    let reader = run_part(&project, &with_events, queries[2]).await.unwrap();
    assert!(reader.reads().contains("pick"));
    assert!(reader.named_selections().contains("pick"));
}

#[tokio::test]
async fn component_input_links_a_private_input_table_to_the_filtering_slider() {
    let (_root, project) = one_partition().await;
    let text = "IMPORT MODULE fixture.*; IMPORT MODULE avenger.controls.text_input;
        DECLARE cutoff STRING DEFAULT '2' WITH STREAM;
        CREATE COMPONENT counter(v INT64) BEGIN
            CREATE TABLE snap (v INT64) AS (
                FROM avenger.previous.snap |> UNION ALL (FROM GROUP ROWS |> SELECT v)
            );
            FROM snap |> AGGREGATE mark_text(text=>CAST(COUNT(*) AS STRING)) AS chart;
        END;
        FROM one_row |> SELECT text_input(cutoff, &cutoff) AS chart;
        FROM host |> WHERE v>=CAST(cutoff AS INT64) |> AGGREGATE counter(v) AS chart";
    let queries = [
        "FROM one_row |> SELECT text_input",
        "FROM host |> WHERE v>=CAST(cutoff",
    ];
    assert_eq!(
        connected(&project, text, &queries, queries[1]).await,
        [0, 1]
    );
}

#[tokio::test]
async fn positioned_layout_preserves_units_and_row_order_after_baking() {
    use avenger_chart::{proto::node::Node, Chart};
    let sql = "FROM UNNEST([1,2]) AS n
        |> AGGREGATE layout_agg(item(text_box(n), position=>'absolute', left=>n, top=>'10%'),
              position=>'relative', right=>2 ORDER BY n DESC) AS chart";
    let (_root, project) = one_partition().await;
    let query = project.run_chart(CHART, sql).await.unwrap();
    for graph in three_graphs(&[query]).await {
        let c = Chart::from_bytes(first_chart(&graph).await).unwrap();
        let Some(Node::Layout(root)) = &c.root().node else {
            panic!()
        };
        assert_eq!(root.right, "2px");
        assert_eq!(root.children.len(), 2);
        for (child, x) in root.children.iter().zip(["2px", "1px"]) {
            let item = child.item.as_ref().unwrap();
            assert_eq!(
                (&*item.position, &*item.left, &*item.top),
                ("absolute", x, "10%")
            );
        }
    }
}

#[tokio::test]
async fn positioned_fps_samples_updates_by_elapsed_script_time() {
    use avenger_chart::{proto::node::Node, Chart};
    use avenger_query_graph::{chart_graph::ChartGraph, ReplayClock};
    let time = |ms| (std::time::UNIX_EPOCH + Duration::from_millis(ms)).into();
    let clock = ReplayClock::new(time(0));
    let (_root, project, _) = project_in(SessionContext::new_with_config(clock.config())).await;
    let sql = "IMPORT MODULE avenger.controls.fps;
             FROM one_row |> AGGREGATE mark_symbol(x => 1, controls => [
                 fps(id => 'left'), item(fps(id => 'right'),position=>'absolute',right=>8)
             ]) AS chart";
    let query = project.run_chart(CHART, sql).await.unwrap();
    let live = query.chart_graph().unwrap();
    let mut state = avenger_sql::bake::baked_session().unwrap().state();
    state.config_mut().set_extension(clock.clone());
    let file = live.bake(&state).await.unwrap().encode().await.unwrap();
    assert!(file.warnings.is_empty(), "{:?}", file.warnings);
    let decoded = ChartGraph::decode(&file.bytes, &state).unwrap();
    for (graph, steps, interval) in [(&live, 30, 500), (&decoded, 45, 750)] {
        let check = |bytes: Vec<u8>, expected: &str| {
            let chart = Chart::from_bytes(bytes).unwrap();
            let Some(Node::Plot(p)) = &chart.root().node else {
                panic!()
            };
            assert_eq!(p.controls.len(), 2);
            assert_eq!(
                p.controls[1]
                    .guide
                    .as_ref()
                    .unwrap()
                    .item
                    .as_ref()
                    .unwrap()
                    .right,
                "8px"
            );
            for child in &p.controls {
                let Some(Node::Component(c)) = &child.node else {
                    panic!()
                };
                let Some(Node::Text(t)) = &c.children[0].node else {
                    panic!()
                };
                let v = chart.value(t.value.as_ref().unwrap());
                let text = datafusion::arrow::util::display::array_value_to_string(v, 0).unwrap();
                assert_eq!(
                    text,
                    expected,
                    "steps = {steps}, values = {:?}",
                    graph.scheduled_values()
                );
            }
        };
        clock.set_time(time(10000));
        if steps == 30 {
            tick(graph, 0).await;
        }
        check(first_chart(graph).await, "— FPS");
        for i in 1..steps {
            clock.set_time(time(10000 + 10 * i));
            tick(graph, i * 10).await;
        }
        check(first_chart(graph).await, "— FPS");
        clock.set_time(time(10000 + interval));
        tick(graph, interval).await;
        let (clauses, values) = (Default::default(), Default::default());
        let run = || graph.run(&clauses, &values, None);
        let sampled = run().await.unwrap();
        check(chart_bytes(&sampled[0]), "60 FPS");
        tick(graph, interval + 1).await;
        let again = run().await.unwrap();
        // The counter changed, but both displayed rates stayed the same.
        // A host running the graph again can reuse the chart result.
        assert!(Arc::ptr_eq(sampled[0][0].column(0), again[0][0].column(0)));
        clock.set_time(time(2000));
        tick(graph, interval + 2).await;
        check(first_chart(graph).await, "— FPS");
        clock.set_time(time(3000));
        tick(graph, interval + 1002).await;
        check(first_chart(graph).await, "1 FPS");
    }
}

#[tokio::test]
async fn a_constant_badge_moves_in_a_baked_layout() {
    use avenger_chart::{proto::node::Node, Chart};
    let sql = "DECLARE x FLOAT64 DEFAULT 8.0;
        SET x = (FROM one_row |> SELECT avenger.previous.x + 1.0) OPTIONS (every = 'frame');
        FROM one_row |> SELECT layout(
            item(text_box('Label'), position=>'absolute', left=>x)
        ) AS chart";
    let (_root, project) = one_partition().await;
    let query = project.run_chart(CHART, sql).await.unwrap();
    for graph in three_graphs(&[query]).await {
        let mut offsets = Vec::new();
        for t in [0, 16] {
            tick(&graph, t).await;
            let c = Chart::from_bytes(first_chart(&graph).await).unwrap();
            let Some(Node::Layout(root)) = &c.root().node else {
                panic!()
            };
            offsets.push(root.children[0].item.as_ref().unwrap().left.clone());
        }
        assert_ne!(offsets[0], offsets[1]);
    }
}

#[tokio::test]
async fn player_stands_alone_or_in_a_guide_and_keeps_its_input_after_baking() {
    use avenger_chart::{
        events::{self, types, Event},
        Chart,
    };
    for (hosted, text) in [
        (false, include_str!("../../examples/canvas/player.av.sql")),
        (
            true,
            include_str!("../../examples/canvas/hosted-player.av.sql"),
        ),
    ] {
        let (root, mut project) = one_partition().await;
        write(
            root.path(),
            "modules/transport.av.sql",
            include_str!("../../examples/canvas/modules/transport.av.sql"),
        );
        project.reload_all().await.unwrap();
        let query = project.run_chart(CHART, text).await.unwrap();
        for graph in three_graphs(&[query]).await {
            for (kind, pointed, value) in [
                ("", 0, 35),
                (types::MOUSE_DOWN, 23, 23),
                (types::CURSOR_MOVED, 88, 88),
                (types::MOUSE_UP, 88, 88),
                (types::CURSOR_MOVED, 12, 88),
                (types::MOUSE_DOWN, 34, 34),
                (types::MOUSE_CANCEL, 34, 34),
                (types::CURSOR_MOVED, 12, 34),
                (types::KEY_PRESS, 0, 100),
                (types::CLICK, 0, 0),
            ] {
                if !kind.is_empty() {
                    graph
                        .update(
                            vec![events::frame(&[Event {
                                ty: kind.to_string(),
                                button: matches!(
                                    kind,
                                    types::MOUSE_DOWN | types::MOUSE_UP | types::CLICK
                                )
                                .then(|| "left".into()),
                                mark_id: (kind == types::CLICK).then(|| "player.reset".into()),
                                focused: Some("player".into()),
                                key: (kind == types::KEY_PRESS).then(|| "End".into()),
                                plot_marks: vec![Some("player.thumb".into())],
                                inverted_texts: vec![Some(pointed.to_string()), None],
                                ..Default::default()
                            }])],
                            None,
                            false,
                            &Default::default(),
                            &Default::default(),
                        )
                        .await
                        .unwrap();
                }
                let chart = Chart::from_bytes(first_chart(&graph).await).unwrap();
                let resolved = chart.resolve();
                let thumb = resolved
                    .tree
                    .layers
                    .iter()
                    .find(|l| l.identity.name() == "player.thumb")
                    .unwrap();
                assert_eq!(resolved.tree.plots[thumb.plot].host, hosted.then_some(0));
                let frames = thumb.table.column_by_name("frame_number").unwrap();
                assert!(!frames.is_null(0));
                assert_eq!(
                    frames
                        .as_any()
                        .downcast_ref::<Int64Array>()
                        .unwrap()
                        .value(0),
                    value,
                    "{kind}"
                );
            }
        }
    }
}

#[tokio::test]
async fn inline_toolbar_updates_the_bar_and_readout_after_baking() {
    use avenger_chart::{
        proto::{encoding::Kind, node::Node, Channel},
        Chart,
    };
    use datafusion::arrow::util::display::array_value_to_string;
    let (_root, project) = one_partition().await;
    let toolbar = include_str!("../../examples/canvas/toolbar.av.sql");
    let floating = toolbar.replace("layout(", "item(layout(").replace(
        "]\n       )",
        "]\n       ), position => 'absolute', bottom => 12)",
    );
    assert_ne!(toolbar, floating);
    for (sql, placed) in [(toolbar, false), (floating.as_str(), true)] {
        let query = project.run_chart(CHART, sql).await.unwrap();
        for graph in three_graphs(&[query]).await {
            for frame in [35, 45] {
                if frame == 45 {
                    let event = avenger_chart::events::Event {
                        ty: avenger_chart::events::types::KEY_PRESS.into(),
                        key: Some("PageUp".into()),
                        focused: Some("slider_1".into()),
                        ..Default::default()
                    };
                    deliver_input(&graph, avenger_chart::events::frame(&[event]))
                        .await
                        .unwrap();
                }
                let chart = Chart::from_bytes(first_chart(&graph).await).unwrap();
                let resolved = chart.resolve();
                let tree = &resolved.tree;
                let [view] = tree.plots[0].plot.controls.as_slice() else {
                    panic!()
                };
                assert_eq!(view.guide.as_ref().unwrap().item.is_some(), placed);
                let Some(Node::Layout(row)) = &view.node else {
                    panic!()
                };
                let Some(Node::Text(label)) = &row.children[2].node else {
                    panic!()
                };
                assert_eq!(
                    array_value_to_string(chart.value(label.value.as_ref().unwrap()), 0).unwrap(),
                    frame.to_string()
                );
                {
                    let layer = &tree.layers[0];
                    let (_, width) = layer
                        .mark
                        .encodings()
                        .find(|(c, _)| *c == Channel::Width)
                        .unwrap();
                    let value = match width.kind.as_ref().unwrap() {
                        Kind::DirectValue(v) => chart.value(v),
                        Kind::DirectField(name) => layer.table.column_by_name(name).unwrap(),
                        _ => panic!(),
                    };
                    assert_eq!(
                        array_value_to_string(value, 0)
                            .unwrap()
                            .parse::<f64>()
                            .unwrap(),
                        frame as f64
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn baked_controls_keep_their_order_and_borrow_only_requested_scales() {
    use avenger_chart::{proto::Channel, resolve::ControlRef, Chart};
    let (_root, project) = one_partition().await;
    let text = "IMPORT MODULE avenger.controls.*;
        DECLARE show STRING DEFAULT 'visible' WITH STREAM;
        DECLARE t FLOAT64 DEFAULT 0 WITH STREAM;
        CREATE COMPONENT badge()
        OPTIONS (inherit_scales = ['color','size'])
        BEGIN
          FROM UNNEST(['local']) AS k
          |> AGGREGATE layout(text_box('Key'), mark_symbol(color => k, size => size(datum(50)))) AS chart;
        END;
        FROM UNNEST([STRUCT(0.0 AS year, 'a' AS name), STRUCT(5.0, 'b')])
        |> AGGREGATE mark_symbol(x => year, color => name,
            controls => [badge(id => 'badge'), text_input(show, &show),
                         playback(t, &t, year, id => 'play')]) AS chart";
    let query = project.run_chart(CHART, text).await.unwrap();
    for graph in three_graphs(&[query]).await {
        let chart = Chart::from_bytes(first_chart(&graph).await).unwrap();
        let resolved = chart.resolve();
        assert!(matches!(
            resolved.tree.plots[0].controls.as_slice(),
            [
                ControlRef::View { .. },
                ControlRef::View { .. },
                ControlRef::View { .. }
            ]
        ));
        let group = resolved
            .scales
            .iter()
            .find(|g| g.channel == Channel::Color)
            .unwrap();
        assert_eq!(
            group.members.iter().map(|m| m.fits).collect::<Vec<_>>(),
            [true, false]
        );
        assert!(resolved
            .scales
            .iter()
            .any(|g| g.channel == Channel::Size && g.members[0].fits));
    }
}

#[tokio::test]
async fn floating_badges_keep_facet_partitions_and_shared_sales_scale() {
    use avenger_chart::{
        proto::{node::Node, Channel},
        Chart,
    };
    let (_root, project) = one_partition().await;
    let sql = include_str!("../../examples/canvas/regions.av.sql");
    let query = project.run_chart(CHART, sql).await.unwrap();
    for graph in three_graphs(&[query]).await {
        let chart = Chart::from_bytes(first_chart(&graph).await).unwrap();
        let resolved = chart.resolve();
        let plots = &resolved.tree.plots;
        assert_eq!(plots.len(), 2);
        assert_ne!(plots[0].identity.panel_key(), plots[1].identity.panel_key());
        let mut labels = Vec::new();
        for plot in plots {
            let [view] = plot.plot.controls.as_slice() else {
                panic!()
            };
            assert_eq!(
                view.guide
                    .as_ref()
                    .unwrap()
                    .item
                    .as_ref()
                    .unwrap()
                    .position_area,
                "center"
            );
            let Some(Node::Text(t)) = &view.node else {
                panic!()
            };
            labels.push(
                datafusion::arrow::util::display::array_value_to_string(
                    chart.value(t.value.as_ref().unwrap()),
                    0,
                )
                .unwrap(),
            );
        }
        labels.sort();
        assert_eq!(labels, ["Peak 20", "Peak 200"]);
        let groups: Vec<_> = resolved
            .scales
            .iter()
            .filter(|g| g.channel == Channel::Y)
            .collect();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].members.len(), 2);
    }
}

#[tokio::test]
async fn argument_title_survives_forwarding_and_baking_without_reading_the_target() {
    let (root, mut project) = one_partition().await;
    write(
        root.path(),
        "modules/captions.av.sql",
        "MODULE captions;
        CREATE PRIVATE COMPONENT badge(target BOOL NOT AGGREGATE, OUT on_change STREAM (value BOOL)) BEGIN
            INSERT INTO on_change OPTIONS (every = 1000) FROM one_row |> SELECT NOT avenger.previous.target AS value;
            FROM one_row |> SELECT text_box(ARGUMENT_TITLE(target)) AS chart;
        END;
        CREATE PUBLIC COMPONENT settings(enabled BOOL NOT AGGREGATE, OUT on_change STREAM (value BOOL)) BEGIN
            FROM one_row |> SELECT badge(enabled, &on_change) AS chart;
        END;",
    );
    project.reload_all().await.unwrap();
    let sql = "IMPORT MODULE captions;
        DECLARE show_grid BOOL DEFAULT FALSE WITH STREAM;
        FROM one_row |> SELECT captions.settings(show_grid, &show_grid) AS chart";
    let queries = [project.run_chart(CHART, sql).await.unwrap()];
    for graph in three_graphs(&queries).await {
        assert!(
            graph.variable_reads().is_empty(),
            "{:?}",
            graph.variable_reads()
        );
        for (at, value) in [(0, false), (1000, true)] {
            tick(&graph, at).await;
            assert_eq!(
                scheduled(&graph, "show_grid"),
                ScalarValue::Boolean(Some(value))
            );
            let output = graph
                .run(&Default::default(), &Default::default(), None)
                .await
                .unwrap();
            assert_eq!(first_caption(&output[0]), "show_grid");
        }
    }
}

fn first_caption(output: &[RecordBatch]) -> String {
    let chart = avenger_chart::Chart::from_bytes(chart_bytes(output)).unwrap();
    let resolved = chart.resolve();
    let label = resolved
        .tree
        .boxes
        .iter()
        .find_map(|b| {
            let avenger_chart::proto::node::Node::Text(t) = b.node else {
                return None;
            };
            Some(chart.value(t.value.as_ref().unwrap()))
        })
        .unwrap();
    datafusion::arrow::util::display::array_value_to_string(label.as_ref(), 0).unwrap()
}

#[tokio::test]
async fn argument_title_keeps_the_title_expression_dependency() {
    let (_root, project) = one_partition().await;
    let sql = "IMPORT MODULE avenger.controls.*;
        DECLARE heading STRING DEFAULT 'Weight' WITH STREAM;
        CREATE COMPONENT caption(v ANY TYPE) BEGIN
            FROM one_row |> SELECT text_box(ARGUMENT_TITLE(v)) AS chart;
        END;
        FROM UNNEST([1,2,3]) AS mass |> AGGREGATE vconcat(
            caption(x(mass, title => UPPER(heading))), text_input(heading, &heading, id => 'heading')
        ) AS chart";
    let queries = [project.run_chart(CHART, sql).await.unwrap()];
    for graph in three_graphs(&queries).await {
        for title in ["Mass (g)", "Body mass"] {
            deliver_input(&graph, text_edit("heading", title))
                .await
                .unwrap();
            let output = graph
                .run(&Default::default(), &Default::default(), None)
                .await
                .unwrap();
            assert_eq!(first_caption(&output[0]), title.to_uppercase());
        }
    }
}

#[tokio::test]
async fn checkbox_counts_completed_gestures_across_frames_and_graph_round_trips() {
    use avenger_chart::events::{frame, Event};
    let (_root, project) = one_partition().await;
    let key = |ty: &str, key: &str| Event {
        ty: ty.into(),
        focused: Some("gate".into()),
        key: Some(key.into()),
        ..Default::default()
    };
    let pointer = |ty: &str| Event {
        ty: ty.into(),
        button: Some("left".into()),
        mark_id: Some("gate.row".into()),
        ..Default::default()
    };
    let down = pointer("mouse_down");
    let up = pointer("mouse_up");
    let click = pointer("click");
    let press = key("key_press", "Space");
    let release = key("key_release", "Space");
    let escape = key("key_press", "Escape");
    let blur = Event {
        ty: "blur".into(),
        mark_id: Some("gate".into()),
        ..Default::default()
    };
    let cancel = pointer("mouse_cancel");
    let double = pointer("double_click");
    for initial in [None, Some(false), Some(true)] {
        let default = initial.map_or("NULL", |b| if b { "TRUE" } else { "FALSE" });
        let sql = format!(
            "IMPORT MODULE avenger.controls.*;
            DECLARE flag BOOL DEFAULT {default} WITH STREAM;
            FROM one_row |> SELECT checkbox(flag, &flag, id => 'gate') AS chart, flag"
        );
        let queries = [project.run_chart(CHART, &sql).await.unwrap()];
        for graph in three_graphs(&queries).await {
            let even = Some(initial.unwrap_or(false));
            let odd = Some(!initial.unwrap_or(false));
            for (batch, expected) in [
                (vec![], initial),
                (vec![&down, &escape, &up, &press, &blur, &release], initial),
                // A held Space repeats in a later frame after Escape.
                (vec![&press, &escape], initial),
                (vec![&press, &release], initial),
                (vec![&press, &cancel, &press, &release, &down, &up], initial),
                (vec![&down, &up, &click, &down, &up, &click, &double], even),
                (vec![&press, &press, &down], even),
                (vec![&release, &release], odd),
                (vec![&up, &click], even),
                (vec![&press, &escape, &release, &down, &cancel, &up], even),
            ] {
                let events: Vec<_> = batch.into_iter().cloned().collect();
                if !events.is_empty() {
                    deliver_input(&graph, frame(&events)).await.unwrap();
                }
                let out = graph
                    .run(&Default::default(), &Default::default(), None)
                    .await
                    .unwrap();
                assert_eq!(
                    ScalarValue::try_from_array(out[0][0].column(1), 0).unwrap(),
                    ScalarValue::Boolean(expected),
                    "{default}, {events:?}"
                );
            }
        }
    }
}

#[tokio::test]
async fn sql_slider_fits_finite_rows_and_applies_batched_keys_in_order() {
    use avenger_chart::events::{frame, types, Event};
    let (_root, project, _) = project().await;
    let sql = "IMPORT MODULE avenger.controls.slider;
        DECLARE distance FLOAT64 WITH STREAM;
        FROM UNNEST([NULL, 2.5, 7.5, 5.0, CAST('NaN' AS FLOAT64), CAST('inf' AS FLOAT64)]) AS x
        |> AGGREGATE slider(distance, &distance, x, id => 'distance_control') AS chart";
    let query = project.run_chart(CHART, sql).await.unwrap();
    let key = |key: &str| Event {
        ty: types::KEY_PRESS.into(),
        key: Some(key.into()),
        focused: Some("distance_control".into()),
        ..Default::default()
    };
    for graph in three_graphs(&[query]).await {
        first_chart(&graph).await;
        assert!(scheduled(&graph, "distance").is_null());
        for (keys, expected) in [
            (vec![key("ArrowRight")], 2.55),
            (vec![key("End"), key("PageDown")], 7.0),
            (vec![key("Home"), key("ArrowLeft")], 2.5),
        ] {
            deliver_input(&graph, frame(&keys)).await.unwrap();
            assert_eq!(scheduled(&graph, "distance"), ScalarValue::from(expected));
        }
        assert!(graph.fallbacks().is_empty());
    }
}

#[tokio::test]
async fn slider_keys_visit_the_next_stop_even_between_steps_and_above_float_precision() {
    use avenger_chart::events::{frame, types, Event};
    let (_root, project, _) = project().await;
    let sql = "IMPORT MODULE avenger.controls.slider;
        DECLARE off_grid INT64 DEFAULT 8 WITH STREAM;
        DECLARE large INT64 DEFAULT 9007199254740992 WITH STREAM;
        FROM one_row |> AGGREGATE layout(
          slider(off_grid, &off_grid, domain => [0, 10], step => 3, id => 'small'),
          slider(large, &large, domain => [9007199254740992, 9007199254741002], id => 'big')) AS chart";
    let query = project.run_chart(CHART, sql).await.unwrap();
    let right = |id: &str| Event {
        ty: types::KEY_PRESS.into(),
        key: Some("ArrowRight".into()),
        focused: Some(id.into()),
        ..Default::default()
    };
    for graph in three_graphs(&[query]).await {
        first_chart(&graph).await;
        deliver_input(&graph, frame(&[right("small"), right("big")]))
            .await
            .unwrap();
        assert_eq!(scheduled(&graph, "off_grid"), ScalarValue::from(9_i64));
        assert_eq!(
            scheduled(&graph, "large"),
            ScalarValue::from(9_007_199_254_740_993_i64)
        );
    }
}

#[tokio::test]
async fn checkboxes_do_not_retarget_space_or_clear_values_when_choices_change() {
    use avenger_chart::events::{frame, types, Event};
    let (_root, project, _) = project().await;
    let sql = "IMPORT MODULE fixture.*;
        IMPORT MODULE avenger.controls.text_input; IMPORT MODULE avenger.controls.checkboxes;
        DECLARE cutoff STRING DEFAULT '4' WITH STREAM;
        DECLARE picked ARRAY<STRING> DEFAULT ['c'] WITH STREAM;
        FROM one_row |> SELECT text_input(cutoff, &cutoff, id => 'cutoff') AS control;
        FROM host |> WHERE v <= CAST(cutoff AS INT64) |> AGGREGATE checkboxes(picked, &picked, k, id => 'picker') AS chart";
    let parts = query_parts(sql);
    let queries = project
        .run_parts(CHART, sql, &parts, &Overrides::new())
        .await
        .unwrap();
    let key = |ty: &str, key: &str| Event {
        ty: ty.into(),
        key: Some(key.into()),
        focused: Some("picker".into()),
        ..Default::default()
    };
    let down = || key(types::KEY_PRESS, "Space");
    let up = || key(types::KEY_RELEASE, "Space");
    let next = || key(types::KEY_PRESS, "ArrowRight");
    for graph in three_graphs(&queries).await {
        first_chart(&graph).await;
        let mut last_cutoff = 4;
        for (cutoff, actions, expected) in [
            (4, vec![down(), key(types::KEY_PRESS, "Escape")], "[c]"),
            (4, vec![down(), up()], "[c]"), // A repeat cannot undo Escape.
            (4, vec![down(), next()], "[c]"), // Moving cancels the press.
            (4, vec![down(), up()], "[c]"),
            (4, vec![down()], "[c]"),       // Space is held on b.
            (1, vec![down(), up()], "[c]"), // A repeat must not switch to a.
            (0, vec![down(), up()], "[c]"),
            (4, vec![down(), up(), next(), down(), up()], "[b]"),
            (1, vec![down(), up()], "[a]"), // An edit writes only visible items.
        ] {
            if cutoff != last_cutoff {
                deliver_input(&graph, text_edit("cutoff", &cutoff.to_string()))
                    .await
                    .unwrap();
                last_cutoff = cutoff;
            }
            deliver_input(&graph, frame(&actions)).await.unwrap();
            assert_eq!(
                scheduled(&graph, "picked").to_string(),
                expected,
                "cutoff {cutoff}"
            );
        }
    }
}

#[tokio::test]
async fn radio_preserves_explicit_order_and_clears_across_graph_round_trips() {
    use avenger_chart::events::{frame, types, Event};
    let (_root, project) = one_partition().await;
    let sql = "IMPORT MODULE avenger.controls.radio;
        DECLARE n INT64 WITH STREAM;
        FROM one_row |> AGGREGATE radio(n, &n, domain => [30, 10, NULL, 30, 20], clear_label => 'All', id => 'level') AS chart";
    let query = project.run_chart(CHART, sql).await.unwrap();
    let key = |key: &str| Event {
        ty: types::KEY_PRESS.into(),
        key: Some(key.into()),
        focused: Some("level".into()),
        ..Default::default()
    };
    for graph in three_graphs(&[query]).await {
        first_chart(&graph).await;
        for (keys, expected) in [
            (vec!["ArrowDown"], Some(30)),
            (vec!["ArrowRight", "ArrowDown"], Some(20)),
            (vec!["ArrowRight"], None),
            (vec!["ArrowUp"], Some(20)),
            (vec!["ArrowLeft"], Some(10)),
        ] {
            let events = keys.into_iter().map(key).collect::<Vec<_>>();
            deliver_input(&graph, frame(&events)).await.unwrap();
            assert_eq!(scheduled(&graph, "n"), ScalarValue::Int64(expected));
        }
    }
}

#[tokio::test]
async fn a_project_copy_of_dropdown_gets_the_same_tokens_and_argument_checks() {
    let (root, mut project) = one_partition().await;
    let source = include_str!("../../avenger-sql/src/library/standard/avenger/controls.av.sql");
    let start = source
        .find("CREATE PRIVATE AGGREGATE FUNCTION choice_list")
        .unwrap();
    let end = source.find("CREATE PUBLIC COMPONENT radio").unwrap();
    let body = source[start..end].replace("COMPONENT dropdown", "COMPONENT picker");
    write(
        root.path(),
        "modules/custom.av.sql",
        &format!("MODULE custom;\n{body}"),
    );
    project.reload_all().await.unwrap();
    let sql = "IMPORT MODULE custom;
        DECLARE n INT64 DEFAULT 9 WITH STREAM;
        FROM one_row |> AGGREGATE custom.picker(n, &n, domain => [20, 10], id => 'local') AS chart";
    let q = project.run_chart(CHART, sql).await.unwrap();
    for graph in three_graphs(&[q]).await {
        first_chart(&graph).await;
        let event = avenger_chart::events::Event {
            ty: avenger_chart::events::types::ACTIVATE.into(),
            mark_id: Some("local.choices".into()),
            key_texts: vec![Some("10".into())],
            ..Default::default()
        };
        deliver_input(&graph, avenger_chart::events::frame(&[event]))
            .await
            .unwrap();
        assert_eq!(scheduled(&graph, "n"), ScalarValue::Int64(Some(10)));
    }
    for arg in ["label", "group_label", "option_disabled"] {
        let bad = sql.replace(
            "domain => [20, 10]",
            &format!("domain => NULL, {arg} => NULL"),
        );
        let err = project
            .run_chart(CHART, &bad)
            .await
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains("cannot be supplied together"), "{err}");
    }
}

#[tokio::test]
async fn dropdown_only_delivers_current_choices_to_their_owner() {
    use avenger_chart::events::{frame, types, Event};
    let (_root, project) = one_partition().await;
    let sql = "IMPORT MODULE avenger.controls.dropdown;
        DECLARE n INT64 WITH STREAM;
        DECLARE m INT64 DEFAULT 20 WITH STREAM;
        DECLARE seen INT64 DEFAULT 0;
        CREATE STREAM public_rows AS (FROM avenger.events |> SELECT type);
        SET seen = avenger.previous.seen + (FROM STREAM_NEW(public_rows) |> AGGREGATE COUNT(*));
        FROM one_row |> AGGREGATE layout(
          dropdown(n, &n, domain => [30, 10, NULL, 30, 20], clear_label => 'All', id => 'level'),
          dropdown(m, &m, domain => [30, 10, 20], id => 'other')
        ) AS chart";
    let query = project.run_chart(CHART, sql).await.unwrap();
    let activate = |token: &str| Event {
        ty: types::ACTIVATE.into(),
        key_texts: vec![Some(token.into())],
        mark_id: Some("level.choices".into()),
        tool_recipients: Some(vec![]),
        ..Default::default()
    };
    for graph in three_graphs(&[query]).await {
        first_chart(&graph).await;
        for (events, expected) in [
            (vec![activate("30")], Some(30)),
            (vec![activate("999")], Some(30)),
            (vec![activate("20"), activate("10")], Some(10)),
            (vec![activate("NULL")], None),
        ] {
            deliver_input(&graph, frame(&events)).await.unwrap();
            assert_eq!(scheduled(&graph, "n"), ScalarValue::Int64(expected));
            assert_eq!(scheduled(&graph, "m"), ScalarValue::Int64(Some(20)));
            assert_eq!(scheduled(&graph, "seen"), ScalarValue::Int64(Some(0)));
        }
    }
}

#[tokio::test]
async fn dropdown_checks_availability_and_uses_the_typed_value_even_for_identical_labels() {
    use avenger_chart::events::{frame, types, Event};
    let (_root, project) = one_partition().await;
    let sql = "IMPORT MODULE avenger.controls.dropdown;
        DECLARE n INT64 DEFAULT 9 WITH STREAM;
        FROM UNNEST([1,2,2,3]) AS v
        |> AGGREGATE dropdown(n, &n, v, label => 'Same', option_disabled => v=2, id => 'field') AS chart";
    let query = project.run_chart(CHART, sql).await.unwrap();
    for graph in three_graphs(&[query]).await {
        first_chart(&graph).await;
        for (i, n) in [(1, 9), (2, 3), (0, 1)] {
            let event = Event {
                ty: types::ACTIVATE.into(),
                mark_id: Some("field.choices".into()),
                key_texts: vec![Some((i + 1).to_string())],
                ..Default::default()
            };
            deliver_input(&graph, frame(&[event])).await.unwrap();
            assert_eq!(scheduled(&graph, "n"), ScalarValue::Int64(Some(n)));
        }
    }
}

#[tokio::test]
async fn popup_actions_belong_to_the_declaring_component_in_live_and_saved_graphs() {
    use avenger_chart::events::{frame, types, Event};
    let (_root, project) = one_partition().await;
    let sql = "DECLARE n INT64 DEFAULT 0 WITH STREAM;
        DECLARE m INT64 DEFAULT 0 WITH STREAM;
        DECLARE seen INT64 DEFAULT 0;
        SET seen = avenger.previous.seen + (FROM STREAM_NEW(avenger.events) |> AGGREGATE COUNT(*));
        CREATE COMPONENT counter(total INT64 NOT AGGREGATE, OUT on_change STREAM (value INT64)) BEGIN
          INSERT INTO on_change
          FROM STREAM_NEW(avenger.events)
          |> WHERE type = 'activate' AND mark_id = 'add' AND popup_session IS NOT NULL
          |> AGGREGATE COUNT(*) AS delta
          |> WHERE delta > 0
          |> SELECT avenger.previous.total + delta AS value;
          FROM one_row |> SELECT popup(text_box('Edit'),
            button(text_box('Add'), id => 'add'), id => 'menu') AS chart;
        END;
        FROM one_row |> SELECT layout(counter(n, &n, id=>'first'),counter(m, &m, id=>'second')) AS chart";
    let query = project.run_chart(CHART, sql).await.unwrap();
    for graph in three_graphs(&[query]).await {
        first_chart(&graph).await;
        let action = |ty: &str, part: &str| Event {
            ty: ty.into(),
            mark_id: Some(format!("first.{part}")),
            popup_session: Some("session".into()),
            tool_recipients: Some(vec![]),
            ..Default::default()
        };
        deliver_input(
            &graph,
            frame(&[
                action(types::POPUP_OPEN, "menu"),
                action(types::ACTIVATE, "add"),
                action(types::POPUP_CLOSE, "menu"),
            ]),
        )
        .await
        .unwrap();
        assert_eq!(scheduled(&graph, "n"), ScalarValue::Int64(Some(1)));
        assert_eq!(scheduled(&graph, "m"), ScalarValue::Int64(Some(0)));
        assert_eq!(scheduled(&graph, "seen"), ScalarValue::Int64(Some(0)));
    }
}

#[tokio::test]
async fn popup_activation_only_updates_its_own_facet() {
    use avenger_chart::{
        events::{frame, types, Event},
        proto::node::Node,
        Chart,
    };
    let (_root, project) = one_partition().await;
    let sql="CREATE COMPONENT counter(v INT64) BEGIN
  DECLARE n INT64 DEFAULT 0;
  SET n = avenger.previous.n + (FROM STREAM_NEW(avenger.events) |> WHERE type='activate' AND mark_id='more' |> AGGREGATE COUNT(*));
  FROM GROUP ROWS |> AGGREGATE MAX(v) AS x |> SELECT popup(text_box(FORMAT('Count %d',n)),button(text_box('Add'),id=>'more'),id=>'menu') AS chart;
END;
FROM UNNEST([1,2]) AS v |> EXTEND v AS k
|> AGGREGATE counter(v,id=>'counter') AS chart GROUP BY k
|> AGGREGATE facet_wrap(chart,k) AS chart;";
    let query = project.run_chart(CHART, sql).await.unwrap();
    for graph in three_graphs(&[query]).await {
        let chart = Chart::from_bytes(first_chart(&graph).await).unwrap();
        let resolved = chart.resolve();
        let mut owners = resolved
            .tree
            .boxes
            .iter()
            .filter_map(|b| b.action_owner(&resolved.tree))
            .filter(|o| o.id == "counter.more");
        let first = owners.next().unwrap();
        assert_ne!(first.panel, owners.next().unwrap().panel);
        let add = Event {
            ty: types::ACTIVATE.into(),
            mark_id: Some(first.id),
            panel: first.panel,
            popup_session: Some("ticket".into()),
            ..Default::default()
        };
        deliver_input(&graph, frame(&[add])).await.unwrap();
        let chart = Chart::from_bytes(first_chart(&graph).await).unwrap();
        let labels = chart
            .resolve()
            .tree
            .boxes
            .iter()
            .filter_map(|b| {
                let Node::Text(t) = b.node else { return None };
                let v = ScalarValue::try_from_array(chart.value(t.value.as_ref().unwrap()), 0)
                    .unwrap()
                    .to_string();
                v.starts_with("Count").then_some(v)
            })
            .collect::<Vec<_>>();
        assert_eq!(labels, ["Count 1", "Count 0"]);
    }
}

#[tokio::test]
async fn controlled_edits_and_apply_reduce_in_order_in_live_and_saved_graphs() {
    use avenger_chart::events::{frame, types, Event};
    let (_root, project) = one_partition().await;
    let query = project
        .run_chart(CHART, include_str!("../../examples/popups/title.av.sql"))
        .await
        .unwrap();
    for graph in three_graphs(&[query]).await {
        first_chart(&graph).await;
        let row = |kind: &str, part: &str, session: &str, text: Option<&str>| Event {
            ty: kind.into(),
            mark_id: Some(format!("editor.{part}")),
            popup_session: Some(session.into()),
            key_texts: text.into_iter().map(|s| Some(s.to_owned())).collect(),
            edit_revision: if text.is_some() { 42 } else { 0 },
            tool_recipients: Some(vec![]),
            ..Default::default()
        };
        let open = |s| row(types::POPUP_OPEN, "menu", s, None);
        let apply = |s| row(types::ACTIVATE, "apply", s, None);
        let edit = |s, line| row(types::INPUT, "field.editor", s, Some(line));
        let close = |s| row(types::POPUP_CLOSE, "menu", s, None);
        deliver_input(&graph, frame(&[open("A"), edit("A", "   "), apply("A")]))
            .await
            .unwrap();
        assert_eq!(scheduled(&graph, "caption").to_string(), "Orders");
        assert_eq!(scheduled(&graph, "editor.active").to_string(), "A");
        deliver_input(
            &graph,
            frame(&[
                edit("A", "  Net  "),
                apply("A"),
                row(types::ACTIVATE, "clear", "A", None),
                close("A"),
            ]),
        )
        .await
        .unwrap();
        assert_eq!(scheduled(&graph, "caption").to_string(), "Net");
        assert_eq!(scheduled(&graph, "editor.finished").to_string(), "A");
        let mut output = graph
            .run(&Default::default(), &Default::default(), None)
            .await
            .unwrap();
        let batches = output.remove(0);
        let mut bytes = chart_bytes(&batches);
        avenger_chart::results::attach_edit_revision(&batches[0], &mut bytes);
        let web = avenger_chart::Chart::from_bytes(bytes).unwrap();
        let native =
            avenger_chart::results::QueryResult::new(batches[0].schema(), batches).unwrap();
        assert_eq!(native.chart(0, 0), Some(&web));
        assert_eq!(web.message().edit_revision, 42);
        deliver_input(
            &graph,
            frame(&[open("B"), edit("B", "Discard"), apply("A"), close("A")]),
        )
        .await
        .unwrap();
        assert_eq!(scheduled(&graph, "editor.active").to_string(), "B");
        deliver_input(
            &graph,
            frame(&[row(types::ACTIVATE, "cancel", "B", None), open("C")]),
        )
        .await
        .unwrap();
        assert_eq!(scheduled(&graph, "editor.draft").to_string(), "Net");
        deliver_input(&graph, frame(&[apply("C")])).await.unwrap();
        assert_eq!(scheduled(&graph, "editor.finished").to_string(), "C");
    }
}

#[tokio::test]
async fn hsv_color_conversions_survive_baking() {
    use avenger_chart::events::{frame, types, Event};
    let (_root, project) = one_partition().await;
    let sql = "DECLARE swatch STRING;
        SET swatch = (FROM STREAM_NEW(avenger.events)
          |> WHERE type = 'activate' |> ORDER BY seq DESC |> LIMIT 1
          |> EXTEND COLOR_TO_HSV(mark_id) AS c
          |> SELECT CONCAT(COLOR_HEX(mark_id), '/', COLOR_FROM_HSV(c.h,c.s,c.v,c.a)));
        FROM one_row |> SELECT text_box(swatch) AS chart";
    let query = project.run_chart(CHART, sql).await.unwrap();
    for graph in three_graphs(&[query]).await {
        first_chart(&graph).await;
        for (name, expected) in [
            ("blue", Some("#0000ff/#0000ff")),
            ("#abc8", Some("#aabbcc88/#aabbcc88")),
            ("bad!", None),
        ] {
            deliver_input(
                &graph,
                frame(&[Event {
                    ty: types::ACTIVATE.into(),
                    mark_id: Some(name.into()),
                    ..Default::default()
                }]),
            )
            .await
            .unwrap();
            assert_eq!(scheduled(&graph, "swatch").try_as_str().flatten(), expected);
        }
    }
}

#[tokio::test]
async fn color_picker_orders_edits_and_confirms_once_in_live_and_saved_graphs() {
    use avenger_chart::events::{frame, types, Event};
    let (_root, project) = one_partition().await;
    let query = project
        .run_chart(
            CHART,
            include_str!("../../examples/color-picker/orders.av.sql"),
        )
        .await
        .unwrap();
    for graph in three_graphs(&[query]).await {
        first_chart(&graph).await;
        let row = |kind: &str, part: &str, session: &str, text: Option<&str>| Event {
            ty: kind.into(),
            mark_id: Some(format!("picker.{part}")),
            popup_session: Some(session.into()),
            key_texts: text.into_iter().map(|s| Some(s.to_owned())).collect(),
            tool_recipients: Some(vec![]),
            ..Default::default()
        };
        let open = |s| row(types::POPUP_OPEN, "trigger", s, None);
        let apply = |s| row(types::ACTIVATE, "actions.apply", s, None);
        let edit = |s, line| row(types::INPUT, "actions.hex", s, Some(line));
        deliver_input(
            &graph,
            frame(&[open("A"), edit("A", "abc"), edit("A", "xy"), apply("A")]),
        )
        .await
        .unwrap();
        assert_eq!(scheduled(&graph, "ink").to_string(), "#356ad4");
        deliver_input(
            &graph,
            frame(&[edit("A", "f000"), apply("A"), edit("A", "fff"), apply("A")]),
        )
        .await
        .unwrap();
        assert_eq!(scheduled(&graph, "ink").to_string(), "#ff000000");
        assert_eq!(scheduled(&graph, "picker.finished").to_string(), "A");

        deliver_input(
            &graph,
            frame(&[open("B"), edit("B", "12345678"), apply("A")]),
        )
        .await
        .unwrap();
        assert_eq!(scheduled(&graph, "ink").to_string(), "#ff000000");
        deliver_input(&graph, frame(&[apply("B")])).await.unwrap();
        assert_eq!(scheduled(&graph, "ink").to_string(), "#12345678");
        // A typed palette color becomes the starting point for arrow navigation.
        let right = Event {
            key: Some("ArrowRight".into()),
            focused: Some("picker.presets".into()),
            ..row(types::KEY_PRESS, "presets", "C", None)
        };
        deliver_input(
            &graph,
            frame(&[open("C"), edit("C", "475569"), right, apply("C")]),
        )
        .await
        .unwrap();
        assert_eq!(scheduled(&graph, "ink").to_string(), "#94a3b8");
    }
}
