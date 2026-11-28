//! The session of `avenger view`, without its window, on copies of avenger-sql-project's fixture
//! project: which changes of the project's files run the chart again, which restyle it, and which
//! do nothing, and the errors of a run that fails.

use std::path::{Path, PathBuf};

use avenger_chart::results::Shape;
use avenger_cli::view::{Outcome, Session};

/// A copy of the fixture project in a temporary directory, by its canonical root, with a
/// document of one labeled cell.
fn project() -> (tempfile::TempDir, PathBuf) {
    fn walk(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap() {
            let path = entry.unwrap().path();
            let target = to.join(path.file_name().unwrap());
            match path.is_dir() {
                true => walk(&path, &target),
                false => drop(std::fs::copy(&path, &target).unwrap()),
            }
        }
    }
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../avenger-sql-project/tests/projects/vega");
    let directory = tempfile::tempdir().unwrap();
    walk(&fixture, directory.path());
    let root = directory.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("reports")).unwrap();
    std::fs::write(root.join("reports/overview.qmd"), REPORT).unwrap();
    (directory, root)
}

const REPORT: &str = "# Report\n\n```{avenger-sql}\n#| label: fig-weather\nFROM wet_days |> AGGREGATE mark_bar(x => weather, y => COUNT(*)) AS chart\n```\n";

/// The kinds of `outcomes`, in order.
fn kinds(outcomes: &[Outcome]) -> Vec<&'static str> {
    (outcomes.iter())
        .map(|outcome| match outcome {
            Outcome::Ran(_) => "ran",
            Outcome::Rows(_) => "rows",
            Outcome::Failed(_) => "failed",
            Outcome::Restyled(_) => "restyled",
        })
        .collect()
}

