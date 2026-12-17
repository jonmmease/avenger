//! The session of `avenger view`, without its window, on copies of avenger-sql-project's fixture
//! project: which changes of the project's files run the chart again, which restyle it, and which
//! do nothing, and the errors of a run that fails. A query runs with the queries of its file that
//! change it and that it changes, as a column, and a file alone runs every one of its queries.

use std::path::{Path, PathBuf};
use std::time::Duration;

use avenger_chart::results::Shape;
use avenger_cli::view::{Column, Outcome, Section, Session};

mod common;

/// A copy of the fixture project in a temporary directory, by its canonical root, with a
/// document of one labeled cell.
fn project() -> (tempfile::TempDir, PathBuf) {
    let (directory, root) = common::project();
    std::fs::write(
        directory.path().join("charts/steps-summaries.av.sql"),
        r#"IMPORT MODULE vega_datasets;
CREATE TABLE heavy AS (
    FROM vega_datasets.cars
    |> WHERE Weight_in_lbs > 3000
);

CREATE TABLE heavy_by_origin AS (
    FROM heavy
    |> AGGREGATE COUNT(*) AS cars GROUP BY Origin
);

CREATE VIEW wet_days AS (
    FROM vega_datasets.seattle_weather
    |> WHERE precipitation > 0
);
"#,
    )
    .unwrap();
    std::fs::write(
        directory.path().join("charts/datasets.av.sql"),
        r#"IMPORT MODULE vega_datasets;





CREATE TABLE seattle_weather AS FROM vega_datasets.seattle_weather;"#,
    )
    .unwrap();
    std::fs::create_dir_all(root.join("reports")).unwrap();
    std::fs::write(root.join("reports/overview.av.qmd"), REPORT).unwrap();
    (directory, root)
}

const REPORT: &str = "# Report\n\n```{avenger-sql}\n#| label: fig-weather\nIMPORT MODULE summaries.*; FROM wet_days |> AGGREGATE mark_bar(x => weather, y => COUNT(*)) AS chart\n```\n";

/// The kinds of `outcomes`, in order.
fn kinds(outcomes: &[Outcome]) -> Vec<&'static str> {
    (outcomes.iter())
        .map(|outcome| match outcome {
            Outcome::Published { .. } => "published",
            Outcome::Ran(_) => "ran",
            Outcome::Rows(_) => "rows",
            Outcome::Column(_) => "column",
            Outcome::Sections(_) => "sections",
            Outcome::Failed(_) => "failed",
            Outcome::Restyled(_) => "restyled",
            Outcome::StyleFailed(_) => "style error",
        })
        .collect()
}

/// Writes `text` to the file `path` of the project at `root`, and gives the session's outcomes.
async fn edit(session: &mut Session, root: &Path, path: &str, text: &str) -> Vec<Outcome> {
    std::fs::write(root.join(path), text).unwrap();
    session.changed(&[root.join(path)]).await
}

#[tokio::test]
async fn the_window_follows_the_nearest_manifest() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let child = root.join("child");
    std::fs::create_dir(&child).unwrap();
    let chart = child.join("chart.av.sql");
    std::fs::write(&chart, "FROM UNNEST([1]) AS x |> SELECT x").unwrap();
    let target = chart.to_str().unwrap();
    assert!(Session::open(target)
        .await
        .err()
        .unwrap()
        .contains("avenger.toml"));
    std::fs::write(root.join("avenger.toml"), "").unwrap();
    let (mut session, _) = Session::open(target).await.unwrap();
    assert_eq!(session.watched_directory(), root);
    edit(&mut session, &child, "avenger.toml", "").await;
    assert_eq!(session.watched_directory(), child);
    let manifest = child.join("avenger.toml");
    std::fs::remove_file(&manifest).unwrap();
    session.changed(&[manifest]).await;
    assert_eq!(session.watched_directory(), root);
}

#[tokio::test]
async fn the_chart_runs_again_when_its_text_or_what_it_reads_changes() {
    let (_directory, root) = project();
    let chart = root.join("charts/origins.av.sql");
    let (mut session, first) = Session::open(chart.to_str().unwrap()).await.unwrap();
    let Outcome::Ran(result) = &first else {
        panic!("the chart runs when the window opens");
    };
    assert_eq!(result.shape(), Shape::Chart);

    // Its own text.
    let text = "IMPORT MODULE vega_datasets; IMPORT MODULE summaries.*; FROM heavy_by_origin\n|> JOIN vega_datasets.regions USING (Origin)\n|> AGGREGATE mark_bar(x => region, y => cars) AS chart\n";
    let outcomes = edit(&mut session, &root, "charts/origins.av.sql", text).await;
    assert_eq!(kinds(&outcomes), ["ran"]);
    // A module that defines a table the chart reads.
    let summaries = std::fs::read_to_string(root.join("modules/summaries.av.sql")).unwrap();
    let heavier = summaries.replace("Weight_in_lbs > 3000", "Weight_in_lbs > 4000");
    let outcomes = edit(&mut session, &root, "modules/summaries.av.sql", &heavier).await;
    assert_eq!(kinds(&outcomes), ["ran"]);
    // The window must also follow a file through a module view.
    let with_view = format!("{heavier}\nCREATE PUBLIC VIEW areas AS FROM vega_datasets.regions;");
    edit(&mut session, &root, "modules/summaries.av.sql", &with_view).await;
    let through_view = text.replace("vega_datasets.regions", "areas");
    let outcomes = edit(&mut session, &root, "charts/origins.av.sql", &through_view).await;
    assert_eq!(kinds(&outcomes), ["ran"]);
    let outcomes = edit(
        &mut session,
        &root,
        "data/regions.csv",
        "Origin,region\nUSA,Americas\n",
    )
    .await;
    assert_eq!(kinds(&outcomes), ["ran"]);
    // Without the join, the chart reads no table of that file, so its change does nothing.
    let text = "IMPORT MODULE summaries.*; FROM heavy_by_origin\n|> AGGREGATE mark_bar(x => Origin, y => cars) AS chart\n";
    edit(&mut session, &root, "charts/origins.av.sql", text).await;
    let outcomes = edit(
        &mut session,
        &root,
        "data/regions.csv",
        "Origin,region\nUSA,North America\n",
    )
    .await;
    assert_eq!(kinds(&outcomes), Vec::<&str>::new());
    // The manifest, which opens the project again.
    let manifest = std::fs::read_to_string(root.join("avenger.toml")).unwrap();
    let outcomes = edit(&mut session, &root, "avenger.toml", &manifest).await;
    assert_eq!(kinds(&outcomes), ["restyled", "ran"]);
}

#[tokio::test]
async fn changing_an_import_alone_restyles_without_running_queries() {
    let (_directory, root) = project();
    let path = "charts/origins.av.sql";
    let chart = root.join(path);
    let sql = std::fs::read_to_string(&chart).unwrap();
    let (mut session, _) = Session::open(chart.to_str().unwrap()).await.unwrap();
    let imported = format!("IMPORT STYLESHEET 'later.css';\n{sql}");
    assert_eq!(
        kinds(&edit(&mut session, &root, path, &imported).await),
        ["style error"]
    );
    assert_eq!(
        kinds(
            &edit(
                &mut session,
                &root,
                "styles/later.css",
                "mark { opacity: 0.5; }"
            )
            .await
        ),
        ["restyled"]
    );
    let sheet = root.join("styles/later.css");
    std::fs::remove_file(&sheet).unwrap();
    assert_eq!(kinds(&session.changed(&[sheet]).await), ["style error"]);
    for name in ["std:reset.css", "std:base.css"] {
        let changed = format!(
            "{};\nIMPORT STYLESHEET '{name}';",
            sql.trim_end().trim_end_matches(';')
        );
        let outcomes = edit(&mut session, &root, path, &changed).await;
        assert_eq!(kinds(&outcomes), ["restyled"]);
    }
    assert_eq!(
        kinds(&edit(&mut session, &root, path, &sql).await),
        ["restyled"]
    );
}

#[tokio::test]
async fn a_stylesheet_restyles_and_another_chart_does_nothing() {
    let (_directory, root) = project();
    let chart = root.join("charts/origins.av.sql");
    let (mut session, _) = Session::open(chart.to_str().unwrap()).await.unwrap();
    let css = std::fs::read_to_string(root.join("styles/main.css")).unwrap();
    let outcomes = edit(
        &mut session,
        &root,
        "styles/main.css",
        &format!("{css}\nmark {{ color: red; }}\n"),
    )
    .await;
    assert_eq!(kinds(&outcomes), ["restyled"]);
    let warm = std::fs::read_to_string(root.join("charts/weather/warm-days.av.sql")).unwrap();
    let outcomes = edit(
        &mut session,
        &root,
        "charts/weather/warm-days.av.sql",
        &format!("{warm}\n"),
    )
    .await;
    assert_eq!(kinds(&outcomes), Vec::<&str>::new());
}

#[tokio::test]
async fn a_run_that_fails_gives_its_errors() {
    let (_directory, root) = project();
    let chart = root.join("charts/origins.av.sql");
    let (mut session, _) = Session::open(chart.to_str().unwrap()).await.unwrap();
    let text = "IMPORT MODULE summaries.*; FROM heavy_by_origin\n|> AGGREGATE mark_bar(x => Origin, y => nope) AS chart\n";
    let outcomes = edit(&mut session, &root, "charts/origins.av.sql", text).await;
    let [Outcome::Failed(errors)] = outcomes.as_slice() else {
        panic!("a failure: {:?}", kinds(&outcomes));
    };
    assert!(
        errors[0].ends_with("2:41: error: Unrecognized name: nope"),
        "{errors:?}"
    );
    // A data script that the chart reads, whose change breaks the chart.
    let fixed = "IMPORT MODULE summaries.*; FROM heavy_by_origin\n|> AGGREGATE mark_bar(x => Origin, y => cars) AS chart\n";
    edit(&mut session, &root, "charts/origins.av.sql", fixed).await;
    let summaries = std::fs::read_to_string(root.join("modules/summaries.av.sql")).unwrap();
    let renamed = summaries.replace("AS cars", "AS n");
    let outcomes = edit(&mut session, &root, "modules/summaries.av.sql", &renamed).await;
    assert_eq!(kinds(&outcomes), ["failed"]);
}

#[tokio::test]
async fn a_cell_keeps_its_label_as_its_document_changes() {
    let (_directory, root) = project();
    let cell = format!(
        "{}#fig-weather",
        root.join("reports/overview.av.qmd").display()
    );
    let (mut session, first) = Session::open(&cell).await.unwrap();
    assert_eq!(kinds(&[first]), ["ran"]);
    // A cell before it moves its number, and its label still names it.
    let moved = REPORT.replace(
        "# Report\n\n",
        "# Report\n\n```{avenger-sql}\nFROM wet_days |> SELECT date\n```\n\n",
    );
    let outcomes = edit(&mut session, &root, "reports/overview.av.qmd", &moved).await;
    let [Outcome::Ran(result)] = outcomes.as_slice() else {
        panic!("a run: {:?}", kinds(&outcomes));
    };
    assert_eq!(result.shape(), Shape::Chart);
}

#[tokio::test]
async fn a_statement_at_a_line_runs_again_when_its_script_changes() {
    let (_directory, root) = project();
    let script = "IMPORT MODULE vega_datasets; FROM vega_datasets.cars |> LIMIT 2;\n\nFROM vega_datasets.cars |> AGGREGATE COUNT(*) AS cars\n";
    std::fs::write(root.join("charts/steps.av.sql"), script).unwrap();
    let target = format!("{}:1", root.join("charts/steps.av.sql").display());
    let (mut session, first) = Session::open(&target).await.unwrap();
    assert_eq!(count(&first).await, 2);
    let edited = script.replace("LIMIT 2", "LIMIT 3");
    let outcomes = edit(&mut session, &root, "charts/steps.av.sql", &edited).await;
    assert_eq!(ran(&outcomes).await, 3);
}

#[tokio::test]
async fn a_script_s_statement_shows_its_table_again_when_the_script_changes() {
    let (_directory, root) = project();
    let target = format!("{}:7", root.join("charts/steps-summaries.av.sql").display());
    let (mut session, first) = Session::open(&target).await.unwrap();
    assert_eq!(count(&first).await, 2);
    let summaries = std::fs::read_to_string(root.join("charts/steps-summaries.av.sql")).unwrap();
    let lighter = summaries.replace("Weight_in_lbs > 3000", "Weight_in_lbs > 0");
    let outcomes = edit(
        &mut session,
        &root,
        "charts/steps-summaries.av.sql",
        &lighter,
    )
    .await;
    assert_eq!(ran(&outcomes).await, 3);
}

/// A chart script of an earlier query, a temporary table, and its last query.
const STEPS: &str = "IMPORT MODULE vega_datasets; FROM vega_datasets.cars |> LIMIT 2;\n\nCREATE TABLE heavy AS (FROM vega_datasets.cars |> WHERE Weight_in_lbs > 4500);\n\nFROM heavy |> AGGREGATE COUNT(*) AS cars\n";

/// The session of the statement at `line` of `charts/steps.av.sql`, with `STEPS`, and the rows
/// of its first run.
async fn steps(root: &Path, line: usize) -> (Session, usize) {
    std::fs::write(root.join("charts/steps.av.sql"), STEPS).unwrap();
    let target = format!("{}:{line}", root.join("charts/steps.av.sql").display());
    let (session, first) = Session::open(&target).await.unwrap();
    let rows = count(&first).await;
    (session, rows)
}

/// The rows of `outcome`, a run: of its result, or the count of its source of rows.
async fn count(outcome: &Outcome) -> usize {
    match outcome {
        Outcome::Ran(result) => result.num_rows(),
        Outcome::Rows(source) => source.count().await.unwrap(),
        _ => panic!("a run: {:?}", kinds(std::slice::from_ref(outcome))),
    }
}