/// Writes `text` to the file `path` of the project at `root`, and gives the session's outcomes.
async fn edit(session: &mut Session, root: &Path, path: &str, text: &str) -> Vec<Outcome> {
    std::fs::write(root.join(path), text).unwrap();
    session.changed(&[root.join(path)]).await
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
    let text = "FROM heavy_by_origin\n|> JOIN vega_datasets.regions USING (Origin)\n|> AGGREGATE mark_bar(x => region, y => cars) AS chart\n";
    let outcomes = edit(&mut session, &root, "charts/origins.av.sql", text).await;
    assert_eq!(kinds(&outcomes), ["ran"]);
    // A data script that defines a table that it reads.
    let summaries = std::fs::read_to_string(root.join("data/summaries.av.sql")).unwrap();
    let heavier = summaries.replace("Weight_in_lbs > 3000", "Weight_in_lbs > 4000");
    let outcomes = edit(&mut session, &root, "data/summaries.av.sql", &heavier).await;
    assert_eq!(kinds(&outcomes), ["ran"]);
    // A data file that a data script that it reads reads.
    let outcomes = edit(
        &mut session,
        &root,
        "data/files/regions.csv",
        "Origin,region\nUSA,Americas\n",
    )
    .await;
    assert_eq!(kinds(&outcomes), ["ran"]);
    // Without the join, the chart reads no table of that file, so its change does nothing.
    let text = "FROM heavy_by_origin\n|> AGGREGATE mark_bar(x => Origin, y => cars) AS chart\n";
    edit(&mut session, &root, "charts/origins.av.sql", text).await;
    let outcomes = edit(
        &mut session,
        &root,
        "data/files/regions.csv",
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
    let text = "FROM heavy_by_origin\n|> AGGREGATE mark_bar(x => Origin, y => nope) AS chart\n";
    let outcomes = edit(&mut session, &root, "charts/origins.av.sql", text).await;
    let [Outcome::Failed(errors)] = outcomes.as_slice() else {
        panic!("a failure: {:?}", kinds(&outcomes));
    };
    assert!(
        errors[0].ends_with("2:41: error: Unrecognized name: nope"),
        "{errors:?}"
    );
    // A data script that the chart reads, whose change breaks the chart.
    let fixed = "FROM heavy_by_origin\n|> AGGREGATE mark_bar(x => Origin, y => cars) AS chart\n";
    edit(&mut session, &root, "charts/origins.av.sql", fixed).await;
    let summaries = std::fs::read_to_string(root.join("data/summaries.av.sql")).unwrap();
    let renamed = summaries.replace("AS cars", "AS n");
    let outcomes = edit(&mut session, &root, "data/summaries.av.sql", &renamed).await;
    assert_eq!(kinds(&outcomes), ["failed"]);
}

#[tokio::test]
async fn a_cell_keeps_its_label_as_its_document_changes() {
    let (_directory, root) = project();
    let cell = format!(
        "{}#fig-weather",
        root.join("reports/overview.qmd").display()
    );
    let (mut session, first) = Session::open(&cell).await.unwrap();
    assert_eq!(kinds(&[first]), ["ran"]);
    // A cell before it moves its number, and its label still names it.
    let moved = REPORT.replace(
        "# Report\n\n",
        "# Report\n\n```{avenger-sql}\nFROM wet_days |> SELECT date\n```\n\n",
    );
    let outcomes = edit(&mut session, &root, "reports/overview.qmd", &moved).await;
    let [Outcome::Ran(result)] = outcomes.as_slice() else {
        panic!("a run: {:?}", kinds(&outcomes));
    };
    assert_eq!(result.shape(), Shape::Chart);
}

#[tokio::test]
async fn a_statement_at_a_line_runs_again_when_its_script_changes() {
    let (_directory, root) = project();
    let script = "FROM vega_datasets.cars |> LIMIT 2;\n\nFROM vega_datasets.cars |> AGGREGATE COUNT(*) AS cars\n";
    std::fs::write(root.join("charts/steps.av.sql"), script).unwrap();
    let target = format!("{}:1", root.join("charts/steps.av.sql").display());
    let (mut session, first) = Session::open(&target).await.unwrap();
    assert_eq!(count(&first).await, 2);
    let edited = script.replace("LIMIT 2", "LIMIT 3");
    let outcomes = edit(&mut session, &root, "charts/steps.av.sql", &edited).await;
    assert_eq!(ran(&outcomes).await, 3);
}

#[tokio::test]
async fn a_data_script_s_statement_shows_its_table_again_when_the_script_changes() {
    let (_directory, root) = project();
    let target = format!("{}:7", root.join("data/summaries.av.sql").display());
    let (mut session, first) = Session::open(&target).await.unwrap();
    assert_eq!(count(&first).await, 2);
    let summaries = std::fs::read_to_string(root.join("data/summaries.av.sql")).unwrap();
    let lighter = summaries.replace("Weight_in_lbs > 3000", "Weight_in_lbs > 0");
    let outcomes = edit(&mut session, &root, "data/summaries.av.sql", &lighter).await;
    assert_eq!(ran(&outcomes).await, 3);
}

/// A chart script of an earlier query, a temporary table, and its last query.
const STEPS: &str = "FROM vega_datasets.cars |> LIMIT 2;\n\nCREATE TEMP TABLE heavy AS (FROM vega_datasets.cars |> WHERE Weight_in_lbs > 4500);\n\nFROM heavy |> AGGREGATE COUNT(*) AS cars\n";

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
    let target = format!("{}:5", root.join("reports/overview.qmd").display());
    let (mut session, first) = Session::open(&target).await.unwrap();
    assert_eq!(kinds(&[first]), ["ran"]);
    assert_eq!(
        session.title(),
        "reports/overview.qmd:5 · cell fig-weather · result"
    );
    let moved = REPORT.replace(
        "# Report\n\n",
        "# Report\n\n```{avenger-sql}\nFROM wet_days |> SELECT date\n```\n\n",
    );
    let outcomes = edit(&mut session, &root, "reports/overview.qmd", &moved).await;
    let [Outcome::Ran(result)] = outcomes.as_slice() else {
        panic!("a run: {:?}", kinds(&outcomes));
    };
    assert_eq!(result.shape(), Shape::Chart);
    assert_eq!(
        session.title(),
        "reports/overview.qmd:9 · cell fig-weather · result"
    );
    // A target without a line names its file, and its cell.
    let chart = root.join("charts/origins.av.sql");
    let (plain, _) = Session::open(chart.to_str().unwrap()).await.unwrap();
    assert_eq!(plain.title(), "charts/origins.av.sql");
}