/// The rows of the one run of `outcomes`.
async fn ran(outcomes: &[Outcome]) -> usize {
    match outcomes {
        [outcome] => count(outcome).await,
        _ => panic!("a run: {:?}", kinds(outcomes)),
    }
}

#[tokio::test]
async fn a_statement_keeps_its_key_as_lines_come_before_it_and_its_title_follows() {
    let (_directory, root) = project();
    let (mut session, rows) = steps(&root, 1).await;
    assert_eq!(rows, 2);
    assert_eq!(session.title(), "charts/steps.av.sql:1 · query 1");
    let moved = format!("-- Steps.\n-- Toward a chart.\n{STEPS}");
    let outcomes = edit(&mut session, &root, "charts/steps.av.sql", &moved).await;
    assert_eq!(ran(&outcomes).await, 2);
    assert_eq!(session.title(), "charts/steps.av.sql:3 · query 1");
    // A table keeps its name, and the script's value stays its last query when a query comes
    // before it.
    let (mut table, _) = steps(&root, 3).await;
    assert_eq!(table.title(), "charts/steps.av.sql:3 · table heavy");
    let (mut value, rows) = steps(&root, 5).await;
    assert_eq!(
        (rows, value.title().as_str()),
        (1, "charts/steps.av.sql:5 · result")
    );
    let more = STEPS.replace("\n\nFROM heavy", "\n\nFROM heavy |> LIMIT 1;\n\nFROM heavy");
    let outcomes = edit(&mut value, &root, "charts/steps.av.sql", &more).await;
    assert_eq!(ran(&outcomes).await, 1);
    assert_eq!(value.title(), "charts/steps.av.sql:7 · result");
    let outcomes = table.changed(&[root.join("charts/steps.av.sql")]).await;
    assert_eq!(table.title(), "charts/steps.av.sql:3 · table heavy");
    assert!(ran(&outcomes).await > 1);
}

#[tokio::test]
async fn a_key_that_finds_no_statement_keeps_the_result_and_says_so() {
    let (_directory, root) = project();
    let (mut session, _) = steps(&root, 3).await;
    let renamed = STEPS.replace("heavy", "weighty");
    let outcomes = edit(&mut session, &root, "charts/steps.av.sql", &renamed).await;
    let [Outcome::Failed(errors)] = outcomes.as_slice() else {
        panic!("a failure: {:?}", kinds(&outcomes));
    };
    assert_eq!(
        errors,
        &["`charts/steps.av.sql` has no table `heavy` any more".to_string()]
    );
    // The table comes back, and shows again.
    let outcomes = edit(&mut session, &root, "charts/steps.av.sql", STEPS).await;
    assert!(ran(&outcomes).await > 1);
}

#[tokio::test]
async fn a_cell_at_a_line_keeps_its_label_and_its_title_names_it() {
    let (_directory, root) = project();
    let target = format!("{}:5", root.join("reports/overview.av.qmd").display());
    let (mut session, first) = Session::open(&target).await.unwrap();
    assert_eq!(kinds(&[first]), ["ran"]);
    assert_eq!(
        session.title(),
        "reports/overview.av.qmd:5 · cell fig-weather · result"
    );
    let moved = REPORT.replace(
        "# Report\n\n",
        "# Report\n\n```{avenger-sql}\nFROM wet_days |> SELECT date\n```\n\n",
    );
    let outcomes = edit(&mut session, &root, "reports/overview.av.qmd", &moved).await;
    let [Outcome::Ran(result)] = outcomes.as_slice() else {
        panic!("a run: {:?}", kinds(&outcomes));
    };
    assert_eq!(result.shape(), Shape::Chart);
    assert_eq!(
        session.title(),
        "reports/overview.av.qmd:9 · cell fig-weather · result"
    );
    // A target without a line names its file, and its cell.
    let chart = root.join("charts/origins.av.sql");
    let (plain, _) = Session::open(chart.to_str().unwrap()).await.unwrap();
    assert_eq!(plain.title(), "charts/origins.av.sql");
}

#[tokio::test]
async fn a_step_of_a_data_script_builds_its_table_again_when_the_script_changes() {
    let (_directory, root) = project();
    let target = format!("{}:2", root.join("charts/steps-summaries.av.sql").display());
    let (mut session, first) = Session::open(&target).await.unwrap();
    assert_eq!(
        session.title(),
        "charts/steps-summaries.av.sql:2 · table heavy"
    );
    let heavy = count(&first).await;
    let summaries = std::fs::read_to_string(root.join("charts/steps-summaries.av.sql")).unwrap();
    let lighter = summaries.replace("Weight_in_lbs > 3000", "Weight_in_lbs > 0");
    let outcomes = edit(
        &mut session,
        &root,
        "charts/steps-summaries.av.sql",
        &lighter,
    )
    .await;
    assert!(ran(&outcomes).await > heavy);
}

/// The number of rows of the table of the one chart of `outcome`: a mark whose channels are
/// columns of the rows draws each row, so the table has the rows of its query. A window follows
/// its brushes and its widgets through the graph of a chart, and a table without charts follows
/// none, so the tests that count rows count them in a chart.
async fn rows(outcome: &Outcome) -> usize {
    chart_of(outcome).tables()[0].num_rows()
}

/// A change of a chart's brush that writes `clauses` to the selection `name`.
fn change(name: &str, clauses: Vec<avenger_selection::Clause>) -> avenger_chart_app::ChartChange {
    avenger_chart_app::ChartChange {
        selections: vec![(name.to_string(), clauses)],
        settled: true,
        ..Default::default()
    }
}

#[tokio::test]
async fn a_brush_runs_the_chart_again_when_its_query_reads_the_selection() {
    use avenger_selection::{Clause, Condition};
    use std::sync::Arc;
    let (_directory, root) = project();
    let text = "DECLARE brush SELECTION;\nDECLARE picks SELECTION;\n\
                IMPORT MODULE vega_datasets; FROM vega_datasets.cars |> WHERE brush |> AGGREGATE mark_symbol(x => Name, y => Origin) AS chart\n";
    std::fs::write(root.join("charts/linked.av.sql"), text).unwrap();
    let usa = "IMPORT MODULE vega_datasets; FROM vega_datasets.cars |> WHERE Origin = 'USA' |> AGGREGATE mark_symbol(x => Name, y => Origin) AS chart\n";
    std::fs::write(root.join("charts/usa.av.sql"), usa).unwrap();
    let chart = root.join("charts/linked.av.sql");
    let (mut session, first) = Session::open(chart.to_str().unwrap()).await.unwrap();
    let all = rows(&first).await;
    let (_, expected) = Session::open(root.join("charts/usa.av.sql").to_str().unwrap())
        .await
        .unwrap();
    let values = Arc::new(arrow::array::StringArray::from(vec!["USA"]));
    let clauses = vec![Clause::new("bars").condition(Condition::values("Origin", None, values))];
    // The query reads no `picks`, so its brush leaves the rows as they are.
    assert!(session
        .gestured(vec![change("picks", clauses.clone())])
        .await
        .is_none());
    // A brush of `brush` runs the query with its clauses.
    let brushed = session
        .gestured(vec![change("brush", clauses)])
        .await
        .unwrap();
    assert_eq!(rows(&brushed).await, rows(&expected).await);
    assert!(rows(&brushed).await < all);
    // An edit of the chart runs it with the clauses that the brush left.
    let outcomes = edit(
        &mut session,
        &root,
        "charts/linked.av.sql",
        &format!("{text}\n"),
    )
    .await;
    assert_eq!(rows(&outcomes[0]).await, rows(&expected).await);
    // An empty brush selects every row again.
    let cleared = session
        .gestured(vec![change("brush", Vec::new())])
        .await
        .unwrap();
    assert_eq!(rows(&cleared).await, all);
}

/// The rows of the table of the chart of `outcome`, each the text of its values, in order.
fn table_rows(outcome: &Outcome) -> Vec<String> {
    let chart = chart_of(outcome);
    let table = &chart.tables()[0];
    let mut rows: Vec<String> = (0..table.num_rows())
        .map(|row| {
            (table.columns().iter())
                .map(|column| arrow::util::display::array_value_to_string(column, row).unwrap())
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect();
    rows.sort();
    rows
}

#[tokio::test]
async fn a_focus_prepares_the_runs_of_a_brush_and_changes_no_rows() {
    use avenger_selection::{Clause, Condition, Focus, FocusDimension};
    use std::sync::Arc;
    let (_directory, root) = project();
    let text = "DECLARE brush SELECTION;\n\
                IMPORT MODULE vega_datasets; FROM vega_datasets.cars |> WHERE brush \
                |> AGGREGATE mark_bar(x => Cylinders, y => COUNT(*)) AS chart\n";
    std::fs::write(root.join("charts/linked.av.sql"), text).unwrap();
    let chart = root.join("charts/linked.av.sql");
    let open = || async { Session::open(chart.to_str().unwrap()).await.unwrap() };
    // A point selection of the origins, of another chart, with any subset of them.
    let picked = |origins: &[&str]| {
        let values = Arc::new(arrow::array::StringArray::from(origins.to_vec()));
        vec![Clause::new("origins").condition(Condition::values("Origin", None, values))]
    };
    let focus = |selection: &str| Focus {
        selection: selection.to_string(),
        owner: "origins".into(),
        dimensions: vec![FocusDimension {
            column: "Origin".into(),
            grid: None,
        }],
    };
    let (mut plain, _) = open().await;
    let (mut focused, _) = open().await;
    // The focus runs the graph once, and gives the window nothing.
    focused.focused(vec![(1, Some(focus("brush")))]).await;
    assert_eq!(focused.focus(), Some(&focus("brush")));
    for origins in [&["USA"][..], &["USA", "Japan"], &["Europe"], &[]] {
        let direct = plain
            .gestured(vec![change("brush", picked(origins))])
            .await
            .unwrap();
        let rolled = focused
            .gestured(vec![change("brush", picked(origins))])
            .await
            .unwrap();
        assert_eq!(table_rows(&rolled), table_rows(&direct), "{origins:?}");
    }
    // The report that the pointer left one chart, which arrives after the focus of the chart
    // that it entered, clears only its own.
    let reports = vec![
        (1, Some(focus("brush"))),
        (2, Some(focus("picks"))),
        (1, None),
    ];
    focused.focused(reports).await;
    assert_eq!(focused.focus(), Some(&focus("picks")));
    focused.focused(vec![(2, None)]).await;
    assert_eq!(focused.focus(), None);
    // An edit of the chart runs it with the focus that the session holds.
    focused.focused(vec![(3, Some(focus("brush")))]).await;
    let brushed = change("brush", picked(&["USA", "Japan"]));
    let expected = plain.gestured(vec![brushed.clone()]).await.unwrap();
    focused.gestured(vec![brushed]).await.unwrap();
    let outcomes = edit(
        &mut focused,
        &root,
        "charts/linked.av.sql",
        &format!("{text}\n"),
    )
    .await;
    assert_eq!(table_rows(&outcomes[0]), table_rows(&expected));
    assert_eq!(focused.focus(), Some(&focus("brush")));
}

#[tokio::test]
async fn a_brush_runs_the_last_query_and_an_edit_analyzes_the_chart_again() {
    use avenger_selection::{Clause, Condition};
    use std::sync::Arc;
    let (_directory, root) = project();
    let text = "DECLARE brush SELECTION;\n\
                IMPORT MODULE vega_datasets; FROM vega_datasets.cars |> WHERE brush |> AGGREGATE mark_symbol(x => Name, y => Origin) AS chart\n";
    std::fs::write(root.join("charts/linked.av.sql"), text).unwrap();
    let chart = root.join("charts/linked.av.sql");
    let (mut session, first) = Session::open(chart.to_str().unwrap()).await.unwrap();
    let all = rows(&first).await;
    // The chart's file changes without a notice of the watcher, so the session's last query is
    // the one that runs for the brush, and it does not read the file again.
    let narrower = "DECLARE brush SELECTION;\n\
                    IMPORT MODULE vega_datasets; FROM vega_datasets.cars |> WHERE brush AND Origin = 'Japan' |> AGGREGATE mark_symbol(x => Name, y => Origin) AS chart\n";
    std::fs::write(&chart, narrower).unwrap();
    let values = Arc::new(arrow::array::StringArray::from(vec!["USA", "Japan"]));
    let clauses = vec![Clause::new("bars").condition(Condition::values("Origin", None, values))];
    let brushed = (session.gestured(vec![change("brush", clauses)]).await).unwrap();
    let two = rows(&brushed).await;
    assert!(two < all);
    // The edit's notice analyzes the chart again, with the brush's clauses.
    let outcomes = edit(&mut session, &root, "charts/linked.av.sql", narrower).await;
    assert!(rows(&outcomes[0]).await < two);
}

/// The attached form of a filter: one query holds a mark and, in its plot, a widget that writes
/// the selection that filters the mark's rows. A change of the widget's clause runs the query
/// again, and the chart of the new run still holds the widget, so the window's update keeps its
/// clause and the widget keeps its value.
#[tokio::test]
async fn a_widget_of_a_layer_filters_the_rows_of_its_plot_and_keeps_its_value() {
    use avenger_chart::{proto::node::Node, Chart};
    use avenger_chart_eval::{PreparedChart, Registry, UpdateOptions, WidgetValue};
    use avenger_style::HostInputs;
    let (_directory, root) = project();
    let text = "DECLARE f SELECTION;
IMPORT MODULE avenger.controls.*;
IMPORT MODULE vega_datasets; FROM vega_datasets.cars
|> WHERE f
|> AGGREGATE layer(
    mark_symbol(x => Horsepower, y => Miles_per_Gallon),
    controls => [range_slider(&f, Horsepower, domain => [0, 250], id => 'power')],
   ) AS chart
";
    std::fs::write(root.join("charts/filtered.av.sql"), text).unwrap();
    let chart = root.join("charts/filtered.av.sql");
    let (mut session, first) = Session::open(chart.to_str().unwrap()).await.unwrap();
    let chart_of = |outcome: &Outcome| -> Chart {
        let Outcome::Ran(result) = outcome else {
            panic!("the chart runs");
        };
        let column = result.chart_columns()[0];
        result.chart(0, column).expect("a chart").clone()
    };
    // The ids of the widgets of the chart's plot, and the number of its points.
    let widgets = |chart: &Chart| -> Vec<String> {
        let Some(Node::Plot(plot)) = &chart.root().node else {
            panic!("the root is a plot");
        };
        plot.widgets
            .iter()
            .map(|widget| widget.id.clone())
            .collect()
    };
    let points = |chart: &Chart| chart.tables()[0].num_rows();
    let first = chart_of(&first);
    assert_eq!(widgets(&first), ["power"]);
    let all = points(&first);

    // The window's evaluator draws the slider beside the plot, and a gesture writes its clause.
    let engine = avenger_sql_project::charts::label_engine();
    let mut evaluator = evaluator_of(&first);
    let host = HostInputs::sized(640.0, 400.0);
    let evaluated = evaluator.evaluate(&host).unwrap();
    let [slider] = &evaluated.widgets[..] else {
        panic!("one widget: {:#?}", evaluated.widgets);
    };
    let value = WidgetValue::Range([100.0, 150.0]);
    evaluator.write_widget(slider, &value);
    let clauses = evaluator.selections()["f"].clauses.clone();
    assert_eq!(clauses.len(), 1);
    assert_eq!(clauses[0].owner, "power");

    // The change of the widget runs the query again, over the rows that its clause selects.
    let ran = (session.gestured(vec![change("f", clauses)]).await).unwrap();
    let second = chart_of(&ran);
    assert!(0 < points(&second) && points(&second) < all);
    assert_eq!(widgets(&second), ["power"]);

    // The window installs the chart of the new run, which keeps the widget's clause, so the
    // slider shows the value of the gesture.
    let prepared = PreparedChart::new(second, &engine, &Registry::new()).unwrap();
    evaluator.install(prepared, &UpdateOptions::new()).unwrap();
    let evaluated = evaluator.evaluate(&host).unwrap();
    assert_eq!(evaluator.selections()["f"].clauses.len(), 1);
    assert_eq!(evaluator.widget_value(&evaluated.widgets[0]), value);

    // The widget at its clear state writes no clause, and every row draws again.
    let slider = &evaluated.widgets[0];
    evaluator.write_widget(slider, &WidgetValue::Range([0.0, 250.0]));
    let clauses = evaluator.selections()["f"].clauses.clone();
    assert!(clauses.is_empty(), "{clauses:?}");
    let ran = (session.gestured(vec![change("f", clauses)]).await).unwrap();
    assert_eq!(points(&chart_of(&ran)), all);
}

/// A read that excludes a widget by its id skips the clause that the widget writes, wherever the
/// widget stands: alone, in a cell of a concat, or in the guide area of a plot. The owner of the
/// clause is the one that the evaluator's gesture writes, so the test holds the name that a
/// query excludes to the name that a window gives.
#[tokio::test]
async fn a_read_that_excludes_a_widget_skips_the_clause_of_its_gesture() {
    use avenger_chart::Chart;
    use avenger_chart_eval::WidgetValue;
    use avenger_style::HostInputs;
    let placements = [
        ("alone", "range_slider(&f, Horsepower, id => 'power')"),
        (
            "concat",
            "vconcat(checkboxes(&f, Origin, id => 'origins'), range_slider(&f, Horsepower, id => \
             'power'))",
        ),
        (
            "layer",
            "mark_symbol(x => Horsepower, y => Miles_per_Gallon, controls => [range_slider(&f, \
             Horsepower, id => 'power')])",
        ),
    ];
    let (_directory, root) = project();
    let chart_of = |outcome: &Outcome| -> Chart {
        let Outcome::Ran(result) = outcome else {
            panic!("the chart runs");
        };
        let column = result.chart_columns()[0];
        result.chart(0, column).expect("a chart").clone()
    };
    for (name, placement) in placements {
        for (read, follows) in [("selected(f, exclude => 'power')", false), ("f", true)] {
            let text = format!(
                "DECLARE f SELECTION;\nIMPORT MODULE avenger.controls.*;\nIMPORT MODULE vega_datasets; FROM vega_datasets.cars\n|> WHERE {read}\n|> AGGREGATE \
                 {placement} AS chart\n"
            );
            let path = root.join(format!("charts/{name}.av.sql"));
            std::fs::write(&path, text).unwrap();
            let (mut session, first) = Session::open(path.to_str().unwrap()).await.unwrap();
            let first = chart_of(&first);
            let mut evaluator = evaluator_of(&first);
            let evaluated = evaluator
                .evaluate(&HostInputs::sized(640.0, 400.0))
                .unwrap();
            let slider = (evaluated.widgets.iter())
                .find(|widget| widget.id == "power")
                .unwrap_or_else(|| panic!("{name}: the slider draws: {:#?}", evaluated.widgets));
            evaluator.write_widget(slider, &WidgetValue::Range([100.0, 150.0]));
            let clauses = evaluator.selections()["f"].clauses.clone();
            assert_eq!(clauses.len(), 1, "{name}: the gesture writes one clause");
            assert_eq!(clauses[0].owner, slider.id);
            let ran = session.gestured(vec![change("f", clauses)]).await;
            // The slider fits its domain to the rows of the read, so a read that follows the
            // slider's clause builds another chart, and a read that excludes it the same one,
            // which the session does not show again.
            let changed = ran
                .is_some_and(|ran| first.to_bytes().unwrap() != chart_of(&ran).to_bytes().unwrap());
            assert_eq!(
                changed, follows,
                "{name}: `WHERE {read}` after the slider's gesture"
            );
        }
    }
}

/// The one chart of `outcome`, a run whose result is charts.
fn chart_of(outcome: &Outcome) -> avenger_chart::Chart {
    let Outcome::Ran(result) = outcome else {
        panic!("the chart runs");
    };
    let column = result.chart_columns()[0];
    result.chart(0, column).expect("a chart").clone()
}

/// The evaluator of `chart`, as a window holds one.
fn evaluator_of(chart: &avenger_chart::Chart) -> avenger_chart_eval::ChartEvaluator {
    let engine = avenger_sql_project::charts::label_engine();
    let cascade = avenger_style::chart_cascade("#ffffff", false, []);
    let registry = avenger_chart_eval::Registry::new();
    avenger_chart_eval::ChartEvaluator::new(chart.clone(), cascade, engine, registry).unwrap()
}

/// Writes `value` to the widget `key` of the chart of `evaluator`, as a gesture on
/// it does, and gives the change that the chart's app reports: the variable that the widget set,
/// with its value.
fn set_widget(
    evaluator: &mut avenger_chart_eval::ChartEvaluator,
    key: &str,
    value: avenger_chart_eval::WidgetValue,
) -> avenger_chart_app::ChartChange {
    let host = avenger_style::HostInputs::sized(640.0, 400.0);
    let evaluated = evaluator.evaluate(&host).unwrap();
    let widget = (evaluated.widgets.iter())
        .find(|widget| widget.id == key)
        .unwrap_or_else(|| panic!("the widget `{key}` draws: {:#?}", evaluated.widgets));
    let variable = widget
        .variable()
        .expect("a widget of a variable")
        .to_string();
    evaluator.write_widget(widget, &value);
    let value = evaluator.variables()[&variable].clone();
    avenger_chart_app::ChartChange {
        variables: vec![(variable, value)],
        settled: true,
        ..Default::default()
    }
}

/// The first value of the variable `name` that `chart` declares, as text.
fn initial(chart: &avenger_chart::Chart, name: &str) -> String {
    let variable = (chart.variables().iter())
        .find(|variable| variable.name == name)
        .unwrap_or_else(|| panic!("the chart declares `{name}`: {:?}", chart.variables()));
    let value = chart.value(variable.initial.as_ref().unwrap());
    arrow::util::display::array_value_to_string(value, 0).unwrap()
}

/// A session of one target runs one statement of a script, as a debugger's does: its last query,
/// or the statement at a line. So a widget in a query of its own runs in one session and the
/// chart of the script in another, and the session of the chart takes the change of the widget's
/// variable: the chart runs again with the widget's value. A window runs both in one column, as
/// `a_query_of_a_script_runs_with_the_queries_that_change_it_and_that_it_changes` shows, and the tests of the
/// values of widgets below run one target too.
#[tokio::test]
async fn a_widget_in_a_query_of_its_own_sets_the_variable_of_the_chart_of_the_script() {
    use avenger_chart::proto::node::Node;
    use avenger_chart_eval::{PreparedChart, Registry, UpdateOptions, WidgetValue};
    use avenger_style::HostInputs;
    let (_directory, root) = project();
    let text = "DECLARE bins INT64 DEFAULT 20;
IMPORT MODULE avenger.controls.*;
IMPORT MODULE vega_datasets; FROM vega_datasets.cars |> AGGREGATE slider(&bins, domain => [5, 50], step => 5) AS controls;
FROM vega_datasets.cars
|> AGGREGATE mark_bar(x => bin(Horsepower, maxbins => bins), y => COUNT(*)) AS chart
";
    let path = root.join("charts/binned.av.sql");
    std::fs::write(&path, text).unwrap();
    let path = path.to_str().unwrap();
    // The script's value is its last query, the bars, whose chart declares no variable.
    let (mut session, first) = Session::open_single(path).await.unwrap();
    let first = chart_of(&first);
    assert!(matches!(first.root().node, Some(Node::Plot(_))));
    assert!(first.variables().is_empty());
    let bars = |chart: &avenger_chart::Chart| chart.tables()[0].num_rows();
    let twenty = bars(&first);
    // The statement at line 3 is the slider alone, a chart of one leaf.
    let (mut controls, slider) = Session::open_single(&format!("{path}:3")).await.unwrap();
    assert_eq!(controls.title(), "charts/binned.av.sql:3 · query 1");
    let slider = chart_of(&slider);
    assert!(matches!(slider.root().node, Some(Node::Widget(_))));
    assert_eq!(initial(&slider, "bins"), "20");

    // A gesture on the slider sets `bins`, and the bars run again with fewer bins.
    let mut evaluator = evaluator_of(&slider);
    let change = set_widget(&mut evaluator, "slider_1", WidgetValue::Number(5.0));
    let ran = session.gestured(vec![change.clone()]).await.unwrap();
    let five = bars(&chart_of(&ran));
    assert!(0 < five && five < twenty, "{five} of {twenty} bars");
    // The same value again changes nothing.
    assert!(session.gestured(vec![change.clone()]).await.is_none());
    // The query of the slider reads no value of `bins`, so its window does not run it again.
    assert!(controls.gestured(vec![change]).await.is_none());
    // An edit of the script runs it with the value that the slider left.
    let outcomes = edit(
        &mut session,
        &root,
        "charts/binned.av.sql",
        &format!("{text}\n"),
    )
    .await;
    assert_eq!(bars(&chart_of(&outcomes[0])), five);
    // And the slider's window. The query of the slider reads no value of `bins`, so its chart
    // declares the first value of the variable, the `DEFAULT`. The window installs the new chart
    // over the old one, which carries the value of the variable, so the slider still shows the
    // reader's value.
    let outcomes = edit(&mut controls, &root, "charts/binned.av.sql", text).await;
    let edited = chart_of(&outcomes[0]);
    assert_eq!(initial(&edited, "bins"), "20");
    let engine = avenger_sql_project::charts::label_engine();
    let prepared = PreparedChart::new(edited, &engine, &Registry::new()).unwrap();
    evaluator.install(prepared, &UpdateOptions::new()).unwrap();
    let evaluated = evaluator
        .evaluate(&HostInputs::sized(640.0, 400.0))
        .unwrap();
    let slider = (evaluated.widgets.iter())
        .find(|widget| widget.id == "slider_1")
        .expect("the slider draws");
    assert_eq!(evaluator.widget_value(slider), WidgetValue::Number(5.0));
}

/// A widget beside the chart that reads its variable, in one query: a gesture on the widget runs
/// the query again, the chart of the new run declares the widget's value as the first value of
/// the variable, and the window's update keeps the value, so the widget shows it.
#[tokio::test]
async fn a_widget_beside_its_chart_runs_the_chart_again_and_keeps_its_value() {
    use avenger_chart::proto::node::Node;
    use avenger_chart_eval::{PreparedChart, Registry, UpdateOptions, WidgetValue};
    use avenger_style::HostInputs;
    let (_directory, root) = project();
    let text = "DECLARE bins INT64 DEFAULT 20;
IMPORT MODULE avenger.controls.*;
IMPORT MODULE vega_datasets; FROM vega_datasets.cars
|> AGGREGATE hconcat(
    slider(&bins, domain => [5, 50], step => 5, id => 'bins'),
    mark_bar(x => bin(Horsepower, maxbins => bins), y => COUNT(*)),
   ) AS chart
";
    std::fs::write(root.join("charts/panel.av.sql"), text).unwrap();
    let chart = root.join("charts/panel.av.sql");
    let (mut session, first) = Session::open(chart.to_str().unwrap()).await.unwrap();
    let first = chart_of(&first);
    let Some(Node::Concat(concat)) = &first.root().node else {
        panic!("the root is a concat: {:?}", first.root().node);
    };
    assert!(matches!(concat.children[0].node, Some(Node::Widget(_))));
    assert_eq!(initial(&first, "bins"), "20");
    let bars = |chart: &avenger_chart::Chart| chart.tables()[0].num_rows();
    let twenty = bars(&first);

    let mut evaluator = evaluator_of(&first);
    let value = WidgetValue::Number(5.0);
    let change = set_widget(&mut evaluator, "bins", value.clone());
    let ran = session.gestured(vec![change]).await.unwrap();
    let second = chart_of(&ran);
    assert!(0 < bars(&second) && bars(&second) < twenty);
    // The chart of the new run declares the reader's value.
    assert_eq!(initial(&second, "bins"), "5");

    // The window installs the chart of the new run, and the slider still shows the value.
    let engine = avenger_sql_project::charts::label_engine();
    let prepared = PreparedChart::new(second, &engine, &Registry::new()).unwrap();
    evaluator.install(prepared, &UpdateOptions::new()).unwrap();
    let evaluated = evaluator
        .evaluate(&HostInputs::sized(640.0, 400.0))
        .unwrap();
    let slider = (evaluated.widgets.iter())
        .find(|widget| widget.id == "bins")
        .expect("the slider draws");
    assert_eq!(evaluator.widget_value(slider), value);
}

/// A `SET` of another variable that reads the variable of a widget is computed again when the
/// widget moves, and so is the query that reads only the other variable.
#[tokio::test]
async fn a_set_that_reads_the_variable_of_a_widget_follows_the_widget() {
    use avenger_chart_eval::WidgetValue;
    let (_directory, root) = project();
    let text = "DECLARE top INT64 DEFAULT 20;
DECLARE shown INT64;
IMPORT MODULE avenger.controls.*;
SET shown = top * 2;
IMPORT MODULE vega_datasets; FROM vega_datasets.cars |> AGGREGATE slider(&top, domain => [5, 50], step => 5) AS controls;
FROM vega_datasets.cars |> ORDER BY Name |> LIMIT shown |> AGGREGATE mark_symbol(x => Name, y => Name) AS chart
";
    let path = root.join("charts/top.av.sql");
    std::fs::write(&path, text).unwrap();
    let path = path.to_str().unwrap();
    let (mut session, first) = Session::open_single(path).await.unwrap();
    assert_eq!(rows(&first).await, 40);
    let (_, slider) = Session::open_single(&format!("{path}:5")).await.unwrap();
    let mut evaluator = evaluator_of(&chart_of(&slider));
    let change = set_widget(&mut evaluator, "slider_1", WidgetValue::Number(5.0));
    let ran = session.gestured(vec![change]).await.unwrap();
    assert_eq!(rows(&ran).await, 10);
    // A value of a variable that no widget sets is no value of a run: `shown` keeps its `SET`.
    let shown: arrow::array::ArrayRef =
        std::sync::Arc::new(arrow::array::Int64Array::from(vec![3]));
    let bogus = avenger_chart_app::ChartChange {
        variables: vec![("shown".to_string(), shown)],
        settled: true,
        ..Default::default()
    };
    assert!(session.gestured(vec![bogus]).await.is_none());
    let outcomes = edit(
        &mut session,
        &root,
        "charts/top.av.sql",
        &format!("{text}\n"),
    )
    .await;
    assert_eq!(rows(&outcomes[0]).await, 10);
}

/// A brush after a widget keeps the widget's value, and a widget after a brush keeps the brush's
/// clauses, through an edit of the chart too.
#[tokio::test]
async fn a_brush_and_a_widget_keep_the_state_of_each_other() {
    use avenger_chart_eval::WidgetValue;
    use avenger_selection::{Clause, Condition};
    use std::sync::Arc;
    let (_directory, root) = project();
    let text = "DECLARE brush SELECTION;
DECLARE min_hp INT64 DEFAULT 0;
IMPORT MODULE avenger.controls.*;
IMPORT MODULE vega_datasets; FROM vega_datasets.cars |> AGGREGATE slider(&min_hp, Horsepower) AS controls;
FROM vega_datasets.cars |> WHERE brush AND Horsepower >= min_hp |> AGGREGATE mark_symbol(x => Name, y => Origin) AS chart
";
    let path = root.join("charts/both.av.sql");
    std::fs::write(&path, text).unwrap();
    let path = path.to_str().unwrap().to_string();
    // The rows of each state, from scripts that write the filters as constants.
    let mut expected = Vec::new();
    for filter in [
        "Horsepower >= 100",
        "Origin = 'Japan'",
        "Origin = 'Japan' AND Horsepower >= 100",
    ] {
        let reference = root.join("charts/reference.av.sql");
        let text = format!("IMPORT MODULE vega_datasets; FROM vega_datasets.cars |> WHERE {filter} |> AGGREGATE mark_symbol(x => Name, y => Origin) AS chart\n");
        std::fs::write(&reference, text).unwrap();
        let (_, outcome) = Session::open_single(reference.to_str().unwrap())
            .await
            .unwrap();
        expected.push(rows(&outcome).await);
    }
    let [strong, japanese, both] = expected[..] else {
        unreachable!("three states");
    };
    assert!(0 < both && both < strong && both < japanese);
    let values = Arc::new(arrow::array::StringArray::from(vec!["Japan"]));
    let clauses = vec![Clause::new("bars").condition(Condition::values("Origin", None, values))];
    let (_, slider) = Session::open_single(&format!("{path}:4")).await.unwrap();
    let slider = chart_of(&slider);
    let moved = || {
        let mut evaluator = evaluator_of(&slider);
        set_widget(&mut evaluator, "slider_1", WidgetValue::Number(100.0))
    };

    // The slider, then the brush.
    let (mut session, _) = Session::open_single(&path).await.unwrap();
    let ran = session.gestured(vec![moved()]).await.unwrap();
    assert_eq!(rows(&ran).await, strong);
    let ran = (session
        .gestured(vec![change("brush", clauses.clone())])
        .await)
        .unwrap();
    assert_eq!(rows(&ran).await, both);
    // The brush, then the slider.
    let (mut session, _) = Session::open_single(&path).await.unwrap();
    let ran = (session
        .gestured(vec![change("brush", clauses.clone())])
        .await)
        .unwrap();
    assert_eq!(rows(&ran).await, japanese);
    let ran = session.gestured(vec![moved()]).await.unwrap();
    assert_eq!(rows(&ran).await, both);
    // An edit of the chart keeps both, and so does a brush after it, which clears.
    let outcomes = edit(
        &mut session,
        &root,
        "charts/both.av.sql",
        &format!("{text}\n"),
    )
    .await;
    assert_eq!(rows(&outcomes[0]).await, both);
    let ran = (session.gestured(vec![change("brush", Vec::new())]).await).unwrap();
    assert_eq!(rows(&ran).await, strong);
}

/// The value of each kind of widget, as a window's chart reports it, runs the chart with it: the
/// struct of a range slider, the list of a check box list, the item of a radio group and the
/// `NULL` of its clearing item, and the Boolean of a check box.
#[tokio::test]
async fn the_value_of_each_kind_of_widget_runs_the_chart() {
    use avenger_chart_eval::WidgetValue;
    let (_directory, root) = project();
    let rows_of = "IMPORT MODULE vega_datasets; FROM vega_datasets.cars";
    let text = format!(
        "DECLARE power STRUCT<low INT64, high INT64> DEFAULT (0, 300);
DECLARE origins ARRAY<STRING> DEFAULT ['Europe', 'Japan', 'USA'];
DECLARE cyl INT64;
DECLARE heavy BOOL DEFAULT FALSE;
IMPORT MODULE avenger.controls.*;
{rows_of}
|> AGGREGATE vconcat(
    range_slider(&power, Horsepower, id => 'power'),
    checkboxes(&origins, Origin, id => 'origins'),
    radio(&cyl, Cylinders, clear_label => 'All', id => 'cyl'),
    checkbox(&heavy, id => 'heavy'),
   ) AS controls;
FROM vega_datasets.cars
|> WHERE Horsepower BETWEEN power.low AND power.high
|> WHERE Origin IN UNNEST(origins)
|> WHERE cyl IS NULL OR Cylinders = cyl
|> WHERE NOT heavy OR Weight_in_lbs > 2500
|> AGGREGATE mark_symbol(x => Name, y => Name) AS chart
"
    );
    let path = root.join("charts/kinds.av.sql");
    std::fs::write(&path, &text).unwrap();
    let path = path.to_str().unwrap().to_string();
    // The rows of each state, from a script that writes the filters as constants.
    let reference = root.join("charts/reference.av.sql");
    let count = |filters: Vec<&'static str>| {
        let reference = reference.clone();
        async move {
            let filters: String = (filters.iter())
                .map(|filter| format!(" |> WHERE {filter}"))
                .collect();
            std::fs::write(
                &reference,
                format!(
                    "{rows_of}{filters} |> AGGREGATE mark_symbol(x => Name, y => Name) AS chart\n"
                ),
            )
            .unwrap();
            let (_, outcome) = Session::open_single(reference.to_str().unwrap())
                .await
                .unwrap();
            rows(&outcome).await
        }
    };
    let power = "Horsepower BETWEEN 100 AND 150";
    let origin = "Origin IN ('Japan', 'USA')";
    let four = "Cylinders = 4";
    let weight = "Weight_in_lbs > 2500";
    let (mut session, first) = Session::open_single(&path).await.unwrap();
    // A row without a horsepower is not between the ends, and every other row shows.
    assert_eq!(
        rows(&first).await,
        count(vec!["Horsepower IS NOT NULL"]).await
    );
    let (_, controls) = Session::open_single(&format!("{path}:6")).await.unwrap();
    let mut evaluator = evaluator_of(&chart_of(&controls));
    // The items of a domain are in ascending order: Europe, Japan, USA, and 3, 4, 5, 6, 8.
    let steps = [
        ("power", WidgetValue::Range([100.0, 150.0]), vec![power]),
        (
            "origins",
            WidgetValue::Items(vec![1, 2]),
            vec![power, origin],
        ),
        (
            "heavy",
            WidgetValue::Checked(true),
            vec![power, origin, weight],
        ),
        (
            "cyl",
            WidgetValue::Item(Some(1)),
            vec![power, origin, weight, four],
        ),
        ("cyl", WidgetValue::Item(None), vec![power, origin, weight]),
    ];
    let mut counts = Vec::new();
    for (key, value, filters) in steps {
        let change = set_widget(&mut evaluator, key, value);
        let ran = (session.gestured(vec![change]).await)
            .unwrap_or_else(|| panic!("the widget `{key}` runs the chart"));
        let found = rows(&ran).await;
        assert_eq!(found, count(filters).await, "after the widget `{key}`");
        counts.push(found);
    }
    // Each widget changed the rows.
    assert!(
        counts[0] > counts[1] && counts[1] > counts[2] && counts[2] > counts[3] && counts[3] > 0,
        "{counts:?}"
    );
    assert_eq!(counts[4], counts[2]);
}

/// An edit of the `DECLARE` of a variable that a widget set leaves the widget's value in another
/// type than the variable. No run casts it, and none fails by it: the run after the edit drops
/// the value and starts from the `DEFAULT` of the variable, as the widget of the new chart does.
#[tokio::test]
async fn a_value_of_another_type_than_its_variable_leaves_the_session() {
    use avenger_chart_eval::WidgetValue;
    let (_directory, root) = project();
    let text = "DECLARE least INT64 DEFAULT 3;
IMPORT MODULE avenger.controls.*;
IMPORT MODULE vega_datasets; FROM vega_datasets.cars |> AGGREGATE slider(&least, domain => [3, 8], step => 1) AS controls;
FROM vega_datasets.cars |> WHERE Cylinders >= least |> AGGREGATE mark_symbol(x => Name, y => Name) AS chart
";
    let path = root.join("charts/least.av.sql");
    std::fs::write(&path, text).unwrap();
    let path = path.to_str().unwrap().to_string();
    let (mut session, first) = Session::open_single(&path).await.unwrap();
    let all = rows(&first).await;
    let (_, controls) = Session::open_single(&format!("{path}:3")).await.unwrap();
    let mut evaluator = evaluator_of(&chart_of(&controls));
    let change = set_widget(&mut evaluator, "slider_1", WidgetValue::Number(6.0));
    let ran = session.gestured(vec![change]).await.unwrap();
    let six = rows(&ran).await;
    assert!(0 < six && six < all);
    // The variable becomes a `FLOAT64`, and the session holds the `INT64` of the widget.
    let float = text.replace("least INT64", "least FLOAT64");
    let outcomes = edit(&mut session, &root, "charts/least.av.sql", &float).await;
    assert_eq!(rows(&outcomes[0]).await, all, "{:?}", kinds(&outcomes));
    // The value is gone, so the first type of the variable does not bring it back.
    let outcomes = edit(&mut session, &root, "charts/least.av.sql", text).await;
    assert_eq!(rows(&outcomes[0]).await, all, "{:?}", kinds(&outcomes));
}

/// A table without charts holds no brush and no widget, and reads its rows as the window
/// scrolls. Its session builds no graph and follows no change, though its query reads a
/// selection.
#[tokio::test]
async fn a_table_without_charts_follows_no_change() {
    use avenger_selection::{Clause, Condition};
    use std::sync::Arc;
    let (_directory, root) = project();
    let text = "DECLARE brush SELECTION;\n\
                IMPORT MODULE vega_datasets; FROM vega_datasets.cars |> WHERE brush |> SELECT Name, Origin\n";
    std::fs::write(root.join("charts/table.av.sql"), text).unwrap();
    let chart = root.join("charts/table.av.sql");
    let (mut session, first) = Session::open(chart.to_str().unwrap()).await.unwrap();
    assert!(matches!(first, Outcome::Rows(_)), "{:?}", kinds(&[first]));
    let values = Arc::new(arrow::array::StringArray::from(vec!["USA"]));
    let clauses = vec![Clause::new("bars").condition(Condition::values("Origin", None, values))];
    assert!(session
        .gestured(vec![change("brush", clauses)])
        .await
        .is_none());
}

/// A window keeps the graph of its chart between two gestures, and each run of the graph lists
/// the files of its tables. So a data file that changes without a notice of the watcher gives
/// its new rows at the next gesture.
#[tokio::test]
async fn a_gesture_after_a_change_of_a_data_file_reads_the_new_rows() {
    use avenger_chart_eval::WidgetValue;
    let (_directory, root) = project();
    let pairs = root.join("data/pairs.csv");
    std::fs::write(&pairs, "k,v\na,1\nb,2\nc,3\n").unwrap();
    let text = "DECLARE least INT64 DEFAULT 0;
IMPORT MODULE avenger.controls.*;
CREATE EXTERNAL TABLE pairs OPTIONS (format = 'CSV', uris = ['pairs.csv']);
FROM pairs
|> WHERE v >= least
|> AGGREGATE hconcat(
    slider(&least, domain => [0, 5], id => 'least'),
    mark_symbol(x => k, y => v),
   ) AS chart
";
    std::fs::write(root.join("charts/pairs.av.sql"), text).unwrap();
    let chart = root.join("charts/pairs.av.sql");
    let (mut session, first) = Session::open(chart.to_str().unwrap()).await.unwrap();
    assert_eq!(rows(&first).await, 3);
    let mut evaluator = evaluator_of(&chart_of(&first));
    let change = set_widget(&mut evaluator, "least", WidgetValue::Number(2.0));
    let ran = session.gestured(vec![change]).await.unwrap();
    assert_eq!(rows(&ran).await, 2);
    // The file gets two rows more, and the session hears of no change.
    std::fs::write(&pairs, "k,v\na,1\nb,2\nc,3\nd,4\ne,5\n").unwrap();
    let change = set_widget(&mut evaluator, "least", WidgetValue::Number(3.0));
    let ran = session.gestured(vec![change]).await.unwrap();
    assert_eq!(rows(&ran).await, 3);
}

/// A `DEFAULT` whose query gives `NULL` is a first value outside the domain of its widget, and
/// no error: the slider draws at the low end of its domain, the query reads the `NULL`, and the
/// variable stays `NULL` until a gesture sets it.
#[tokio::test]
async fn a_widget_draws_a_null_first_value_and_sets_the_variable_at_its_first_gesture() {
    use arrow::array::Array;
    use avenger_chart_eval::WidgetValue;
    let (_directory, root) = project();
    let text = "IMPORT MODULE vega_datasets; DECLARE least INT64 DEFAULT (
    FROM vega_datasets.cars |> WHERE FALSE |> AGGREGATE MAX(Cylinders)
);
IMPORT MODULE avenger.controls.*;
FROM vega_datasets.cars
|> AGGREGATE hconcat(
    slider(&least, domain => [3, 8], step => 1, id => 'least'),
    mark_bar(x => Origin, y => COUNTIF(least IS NULL OR Cylinders >= least)),
   ) AS chart
";
    std::fs::write(root.join("charts/null.av.sql"), text).unwrap();
    let chart = root.join("charts/null.av.sql");
    let (mut session, first) = Session::open(chart.to_str().unwrap()).await.unwrap();
    let first = chart_of(&first);
    assert_eq!(initial(&first, "least"), "");
    let mut evaluator = evaluator_of(&first);
    let host = avenger_style::HostInputs::sized(640.0, 400.0);
    let evaluated = evaluator.evaluate(&host).unwrap();
    let slider = (evaluated.widgets.iter())
        .find(|widget| widget.id == "least")
        .expect("the slider draws");
    assert_eq!(evaluator.widget_value(slider), WidgetValue::Number(3.0));
    assert_eq!(evaluator.variables()["least"].null_count(), 1);
    // The first gesture sets the variable, and the chart runs again with its value.
    let change = set_widget(&mut evaluator, "least", WidgetValue::Number(8.0));
    let ran = session.gestured(vec![change]).await.unwrap();
    let second = chart_of(&ran);
    assert_eq!(initial(&second, "least"), "8");
    assert_ne!(first.tables()[0], second.tables()[0]);
}