#[tokio::test]
async fn a_step_of_a_data_script_builds_its_table_again_when_the_script_changes() {
    let (_directory, root) = project();
    let target = format!("{}:2", root.join("data/summaries.av.sql").display());
    let (mut session, first) = Session::open(&target).await.unwrap();
    assert_eq!(session.title(), "data/summaries.av.sql:2 · table heavy");
    let heavy = count(&first).await;
    let summaries = std::fs::read_to_string(root.join("data/summaries.av.sql")).unwrap();
    let lighter = summaries.replace("Weight_in_lbs > 3000", "Weight_in_lbs > 0");
    let outcomes = edit(&mut session, &root, "data/summaries.av.sql", &lighter).await;
    assert!(ran(&outcomes).await > heavy);
}

/// The number of rows of `outcome`, a table without charts.
async fn rows(outcome: &Outcome) -> usize {
    let Outcome::Rows(source) = outcome else {
        panic!("a table of rows");
    };
    source.count().await.unwrap()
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
                FROM vega_datasets.cars |> WHERE brush |> SELECT Name, Origin\n";
    std::fs::write(root.join("charts/linked.av.sql"), text).unwrap();
    let usa = "FROM vega_datasets.cars |> WHERE Origin = 'USA' |> SELECT Name, Origin\n";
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
        .selected(vec![change("picks", clauses.clone())])
        .await
        .is_none());
    // A brush of `brush` runs the query with its clauses.
    let brushed = session
        .selected(vec![change("brush", clauses)])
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
        .selected(vec![change("brush", Vec::new())])
        .await
        .unwrap();
    assert_eq!(rows(&cleared).await, all);
}