/// The latest click on the bars of a chart, as a query of one row.
const CLICKED: &str =
    "FROM NEW_EVENTS(avenger.events) |> WHERE type = 'click' AND mark_id = 'bars' \
                       |> ORDER BY seq DESC |> LIMIT 1";

/// The bars of the cars of each origin, with the `id` `bars` and the origin as their key.
const BARS: &str = "AGGREGATE mark_bar(x => Origin, y => COUNT(*), id => 'bars', \
                    keys => ['Origin']) AS chart";

/// The frame of the events of a click on the bar of `origin` of `chart`, as a window captures
/// it: an app of the chart, as a window holds one, captures its events, the pointer moves along
/// the feet of the bars until it rests on the bar, and the button goes down and up there.
async fn click_on(chart: &avenger_chart::Chart, origin: &str) -> arrow::array::RecordBatch {
    use avenger_chart::events::types;
    use avenger_common::time::Instant;
    use avenger_eventstream::window::{
        ElementState, MouseButton, WindowCursorMoved, WindowEvent, WindowMouseInput,
    };
    let updates = avenger_chart_app::ChartUpdates::new();
    let engine = avenger_sql_project::charts::label_engine();
    let cascade = avenger_style::chart_cascade("#ffffff", false, []);
    let app = avenger_chart_app::ChartApp::new(chart.clone(), cascade, engine)
        .size([800.0, 400.0])
        .updates(&updates)
        .build()
        .await
        .unwrap();
    let mut app = app.with_runtime(tokio::runtime::Handle::current()).unwrap();
    updates.capture_events(true);
    app.refresh().await;
    let [left, top, width, height] = app.state().plots()[0].rect;
    let mut found = false;
    for step in 0..(width as usize / 4) {
        let position = [left + 4.0 * step as f32, top + height - 4.0];
        let moved = WindowEvent::CursorMoved(WindowCursorMoved { position });
        app.update(&moved, Instant::now()).await;
        let rows = app.state_mut().take_events();
        let key = rows.last().and_then(|row| row.key_texts.first().cloned());
        if key.flatten().as_deref() == Some(origin) {
            found = true;
            break;
        }
    }
    assert!(found, "the pointer finds the bar of {origin}");
    for state in [ElementState::Pressed, ElementState::Released] {
        let button = MouseButton::Left;
        let input = WindowEvent::MouseInput(WindowMouseInput { state, button });
        app.update(&input, Instant::now()).await;
    }
    let rows = app.state_mut().take_events();
    let kinds: Vec<&str> = rows.iter().map(|row| row.ty.as_str()).collect();
    assert_eq!(kinds, [types::MOUSE_DOWN, types::MOUSE_UP, types::CLICK]);
    avenger_chart::events::frame(&rows)
}

/// The initial query sees the replay clock. A brush and a click in the same pass
/// leave only USA, instead of the two rows that either input alone would leave.
#[tokio::test(flavor = "multi_thread")]
async fn a_replay_pass_uses_the_clock_and_combines_the_gesture_with_the_frame() {
    use avenger_query_graph::ReplayClock;
    use avenger_selection::{Clause, Condition};
    use std::sync::Arc;
    let (_dir, root) = project();
    let text = format!(
        "DECLARE brush SELECTION;
         IMPORT MODULE vega_datasets;
         CREATE TABLE picked (Origin STRING) AS
             ({CLICKED} |> SELECT keys.bars.Origin AS Origin);
         FROM vega_datasets.cars |> WHERE brush
         |> WHERE UNIX_MICROS(CURRENT_TIMESTAMP()) = 1000000
         |> WHERE Origin NOT IN (FROM picked |> SELECT Origin)
         |> {BARS}"
    );
    let path = root.join("charts/pass.av.sql");
    std::fs::write(&path, text).unwrap();
    let replay = ReplayClock::new("1970-01-01T00:00:01Z".parse().unwrap());
    let events = avenger_streaming::EventQueue::new(avenger_chart::events::schema()).unwrap();
    let (mut session, first) = Session::open_replay(path.to_str().unwrap(), &replay, events)
        .await
        .unwrap();
    assert_eq!(rows(&first).await, 3);
    let click = click_on(&chart_of(&first), "Japan").await;
    let origins = Arc::new(arrow::array::StringArray::from(vec!["USA", "Japan"]));
    let brush = Clause::new("bars").condition(Condition::values("Origin", None, origins));
    let result = session
        .pass(
            vec![change("brush", vec![brush])],
            vec![click],
            Some(Duration::ZERO),
        )
        .await
        .unwrap();
    assert_eq!(rows(&result).await, 1);
}

/// A session of a chart whose query reads the events follows a click on the chart, as the app
/// of the window captures it: through the value of a `SET`, and through a temporary table.
/// The chart of the value keeps the click through an edit of its text and through a project
/// that opens again, through a compatible model snapshot.
#[tokio::test(flavor = "multi_thread")]
async fn a_click_runs_the_chart_through_a_value_and_through_a_temporary_table() {
    let scripts = [
        // The value of a variable keeps the cars of the origin of the click.
        (
            format!(
                "DECLARE picked STRING;\n\
                 SET picked = IFNULL(({CLICKED} |> SELECT keys.bars.Origin), picked);\n\
                 IMPORT MODULE vega_datasets; FROM vega_datasets.cars |> WHERE picked IS NULL OR Origin = picked\n\
                 |> {BARS}\n"
            ),
            1,
        ),
        // A temporary table drops the cars of the origin of the click.
        (
            format!(
                "CREATE TABLE picked (Origin STRING) AS \
                 ({CLICKED} |> SELECT keys.bars.Origin AS Origin);\n\
                 IMPORT MODULE vega_datasets; FROM vega_datasets.cars |> WHERE Origin NOT IN (FROM picked |> SELECT Origin)\n\
                 |> {BARS}\n"
            ),
            2,
        ),
    ];
    for (index, (text, after)) in scripts.into_iter().enumerate() {
        let (_directory, root) = project();
        let path = root.join("charts/clicked.av.sql");
        std::fs::write(&path, &text).unwrap();
        let (mut session, first) = Session::open(path.to_str().unwrap()).await.unwrap();
        assert!(session.reads_events(), "{text}");
        assert_eq!(rows(&first).await, 3, "{text}");
        let click = click_on(&chart_of(&first), "Japan").await;
        // A frame of a move changes no table that the chart reads, and the click runs the chart.
        let moved = avenger_chart::events::frame(&[avenger_chart::events::Event {
            ty: avenger_chart::events::types::CURSOR_MOVED.to_string(),
            ..Default::default()
        }]);
        assert!(session.pushed(vec![moved]).await.is_none(), "{text}");
        let ran = session.pushed(vec![click]).await.expect("the chart runs");
        assert_eq!(rows(&ran).await, after, "{text}");
        if index > 0 {
            continue;
        }
        // An edit of the chart's text keeps the compatible input state.
        let edited = format!("{text}\n");
        let outcomes = edit(&mut session, &root, "charts/clicked.av.sql", &edited).await;
        assert_eq!(kinds(&outcomes), ["ran"], "{text}");
        assert_eq!(rows(&outcomes[0]).await, after, "{text}");
        // A project that opens again reads the log of the project before it.
        let manifest = root.join("avenger.toml");
        let outcomes = session.changed(&[manifest]).await;
        assert_eq!(kinds(&outcomes), ["restyled", "ran"], "{text}");
        assert_eq!(rows(&outcomes[1]).await, after, "{text}");
        assert!(session.reads_events(), "{text}");
    }
}

/// A session of a chart that reads a temporary table with a schedule steps the table at the
/// ticks of the window, and the table keeps its rows through an edit of the chart's text and
/// through a project that opens again: the graph after each starts from the rows, and runs the
/// statement once. A table whose columns an edit changes starts without a row.
#[tokio::test(flavor = "multi_thread")]
async fn a_table_with_a_schedule_keeps_its_rows_through_an_edit() {
    use avenger_query_graph::chart_graph::NextTick;
    let script = |column: &str| {
        format!(
            "CREATE TABLE steps (n {column}) OPTIONS (every = 'frame') AS (\n\
                 FROM avenger.previous.steps |> SELECT n + 1 AS n\n\
                 |> UNION ALL (FROM one_row |> SELECT CAST(0 AS {column}) AS n)\n\
             );\n\
             FROM steps |> AGGREGATE mark_symbol(x => n, y => n) AS chart\n"
        )
    };
    let text = script("INT64");
    let (_directory, root) = project();
    let path = root.join("charts/steps.av.sql");
    std::fs::write(&path, &text).unwrap();
    let (mut session, first) = Session::open(path.to_str().unwrap()).await.unwrap();
    // The first run of the graph runs the statement once.
    assert_eq!(rows(&first).await, 1);
    assert_eq!(session.next_tick(), Some(NextTick::Frame));
    // The ticks of the frames, each at its time.
    let mut frames = (0..).map(|frame| Some(Duration::from_millis(16 * frame)));
    for after in [2, 3] {
        let ran = session.ticked(Vec::new(), frames.next().unwrap()).await;
        assert_eq!(rows(&ran.expect("the chart runs")).await, after);
    }
    // An edit of the chart's text builds a new graph, which starts from the three rows.
    let outcomes = edit(
        &mut session,
        &root,
        "charts/steps.av.sql",
        &format!("{text}\n"),
    )
    .await;
    assert_eq!(kinds(&outcomes), ["ran"]);
    assert_eq!(rows(&outcomes[0]).await, 4);
    let ran = session.ticked(Vec::new(), frames.next().unwrap()).await;
    assert_eq!(rows(&ran.expect("the chart runs")).await, 5);
    // A project that opens again does the same.
    let outcomes = session.changed(&[root.join("avenger.toml")]).await;
    assert_eq!(kinds(&outcomes), ["restyled", "ran"]);
    assert_eq!(rows(&outcomes[1]).await, 6);
    // The rows of a column of another type are not the rows of the table.
    let outcomes = edit(
        &mut session,
        &root,
        "charts/steps.av.sql",
        &script("FLOAT64"),
    )
    .await;
    assert_eq!(kinds(&outcomes), ["ran"]);
    assert_eq!(rows(&outcomes[0]).await, 1);
}