#[tokio::test]
async fn a_brush_runs_the_last_query_and_an_edit_analyzes_the_chart_again() {
    use avenger_selection::{Clause, Condition};
    use std::sync::Arc;
    let (_directory, root) = project();
    let text = "DECLARE brush SELECTION;\n\
                FROM vega_datasets.cars |> WHERE brush |> SELECT Name, Origin\n";
    std::fs::write(root.join("charts/linked.av.sql"), text).unwrap();
    let chart = root.join("charts/linked.av.sql");
    let (mut session, first) = Session::open(chart.to_str().unwrap()).await.unwrap();
    let all = rows(&first).await;
    // The chart's file changes without a notice of the watcher, so the session's last query is
    // the one that runs for the brush, and it does not read the file again.
    let narrower = "DECLARE brush SELECTION;\n\
                    FROM vega_datasets.cars |> WHERE brush AND Origin = 'Japan' |> SELECT Name, Origin\n";
    std::fs::write(&chart, narrower).unwrap();
    let values = Arc::new(arrow::array::StringArray::from(vec!["USA", "Japan"]));
    let clauses = vec![Clause::new("bars").condition(Condition::values("Origin", None, values))];
    let brushed = (session.selected(vec![change("brush", clauses)]).await).unwrap();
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
    use avenger_chart_eval::{ChartEvaluator, PreparedChart, Registry, UpdateOptions, WidgetValue};
    use avenger_style::HostInputs;
    let (_directory, root) = project();
    let text = "DECLARE f SELECTION;
FROM vega_datasets.cars
|> WHERE f
|> AGGREGATE layer(
    mark_symbol(x => Horsepower, y => Miles_per_Gallon),
    range_slider(f, Horsepower, domain => [0, 250], id => 'power'),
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
    // The keys of the widgets of the chart's plot, and the number of its points.
    let widgets = |chart: &Chart| -> Vec<String> {
        let Some(Node::Plot(plot)) = &chart.root().node else {
            panic!("the root is a plot");
        };
        plot.widgets
            .iter()
            .map(|widget| widget.key.clone())
            .collect()
    };
    let points = |chart: &Chart| chart.tables()[0].num_rows();
    let first = chart_of(&first);
    assert_eq!(widgets(&first), ["power"]);
    let all = points(&first);

    // The window's evaluator draws the slider beside the plot, and a gesture writes its clause.
    let engine = avenger_sql_project::charts::label_engine();
    let cascade = avenger_style::chart_cascade("#ffffff", false, []);
    let mut evaluator =
        ChartEvaluator::new(first.clone(), cascade, engine.clone(), Registry::new()).unwrap();
    let host = HostInputs::sized(640.0, 400.0);
    let evaluated = evaluator.evaluate(&host).unwrap();
    let [slider] = &evaluated.widgets[..] else {
        panic!("one widget: {:#?}", evaluated.widgets);
    };
    let value = WidgetValue::Range([100.0, 150.0]);
    evaluator.write_widget(slider, &value);
    let clauses = evaluator.selections()["f"].clauses.clone();
    assert_eq!(clauses.len(), 1);
    assert_eq!(
        clauses[0].owner,
        avenger_chart::resolve::Identity::owner_name("power", "")
    );

    // The change of the widget runs the query again, over the rows that its clause selects.
    let ran = (session.selected(vec![change("f", clauses)]).await).unwrap();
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
    let ran = (session.selected(vec![change("f", clauses)]).await).unwrap();
    assert_eq!(points(&chart_of(&ran)), all);
}

/// A read that excludes a widget by its id skips the clause that the widget writes, wherever the
/// widget stands: alone, in a cell of a concat, or in the guide area of a plot. The owner of the
/// clause is the one that the evaluator's gesture writes, so the test holds the name that a
/// query excludes to the name that a window gives.
#[tokio::test]
async fn a_read_that_excludes_a_widget_skips_the_clause_of_its_gesture() {
    use avenger_chart::Chart;
    use avenger_chart_eval::{ChartEvaluator, Registry, WidgetValue};
    use avenger_style::HostInputs;
    let placements = [
        ("alone", "range_slider(f, Horsepower, id => 'power')"),
        (
            "concat",
            "vconcat(checkboxes(f, Origin, id => 'origins'), range_slider(f, Horsepower, id => \
             'power'))",
        ),
        (
            "layer",
            "layer(mark_symbol(x => Horsepower, y => Miles_per_Gallon), range_slider(f, \
             Horsepower, id => 'power'))",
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
                "DECLARE f SELECTION;\nFROM vega_datasets.cars\n|> WHERE {read}\n|> AGGREGATE \
                 {placement} AS chart\n"
            );
            let path = root.join(format!("charts/{name}.av.sql"));
            std::fs::write(&path, text).unwrap();
            let (mut session, first) = Session::open(path.to_str().unwrap()).await.unwrap();
            let first = chart_of(&first);
            let engine = avenger_sql_project::charts::label_engine();
            let cascade = avenger_style::chart_cascade("#ffffff", false, []);
            let mut evaluator =
                ChartEvaluator::new(first.clone(), cascade, engine, Registry::new()).unwrap();
            let evaluated = evaluator
                .evaluate(&HostInputs::sized(640.0, 400.0))
                .unwrap();
            let slider = (evaluated.widgets.iter())
                .find(|widget| widget.key == "power")
                .unwrap_or_else(|| panic!("{name}: the slider draws: {:#?}", evaluated.widgets));
            evaluator.write_widget(slider, &WidgetValue::Range([100.0, 150.0]));
            let clauses = evaluator.selections()["f"].clauses.clone();
            assert_eq!(clauses.len(), 1, "{name}: the gesture writes one clause");
            assert_eq!(clauses[0].owner, slider.owner());
            let ran = (session.selected(vec![change("f", clauses)]).await).unwrap();
            let second = chart_of(&ran);
            // The slider fits its domain to the rows of the read, so a read that follows the
            // slider's clause builds another chart, and a read that excludes it the same one.
            assert_eq!(
                first.to_bytes().unwrap() != second.to_bytes().unwrap(),
                follows,
                "{name}: `WHERE {read}` after the slider's gesture"
            );
        }
    }
}