/// A statement that a condition enabled stays enabled through an edit of the chart's text:
/// the graph after the edit does not run the statement again for its `immediate`, and the
/// period goes on from its start.
#[tokio::test(flavor = "multi_thread")]
async fn a_statement_stays_enabled_through_an_edit() {
    let text = "DECLARE beat INT64 DEFAULT 0;\n\
                SET beat = beat + 1 OPTIONS (every = 'frame');\n\
                CREATE TABLE steps (n INT64)\n\
                OPTIONS (every = 1000, immediate = TRUE, enabled = beat >= 2) AS (\n\
                    FROM avenger.previous.steps |> SELECT n + 1 AS n\n\
                    |> UNION ALL (FROM one_row |> SELECT 0 AS n)\n\
                );\n\
                FROM steps |> AGGREGATE mark_symbol(x => n, y => n) AS chart\n";
    let (_directory, root) = project();
    let path = root.join("charts/enabled.av.sql");
    std::fs::write(&path, text).unwrap();
    let (mut session, first) = Session::open(path.to_str().unwrap()).await.unwrap();
    let at = |millis| Some(Duration::from_millis(millis));
    // The first tick of the graph: the condition is false, and the table has no row.
    assert_eq!(rows(&first).await, 0);
    // The condition turns true, and the statement runs in that tick for its `immediate`.
    let ran = session.ticked(Vec::new(), at(0)).await;
    assert_eq!(rows(&ran.expect("the chart runs")).await, 1);
    assert!(session.ticked(Vec::new(), at(16)).await.is_none());
    // The graph after an edit keeps the statement enabled: it does not run it again.
    let outcomes = edit(
        &mut session,
        &root,
        "charts/enabled.av.sql",
        &format!("{text}\n"),
    )
    .await;
    assert_eq!(kinds(&outcomes), ["ran"]);
    assert_eq!(rows(&outcomes[0]).await, 1);
    assert!(session.ticked(Vec::new(), at(32)).await.is_none());
    // The period goes on from its start, at the tick of 0.
    assert!(session.ticked(Vec::new(), at(999)).await.is_none());
    let ran = session.ticked(Vec::new(), at(1000)).await;
    assert_eq!(rows(&ran.expect("the chart runs")).await, 2);
}

/// A session of a chart that does not read the events asks for no capture, and frames do
/// nothing to it.
#[tokio::test]
async fn a_chart_that_reads_no_event_asks_for_no_capture() {
    let (_directory, root) = project();
    let chart = root.join("charts/origins.av.sql");
    let (mut session, _) = Session::open(chart.to_str().unwrap()).await.unwrap();
    assert!(!session.reads_events());
    let frame = avenger_chart::events::frame(&[avenger_chart::events::Event {
        ty: avenger_chart::events::types::CLICK.to_string(),
        ..Default::default()
    }]);
    assert!(session.pushed(vec![frame]).await.is_none());
}

/// A document of a slider, a chart that reads its variable and writes a selection, a chart and a
/// table that read the selection, and a chart that shares nothing, under headings.
const LINKED: &str = "\
---
title: Cars
---

# Cars

## Controls

```{avenger-sql}
#| label: power
#| fig-cap: The least power of a car
DECLARE least INT64 DEFAULT 100;
DECLARE picked SELECTION;
IMPORT MODULE avenger.tools.*;
IMPORT MODULE avenger.controls.*;
IMPORT MODULE vega_datasets; FROM vega_datasets.cars |> AGGREGATE slider(&least, domain => [0, 200]) AS controls
```

## Charts

### Scatter

```{avenger-sql}
#| label: scatter
FROM vega_datasets.cars
|> WHERE Horsepower >= least
|> AGGREGATE mark_symbol(x => Horsepower, y => Miles_per_Gallon,
     tools => [select(&picked, type => interval(channels => ['x']))]) AS chart
```

### Counts

```{avenger-sql}
#| label: counts
FROM vega_datasets.cars |> WHERE picked |> AGGREGATE mark_bar(x => Origin, y => COUNT(*)) AS chart
```

## Rows

```{avenger-sql}
#| label: rows
FROM vega_datasets.cars |> WHERE picked |> SELECT Name, Horsepower
```

# Other

## Cylinders

```{avenger-sql}
#| label: other
FROM vega_datasets.cars |> AGGREGATE mark_bar(x => Cylinders, y => COUNT(*)) AS chart
```
";

/// The column of `outcome`, a run of a column.
fn column_of(outcome: Outcome) -> Column {
    match outcome {
        Outcome::Column(column) => column,
        other => panic!("a column: {:?}", kinds(&[other])),
    }
}

/// The outline of `column`, a line for each item: a heading as its `#` marks and its text, and
/// a section as its key in brackets, with its caption.
fn outline_of(column: &Column) -> String {
    use avenger_results_egui::ColumnItem;
    (column.outline.iter())
        .map(|item| match item {
            ColumnItem::Heading { level, text } => {
                format!("{} {text}\n", "#".repeat((*level).into()))
            }
            ColumnItem::Section(section) => match &section.caption {
                Some(caption) => format!("[{}] {caption}\n", section.key),
                None => format!("[{}]\n", section.key),
            },
        })
        .collect()
}

/// The sections of `sections`, each as its key and what it shows.
fn shown(sections: &[(String, Section)]) -> Vec<(&str, &'static str)> {
    (sections.iter())
        .map(|(key, section)| {
            let shows = match section {
                Section::Ran(_) => "ran",
                Section::Rows(_) => "rows",
                Section::Failed(_) => "failed",
            };
            (key.as_str(), shows)
        })
        .collect()
}

/// The count of the rows that the section `key` of `sections` shows: of the first table of its
/// chart, or of its table.
async fn section_rows(sections: &[(String, Section)], key: &str) -> usize {
    let (_, section) = (sections.iter().find(|(name, _)| name == key)).expect("the section");
    match section {
        Section::Ran(result) => {
            let column = result.chart_columns()[0];
            result.chart(0, column).expect("a chart").tables()[0].num_rows()
        }
        Section::Rows(source) => source.count().await.unwrap(),
        Section::Failed(errors) => panic!("{key} failed: {errors:?}"),
    }
}

/// The clauses of a brush of the cars of 100 to 150 horsepower.
fn powered() -> Vec<avenger_selection::Clause> {
    use avenger_selection::{Clause, Condition};
    vec![Clause::new("scatter").condition(Condition::Range {
        column: "Horsepower".into(),
        channel: None,
        ends: std::sync::Arc::new(arrow::array::Int64Array::from(vec![100, 150])),
        exclude_start: false,
        exclude_end: false,
        cells: None,
    })]
}

/// A change of a widget that sets the variable `name` to `value`.
fn set(name: &str, value: i64) -> avenger_chart_app::ChartChange {
    let value: arrow::array::ArrayRef =
        std::sync::Arc::new(arrow::array::Int64Array::from(vec![value]));
    avenger_chart_app::ChartChange {
        variables: vec![(name.to_string(), value)],
        settled: true,
        ..Default::default()
    }
}

#[tokio::test]
async fn a_cell_runs_with_the_cells_that_change_it_and_that_it_changes_under_their_headings() {
    let (_directory, root) = project();
    std::fs::write(root.join("reports/linked-cars.av.qmd"), LINKED).unwrap();
    let document = root
        .join("reports/linked-cars.av.qmd")
        .display()
        .to_string();
    let linked = "# Cars\n## Controls\n[power] The least power of a car\n## Charts\n### Scatter\n\
                  [scatter]\n### Counts\n[counts]\n## Rows\n[rows]\n";
    // The slider, and the chart whose brush the others read, change every cell of the chain,
    // so each opens the whole chain, at its own section.
    for cell in ["power", "scatter"] {
        let (_, first) = Session::open(&format!("{document}#{cell}")).await.unwrap();
        let column = column_of(first);
        assert_eq!(outline_of(&column), linked, "{cell}");
        assert_eq!(column.opened.as_deref(), Some(cell));
        assert_eq!(
            shown(&column.sections),
            [
                ("power", "ran"),
                ("scatter", "ran"),
                ("counts", "ran"),
                ("rows", "rows")
            ]
        );
    }
    // A cell that only reads the brush opens with the cells that change it, the chart of the
    // brush and the slider of that chart, and not with the other cell that reads the brush.
    let (_, first) = Session::open(&format!("{document}#counts")).await.unwrap();
    let column = column_of(first);
    assert_eq!(
        outline_of(&column),
        "# Cars\n## Controls\n[power] The least power of a car\n## Charts\n### Scatter\n\
         [scatter]\n### Counts\n[counts]\n"
    );
    let (_, first) = Session::open(&format!("{document}#rows")).await.unwrap();
    let column = column_of(first);
    assert_eq!(
        outline_of(&column),
        "# Cars\n## Controls\n[power] The least power of a car\n## Charts\n### Scatter\n\
         [scatter]\n## Rows\n[rows]\n"
    );
    assert_eq!(
        shown(&column.sections),
        [("power", "ran"), ("scatter", "ran"), ("rows", "rows")]
    );
    // A cell that shares nothing runs alone, and so does a statement at a line.
    let (session, first) = Session::open(&format!("{document}#other")).await.unwrap();
    assert_eq!(kinds(&[first]), ["ran"]);
    assert!(
        session.title().contains("cell other"),
        "{}",
        session.title()
    );
    // The document alone runs every cell, under its whole outline, and opens at its top.
    let (session, first) = Session::open(&document).await.unwrap();
    let column = column_of(first);
    assert_eq!(
        outline_of(&column),
        format!("{linked}# Other\n## Cylinders\n[other]\n")
    );
    assert_eq!(column.opened, None);
    assert_eq!(column.sections.len(), 5);
    assert_eq!(session.title(), "reports/linked-cars.av.qmd");
}

#[tokio::test]
async fn a_focus_prepares_the_runs_of_a_column() {
    use avenger_selection::{Clause, Condition, Focus, FocusDimension};
    use std::sync::Arc;
    let (_directory, root) = project();
    std::fs::write(root.join("reports/linked-cars.av.qmd"), LINKED).unwrap();
    let document = root
        .join("reports/linked-cars.av.qmd")
        .display()
        .to_string();
    let target = format!("{document}#scatter");
    let (mut plain, _) = Session::open(&target).await.unwrap();
    let (mut focused, _) = Session::open(&target).await.unwrap();
    let focus = Focus {
        selection: "picked".into(),
        owner: "scatter".into(),
        dimensions: vec![FocusDimension {
            column: "Origin".into(),
            grid: None,
        }],
    };
    focused.focused(vec![(1, Some(focus))]).await;
    // The rows of the table of the chart of the section `counts`.
    let counts = |outcome: Option<Outcome>| -> Vec<String> {
        let Some(Outcome::Sections(sections)) = outcome else {
            panic!("the brush changes sections");
        };
        assert_eq!(shown(&sections), [("counts", "ran"), ("rows", "rows")]);
        let Section::Ran(result) = &sections[0].1 else {
            panic!("a chart");
        };
        table_rows(&Outcome::Ran(result.clone()))
    };
    for origins in [&["USA"][..], &["USA", "Japan"]] {
        let values = Arc::new(arrow::array::StringArray::from(origins.to_vec()));
        let picked =
            vec![Clause::new("scatter").condition(Condition::values("Origin", None, values))];
        let direct = counts(plain.gestured(vec![change("picked", picked.clone())]).await);
        let rolled = counts(focused.gestured(vec![change("picked", picked)]).await);
        assert_eq!(rolled, direct, "{origins:?}");
        assert_eq!(rolled.len(), origins.len());
    }
}

#[tokio::test]
async fn a_gesture_runs_the_sections_that_read_what_it_changed() {
    let (_directory, root) = project();
    std::fs::write(root.join("reports/linked-cars.av.qmd"), LINKED).unwrap();
    let document = root
        .join("reports/linked-cars.av.qmd")
        .display()
        .to_string();
    let (mut session, first) = Session::open(&format!("{document}#scatter")).await.unwrap();
    let first = column_of(first);
    let all = section_rows(&first.sections, "rows").await;
    let scattered = section_rows(&first.sections, "scatter").await;
    // A brush of `picked` runs the chart and the table that read it, and no other section.
    let brushed = session.gestured(vec![change("picked", powered())]).await;
    let Some(Outcome::Sections(sections)) = brushed else {
        panic!("the brush changes sections");
    };
    assert_eq!(shown(&sections), [("counts", "ran"), ("rows", "rows")]);
    let picked = section_rows(&sections, "rows").await;
    assert!(0 < picked && picked < all, "{picked} of {all}");
    // A slider of `least` runs the chart that reads it.
    let slid = session.gestured(vec![set("least", 150)]).await;
    let Some(Outcome::Sections(sections)) = slid else {
        panic!("the slider changes sections");
    };
    assert_eq!(shown(&sections), [("scatter", "ran")]);
    assert!(section_rows(&sections, "scatter").await < scattered);
    // A selection that no query of the column reads changes nothing, and neither does the
    // value that the variable already has.
    assert!(session
        .gestured(vec![change("elsewhere", powered())])
        .await
        .is_none());
    assert!(session.gestured(vec![set("least", 150)]).await.is_none());
    // An edit runs the column with the clauses and the values that the gestures left.
    let outcomes = edit(
        &mut session,
        &root,
        "reports/linked-cars.av.qmd",
        &format!("{LINKED}\n"),
    )
    .await;
    let [Outcome::Column(column)] = outcomes.as_slice() else {
        panic!("a column: {:?}", kinds(&outcomes));
    };
    assert_eq!(section_rows(&column.sections, "rows").await, picked);
    assert!(section_rows(&column.sections, "scatter").await < scattered);
}

#[tokio::test]
async fn an_edit_moves_a_cell_into_its_column_and_out_of_it() {
    let (_directory, root) = project();
    std::fs::write(root.join("reports/linked-cars.av.qmd"), LINKED).unwrap();
    let document = root
        .join("reports/linked-cars.av.qmd")
        .display()
        .to_string();
    let (mut session, first) = Session::open(&format!("{document}#counts")).await.unwrap();
    assert_eq!(kinds(&[first]), ["column"]);
    // The cell reads its selection no longer, so it shares nothing and runs alone.
    let alone = LINKED.replace(
        "|> WHERE picked |> AGGREGATE mark_bar(x => Origin",
        "|> AGGREGATE mark_bar(x => Origin",
    );
    assert_ne!(alone, LINKED);
    let outcomes = edit(&mut session, &root, "reports/linked-cars.av.qmd", &alone).await;
    assert_eq!(kinds(&outcomes), ["ran"]);
    // The edit back brings its column back.
    let outcomes = edit(&mut session, &root, "reports/linked-cars.av.qmd", LINKED).await;
    assert_eq!(kinds(&outcomes), ["column"]);
    // An error in another cell of the column gives its errors as its section, in its place,
    // and the other sections run.
    let broken = LINKED.replace(
        "|> WHERE Horsepower >= least",
        "|> WHERE Horsepowr >= least",
    );
    let outcomes = edit(&mut session, &root, "reports/linked-cars.av.qmd", &broken).await;
    let [Outcome::Column(column)] = outcomes.as_slice() else {
        panic!("a column: {:?}", kinds(&outcomes));
    };
    assert_eq!(
        shown(&column.sections),
        [("power", "ran"), ("scatter", "failed"), ("counts", "ran")]
    );
    let (_, Section::Failed(errors)) = &column.sections[1] else {
        panic!("the errors of the cell");
    };
    assert!(errors[0].contains("Horsepowr"), "{errors:?}");
    // An error in the cell of the target keeps its column too.
    let broken = LINKED.replace(
        "|> WHERE picked |> AGGREGATE mark_bar",
        "|> WHERE pickd |> AGGREGATE mark_bar",
    );
    let outcomes = edit(&mut session, &root, "reports/linked-cars.av.qmd", &broken).await;
    let [Outcome::Column(column)] = outcomes.as_slice() else {
        panic!("a column: {:?}", kinds(&outcomes));
    };
    assert_eq!(
        shown(&column.sections),
        [("power", "ran"), ("scatter", "ran"), ("counts", "failed")]
    );
}

/// A chart script of a slider, a chart that reads its variable, and a chart that shares nothing.
const QUERIES: &str = "\
DECLARE least INT64 DEFAULT 100;
IMPORT MODULE avenger.controls.*;
IMPORT MODULE vega_datasets; FROM vega_datasets.cars |> AGGREGATE slider(&least, domain => [0, 200]) AS controls;

FROM vega_datasets.cars
|> WHERE Horsepower >= least
|> AGGREGATE mark_symbol(x => Horsepower, y => Miles_per_Gallon) AS chart;

FROM vega_datasets.cars |> AGGREGATE mark_bar(x => Cylinders, y => COUNT(*)) AS chart
";

#[tokio::test]
async fn a_query_of_a_script_runs_with_the_queries_that_change_it_and_that_it_changes() {
    let (_directory, root) = project();
    std::fs::write(root.join("charts/queries.av.sql"), QUERIES).unwrap();
    let script = root.join("charts/queries.av.sql").display().to_string();
    // The slider and the chart that reads it open one column, without headings.
    for (line, opened) in [(3, "query 1"), (5, "query 2")] {
        let (_, first) = Session::open(&format!("{script}:{line}")).await.unwrap();
        let column = column_of(first);
        assert_eq!(outline_of(&column), "[query 1]\n[query 2]\n", "line {line}");
        assert_eq!(column.opened.as_deref(), Some(opened));
        assert_eq!(
            shown(&column.sections),
            [("query 1", "ran"), ("query 2", "ran")]
        );
    }
    // The last query shares nothing, so its line runs it alone.
    let (_, first) = Session::open(&format!("{script}:9")).await.unwrap();
    assert_eq!(kinds(&[first]), ["ran"]);
    // The script alone runs every query.
    let (mut session, first) = Session::open(&script).await.unwrap();
    let column = column_of(first);
    assert_eq!(outline_of(&column), "[query 1]\n[query 2]\n[query 3]\n");
    assert_eq!(column.opened, None);
    assert_eq!(session.title(), "charts/queries.av.sql");
    let scattered = section_rows(&column.sections, "query 2").await;
    let Some(Outcome::Sections(sections)) = session.gestured(vec![set("least", 150)]).await else {
        panic!("the slider changes a section");
    };
    assert_eq!(shown(&sections), [("query 2", "ran")]);
    assert!(section_rows(&sections, "query 2").await < scattered);
    // A script of one query runs as one result.
    let one =
        "IMPORT MODULE vega_datasets; FROM vega_datasets.cars |> AGGREGATE mark_bar(x => Origin, y => COUNT(*)) AS chart\n";
    let outcomes = edit(&mut session, &root, "charts/queries.av.sql", one).await;
    assert_eq!(kinds(&outcomes), ["ran"]);
}

/// The line, from 1, of the first line of `text` that starts with `starts`.
fn line_of(text: &str, starts: &str) -> usize {
    let line = text.lines().position(|line| line.starts_with(starts));
    line.unwrap_or_else(|| panic!("no line starts with {starts}")) + 1
}

/// A run arrow of an editor names a statement by its line. The line of the value of a cell
/// opens the cell's column, and the line of another query of the cell opens that query alone.
#[tokio::test]
async fn a_line_of_a_cell_s_value_runs_its_column_and_another_line_runs_alone() {
    let (_directory, root) = project();
    // The cell of the counts holds a query before its value.
    let text = LINKED.replace(
        "#| label: counts\n",
        "#| label: counts\nFROM vega_datasets.cars |> WHERE picked |> LIMIT 5;\n",
    );
    assert_ne!(text, LINKED);
    std::fs::write(root.join("reports/linked-cars.av.qmd"), &text).unwrap();
    let document = root
        .join("reports/linked-cars.av.qmd")
        .display()
        .to_string();
    let value = "FROM vega_datasets.cars |> WHERE picked |> AGGREGATE mark_bar";
    let (mut session, first) = Session::open(&format!("{document}:{}", line_of(&text, value)))
        .await
        .unwrap();
    let column = column_of(first);
    assert_eq!(column.opened.as_deref(), Some("counts"));
    assert_eq!(
        shown(&column.sections),
        [("power", "ran"), ("scatter", "ran"), ("counts", "ran")]
    );
    // Lines before the cell move its line, and the target follows its statement.
    let moved = text.replace("# Cars\n", "# Cars\n\nA paragraph.\n\nAnother.\n");
    let outcomes = edit(&mut session, &root, "reports/linked-cars.av.qmd", &moved).await;
    let [Outcome::Column(column)] = outcomes.as_slice() else {
        panic!("a column: {:?}", kinds(&outcomes));
    };
    assert_eq!(column.opened.as_deref(), Some("counts"));
    assert_eq!(column.sections.len(), 3);
    assert!(
        session
            .title()
            .contains(&format!(":{}", line_of(&moved, value))),
        "{}",
        session.title()
    );
    // The query before the value is no unit of the document, so it runs alone.
    let earlier = "FROM vega_datasets.cars |> WHERE picked |> LIMIT 5";
    let (_, first) = Session::open(&format!("{document}:{}", line_of(&moved, earlier)))
        .await
        .unwrap();
    assert_eq!(kinds(&[first]), ["rows"]);
}

/// The times of the session of a window on a script of three histograms that filter each other,
/// over a table of one million and of ten million rows that the project loads from a Parquet
/// file: a move of a brush after the focus of its plot, and a move without a focus, each with
/// the charts that the window draws. Run it with
/// `cargo test --release -p avenger-cli --test view -- --ignored --nocapture`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement, which prints its times"]
async fn measure_the_moves_of_a_brush_in_a_window() {
    use arrow::array::{ArrayRef, Int64Array, RecordBatch};
    use avenger_selection::{Clause, Condition, Focus, FocusDimension};
    use datafusion::{dataframe::DataFrameWriteOptions, prelude::SessionContext};
    use std::sync::Arc;
    use std::time::Instant;
    for rows in [1_000_000_i64, 10_000_000] {
        let (_directory, root) = project();
        let column = |factor: i64, modulus: i64| -> ArrayRef {
            Arc::new(Int64Array::from_iter_values(
                (1..=rows).map(|n| (n * factor) % modulus),
            ))
        };
        let batch = RecordBatch::try_from_iter([
            ("first", column(37, 101)),
            ("second", column(53, 89)),
            ("third", column(17, 61)),
        ])
        .unwrap();
        let file = root.join("data/readings.parquet");
        (SessionContext::new().read_batch(batch).unwrap())
            .write_parquet(file.to_str().unwrap(), DataFrameWriteOptions::new(), None)
            .await
            .unwrap();
        let data = "LOAD DATA OVERWRITE readings\n\
                    FROM FILES (format = 'PARQUET', uris = ['readings.parquet']);\n";
        let histogram = |column: &str| {
            format!(
                "FROM readings\n|> WHERE selected(brush, exclude => '{column}')\n\
                 |> AGGREGATE mark_bar(x => bin({column}, maxbins => 40), y => COUNT(*), \
                 id => '{column}',\n     \
                 tools => [select(&brush, type => point(channels => ['x']))]) AS chart;\n"
            )
        };
        let text = format!(
            "DECLARE brush SELECTION;\nIMPORT MODULE avenger.tools.*;\n{data}{}{}{}",
            histogram("first"),
            histogram("second"),
            histogram("third"),
        );
        std::fs::write(root.join("charts/filters.av.sql"), text).unwrap();
        let chart = root.join("charts/filters.av.sql");
        let open = || async { Session::open(chart.to_str().unwrap()).await.unwrap() };
        // A selection of the readings of `first` among the values `values`, by the mark `first`.
        let picked = |values: std::ops::Range<i64>| {
            let values = Arc::new(Int64Array::from_iter_values(values));
            vec![Clause::new("first").condition(Condition::values("first", None, values))]
        };
        let focus = Focus {
            selection: "brush".into(),
            owner: "first".into(),
            dimensions: vec![FocusDimension {
                column: "first".into(),
                grid: None,
            }],
        };
        let mut times = Vec::new();
        for focused in [true, false] {
            let started = Instant::now();
            let (mut session, _) = open().await;
            let opened = started.elapsed().as_secs_f64() * 1000.0;
            let started = Instant::now();
            if focused {
                session.focused(vec![(1, Some(focus.clone()))]).await;
            }
            let rested = started.elapsed().as_secs_f64() * 1000.0;
            let mut moves = Vec::new();
            for step in 0..20 {
                let started = Instant::now();
                let outcome = session
                    .gestured(vec![change("brush", picked(step..step + 30))])
                    .await;
                assert!(matches!(outcome, Some(Outcome::Sections(_))));
                moves.push(started.elapsed().as_secs_f64() * 1000.0);
            }
            let mean = moves.iter().sum::<f64>() / moves.len() as f64;
            let worst = moves.iter().copied().fold(0.0, f64::max);
            times.push((opened, rested, mean, worst));
        }
        let (with, without) = (times[0], times[1]);
        println!(
            "{rows} rows: the window opens in {:.0} ms, the focus builds its cells in {:.1} ms, \
             a move with the focus {:.2} ms (at most {:.2} ms), a move without it {:.1} ms (at \
             most {:.1} ms)",
            with.0, with.1, with.2, with.3, without.2, without.3
        );
    }
}

/// A chart script of a counter on a schedule of a second, and a chart that reads a value that
/// the script computes from the counter.
const COUNTED: &str = "\
DECLARE n INT64 DEFAULT 0;
DECLARE every_origin BOOL;
SET n = n + 1 OPTIONS (every = 1000);
SET every_origin = n > 2;
IMPORT MODULE vega_datasets; FROM vega_datasets.cars |> WHERE every_origin OR Origin = 'Japan'
|> AGGREGATE mark_bar(x => Origin, y => COUNT(*)) AS chart
";

/// A session runs the `SET`s with a schedule of its script at the ticks where their periods
/// end, the first of which starts at the first tick. A tick that changes the rows of its
/// chart shows the chart, and a tick that changes none shows nothing. The values hold through
/// an edit of the script and through a project that opens again, whose graphs start from them.
#[tokio::test]
async fn a_tick_runs_the_scheduled_sets_and_shows_the_rows_that_changed() {
    use avenger_query_graph::chart_graph::NextTick;
    let (_directory, root) = project();
    let path = root.join("charts/counted.av.sql");
    std::fs::write(&path, COUNTED).unwrap();
    let (mut session, first) = Session::open(path.to_str().unwrap()).await.unwrap();
    let at = |millis| Some(Duration::from_millis(millis));
    // The period has no start before the first tick, so the graph wants a tick at once.
    assert_eq!(session.next_tick(), at(0).map(NextTick::At));
    assert!(!session.reads_events());
    // The start runs no statement of a period: the counter is 0.
    assert_eq!(rows(&first).await, 1);
    // The period starts at the first tick, and a tick before its end runs nothing.
    for early in [0, 999] {
        assert!(session.ticked(Vec::new(), at(early)).await.is_none());
        assert_eq!(session.next_tick(), at(1000).map(NextTick::At));
    }
    // The counter is 1 and then 2: the value that the chart reads is the same, and so are
    // its rows.
    for period in [1000, 2000] {
        assert!(session.ticked(Vec::new(), at(period)).await.is_none());
    }
    let ran = session.ticked(Vec::new(), at(3000)).await;
    assert_eq!(rows(&ran.expect("the chart runs")).await, 3);
    // An edit builds a new graph, which starts from the counter of the graph before.
    let edited = format!("{COUNTED}\n");
    let outcomes = edit(&mut session, &root, "charts/counted.av.sql", &edited).await;
    assert_eq!(kinds(&outcomes), ["ran"]);
    assert_eq!(rows(&outcomes[0]).await, 3);
    // The period goes on from its start, at the tick of 3000.
    assert_eq!(session.next_tick(), at(4000).map(NextTick::At));
    // A project that opens again keeps the counter.
    let outcomes = session.changed(&[root.join("avenger.toml")]).await;
    assert_eq!(kinds(&outcomes), ["restyled", "ran"]);
    assert_eq!(rows(&outcomes[1]).await, 3);
    assert_eq!(session.next_tick(), at(4000).map(NextTick::At));
    // A chart without a schedule wants no tick.
    let chart = root.join("charts/origins.av.sql");
    let (session, _) = Session::open(chart.to_str().unwrap()).await.unwrap();
    assert_eq!(session.next_tick(), None);
}

/// A tick of a column runs the graph of its charts once, and shows the sections whose rows
/// changed. Each chart reads a value that the script computes from the counter, so a tick that
/// leaves the value of a chart computes nothing of it.
#[tokio::test]
async fn a_tick_of_a_column_shows_the_sections_whose_rows_changed() {
    use avenger_query_graph::chart_graph::NextTick;
    let text = "\
DECLARE n INT64 DEFAULT 0;
DECLARE wide BOOL;
DECLARE wider BOOL;
SET n = n + 1 OPTIONS (every = 'frame');
SET wide = n > 1;
SET wider = n > 2;
IMPORT MODULE vega_datasets; FROM vega_datasets.cars |> WHERE wide OR Origin = 'Japan'
|> AGGREGATE mark_bar(x => Origin, y => COUNT(*)) AS chart;

FROM vega_datasets.cars |> WHERE wider OR Origin = 'USA'
|> AGGREGATE mark_bar(x => Origin, y => COUNT(*)) AS chart
";
    let (_directory, root) = project();
    let path = root.join("charts/ticked.av.sql");
    std::fs::write(&path, text).unwrap();
    let (mut session, first) = Session::open(path.to_str().unwrap()).await.unwrap();
    let column = column_of(first);
    assert_eq!(
        shown(&column.sections),
        [("query 1", "ran"), ("query 2", "ran")]
    );
    assert_eq!(session.next_tick(), Some(NextTick::Frame));
    let mut frames = (0..).map(|frame| Some(Duration::from_millis(16 * frame)));
    for (key, other) in [("query 1", "query 2"), ("query 2", "query 1")] {
        assert_eq!(section_rows(&column.sections, other).await, 1);
        let ran = session.ticked(Vec::new(), frames.next().unwrap()).await;
        let Some(Outcome::Sections(sections)) = ran else {
            panic!("the tick changes a section");
        };
        assert_eq!(shown(&sections), [(key, "ran")]);
        assert_eq!(section_rows(&sections, key).await, 3);
    }
    let ran = session.ticked(Vec::new(), frames.next().unwrap()).await;
    assert!(ran.is_none());
}

/// The charts of a file that read one temporary table with a schedule read the same rows: a
/// tick steps the table once, whatever the number of the charts, and both sections show its
/// rows. The table keeps its rows through an edit of the file, as that of one chart does.
#[tokio::test(flavor = "multi_thread")]
async fn the_charts_of_a_column_read_one_table_with_a_schedule() {
    use avenger_query_graph::chart_graph::NextTick;
    let text = "\
CREATE TABLE steps (n INT64) OPTIONS (every = 'frame') AS (
    FROM avenger.previous.steps |> SELECT n + 1 AS n
    |> UNION ALL (FROM one_row |> SELECT 0 AS n)
);
FROM steps |> AGGREGATE mark_symbol(x => n, y => n) AS chart;

FROM steps |> WHERE n > 0 |> AGGREGATE mark_symbol(x => n, y => n) AS chart
";
    let (_directory, root) = project();
    let path = root.join("charts/stepped.av.sql");
    std::fs::write(&path, text).unwrap();
    let (mut session, first) = Session::open(path.to_str().unwrap()).await.unwrap();
    let column = column_of(first);
    assert_eq!(
        shown(&column.sections),
        [("query 1", "ran"), ("query 2", "ran")]
    );
    assert_eq!(section_rows(&column.sections, "query 1").await, 1);
    assert_eq!(section_rows(&column.sections, "query 2").await, 0);
    assert_eq!(session.next_tick(), Some(NextTick::Frame));
    for (frame, rows) in (0..).zip([2, 3]) {
        let at = Some(Duration::from_millis(16 * frame));
        let Some(Outcome::Sections(sections)) = session.ticked(Vec::new(), at).await else {
            panic!("the tick changes the sections");
        };
        assert_eq!(shown(&sections), [("query 1", "ran"), ("query 2", "ran")]);
        assert_eq!(section_rows(&sections, "query 1").await, rows);
        assert_eq!(section_rows(&sections, "query 2").await, rows - 1);
    }
    // The graph of the file after an edit starts from the three rows, and steps them once.
    let edited = format!("{text}\n");
    let outcomes = edit(&mut session, &root, "charts/stepped.av.sql", &edited).await;
    let [Outcome::Column(column)] = outcomes.as_slice() else {
        panic!("a column: {:?}", kinds(&outcomes));
    };
    assert_eq!(section_rows(&column.sections, "query 1").await, 4);
    assert_eq!(section_rows(&column.sections, "query 2").await, 3);
}

fn publication(outcome: Outcome) -> (Option<Outcome>, Box<avenger_chart_app::ChartChange>) {
    match outcome {
        Outcome::Published { result, change, .. } => (result.map(|r| *r), change),
        Outcome::Failed(errors) => panic!("{errors:?}"),
        other => panic!("expected a published result, got {:?}", kinds(&[other])),
    }
}

#[tokio::test]
async fn a_selected_cell_shares_a_writer_with_a_control_and_a_paged_reader() {
    let (_dir, root) = project();
    let path = root.join("reports/writer.av.qmd");
    let text = "```{avenger-sql}\nIMPORT MODULE avenger.controls.slider;
DECLARE b SELECTION;
DECLARE n INT64 DEFAULT 1;
FROM one_row |> AGGREGATE slider(&n,domain => [0,5]) AS control\n```\n
```{avenger-sql}\nFROM UNNEST([1,2,3]) AS x |> AGGREGATE mark_symbol(x => x,y => x,opacity => IF(b,value(1.0),value(0.1))) AS chart\n```\n
```{avenger-sql}\nFROM UNNEST([1,2,3]) AS x |> WHERE b |> SELECT x\n```\n
```{avenger-sql}\nSET b = x >= n OPTIONS (id='cutoff')\n```\n";
    std::fs::write(&path, text).unwrap();
    let (mut session, first) = Session::open(&format!("{}#2", path.display()))
        .await
        .unwrap();
    let (Some(Outcome::Column(column)), initial) = publication(first) else {
        panic!()
    };
    assert_eq!(column.sections.len(), 3);
    assert_eq!(initial.selection("b").unwrap()[0].owner, "cutoff");
    let rows = |sections: Vec<(String, Section)>| {
        sections
            .into_iter()
            .find_map(|(_, s)| match s {
                Section::Rows(rows) => Some(rows),
                Section::Failed(errors) => panic!("{errors:?}"),
                _ => None,
            })
            .unwrap()
    };
    assert_eq!(rows(column.sections).count().await.unwrap(), 3);
    let (Some(Outcome::Sections(sections)), next) =
        publication(session.gestured(vec![set("n", 3)]).await.unwrap())
    else {
        panic!()
    };
    assert_eq!(sections.len(), 1);
    assert_eq!(rows(sections).count().await.unwrap(), 1);
    assert_ne!(
        initial.selection("b").unwrap()[0].fingerprint(),
        next.selection("b").unwrap()[0].fingerprint()
    );
    assert!(session.gestured(vec![set("n", 3)]).await.is_none());
}

#[tokio::test]
async fn a_single_chart_receives_clause_only_changes_and_keeps_a_global_clear_across_edits() {
    let (_dir, root) = project();
    let path = "charts/writer.av.sql";
    let source = "IMPORT MODULE avenger.controls.slider;
        DECLARE b SELECTION OPTIONS (resolution='global');
        DECLARE n INT64 DEFAULT 1;
        SET b = x >= n OPTIONS (id='cutoff');
        FROM UNNEST([1,2,3]) AS x |> AGGREGATE mark_symbol(x => x,y => x,opacity => IF(b,value(1.0),value(0.1))) AS chart, slider(&n,domain => [0,5]) AS control";
    std::fs::write(root.join(path), source).unwrap();
    let (mut session, first) = Session::open(root.join(path).to_str().unwrap())
        .await
        .unwrap();
    let (Some(first @ Outcome::Ran(_)), initial) = publication(first) else {
        panic!()
    };
    // A view can clear its local copy but cannot remove the SQL owner's clause.
    let (rows, restored) = publication(session.gestured(vec![change("b", vec![])]).await.unwrap());
    assert!(rows.is_none());
    assert_eq!(restored.selection("b").unwrap()[0].owner, "cutoff");
    let (rows, next) = publication(session.gestured(vec![set("n", 2)]).await.unwrap());
    assert!(rows.is_none());
    // The same chart draws a different scene solely from the delivered clauses.
    let mut evaluator = evaluator_of(&chart_of(&first));
    let mut scene = |change: &avenger_chart_app::ChartChange| {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut states = evaluator.selections().clone();
        states.get_mut("b").unwrap().clauses = change.selection("b").unwrap().to_vec();
        evaluator.set_selections(states);
        let mut hash = DefaultHasher::new();
        evaluator
            .evaluate(&avenger_style::HostInputs::sized(640.0, 400.0))
            .unwrap()
            .scene
            .hash(&mut hash);
        hash.finish()
    };
    let first_scene = scene(&initial);
    assert_ne!(first_scene, scene(&next));
    assert_eq!(first_scene, scene(&initial));
    let mut native = initial.selection("b").unwrap()[0].clone();
    native.owner = "brush".into();
    let gesture = change("b", vec![native.clone()]);
    let (_, takeover) = publication(session.gestured(vec![gesture.clone()]).await.unwrap());
    assert_eq!(takeover.selection("b").unwrap()[0].owner, "brush");
    let (_, sql) = publication(session.gestured(vec![set("n", 3)]).await.unwrap());
    assert_eq!(sql.selection("b").unwrap()[0].owner, "cutoff");
    assert_ne!(
        sql.selection("b").unwrap()[0].fingerprint(),
        next.selection("b").unwrap()[0].fingerprint()
    );
    let (_, again) = publication(session.gestured(vec![gesture]).await.unwrap());
    assert_eq!(again.selection("b").unwrap()[0].owner, "brush");
    let (_, cleared) = publication(session.gestured(vec![change("b", vec![])]).await.unwrap());
    assert!(cleared.selection("b").unwrap().is_empty());
    let (_, compatible) = publication(
        edit(&mut session, &root, path, &format!("{source}\n-- comment"))
            .await
            .pop()
            .unwrap(),
    );
    assert!(compatible.selection("b").unwrap().is_empty());
    let (_, changed) = publication(
        edit(
            &mut session,
            &root,
            path,
            &source.replace("x >= n", "x > n"),
        )
        .await
        .pop()
        .unwrap(),
    );
    assert_eq!(changed.selection("b").unwrap()[0].owner, "cutoff");
    let removed = source.replace("SET b = x >= n OPTIONS (id='cutoff');", "");
    let (_, deleted) = publication(
        edit(&mut session, &root, path, &removed)
            .await
            .pop()
            .unwrap(),
    );
    assert!(deleted.selection("b").unwrap().is_empty());
}

#[tokio::test]
async fn a_paged_output_follows_a_writer_without_a_chart() {
    let (_dir, root) = project();
    let path = root.join("charts/rows.av.sql");
    let text = "DECLARE b SELECTION;
        DECLARE n INT64 DEFAULT 0;
        DECLARE presses INT64 DEFAULT 0;
        SET n = n + 1 OPTIONS (every='frame');
        SET presses = presses + (FROM NEW_EVENTS(avenger.events) |> WHERE type = 'click' |> AGGREGATE COUNT(*));
        SET b = x <= n + presses;
        FROM UNNEST([1,2,3]) AS x |> WHERE b |> SELECT x";
    std::fs::write(&path, text).unwrap();
    let (mut session, first) = Session::open(path.to_str().unwrap()).await.unwrap();
    let (Some(first @ Outcome::Rows(_)), _) = publication(first) else {
        panic!()
    };
    assert_eq!(count(&first).await, 1);
    let tick = session.ticked(vec![], Some(Duration::ZERO)).await.unwrap();
    let (Some(next @ Outcome::Rows(_)), _) = publication(tick) else {
        panic!()
    };
    assert_eq!(count(&next).await, 2);
    assert!(session.reads_events());
    let click = avenger_chart::events::frame(&[avenger_chart::events::Event {
        ty: avenger_chart::events::types::CLICK.to_owned(),
        ..Default::default()
    }]);
    let (Some(clicked @ Outcome::Rows(_)), _) =
        publication(session.pushed(vec![click]).await.unwrap())
    else {
        panic!()
    };
    assert_eq!(count(&clicked).await, 3);
}

#[tokio::test]
async fn input_driven_initializers_survive_chart_and_project_reload() {
    let text = "CREATE TABLE steps (n INT64) AS (
        FROM avenger.previous.steps |> SELECT n
        |> UNION ALL (FROM one_row |> SELECT 1 AS n)
    );
    FROM steps |> AGGREGATE mark_symbol(x => n, y => n) AS chart";
    let (_directory, root) = project();
    let relative = "charts/held.av.sql";
    let path = root.join(relative);
    std::fs::write(&path, text).unwrap();
    let (mut session, first) = Session::open(path.to_str().unwrap()).await.unwrap();
    assert_eq!(rows(&first).await, 1);
    assert_eq!(session.next_tick(), None);
    let edited = edit(&mut session, &root, relative, &format!("{text}\n")).await;
    assert_eq!(kinds(&edited), ["ran"]);
    assert_eq!(rows(&edited[0]).await, 1);
    let reopened = session.changed(&[root.join("avenger.toml")]).await;
    assert_eq!(kinds(&reopened), ["restyled", "ran"]);
    assert_eq!(rows(&reopened[1]).await, 1);
    let changed = edit(
        &mut session,
        &root,
        relative,
        &text.replace("SELECT 1 AS n", "SELECT 2 AS n"),
    )
    .await;
    assert_eq!(rows(&changed[0]).await, 2);
    assert_eq!(session.next_tick(), None);
}
