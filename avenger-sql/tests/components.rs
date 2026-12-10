//! Components: the checks of their definitions and their calls, and their instances, whose
//! bodies run as statements of the script above their calls and whose views take the place of
//! the calls.

mod pass;

use avenger_chart::{charts_from_arrow, Chart, Decode};
use avenger_sql::analysis::StatementPlan;
use datafusion::arrow::util::pretty::pretty_format_batches;

/// A button that counts its clicks into its target, and shows the count.
const CLICK_COUNTER: &str = "CREATE TEMP COMPONENT click_counter(
    OUT n_clicks INT64,
    color STRING DEFAULT 'steelblue' NOT AGGREGATE,
)
BEGIN
    SET n_clicks = (
        FROM avenger.events
        |> WHERE type = 'click' AND mark_id = 'button'
        |> AGGREGATE COUNT(*)
    );
    FROM one_row
    |> SELECT n_clicks AS n, color
    |> AGGREGATE layer(
        mark_rect(x => value(0), x2 => value(1), y => value(0), y2 => value(1), fill => value(color), id => 'button'),
        mark_text(x => value(0.5), y => value(0.5), text => CAST(n AS STRING), fill => 'white'),
        width => 120,
        height => 60,
    ) AS chart;
END;";

/// The charts of the column `chart` of `batches`.
fn charts_of(batches: &[datafusion::arrow::record_batch::RecordBatch]) -> Vec<Chart> {
    (batches.iter())
        .flat_map(|batch| {
            let column = batch.column_by_name("chart").expect("a chart column");
            charts_from_arrow(column, Decode::Auto).unwrap()
        })
        .map(Option::unwrap)
        .collect()
}

/// The chart of the script `text`, which gives one.
async fn chart(text: &str) -> Chart {
    let batches = pass::run(text)
        .await
        .unwrap_or_else(|errors| panic!("{text}: {errors:?}"));
    let mut charts = charts_of(&batches);
    assert_eq!(charts.len(), 1, "{text}");
    charts.remove(0)
}

/// The rows of each table of `chart`, as text, sorted.
fn tables(chart: &Chart) -> Vec<String> {
    let mut tables: Vec<String> = (chart.tables().iter())
        .map(|table| {
            pretty_format_batches(std::slice::from_ref(table))
                .unwrap()
                .to_string()
        })
        .collect();
    tables.sort();
    tables
}

#[tokio::test]
async fn an_instance_runs_its_body_above_its_call_and_its_view_takes_the_place_of_the_call() {
    let text = format!(
        "DECLARE clicks INT64;\n{CLICK_COUNTER}\n\
         FROM UNNEST([1.0, 2.0, 3.0]) AS v\n\
         |> AGGREGATE vconcat(click_counter(&clicks, id => 'counter'), mark_bar(x => v, y => v)) AS chart"
    );
    let analysis = pass::analysis(&text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    // The body's SET writes the caller's variable, between its DECLARE and the query.
    let plans: Vec<String> = (analysis.statements.iter())
        .map(|statement| match &statement.plan {
            StatementPlan::Variable { name, default, .. } => format!("{name} {default}"),
            StatementPlan::Query(_) => "query".to_string(),
            _ => "other".to_string(),
        })
        .collect();
    assert_eq!(plans, ["clicks true", "clicks false", "query"]);
    // No event has come, so the count is 0, which the view's text shows.
    let chart = chart(&text).await;
    let tables = tables(&chart);
    assert_eq!(tables.len(), 3, "{tables:#?}");
    assert!(
        tables.iter().any(|table| table.contains("| 0 ")),
        "{tables:#?}"
    );
    // The chart composes the view and the bars as a chart without the component.
    let plain = chart_without_component().await;
    assert_eq!(chart.tables().len(), plain.tables().len());
}

/// The chart of the script of the test above, with the view written in the place of the call.
async fn chart_without_component() -> Chart {
    chart(
        "FROM UNNEST([1.0, 2.0, 3.0]) AS v
|> AGGREGATE vconcat((
    FROM one_row
    |> SELECT 0 AS n, 'steelblue' AS color
    |> AGGREGATE layer(
        mark_rect(x => value(0), x2 => value(1), y => value(0), y2 => value(1), fill => value(color), id => 'button'),
        mark_text(x => value(0.5), y => value(0.5), text => CAST(n AS STRING), fill => 'white'),
        width => 120,
        height => 60,
    ) AS chart
), mark_bar(x => v, y => v)) AS chart",
    )
    .await
}

#[tokio::test]
async fn a_call_that_leaves_out_an_out_target_gives_the_instance_a_variable_of_its_own() {
    let text =
        format!("{CLICK_COUNTER}\nFROM one_row |> SELECT click_counter(color => 'red') AS chart");
    let analysis = pass::analysis(&text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let names: Vec<&str> = (analysis.statements.iter())
        .filter_map(|statement| match &statement.plan {
            StatementPlan::Variable { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        names,
        ["click_counter_1.n_clicks", "click_counter_1.n_clicks"]
    );
    let chart = chart(&text).await;
    assert!(
        tables(&chart).iter().any(|table| table.contains("| 0 ")),
        "{:#?}",
        tables(&chart)
    );
}

#[test]
fn the_errors_of_the_definitions_and_the_calls_of_components() {
    let counter = |call: &str| {
        format!("DECLARE clicks INT64;\nDECLARE label STRING;\n{CLICK_COUNTER}\nFROM one_row |> SELECT {call} AS chart")
    };
    let cases: Vec<(String, &str, &str)> = vec![
        (
            counter("click_counter(clicks)"),
            "`clicks` is the target that component click_counter writes, and a call marks what it writes with `&`",
            "clicks",
        ),
        (
            counter("click_counter(&label)"),
            "The target `n_clicks` of component click_counter is INT64, and `label` is STRING",
            "label",
        ),
        (
            counter("click_counter(&nope)"),
            "Unrecognized name: nope",
            "nope",
        ),
        (
            counter("click_counter(&clicks, size => 2)"),
            "Component click_counter has no parameter `size`",
            "size => 2",
        ),
        (
            counter("click_counter(&clicks, color => upper('red'))"),
            "`color` of component click_counter is NOT AGGREGATE, so the call gives it a literal, an array of literals, a variable, or a query parameter",
            "upper('red')",
        ),
        (
            format!("DECLARE clicks INT64 DEFAULT 0;\n{CLICK_COUNTER}\nFROM one_row |> SELECT click_counter(&clicks) AS chart"),
            "`clicks` is the OUT target `n_clicks` of the component `click_counter_1`, which writes its value, so its DECLARE takes no DEFAULT",
            "0",
        ),
        (
            "DECLARE shown BOOL;\nCREATE TEMP COMPONENT toggle(INOUT state BOOL) BEGIN FROM one_row |> AGGREGATE mark_text(text => CAST(state AS STRING)) AS chart; END;\nFROM one_row |> SELECT toggle() AS chart".to_string(),
            "Component toggle reads and writes its target `state`, so the call gives a variable of it, as `&state`",
            "toggle()",
        ),
        (
            "DECLARE shown INT64 DEFAULT 1;\nCREATE TEMP COMPONENT peek() BEGIN FROM one_row |> AGGREGATE mark_text(text => CAST(shown AS STRING)) AS chart; END;\nFROM one_row |> SELECT peek() AS chart".to_string(),
            "In peek: Unrecognized name: shown",
            "peek()",
        ),
        (
            "FROM one_row |> SELECT later() AS chart;\nCREATE TEMP COMPONENT later() BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END".to_string(),
            "Component later is created below this call, or its definition has an error: a call follows the CREATE TEMP COMPONENT of its component",
            "later()",
        ),
        (
            "CREATE TEMP COMPONENT picked(brush SELECTION) BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END".to_string(),
            "a selection target is INOUT, since the caller's selection holds its clauses",
            "brush SELECTION",
        ),
        (
            "DECLARE n INT64;\nCREATE TEMP COMPONENT picked(INOUT brush SELECTION) BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;\nFROM one_row |> SELECT picked(&n) AS chart".to_string(),
            "the target `brush` of component picked is a selection, as `&name` after `DECLARE name SELECTION`",
            "n",
        ),
        (
            "CREATE TEMP COMPONENT picked() BEGIN DECLARE own SELECTION; FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;\nFROM one_row |> SELECT picked() AS chart".to_string(),
            "In picked: a component's body declares no SELECTION: its tools and widgets write a selection of the caller, through a target",
            "picked()",
        ),
        (
            "CREATE TEMP FUNCTION f(brush SELECTION) AS (1)".to_string(),
            "`SELECTION` is not a type of avenger-sql",
            "SELECTION",
        ),
        (
            "CREATE TEMP COMPONENT words() BEGIN FROM one_row |> SELECT 'x' AS label; END;\nFROM one_row |> SELECT words() AS chart".to_string(),
            "The view of component words gives one column of a chart, its last query's",
            "words()",
        ),
        (
            counter("click_counter(&clicks, id => 'a.b')"),
            "the `id` of a component's call has no dot, because the ids of its instance's marks and widgets are qualified by the `id` and a dot",
            "'a.b'",
        ),
        (
            counter("click_counter(&clicks, id => '')"),
            "the `id` of a component's call is not empty",
            "''",
        ),
        (
            counter("vconcat(click_counter(&clicks, id => 'one'), click_counter(&clicks, id => 'one'))"),
            "the calls of the id `one` show one instance, which draws in one place of its chart, and this chart calls it twice: give this call an `id` of its own",
            "click_counter(&clicks, id => 'one')",
        ),
        (
            counter("vconcat(click_counter(&clicks, id => 'one'), click_counter(&clicks, id => 'two'))"),
            "the instances `one` and `two` write `clicks`, and one writer sets a variable: give this call a variable of its own, or the `id` of the other call, as `id => 'one'`, so the two calls show one instance",
            "click_counter(&clicks, id => 'two')",
        ),
        (
            format!("DECLARE clicks INT64;\n{CLICK_COUNTER}\nSET clicks = 3;\nFROM one_row |> SELECT click_counter(&clicks) AS chart"),
            "the instance `click_counter_1` writes `clicks`, so SET can't assign it: SET another variable to a value that reads `clicks`",
            "clicks",
        ),
        (
            format!("DECLARE clicks INT64;\n{CLICK_COUNTER}\nFROM one_row |> SELECT click_counter(&clicks, id => 'one') AS chart;\nFROM one_row |> SELECT click_counter(id => 'one') AS chart"),
            "the calls of the id `one` show one instance, and its first call gives `&clicks` at the target `n_clicks`: give this call the target of the first, or an `id` of its own",
            "click_counter(id => 'one')",
        ),
        (
            format!("DECLARE p STRING;\nDECLARE q STRING;\n{PICKER}\nSET q = (FROM avenger.events |> SELECT keys.dots.k |> LIMIT 1);\nFROM one_row |> SELECT picker(&p, id => 'one') AS chart"),
            "The mark `dots` is of the view of the instance `one` of the component picker, and the script reads no field of a mark of an instance: read it in the body of picker, and give the script what it needs through a target",
            "dots",
        ),
        (
            "CREATE TEMP COMPONENT tabled() BEGIN CREATE TEMP TABLE t OPTIONS (every = INTERVAL 1 SECOND) AS (FROM UNNEST([1]) AS x); FROM t |> AGGREGATE mark_bar(x => x, y => x) AS chart; END".to_string(),
            "avenger-sql takes no temporary table with a schedule in the body of a component yet",
            "CREATE TEMP TABLE t OPTIONS (every = INTERVAL 1 SECOND) AS (FROM UNNEST([1]) AS x)",
        ),
        (
            "CREATE TEMP TOOL c() OPTIONS (orient = 'top') BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END".to_string(),
            "a tool draws over the plot, so it takes no `orient`",
            "orient = 'top'",
        ),
        (
            "CREATE TEMP COMPONENT c() OPTIONS (orient = 'middle') BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END".to_string(),
            "the `orient` of a component is 'bottom', 'top', 'left', or 'right'",
            "orient = 'middle'",
        ),
        (
            "CREATE TEMP COMPONENT c(orient STRING NOT AGGREGATE) BEGIN FROM one_row |> AGGREGATE mark_text(text => orient) AS chart; END".to_string(),
            "`orient` names an option of a component's call, so a parameter takes another name",
            "orient STRING NOT AGGREGATE",
        ),
        (
            "CREATE TEMP COMPONENT c() OPTIONS (placement = 'plot') BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END".to_string(),
            "a component takes no `placement` option",
            "placement = 'plot'",
        ),
        (
            "CREATE TEMP TOOL c() BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;\nFROM one_row |> SELECT c() AS chart".to_string(),
            "Tool c draws over a plot, so a call goes in `tools => [...]` of a mark or a `layer`",
            "c()",
        ),
        (
            format!("DECLARE clicks INT64;\n{CLICK_COUNTER}\nFROM one_row |> AGGREGATE mark_text(text => 'x', controls => [click_counter(&clicks, orient => 'middle')]) AS chart"),
            "the `orient` of a component is 'bottom', 'top', 'left', or 'right'",
            "'middle'",
        ),
        (
            format!("{THUMB}\nFROM penguins |> AGGREGATE layer(controls => [thumb(1, id => 'a'), thumb(2, id => 'b')]) AS chart"),
            "a `layer` with only `tools` or `controls` has no plot that holds them",
            "layer(controls => [thumb(1, id => 'a'), thumb(2, id => 'b')])",
        ),
        (
            format!("{THUMB}\nFROM penguins |> AGGREGATE layer(mark_symbol(x => body_mass_g, y => flipper_length_mm), thumb(1, id => 'a')) AS chart"),
            "Component thumb draws in a cell of its own or in `controls => [...]` of a mark or a `layer`, not as a positional argument of `layer`",
            "thumb(1, id => 'a')",
        ),
        (
            format!("{THUMB}\nFROM penguins |> AGGREGATE mark_symbol(x => body_mass_g, y => flipper_length_mm, tools => [thumb(1, id => 'a')]) AS chart"),
            "Component thumb is a component, not a tool, so it does not go in `tools => [...]`",
            "thumb(1, id => 'a')",
        ),
        (
            format!("DECLARE n INT64;\n{MARKER}\nFROM penguins |> AGGREGATE mark_symbol(x => body_mass_g, y => flipper_length_mm, controls => [marker(&n, 1, id => 'm')]) AS chart"),
            "Tool marker draws over a plot, so a call goes in `tools => [...]` of a mark or a `layer`",
            "marker(&n, 1, id => 'm')",
        ),
        (
            format!("DECLARE n INT64;\n{MARKER}\nFROM penguins |> AGGREGATE mark_symbol(x => body_mass_g, y => flipper_length_mm, tools => marker(&n, 1, id => 'm')) AS chart"),
            "`tools` takes an array of its elements, as `tools => [marker(...)]`",
            "marker(&n, 1, id => 'm')",
        ),
        (
            "FROM penguins |> AGGREGATE mark_symbol(x => body_mass_g, y => flipper_length_mm, controls => [navigate()]) AS chart".to_string(),
            "`navigate(...)` is a tool, not a control, so it does not go in `controls => [...]`",
            "navigate()",
        ),
        (
            "DECLARE v FLOAT64;\nFROM penguins |> AGGREGATE mark_symbol(x => body_mass_g, y => flipper_length_mm, tools => [slider(&v, body_mass_g)]) AS chart".to_string(),
            "`slider(...)` is a control, not a tool, so it does not go in `tools => [...]`",
            "slider(&v, body_mass_g)",
        ),
        (
            "CREATE TEMP COMPONENT ruler(spot FLOAT64 NOT AGGREGATE) BEGIN FROM one_row |> AGGREGATE mark_symbol(x => x(spot, axis => TRUE), y => 0) AS chart; END;\nFROM penguins |> AGGREGATE mark_symbol(x => body_mass_g, y => flipper_length_mm, controls => [ruler(1)]) AS chart".to_string(),
            "In ruler: a control in `controls => [...]` draws in the guide area of its plot without axes, so the position `x` of its view takes no `axis`",
            "axis => TRUE",
        ),
        (
            format!("DECLARE n INT64;\n{MARKER}\nFROM one_row |> AGGREGATE mark_text(text => 'x', tools => [marker(&n, 1, orient => 'top')]) AS chart"),
            "Tool marker draws over the plot, so its call takes no `orient`",
            "orient => 'top'",
        ),
        (
            "CREATE TEMP COMPONENT doubled() BEGIN CREATE TEMP FUNCTION twice(v INT64) AS (v * 2); FROM one_row |> AGGREGATE mark_text(text => CAST(twice(2) AS STRING)) AS chart; END".to_string(),
            "avenger-sql takes no temporary function in the body of a component yet",
            "CREATE TEMP FUNCTION twice(v INT64) AS (v * 2)",
        ),
        (
            format!("DECLARE clicks INT64;\n{CLICK_COUNTER}\nFROM one_row |> SELECT click_counter(&clicks, color => 'red', id => 'one') AS chart;\nFROM one_row |> SELECT click_counter(&clicks, color => 'blue', id => 'one') AS chart"),
            "the calls of the id `one` show one instance, and its first call gives `color` another value: give this call the value of the first, or an `id` of its own",
            "click_counter(&clicks, color => 'blue', id => 'one')",
        ),
    ];
    for (text, message, at) in cases {
        let errors = pass::errors(&text);
        let errors: Vec<(&str, &str)> = (errors.iter())
            .map(|(m, a)| (m.as_str(), a.as_str()))
            .collect();
        assert_eq!(errors, [(message, at)], "{text}");
    }
}

#[test]
fn two_instances_with_variables_of_their_own_run_their_bodies_one_after_the_other() {
    let text = format!(
        "DECLARE a INT64;\nDECLARE b INT64;\n{CLICK_COUNTER}\n\
         FROM one_row\n\
         |> SELECT vconcat(click_counter(&a, id => 'first'), click_counter(&b, id => 'second')) AS chart"
    );
    let analysis = pass::analysis(&text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    // The SETs of the two bodies stand at one call's range, and are statements of their own.
    let plans: Vec<String> = (analysis.statements.iter())
        .map(|statement| match &statement.plan {
            StatementPlan::Variable { name, default, .. } => format!("{name} {default}"),
            StatementPlan::Query(_) => "query".to_string(),
            _ => "other".to_string(),
        })
        .collect();
    assert_eq!(plans, ["a true", "b true", "a false", "b false", "query"]);
    let indexes: Vec<usize> = (analysis.statements.iter())
        .map(|statement| statement.index)
        .collect();
    let mut distinct = indexes.clone();
    distinct.dedup();
    assert_eq!(indexes, distinct, "{indexes:?}");
}

#[tokio::test]
async fn the_marks_of_two_instances_have_identities_of_their_own() {
    let text = format!(
        "DECLARE a INT64;\nDECLARE b INT64;\n{CLICK_COUNTER}\n\
         FROM one_row\n\
         |> SELECT vconcat(click_counter(&a, id => 'first'), click_counter(&b, id => 'second')) AS chart"
    );
    let chart = chart(&text).await;
    let resolved = chart.resolve();
    let ids: Vec<String> = (resolved.tree.layers.iter())
        .map(|layer| layer.identity.name())
        .filter(|name| !name.starts_with("root"))
        .collect();
    assert_eq!(ids, ["first.button", "second.button"]);
    // The two counts are equal, so the chart holds one table of them.
    assert!(
        tables(&chart).iter().any(|table| table.contains("| 0 ")),
        "{:#?}",
        tables(&chart)
    );
}

#[tokio::test]
async fn calls_of_one_id_show_one_instance() {
    let text = format!(
        "DECLARE a INT64;\n{CLICK_COUNTER}\n\
         FROM one_row |> SELECT click_counter(&a, id => 'counter') AS chart;\n\
         FROM one_row |> SELECT click_counter(&a, id => 'counter') AS chart"
    );
    let analysis = pass::analysis(&text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let names: Vec<&str> = (analysis.statements.iter())
        .filter_map(|statement| match &statement.plan {
            StatementPlan::Variable { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(names, ["a", "a"]);
}

#[test]
fn a_widget_of_a_view_writes_the_target_of_its_instance() {
    let text = "DECLARE bins INT64 DEFAULT 20;
CREATE TEMP COMPONENT bins_slider(INOUT n INT64) BEGIN
    FROM one_row |> AGGREGATE slider(&n, domain => [5, 50], step => 5) AS chart;
END;
FROM one_row |> SELECT bins_slider(&bins) AS chart";
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let names: Vec<&str> = (analysis.widget_variables.iter())
        .map(|variable| variable.name.as_str())
        .collect();
    assert_eq!(names, ["bins"]);
    // A widget of the view of a part of an instance writes the target of the instance.
    let text = "DECLARE bins INT64 DEFAULT 20;
CREATE TEMP COMPONENT bins_slider(INOUT n INT64) BEGIN
    FROM one_row |> AGGREGATE slider(&n, domain => [5, 50], step => 5) AS chart;
END;
CREATE TEMP COMPONENT panel(INOUT n INT64) BEGIN
    FROM one_row |> SELECT bins_slider(&n, id => 'a') AS chart;
END;
FROM one_row |> SELECT panel(&bins) AS chart";
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
}

/// A component whose body reads the key of the latest click on the marks of its view.
const PICKER: &str = "CREATE TEMP COMPONENT picker(OUT picked STRING) BEGIN
    SET picked = (
        FROM avenger.events
        |> WHERE type = 'click' AND mark_id = 'dots'
        |> ORDER BY seq DESC
        |> LIMIT 1
        |> SELECT keys.dots.k
    );
    FROM UNNEST(['x', 'y']) AS k
    |> AGGREGATE mark_symbol(x => k, y => k, id => 'dots', keys => ['k']) AS chart;
END;";

#[tokio::test]
async fn a_body_reads_the_fields_of_the_marks_of_its_view_by_their_own_ids() {
    let text = format!(
        "DECLARE a STRING;\nDECLARE b STRING;\n{PICKER}\n\
         FROM one_row |> SELECT vconcat(picker(&a, id => 'one'), picker(&b, id => 'two')) AS chart"
    );
    let analysis = pass::analysis(&text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    // The plans of the bodies, with the reads of the fields beside the instance's `mark_id`, run.
    let chart = chart(&text).await;
    assert_eq!(chart.resolve().tree.layers.len(), 2);
}

#[tokio::test]
async fn a_body_reads_the_values_of_the_rows_of_its_variables_by_their_own_names() {
    let text = "DECLARE a INT64;
DECLARE b INT64;
CREATE TEMP COMPONENT timer(OUT last INT64) BEGIN
    DECLARE t INT64 DEFAULT 0;
    SET t = t + 1 OPTIONS (every = 1000, events = TRUE);
    SET last = (
        FROM avenger.events
        |> WHERE type = 'set' AND variable = 't'
        |> ORDER BY seq DESC
        |> LIMIT 1
        |> SELECT value.t
    );
    FROM one_row
    |> AGGREGATE mark_text(x => value(0.5), y => value(0.5), text => CAST(t AS STRING)) AS chart;
END;
FROM one_row |> SELECT vconcat(timer(&a, id => 'one'), timer(&b, id => 'two')) AS chart";
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let rows: Vec<String> = (analysis.event_variables.into_iter())
        .map(|(name, _)| name)
        .collect();
    assert_eq!(rows, ["one.t", "two.t"]);
    chart(text).await;
}

#[tokio::test]
async fn the_widgets_of_two_instances_have_ids_of_their_own() {
    let text = "DECLARE x INT64 DEFAULT 20;
DECLARE y INT64 DEFAULT 20;
CREATE TEMP COMPONENT bins_slider(INOUT n INT64) BEGIN
    FROM one_row |> AGGREGATE slider(&n, domain => [5, 50], step => 5, id => 'knob') AS chart;
END;
FROM one_row |> SELECT vconcat(bins_slider(&x, id => 'one'), bins_slider(&y, id => 'two')) AS chart";
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let names: Vec<&str> = (analysis.widget_variables.iter())
        .map(|variable| variable.name.as_str())
        .collect();
    assert_eq!(names, ["x", "y"]);
    let chart = chart(text).await;
    let ids: Vec<String> = (chart.resolve().widgets.iter())
        .map(|widget| widget.id.clone())
        .collect();
    assert_eq!(ids, ["one.knob", "two.knob"]);
}

/// A strip of the values of a column of the rows of the call, whose clicks count into its
/// target, and which shows the count.
const STRIP: &str = "CREATE TEMP COMPONENT strip(
    OUT n_clicks INT64,
    v FLOAT64,
    color STRING DEFAULT 'steelblue' NOT AGGREGATE,
)
BEGIN
    SET n_clicks = (
        FROM avenger.events
        |> WHERE type = 'click' AND mark_id = 'dots'
        |> AGGREGATE COUNT(*)
    );
    FROM GROUP ROWS
    |> AGGREGATE layer(
        mark_symbol(x => v, y => value(0.5), fill => value(color), id => 'dots'),
        mark_text(x => value(0.5), y => value(0.9), text => CAST(n_clicks AS STRING), id => 'count'),
    ) AS chart;
END;";

#[tokio::test]
async fn the_view_of_a_component_reads_the_rows_of_its_call() {
    let bare = format!(
        "DECLARE a INT64;\n{STRIP}\nFROM penguins |> AGGREGATE strip(&a, body_mass_g, id => 'mass') AS chart"
    );
    let one = chart(&bare).await;
    let resolved = one.resolve();
    let ids: Vec<String> = (resolved.tree.layers.iter())
        .map(|layer| layer.identity.name())
        .filter(|name| !name.starts_with("root"))
        .collect();
    assert_eq!(ids, ["mass.dots", "mass.count"]);
    assert!(
        tables(&one).iter().any(|table| table.contains("4200")),
        "{:#?}",
        tables(&one)
    );
    let two = format!(
        "DECLARE a INT64;\nDECLARE b INT64;\n{STRIP}\n\
         FROM penguins\n\
         |> AGGREGATE vconcat(strip(&a, body_mass_g, id => 'mass'), strip(&b, flipper_length_mm, color => 'red', id => 'flipper')) AS chart"
    );
    let both = chart(&two).await;
    let resolved = both.resolve();
    let ids: Vec<String> = (resolved.tree.layers.iter())
        .map(|layer| layer.identity.name())
        .filter(|name| !name.starts_with("root"))
        .collect();
    assert_eq!(
        ids,
        ["mass.dots", "mass.count", "flipper.dots", "flipper.count"]
    );
}

#[test]
fn the_errors_of_the_row_parameters_of_components() {
    let strip = |call: &str| format!("DECLARE a INT64;\n{STRIP}\n{call}");
    let cases: Vec<(String, &str, &str)> = vec![
        (
            strip("FROM penguins |> SELECT strip(&a, body_mass_g) AS chart"),
            "Component strip reads the rows of its call, so a call goes in the items of a pipe AGGREGATE, not in pipe SELECT",
            "strip(&a, body_mass_g)",
        ),
        (
            strip("FROM penguins |> AGGREGATE strip(&a, species) AS chart"),
            "The row parameter `v` of component strip is FLOAT64, and the call gives STRING",
            "species",
        ),
        (
            "CREATE TEMP COMPONENT c(v FLOAT64) BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END".to_string(),
            "Component c takes the row parameter `v`, so its view reads the rows of the call, as `FROM GROUP ROWS`",
            "FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart",
        ),
        (
            "CREATE TEMP COMPONENT c() BEGIN FROM GROUP ROWS |> AGGREGATE mark_text(text => 'x') AS chart; END".to_string(),
            "Component c takes no row parameter, so its view has no rows of the call to read",
            "GROUP ROWS",
        ),
        (
            "CREATE TEMP COMPONENT c(v FLOAT64 DEFAULT 1) BEGIN FROM GROUP ROWS |> AGGREGATE mark_symbol(x => v) AS chart; END".to_string(),
            "`v` is a row parameter of the component, a column of the rows of the call, so it takes no DEFAULT",
            "1",
        ),
        (
            "DECLARE a FLOAT64;\nCREATE TEMP COMPONENT c(OUT m FLOAT64, v FLOAT64) BEGIN SET m = (FROM one_row |> SELECT v); FROM GROUP ROWS |> AGGREGATE mark_symbol(x => v) AS chart; END;\nFROM penguins |> AGGREGATE c(&a, body_mass_g) AS chart".to_string(),
            "In c: `v` is a row parameter of component c, a column of the rows of the call, which only the view reads, through GROUP ROWS",
            "c(&a, body_mass_g)",
        ),
        (
            "CREATE TEMP COMPONENT c(v FLOAT64) BEGIN DECLARE x INT64 DEFAULT (FROM GROUP ROWS |> AGGREGATE COUNT(*)); FROM GROUP ROWS |> AGGREGATE mark_symbol(x => v) AS chart; END".to_string(),
            "only the view of component c, the last query of its body, reads GROUP ROWS",
            "GROUP ROWS",
        ),
    ];
    for (text, message, at) in cases {
        let errors = pass::errors(&text);
        let errors: Vec<(&str, &str)> = (errors.iter())
            .map(|(m, a)| (m.as_str(), a.as_str()))
            .collect();
        assert_eq!(errors, [(message, at)], "{text}");
    }
}

#[tokio::test]
async fn a_body_reads_the_keys_of_a_mark_of_a_view_over_the_rows_of_its_call() {
    let text = "DECLARE a STRING;
CREATE TEMP COMPONENT picker(OUT picked STRING, k STRING) BEGIN
    SET picked = (
        FROM avenger.events
        |> WHERE type = 'click' AND mark_id = 'dots'
        |> ORDER BY seq DESC
        |> LIMIT 1
        |> SELECT keys.dots.k
    );
    FROM GROUP ROWS
    |> AGGREGATE mark_symbol(x => k, y => k, id => 'dots', keys => ['k']) AS chart;
END;
FROM penguins |> AGGREGATE picker(&a, species, id => 'one') AS chart";
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let chart = chart(text).await;
    let resolved = chart.resolve();
    let ids: Vec<String> = (resolved.tree.layers.iter())
        .map(|layer| layer.identity.name())
        .collect();
    assert_eq!(ids, ["one.dots"]);
}

#[test]
fn a_call_of_a_component_in_an_aggregate_with_group_by_is_an_error() {
    let message = |name: &str| {
        format!(
            "Component {name} has one instance with one state, so a call in an `AGGREGATE` with \
             `GROUP BY` would show that one instance in the chart of each group"
        )
    };
    let strip = format!(
        "DECLARE a INT64;\n{STRIP}\n\
         FROM penguins\n\
         |> AGGREGATE strip(&a, body_mass_g, id => 'mass') AS chart GROUP BY species\n\
         |> AGGREGATE facet_wrap(chart, species) AS chart"
    );
    let guide = format!(
        "{HISTOGRAM}\n\
         FROM penguins\n\
         |> AGGREGATE layer(\n\
              mark_symbol(x => bill_length_mm, y => bill_depth_mm),\n\
              histogram(body_mass_g, id => 'mass')\n\
            ) AS chart GROUP BY island"
    );
    // A part in a grouped view of its parent.
    let part = format!(
        "{HISTOGRAM}\n\
         CREATE TEMP COMPONENT islands(v FLOAT64, island STRING)\n\
         BEGIN\n\
             FROM GROUP ROWS |> AGGREGATE histogram(v, id => 'h') AS chart GROUP BY island;\n\
         END;\n\
         FROM penguins |> AGGREGATE islands(body_mass_g, island) AS chart"
    );
    let cases = [
        (
            part,
            format!("In islands: {}", message("histogram")),
            "islands(body_mass_g, island)",
        ),
        (
            strip,
            message("strip"),
            "strip(&a, body_mass_g, id => 'mass')",
        ),
        (
            guide,
            message("histogram"),
            "histogram(body_mass_g, id => 'mass')",
        ),
    ];
    for (text, message, at) in cases {
        let errors = pass::errors(&text);
        let errors: Vec<(&str, &str)> = (errors.iter())
            .map(|(m, a)| (m.as_str(), a.as_str()))
            .collect();
        assert_eq!(errors, [(message.as_str(), at)], "{text}");
    }
}

#[tokio::test]
async fn the_tables_of_a_body_belong_to_its_instance() {
    let tagged = "CREATE TEMP COMPONENT tagged(tag STRING NOT AGGREGATE) BEGIN
    CREATE TEMP TABLE words AS (FROM UNNEST([tag, CONCAT(tag, '!')]) AS word);
    FROM words |> AGGREGATE mark_text(x => word, text => word, id => 'words') AS chart;
END;";
    let text = format!(
        "{tagged}\nFROM one_row |> SELECT vconcat(tagged('a', id => 'one'), tagged('b', id => 'two')) AS chart"
    );
    let chart = chart(&text).await;
    let words: Vec<String> = tables(&chart);
    assert!(
        words.iter().any(|table| table.contains("a!"))
            && words.iter().any(|table| table.contains("b!")),
        "{words:#?}"
    );
    // The script reads no table of a body, by its own name or by the instance's.
    for read in ["words", "`one.words`"] {
        let text = format!(
            "{tagged}\nFROM one_row |> SELECT tagged('a', id => 'one') AS chart;\nFROM {read} |> SELECT word"
        );
        let errors = pass::errors(&text);
        assert!(
            errors
                .iter()
                .any(|(message, _)| message.contains("not found")),
            "{read}: {errors:?}"
        );
    }
}

/// A rule at a value of the call, over the plot of its host, whose clicks count into its target.
const MARKER: &str = "CREATE TEMP TOOL marker(OUT n_clicks INT64, spot FLOAT64 NOT AGGREGATE)
BEGIN
    SET n_clicks = (
        FROM avenger.events
        |> WHERE type = 'click' AND mark_id = 'rule'
        |> AGGREGATE COUNT(*)
    );
    FROM one_row
    |> AGGREGATE layer(
        mark_rule(x => spot, id => 'rule'),
        mark_text(x => spot, y => -1000, text => 'far', id => 'label'),
    ) AS chart;
END;";

/// The domains of the scales of `chart`, evaluated at 400 by 300, sorted.
fn domains(chart: &Chart) -> Vec<String> {
    let mut evaluator = evaluator(chart);
    evaluator
        .evaluate(&avenger_style::HostInputs::sized(400.0, 300.0))
        .unwrap();
    let mut domains: Vec<String> = (evaluator.scales().iter())
        .map(|scale| format!("{:?}", scale.scale.domain()))
        .collect();
    domains.sort();
    domains
}

/// An evaluator of `chart` with the base stylesheet.
fn evaluator(chart: &Chart) -> avenger_chart_eval::ChartEvaluator {
    styled_evaluator(chart, "")
}

/// The evaluator of `chart` with the base stylesheet and the rules `css` after it.
fn styled_evaluator(chart: &Chart, css: &str) -> avenger_chart_eval::ChartEvaluator {
    use avenger_chart_eval::{ChartEvaluator, Registry};
    use avenger_style::{Cascade, Env, ParseOptions, Sheet, SourceId, StyleTable};
    let mut no_files = |url: &str, _: Option<&str>| Err(format!("no file `{url}`"));
    let options = ParseOptions {
        allow_import: true,
        ..Default::default()
    };
    let (sheet, _) = Sheet::load(
        &format!("@import 'std:base.css';\n{css}"),
        None,
        SourceId(1),
        options,
        &mut no_files,
    );
    let cascade = std::sync::Arc::new(Cascade::new(
        &StyleTable::new().with_author(sheet, Env::new()),
    ));
    let engine = avenger_typst_label::LabelEngine::new(avenger_typst_label::EngineOptions {
        fonts: avenger_render_fixtures::scene::fonts(),
    })
    .with_number_formatting(std::sync::Arc::new(
        avenger_format_number_googlesql::GoogleSqlNumberFormatProvider::new(),
    ))
    .with_datetime_formatting(std::sync::Arc::new(
        avenger_format_datetime_googlesql::GoogleSqlDateTimeFormatProvider::new(),
    ));
    ChartEvaluator::new(chart.clone(), cascade, engine, Registry::new()).unwrap()
}

#[tokio::test]
async fn a_plot_component_draws_on_the_scales_of_its_host_and_fits_none_of_them() {
    let host = "mark_symbol(x => body_mass_g, y => flipper_length_mm, id => 'dots')";
    let alone = chart(&format!("FROM penguins |> AGGREGATE {host} AS chart")).await;
    // Works both directly on a mark (mixed with built-in tools) and on `layer`.
    for query in [
        format!(
            "DECLARE n INT64;\n{MARKER}\n\
             FROM penguins |> AGGREGATE mark_symbol(x => body_mass_g, y => flipper_length_mm, id => 'dots', tools => [navigate(), marker(&n, 100000, id => 'far')]) AS chart"
        ),
        format!(
            "DECLARE n INT64;\n{MARKER}\n\
             FROM penguins |> AGGREGATE layer({host}, tools => [marker(&n, 100000, id => 'far')]) AS chart"
        ),
    ] {
        let joined = chart(&query).await;
        // The marks of the instance join the plot of the host, with identities of their own, and
        // fit no scale.
        let resolved = joined.resolve();
        let layers: Vec<(String, usize, bool)> = (resolved.tree.layers.iter())
            .map(|layer| {
                (
                    layer.identity.name(),
                    layer.plot,
                    layer.layer.fits_no_scale(),
                )
            })
            .collect();
        assert_eq!(
            layers,
            [
                ("dots".to_string(), 0, false),
                ("far.rule".to_string(), 0, true),
                ("far.label".to_string(), 0, true),
            ],
            "{query}"
        );
        assert_eq!(domains(&joined), domains(&alone), "{query}");
    }
    // A host whose scale has an explicit domain takes the tool, whose scale has none.
    let explicit = "mark_rect(x => x(0, scale => scale(domain => [0, 800])), x2 => 800, y => y(0, scale => scale(domain => [0, 600])), y2 => 600, id => 'frame')";
    let alone = chart(&format!(
        "FROM one_row |> AGGREGATE layer({explicit}) AS chart"
    ))
    .await;
    let text = format!(
        "DECLARE n INT64;\n{MARKER}\n\
         FROM one_row |> AGGREGATE layer({explicit}, tools => [marker(&n, 5000, id => 'far')]) AS chart"
    );
    let joined = chart(&text).await;
    assert_eq!(domains(&joined), domains(&alone));
}

/// A thumb at a value of the call, which draws in the guide area of the plot of its host.
const THUMB: &str = "CREATE TEMP COMPONENT thumb(spot FLOAT64 NOT AGGREGATE)
OPTIONS (orient = 'top')
BEGIN
    FROM one_row
    |> AGGREGATE mark_symbol(x => spot, y => 0, id => 'knob') AS chart;
END;";

#[tokio::test]
async fn a_guide_component_in_a_layer_is_a_guide_of_the_plot_on_the_side_of_its_orient() {
    let host = "mark_symbol(x => body_mass_g, y => flipper_length_mm, id => 'dots')";
    for (call, side) in [
        ("thumb(4000, id => 'up')", "Top"),
        ("thumb(4000, orient => 'left', id => 'up')", "Left"),
    ] {
        for text in [
            format!(
                "{THUMB}\nFROM penguins |> AGGREGATE layer({host}, controls => [{call}]) AS chart"
            ),
            format!(
                "{THUMB}\nFROM penguins |> AGGREGATE mark_symbol(x => body_mass_g, y => flipper_length_mm, id => 'dots', controls => [{call}]) AS chart"
            ),
        ] {
            let joined = chart(&text).await;
            let resolved = joined.resolve();
            let plots: Vec<(String, Option<usize>, Option<String>)> = (resolved.tree.plots.iter())
                .map(|plot| {
                    let orient =
                        (plot.plot.guide.as_ref()).map(|guide| format!("{:?}", guide.orient()));
                    (plot.path.clone(), plot.host, orient)
                })
                .collect();
            assert_eq!(plots.len(), 2, "{call}: {plots:?}");
            assert_eq!(plots[0].1, None, "{call}");
            assert_eq!(plots[1].1, Some(0), "{call}");
            assert_eq!(plots[1].2.as_deref(), Some(side), "{call}");
            // The guide's marks are its own, with identities of the instance, and the host keeps
            // the marks of the plot.
            let layers: Vec<(String, usize)> = (resolved.tree.layers.iter())
                .map(|layer| (layer.identity.name(), layer.plot))
                .collect();
            assert_eq!(
                layers,
                [("dots".to_string(), 0), ("up.knob".to_string(), 1)],
                "{call}"
            );
        }
    }
}

/// A line above its plot, 120 pixels long and 20 thick.
const SHORT_LINE: &str = "CREATE TEMP COMPONENT short_line()
OPTIONS (orient = 'top')
BEGIN
    FROM one_row
    |> AGGREGATE mark_rule(
        x => value(0), x2 => value(1), y => value(0.5), width => 120, height => 20,
        id => 'line') AS chart;
END;";

/// The guides of one side stand apart by the largest offset of their instances, and each stands
/// past its own offset from its plot: 12 pixels from the base stylesheet, or what a stylesheet
/// sets.
#[tokio::test]
async fn the_guides_of_one_side_stand_apart_by_the_offsets_of_their_instances() {
    use avenger_style::HostInputs;
    let text = format!(
        "{SHORT_LINE}\n\
         FROM penguins |> AGGREGATE mark_symbol(\n\
             x => bill_length_mm, y => bill_depth_mm, id => 'dots',\n\
             controls => [short_line(id => 'a'), short_line(id => 'b')],\n\
         ) AS chart"
    );
    let joined = chart(&text).await;
    for (css, [a_offset, b_offset]) in [
        ("", [12.0, 12.0]),
        ("component#b { offset: 20; }", [12.0, 20.0]),
    ] {
        let mut evaluator = styled_evaluator(&joined, css);
        let evaluated = evaluator
            .evaluate(&HostInputs::sized(720.0, 400.0))
            .unwrap();
        let [host, a, b] = [0, 1, 2].map(|plot| evaluated.plots[plot].rect);
        let gap = b[0] - (a[0] + a[2]);
        assert!((gap - b_offset).abs() < 0.01, "{css}: {a:?} {b:?}");
        for (guide, offset) in [(a, a_offset), (b, b_offset)] {
            let past = host[1] - (guide[1] + guide[3]);
            assert!((past - offset).abs() < 0.01, "{css}: {guide:?} {host:?}");
        }
    }
}

#[tokio::test]
async fn a_guide_with_a_length_stands_in_the_row_of_the_widgets_of_its_side() {
    use avenger_style::HostInputs;
    let rect = |rect: [f32; 4]| (rect[0], rect[1], rect[0] + rect[2], rect[1] + rect[3]);
    let text = format!(
        "DECLARE least FLOAT64 DEFAULT 4000;\n{SHORT_LINE}\n\
         FROM penguins |> AGGREGATE mark_symbol(\n\
             x => bill_length_mm, y => bill_depth_mm, id => 'dots',\n\
             controls => [\n\
                 slider(&least, domain => [3000, 6000], orient => 'top', id => 'least'),\n\
                 short_line(id => 'short'),\n\
             ],\n\
         ) AS chart"
    );
    let mut stacked = evaluator(&chart(&text).await);

    // A wide plot holds the guide beside the slider on one row, at the length and the thickness
    // of its view.
    let wide = stacked.evaluate(&HostInputs::sized(720.0, 400.0)).unwrap();
    assert_eq!(wide.plots.len(), 2, "{:#?}", wide.plots);
    let (gx0, gy0, gx1, gy1) = rect(wide.plots[1].rect);
    let (wx0, wy0, wx1, wy1) = rect(wide.widgets[0].rect);
    assert!(
        gy0 < wy1 && wy0 < gy1,
        "across: {:?} {:?}",
        wide.plots[1].rect,
        wide.widgets[0].rect
    );
    assert!(
        gx0 >= wx1 || wx0 >= gx1,
        "along: {:?} {:?}",
        wide.plots[1].rect,
        wide.widgets[0].rect
    );
    assert!(gx1 - gx0 <= 120.0 + 0.01, "{:?}", wide.plots[1].rect);
    assert!((gy1 - gy0 - 20.0).abs() < 0.01, "{:?}", wide.plots[1].rect);
    assert!(
        gy1 <= wide.plots[0].rect[1],
        "{:?} {:?}",
        wide.plots[1].rect,
        wide.plots[0].rect
    );

    // A narrow one moves the guide to a row farther from the plot.
    let narrow = stacked.evaluate(&HostInputs::sized(240.0, 400.0)).unwrap();
    let (_, _, _, gy1) = rect(narrow.plots[1].rect);
    let (_, wy0, _, _) = rect(narrow.widgets[0].rect);
    assert!(
        gy1 <= wy0 + 0.01,
        "{:?} {:?}",
        narrow.plots[1].rect,
        narrow.widgets[0].rect
    );

    // A guide without a length spans its plot's width.
    let spanning = format!(
        "{METER}\nFROM penguins |> AGGREGATE mark_symbol(\n\
             x => bill_length_mm, y => bill_depth_mm, id => 'dots',\n\
             controls => [meter(id => 'meter')],\n\
         ) AS chart"
    );
    let mut alone = evaluator(&chart(&spanning).await);
    let spanning = alone.evaluate(&HostInputs::sized(720.0, 400.0)).unwrap();
    let [host, guide] = [0, 1].map(|plot| spanning.plots[plot].rect);
    assert!(
        (guide[0] - host[0]).abs() < 0.01 && (guide[2] - host[2]).abs() < 0.01,
        "{guide:?} {host:?}"
    );
}

/// A histogram whose brush writes the selection of its caller through the column of its call.
const BRUSH_HISTOGRAM: &str = "CREATE TEMP COMPONENT brush_histogram(
    INOUT sel SELECTION,
    v FLOAT64,
    maxbins INT64 DEFAULT 20 NOT AGGREGATE,
)
BEGIN
    FROM GROUP ROWS
    |> AGGREGATE mark_bar(
        x => bin(v, maxbins => maxbins), y => COUNT(*),
        tools => [select(&sel, type => interval(channels => ['x']))],
        id => 'bars') AS chart;
END;";

/// Two histograms on the selection `f`, and a scatter plot of the rows that `f` selects, read
/// as `filter`.
fn brushed_histograms(filter: &str) -> String {
    format!(
        "DECLARE f SELECTION;\n{BRUSH_HISTOGRAM}\n\
         FROM penguins\n\
         |> AGGREGATE vconcat(\n\
              brush_histogram(&f, body_mass_g, id => 'mass'),\n\
              brush_histogram(&f, flipper_length_mm, id => 'flipper')\n\
            ) AS controls;\n\
         FROM penguins |> WHERE {filter} |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm) AS chart"
    )
}

#[tokio::test]
async fn the_instances_of_a_component_write_the_selection_of_their_target_through_the_columns_of_their_calls(
) {
    let text = brushed_histograms("f");
    let analysis = pass::analysis(&text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    assert_eq!(
        analysis.selections[0].fields,
        Some(vec![
            "body_mass_g".to_string(),
            "flipper_length_mm".to_string()
        ])
    );
    // The bars of each instance draw the bins of the body's `v`, and their brush writes `f`
    // through the column of the call.
    let drawn = text.replace("AS controls", "AS chart").replace(
        "\nFROM penguins |> WHERE f |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm) AS chart",
        "",
    );
    let controls = chart(&drawn).await;
    let resolved = controls.resolve();
    let layers: Vec<(String, String, String)> = (resolved.tree.layers.iter())
        .filter(|layer| !layer.identity.name().starts_with("root"))
        .map(|layer| {
            let x = layer
                .mark
                .encoding(avenger_chart::proto::Channel::X)
                .expect("an x");
            let selection = (layer.layer.tools().iter())
                .find_map(|tool| match &tool.kind {
                    Some(avenger_chart::proto::layer_tool::Kind::Select(select)) => {
                        Some(select.selection.clone())
                    }
                    _ => None,
                })
                .unwrap_or_default();
            (layer.identity.name(), selection, x.selection_field.clone())
        })
        .collect();
    assert_eq!(
        layers,
        [
            (
                "mass.bars".to_string(),
                "f".to_string(),
                "body_mass_g".to_string()
            ),
            (
                "flipper.bars".to_string(),
                "f".to_string(),
                "flipper_length_mm".to_string()
            ),
        ]
    );
    // `exclude` names an instance, whose tools it skips, or the mark of an instance by its
    // qualified id.
    for exclude in ["'mass'", "'mass.bars'", "['mass', 'flipper']"] {
        let text = brushed_histograms(&format!("selected(f, exclude => {exclude})"));
        assert!(
            pass::errors(&text).is_empty(),
            "{exclude}: {:?}",
            pass::errors(&text)
        );
    }
    let text = brushed_histograms("selected(f, exclude => 'bars')");
    assert_eq!(
        pass::errors(&text),
        [(
            "`bars` is not the `id` of a mark whose select tool writes `f`, or of a widget that writes it, which `exclude` names".to_string(),
            "'bars'".to_string()
        )]
    );
}

#[test]
fn a_restyle_by_a_selection_of_two_columns_in_the_view_of_a_component_is_an_error() {
    // Each instance restyles its bars by `f`, which also tests the column of the other
    // instance, which the bars lack.
    let restyled = BRUSH_HISTOGRAM.replace(
        "y => COUNT(*),",
        "y => COUNT(*), fill => IF(sel, value('steelblue'), value('lightgray')),",
    );
    let text = brushed_histograms("f").replace(BRUSH_HISTOGRAM, &restyled);
    let errors = pass::errors(&text);
    for column in ["body_mass_g", "flipper_length_mm"] {
        assert!(
            (errors.iter()).any(|(message, _)| message.contains(&format!(
                "`f` tests `{column}`, which the items of this mark lack"
            ))),
            "{errors:?}"
        );
    }
}

/// A module of a button that counts its clicks into its target, whose text a private function
/// of the module gives, and a private component.
const WIDGETS: &str = "MODULE widgets;
CREATE PRIVATE FUNCTION label(n INT64) AS (CONCAT('clicks: ', CAST(n AS STRING)));
CREATE PUBLIC COMPONENT counter(OUT n_clicks INT64)
BEGIN
    SET n_clicks = (
        FROM avenger.events
        |> WHERE type = 'click' AND mark_id = 'button'
        |> AGGREGATE COUNT(*)
    );
    FROM one_row
    |> SELECT label(n_clicks) AS text
    |> AGGREGATE layer(
        mark_rect(x => value(0), x2 => value(1), y => value(0), y2 => value(1), id => 'button'),
        mark_text(x => value(0.5), y => value(0.5), text => text),
    ) AS chart;
END;
CREATE PRIVATE COMPONENT hidden()
BEGIN
    FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart;
END;
";

/// The catalog of the tests with the module `widgets`.
fn widgets_catalog() -> avenger_sql::catalog::MemoryCatalog {
    pass::catalog().with_module(&["widgets"], WIDGETS)
}

#[tokio::test]
async fn a_script_calls_the_public_component_of_a_module_that_it_imports() {
    let calls = [
        "DECLARE clicks INT64;\nIMPORT MODULE widgets;\nFROM one_row |> SELECT widgets.counter(&clicks) AS chart",
        "DECLARE clicks INT64;\nIMPORT MODULE widgets AS w;\nFROM one_row |> SELECT w.counter(&clicks) AS chart",
        "DECLARE clicks INT64;\nIMPORT MODULE widgets.*;\nFROM one_row |> SELECT counter(&clicks) AS chart",
        "DECLARE clicks INT64;\nIMPORT MODULE widgets.counter AS clicker;\nFROM one_row |> SELECT clicker(&clicks) AS chart",
    ];
    for text in calls {
        let batches = pass::run_in(&pass::session(), &widgets_catalog(), text)
            .await
            .unwrap_or_else(|errors| panic!("{text}: {errors:?}"));
        let charts = charts_of(&batches);
        assert_eq!(charts.len(), 1, "{text}");
        assert!(
            tables(&charts[0])
                .iter()
                .any(|table| table.contains("clicks: 0")),
            "{text}: {:#?}",
            tables(&charts[0])
        );
    }
}

#[test]
fn a_body_of_a_component_of_a_module_reads_the_names_of_its_module_and_none_of_the_script() {
    let module =
        |body: &str| format!("MODULE probes;\nCREATE PUBLIC COMPONENT probe() BEGIN {body} END;\n");
    let cases: Vec<(String, &str, &str)> = vec![
        (
            module("FROM one_row |> AGGREGATE mark_text(text => CAST(shown AS STRING)) AS chart;"),
            "DECLARE shown INT64 DEFAULT 1;\nIMPORT MODULE probes;\nFROM one_row |> SELECT probes.probe() AS chart",
            "In probe: Unrecognized name: shown",
        ),
        (
            module("FROM words |> AGGREGATE mark_text(text => word) AS chart;"),
            "IMPORT MODULE probes;\nCREATE TEMP TABLE words AS (FROM UNNEST(['a']) AS word);\nFROM one_row |> SELECT probes.probe() AS chart",
            "In probe: Table not found: words",
        ),
        (
            module("FROM one_row |> AGGREGATE mark_text(text => shout('a')) AS chart;"),
            "IMPORT MODULE probes;\nCREATE TEMP FUNCTION shout(s STRING) AS (UPPER(s));\nFROM one_row |> SELECT probes.probe() AS chart",
            "In probe: Function not found: shout",
        ),
        (
            WIDGETS.to_string(),
            "IMPORT MODULE widgets;\nFROM one_row |> SELECT widgets.hidden() AS chart",
            "`hidden` is private to the module `widgets`",
        ),
        (
            WIDGETS.to_string(),
            "IMPORT MODULE widgets.*;\nFROM one_row |> SELECT hidden() AS chart",
            "`hidden` is private to the module `widgets`",
        ),
        // A bare name of a component of a module that no import binds.
        (
            WIDGETS.to_string(),
            "IMPORT MODULE widgets;\nFROM one_row |> SELECT counter() AS chart",
            "Function not found: counter",
        ),
    ];
    for (module_text, script, want) in cases {
        let name = if module_text.starts_with("MODULE widgets") {
            "widgets"
        } else {
            "probes"
        };
        let catalog = pass::catalog().with_module(&[name], &module_text);
        let analysis = pass::analysis_in(&catalog, script);
        let messages: Vec<String> = (analysis.diagnostics.iter())
            .map(|diagnostic| format!("{} [{:?}]", diagnostic.message, diagnostic.help))
            .collect();
        assert!(
            messages.iter().any(|message| message.contains(want)),
            "{script}: {messages:?}"
        );
    }
}

/// A module of a strip of the values of a row parameter.
const STRIPS: &str = "MODULE strips;
CREATE PUBLIC COMPONENT strip(v FLOAT64)
BEGIN
    FROM GROUP ROWS
    |> AGGREGATE mark_symbol(x => v, y => value(0.5), id => 'dots') AS chart;
END;
";

#[tokio::test]
async fn the_arguments_of_the_row_parameters_of_a_component_of_a_module_read_the_names_of_the_script(
) {
    let catalog = pass::catalog().with_module(&["strips"], STRIPS);
    let text = "IMPORT MODULE strips;
CREATE TEMP FUNCTION twice(x FLOAT64) AS (x * 2);
FROM penguins |> AGGREGATE strips.strip(twice(body_mass_g), id => 'mass') AS chart";
    let batches = pass::run_in(&pass::session(), &catalog, text)
        .await
        .unwrap_or_else(|errors| panic!("{text}: {errors:?}"));
    let charts = charts_of(&batches);
    assert!(
        tables(&charts[0])
            .iter()
            .any(|table| table.contains("8400")),
        "{:#?}",
        tables(&charts[0])
    );
}

/// A component that shows `label`, whose call writes nothing.
fn label_component(name: &str) -> String {
    format!(
        "CREATE TEMP COMPONENT {name}(label STRING NOT AGGREGATE) BEGIN FROM one_row |> AGGREGATE mark_text(x => value(0.5), y => value(0.5), text => label, id => 't') AS chart; END;"
    )
}

#[test]
fn the_errors_of_the_ids_and_the_names_of_instances_and_of_their_bodies() {
    let red = label_component("red");
    let blue = label_component("blue");
    let cases: Vec<(String, &str, &str)> = vec![
        (
            format!("DECLARE a1 INT64;\nDECLARE a2 INT64;\n{CLICK_COUNTER}\nFROM one_row |> SELECT click_counter(&a1, id => 'a') AS chart;\nFROM one_row |> SELECT click_counter(&a2, id => 'A') AS chart"),
            "the ids `a` and `A` differ only in case, and the names of an instance ignore case",
            "click_counter(&a2, id => 'A')",
        ),
        (
            format!("{red}\n{blue}\nFROM one_row |> SELECT red('a', id => 'x') AS chart;\nFROM one_row |> SELECT blue('a', id => 'x') AS chart"),
            "the id `x` names an instance of component red, and this call calls component blue",
            "blue('a', id => 'x')",
        ),
        (
            format!("{}\nFROM one_row |> SELECT upper('hello') AS chart", label_component("upper")),
            "Component upper has the name of a function, which its calls would call",
            "upper",
        ),
        (
            format!("{red}\nCREATE TEMP FUNCTION red(v INT64) AS (v);\nFROM one_row |> SELECT 1 AS v"),
            "Function red has the name of a component",
            "CREATE TEMP FUNCTION red(v INT64) AS (v)",
        ),
        (
            "DECLARE v INT64;\nCREATE TEMP COMPONENT c(OUT n INT64) BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;\nSET v = 3;\nFROM one_row |> SELECT c(&v, id => 'a') AS chart, v".to_string(),
            "the instance `a` writes `v`, so SET can't assign it: SET another variable to a value that reads `v`",
            "v",
        ),
        (
            "CREATE TEMP COMPONENT bars() BEGIN FROM gentoos |> AGGREGATE mark_text(text => 'x') AS chart; END;\nFROM one_row\n|> WITH gentoos AS (FROM penguins)\n|> SELECT bars(id => 'a') AS chart".to_string(),
            "In bars: Table not found: gentoos",
            "bars(id => 'a')",
        ),
        (
            "CREATE TEMP COMPONENT c(OUT n INT64) BEGIN DECLARE n INT64 DEFAULT 5; FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END".to_string(),
            "`n` is a parameter of component c, which the body reads by its name",
            "n",
        ),
        (
            "DECLARE total INT64;\nDECLARE `one.clicks` INT64 DEFAULT 7;\nCREATE TEMP COMPONENT counter(OUT n INT64) BEGIN DECLARE clicks INT64 DEFAULT 0; SET n = clicks; FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;\nFROM one_row |> SELECT counter(&total, id => 'one') AS chart, `one.clicks` AS shown".to_string(),
            "In counter: the instance `one` keeps its `clicks` as `one.clicks`, which a name of the script takes",
            "counter(&total, id => 'one')",
        ),
        (
            "CREATE TEMP COMPONENT c1() BEGIN DECLARE k INT64 DEFAULT (FROM avenger.events |> AGGREGATE COUNT(*)); FROM one_row |> AGGREGATE mark_text(text => format('%d', k)) AS chart; END;\nFROM one_row |> SELECT c1(id => 'one') AS chart".to_string(),
            "In c1: the `DEFAULT` of `k` reads `avenger.events`, which grows while the script is open, and a `DEFAULT` is computed once, when the script opens",
            "c1(id => 'one')",
        ),
        (
            "CREATE TEMP COMPONENT c1() BEGIN DECLARE t INT64 DEFAULT 0; DECLARE a INT64; SET a = t * 2; SET t = t + 1 OPTIONS (every = 1000); FROM one_row |> AGGREGATE mark_text(text => format('%d', a)) AS chart; END;\nFROM one_row |> SELECT c1(id => 'one') AS chart".to_string(),
            "In c1: `t` is read above its SET with a schedule, where it has the value of its `DECLARE` only: move the read below the SET",
            "c1(id => 'one')",
        ),
        (
            "DECLARE level FLOAT64 DEFAULT 3;\nCREATE TEMP COMPONENT knob(INOUT v FLOAT64) BEGIN SET v = 5; FROM one_row |> AGGREGATE slider(&v, domain => [0, 10], id => 'k') AS chart; END;\nFROM one_row |> SELECT knob(&level, id => 'one') AS chart".to_string(),
            "In knob: the widget `one.k` of the view sets `level`, so a SET of the body can't assign it: SET another variable to a value that reads it",
            "knob(&level, id => 'one')",
        ),
        (
            "FROM penguins |> AGGREGATE mark_bar(x => &species, y => COUNT(*)) AS chart".to_string(),
            "`&` marks the variable or the selection that a call writes, as the target of a widget, the selection of `select`, or a target of a component, and this argument is no target",
            "&",
        ),
        (
            format!("DECLARE c INT64;\n{CLICK_COUNTER}\nFROM one_row |> SELECT hconcat(click_counter(c, id => 'one'), click_counter(&c, id => 'one')) AS chart"),
            "`c` is the target that component click_counter writes, and a call marks what it writes with `&`",
            "c",
        ),
        (
            "DECLARE picked SELECTION;\nCREATE TEMP COMPONENT bh(INOUT sel SELECTION, v FLOAT64) BEGIN FROM GROUP ROWS |> AGGREGATE mark_bar(x => nope, y => COUNT(*), tools => [select(&sel)], id => 'bars') AS chart; END;\nFROM penguins |> AGGREGATE bh(&picked, body_mass_g, id => 'mass') AS chart".to_string(),
            "In bh: Unrecognized name: nope",
            "bh(&picked, body_mass_g, id => 'mass')",
        ),
        (
            "DECLARE brush SELECTION;\nFROM penguins |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm, id => 'a.b', tools => [select(&brush)]) AS c;\nFROM penguins |> WHERE selected(brush, exclude => 'a') |> AGGREGATE mark_bar(x => species, y => COUNT(*)) AS chart".to_string(),
            "`a` is not the `id` of a mark whose select tool writes `brush`, or of a widget that writes it, which `exclude` names",
            "'a'",
        ),
    ];
    for (text, message, at) in cases {
        let errors = pass::errors(&text);
        let errors: Vec<(&str, &str)> = (errors.iter())
            .map(|(m, a)| (m.as_str(), a.as_str()))
            .collect();
        assert_eq!(errors, [(message, at)], "{text}");
    }
}

#[test]
fn instances_and_markers_that_take_no_error() {
    let red = label_component("red");
    let cases: Vec<String> = vec![
        // An explicit id that a call without an id would take as its own.
        format!("{red}\nFROM one_row |> SELECT red('a', id => 'red_1') AS chart;\nFROM one_row |> SELECT red('b') AS chart"),
        // A later call that writes out the value of a DEFAULT, or the value of a variable.
        "CREATE TEMP COMPONENT c(label STRING NOT AGGREGATE, color STRING DEFAULT 'steelblue' NOT AGGREGATE) BEGIN FROM one_row |> AGGREGATE mark_text(text => label, fill => value(color)) AS chart; END;\nFROM one_row |> SELECT c('x', id => 'a') AS chart;\nFROM one_row |> SELECT c('x', color => 'steelblue', id => 'a') AS chart".to_string(),
        // The markers of a later call of an instance, in another statement.
        format!("DECLARE clicks INT64;\n{CLICK_COUNTER}\nFROM one_row |> SELECT click_counter(&clicks, id => 'one') AS chart;\nFROM one_row |> SELECT click_counter(&clicks, id => 'one') AS chart"),
        // The markers of a component and of a function that no call reaches.
        "DECLARE brush SELECTION;\nCREATE TEMP FUNCTION f(v ANY TYPE) AS (mark_bar(x => v, y => 1, tools => [select(&brush)]));\nFROM penguins |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm) AS chart".to_string(),
        "DECLARE picked SELECTION;\nCREATE TEMP COMPONENT bh(INOUT sel SELECTION, v FLOAT64) BEGIN FROM GROUP ROWS |> AGGREGATE mark_bar(x => bin(v), y => COUNT(*), tools => [select(&sel, type => interval(channels => ['x']))], id => 'bars') AS chart; END;\nFROM penguins |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm) AS chart".to_string(),
    ];
    for text in cases {
        assert_eq!(pass::errors(&text), [], "{text}");
    }
}

#[tokio::test]
async fn tables_with_a_schedule_run_below_a_call_and_in_a_view() {
    let ticks = "CREATE TEMP TABLE ticks (n INT64) OPTIONS (every = 1000, immediate = TRUE) AS (FROM one_row |> SELECT 7 AS n);";
    let shows = "CREATE TEMP COMPONENT shows() BEGIN FROM ticks |> AGGREGATE mark_text(x => value(0.5), y => value(0.5), text => format('%d', MAX(n))) AS chart; END;";
    let texts = [
        // A view that reads the table.
        format!("{ticks}\n{shows}\nFROM one_row |> SELECT shows(id => 's') AS chart"),
        // A table below the call of an instance, which the last query reads.
        format!("{}\nFROM one_row |> SELECT red('x', id => 'r') AS c;\n{ticks}\nFROM ticks |> AGGREGATE mark_text(x => value(0.5), y => value(0.5), text => format('%d', MAX(n))) AS chart", label_component("red")),
    ];
    for text in texts {
        let chart = chart(&text).await;
        assert!(
            tables(&chart).iter().any(|table| table.contains('7')),
            "{text}: {:#?}",
            tables(&chart)
        );
    }
}

#[test]
fn a_read_of_the_events_skips_the_set_rows_only_of_instances_that_write_rows() {
    let text = format!(
        "{}\nFROM one_row |> SELECT red('x', id => 'r') AS c;\nFROM avenger.events |> WHERE type = 'click' |> AGGREGATE COUNT(*) AS n",
        label_component("red")
    );
    let analysis = pass::analysis(&text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let Some(StatementPlan::Query(plan)) =
        analysis.statements.last().map(|statement| &statement.plan)
    else {
        panic!("the script ends with a query");
    };
    let plan = plan.display_indent().to_string();
    assert!(!plan.contains(r#"Utf8("set")"#), "{plan}");
}

/// A component that counts the presses of a key while its instance has the keyboard focus, with
/// the OPTIONS `options`.
fn key_counter(options: &str) -> String {
    format!(
        "CREATE TEMP COMPONENT key_counter(OUT presses INT64) {options}
BEGIN
  SET presses = (FROM avenger.events |> WHERE type = 'key_press' |> AGGREGATE COUNT(*));
  FROM one_row |> AGGREGATE mark_text(text => 'keys', id => 'label') AS chart;
END;"
    )
}

#[test]
fn a_body_reads_the_keys_only_of_a_component_that_takes_the_keyboard_focus() {
    let text = format!(
        "DECLARE n INT64;\n{}\nFROM one_row |> SELECT key_counter(&n) AS chart",
        key_counter("OPTIONS (focusable = TRUE)")
    );
    let analysis = pass::analysis(&text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let cases = [
        (
            key_counter(""),
            "Component key_counter does not take the keyboard focus, so its body reads no row of the keys or of the focus, and `type` is never 'key_press'",
            "type = 'key_press'",
        ),
        (
            key_counter("OPTIONS (focusable = 'yes')"),
            "the `focusable` of a component is TRUE or FALSE",
            "focusable = 'yes'",
        ),
        (
            key_counter("OPTIONS (focusable = TRUE, focus_ring = 'no')"),
            "the `focus_ring` of a component is TRUE or FALSE",
            "focus_ring = 'no'",
        ),
        (
            key_counter("OPTIONS (focus_ring = FALSE)"),
            "a component without `focusable = TRUE` never has the focus, so it takes no `focus_ring`",
            "focus_ring = FALSE",
        ),
    ];
    for (text, message, at) in cases {
        let errors = pass::errors(&text);
        let errors: Vec<(&str, &str)> = (errors.iter())
            .map(|(m, a)| (m.as_str(), a.as_str()))
            .collect();
        assert_eq!(errors, [(message, at)], "{text}");
    }
}

#[tokio::test]
async fn the_layers_of_a_focusable_instance_have_the_ring_of_the_chart_unless_its_view_draws_its_own(
) {
    let rings = |options: &'static str| async move {
        let text = format!(
            "DECLARE n INT64;\n{}\nFROM one_row |> SELECT key_counter(&n) AS chart",
            key_counter(options)
        );
        let mut evaluator = evaluator(&chart(&text).await);
        let evaluated = evaluator
            .evaluate(&avenger_style::HostInputs::sized(400.0, 300.0))
            .unwrap();
        (evaluated.plots.iter())
            .flat_map(|plot| &plot.layers)
            .map(|layer| layer.focus_ring.map(|ring| (ring.width, ring.offset)))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        rings("OPTIONS (focusable = TRUE)").await,
        [Some((2.0, 2.0))]
    );
    assert_eq!(
        rings("OPTIONS (focusable = TRUE, focus_ring = FALSE)").await,
        [None]
    );
}

/// A module of a switch that a click flips.
const CONTROLS: &str = "MODULE controls;
CREATE PUBLIC COMPONENT toggle(OUT is_on BOOL, label STRING NOT AGGREGATE)
BEGIN
    SET is_on = mod((FROM avenger.events |> WHERE type = 'click' AND mark_id = 'switch' |> AGGREGATE count(*)), 2) = 1;
    FROM one_row |> AGGREGATE mark_text(x => value(0.5), y => value(0.5), text => label, id => 'switch') AS chart;
END;
";

#[test]
fn the_instances_of_a_component_of_a_module_in_a_script_and_in_a_body() {
    let catalog = pass::catalog().with_module(&["controls"], CONTROLS);
    let errors = |text: &str| -> Vec<(String, String)> {
        let analysis = pass::analysis_in(&catalog, text);
        (analysis.diagnostics.iter())
            .map(|diagnostic| {
                let range = std::ops::Range::<usize>::from(diagnostic.range);
                (diagnostic.message.clone(), text[range].to_string())
            })
            .collect()
    };
    let cases: Vec<(&str, Vec<(&str, &str)>)> = vec![
        (
            "DECLARE on1 BOOL;\nIMPORT MODULE controls;\nSET on1 = TRUE;\nFROM one_row |> SELECT controls.toggle(&on1, 'x', id => 'a') AS chart",
            vec![(
                "the instance `a` writes `on1`, so SET can't assign it: SET another variable to a value that reads `on1`",
                "on1",
            )],
        ),
        (
            "IMPORT MODULE controls;\nCREATE TEMP COMPONENT outer_c() BEGIN FROM one_row |> SELECT controls.toggle(label => 'top', id => 'i') AS chart; END",
            vec![],
        ),
        // A body calls the script's function of the name of a component of a module.
        (
            "IMPORT MODULE controls;\nCREATE TEMP FUNCTION toggle(s STRING) AS (concat('fn ', s));\nCREATE TEMP COMPONENT c(label STRING NOT AGGREGATE) BEGIN FROM one_row |> AGGREGATE mark_text(text => toggle(label)) AS chart; END;\nFROM one_row |> SELECT c('hello', id => 'a') AS chart",
            vec![],
        ),
    ];
    for (text, want) in cases {
        let found = errors(text);
        let found: Vec<(&str, &str)> = (found.iter())
            .map(|(m, a)| (m.as_str(), a.as_str()))
            .collect();
        assert_eq!(found, want, "{text}");
    }
}

#[tokio::test]
async fn two_instances_of_a_view_whose_plot_and_axis_have_ids_compose() {
    let text = "CREATE TEMP COMPONENT panel() BEGIN FROM one_row |> AGGREGATE layer(mark_symbol(x => x(1.0, axis => axis(id => 'ax')), y => value(0.5), id => 'pt'), id => 'p', width => 100, height => 50) AS chart; END;
FROM one_row |> SELECT hconcat(panel(id => 'a'), panel(id => 'b')) AS chart";
    chart(text).await;
}

/// A component that picks a value of the rows of its call into its target, whatever the type.
const ANY_PICKER: &str = "CREATE TEMP COMPONENT picker(OUT picked ANY TYPE, k ANY TYPE) BEGIN
    SET picked = (
        FROM avenger.events
        |> WHERE type = 'click' AND mark_id = 'dots'
        |> ORDER BY seq DESC
        |> LIMIT 1
        |> SELECT keys.dots.k
    );
    FROM GROUP ROWS
    |> AGGREGATE mark_symbol(x => k, y => k, id => 'dots', keys => ['k']) AS chart;
END;";

#[tokio::test]
async fn a_parameter_of_any_type_takes_the_type_of_the_argument_or_the_target_of_each_instance() {
    // A target of ANY TYPE takes the type of the caller's variable, and a row parameter the
    // type of its argument.
    let text = format!(
        "DECLARE a STRING;\nDECLARE b INT64;\n{ANY_PICKER}\n\
         FROM penguins\n\
         |> AGGREGATE vconcat(picker(&a, species, id => 'one'), picker(&b, CAST(body_mass_g AS INT64), id => 'two')) AS chart"
    );
    let analysis = pass::analysis(&text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    chart(&text).await;
    // A SET of a target of ANY TYPE coerces its value to the type of the caller's variable, as a
    // SET of the script does.
    let widened = "DECLARE f FLOAT64;
CREATE TEMP COMPONENT setter(OUT v ANY TYPE) BEGIN SET v = 2; FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;
FROM one_row |> SELECT setter(&f) AS chart";
    let analysis = pass::analysis(widened);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    // A NOT AGGREGATE parameter of ANY TYPE keeps the type of its argument, or of its DEFAULT.
    let shown = "CREATE TEMP COMPONENT shown(t ANY TYPE DEFAULT 1 NOT AGGREGATE) BEGIN
    FROM UNNEST([CAST(t AS STRING)]) AS word |> AGGREGATE mark_text(x => word, text => word, id => 'label') AS chart;
END;
FROM one_row |> SELECT vconcat(shown(id => 'a'), shown(2.5, id => 'b'), shown('x', id => 'c')) AS chart";
    let texts = tables(&chart(shown).await).join("\n");
    for value in ["| 1 ", "| 2.5 ", "| x "] {
        assert!(texts.contains(value), "{value}: {texts}");
    }
}

#[test]
fn a_set_of_a_target_that_does_not_coerce_names_the_variable_of_the_call() {
    let text = "DECLARE n INT64;
CREATE TEMP COMPONENT setter(OUT v ANY TYPE) BEGIN SET v = 2.5; FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;
FROM one_row |> SELECT setter(&n) AS chart";
    let analysis = pass::analysis(text);
    let helps: Vec<Option<&str>> = (analysis.diagnostics.iter())
        .map(|diagnostic| diagnostic.help.as_deref())
        .collect();
    assert_eq!(
        helps,
        [Some(
            "the target `v` writes `n` of the call, which is INT64, so a value of another type takes `CAST(... AS INT64)` in the body"
        )]
    );
}

#[test]
fn the_errors_of_the_parameters_of_any_type_stand_at_the_call_whose_types_give_them() {
    let cases: Vec<(String, &str, &str)> = vec![
        (
            "DECLARE n INT64;\nCREATE TEMP COMPONENT setter(OUT v ANY TYPE) BEGIN SET v = 2.5; FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;\nFROM one_row |> SELECT setter(&n) AS chart".to_string(),
            "In setter: Expected type INT64; found FLOAT64",
            "setter(&n)",
        ),
        (
            "CREATE TEMP COMPONENT setter(OUT v ANY TYPE) BEGIN SET v = 2; FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;\nFROM one_row |> SELECT setter() AS chart".to_string(),
            "Component setter writes its target `v` of ANY TYPE, which takes the type of the caller's variable, so the call gives a variable of it, as `&v`",
            "setter()",
        ),
        (
            "CREATE TEMP COMPONENT doubled(t ANY TYPE NOT AGGREGATE) BEGIN FROM one_row |> AGGREGATE mark_text(text => CAST(t * 2 AS STRING)) AS chart; END;\nFROM one_row |> SELECT vconcat(doubled(2, id => 'a'), doubled('b', id => 'b')) AS chart".to_string(),
            "In doubled: No matching signature for operator * for argument types: STRING, INT64",
            "doubled('b', id => 'b')",
        ),
        (
            "CREATE TEMP COMPONENT strip(v ANY TYPE) BEGIN FROM GROUP ROWS |> AGGREGATE mark_symbol(x => v * 2, y => value(0.5), id => 'dots') AS chart; END;\nFROM penguins |> AGGREGATE vconcat(strip(body_mass_g), strip(species)) AS chart".to_string(),
            "In strip: No matching signature for operator * for argument types: STRING, INT64",
            "strip(species)",
        ),
        (
            format!("DECLARE a STRING;\n{ANY_PICKER}\nFROM penguins |> AGGREGATE picker(&a, body_mass_g, id => 'one') AS chart"),
            "In picker: Expected type STRING; found FLOAT64",
            "picker(&a, body_mass_g, id => 'one')",
        ),
    ];
    for (text, message, at) in cases {
        let errors = pass::errors(&text);
        let errors: Vec<(&str, &str)> = (errors.iter())
            .map(|(m, a)| (m.as_str(), a.as_str()))
            .collect();
        assert_eq!(errors, [(message, at)], "{text}");
    }
}

/// A rail over the range of its rows, with a thumb at its target, in the guide area of its plot.
const RAIL: &str = "CREATE TEMP COMPONENT rail(
    INOUT v FLOAT64,
    col FLOAT64,
    domain ARRAY<FLOAT64> DEFAULT NULL NOT AGGREGATE,
)
BEGIN
    FROM GROUP ROWS
    |> AGGREGATE MIN(col) AS lo, MAX(col) AS hi
    |> EXTEND v AS thumb_at
    |> AGGREGATE layer(
        mark_rule(x => x(lo, scale => scale(domain => domain)), x2 => hi, y => value(0.5), id => 'track'),
        mark_symbol(x => x(thumb_at, scale => scale(domain => domain)), y => value(0.5), id => 'thumb'),
    ) AS chart;
END;";

#[test]
fn a_filter_by_the_target_of_a_call_above_the_call_warns_when_its_view_fits_the_rows() {
    let warnings = |query: &str| -> Vec<(String, String)> {
        let text = format!("DECLARE least FLOAT64 DEFAULT 4000;\n{RAIL}\n{query}");
        let analysis = pass::analysis(&text);
        assert!(
            analysis.diagnostics.is_empty(),
            "{query}: {:?}",
            analysis.diagnostics
        );
        (analysis.warnings.iter())
            .map(|warning| {
                let range = std::ops::Range::<usize>::from(warning.range);
                (warning.message.clone(), text[range].to_string())
            })
            .collect()
    };
    let call = "rail(&least, body_mass_g, id => 'mass')";
    let plot = "mark_symbol(x => bill_length_mm, y => bill_depth_mm)";
    assert_eq!(
        warnings(&format!(
            "FROM penguins |> WHERE body_mass_g >= least |> AGGREGATE layer({plot}, controls => [{call}]) AS chart"
        )),
        [(
            "this filter keeps the rows of the call of rail by `least`, which the call writes, so \
             the scale that its view fits to the rows follows the filter as `least` moves"
                .to_string(),
            "body_mass_g >= least".to_string()
        )]
    );
    // A call with a `domain`, a read of the target outside a filter, a function of the same
    // name, and a filter in a query that the call's query reads, warn of nothing.
    for query in [
        format!(
            "FROM penguins |> WHERE body_mass_g >= least |> AGGREGATE layer({plot}, controls => [rail(&least, body_mass_g, domain => [2000, 7000], id => 'mass')]) AS chart"
        ),
        format!(
            "FROM penguins |> EXTEND body_mass_g >= least AS kept |> AGGREGATE layer({plot}, controls => [{call}]) AS chart"
        ),
        format!(
            "FROM penguins |> WHERE body_mass_g >= LEAST(3000, 4000) |> AGGREGATE layer({plot}, controls => [{call}]) AS chart"
        ),
        format!(
            "FROM (FROM penguins |> WHERE body_mass_g >= least) |> AGGREGATE layer({plot}, controls => [{call}]) AS chart"
        ),
    ] {
        assert_eq!(warnings(&query), [], "{query}");
    }
}

/// A histogram of its rows, in the guide area of its plot.
const HISTOGRAM: &str = "CREATE TEMP COMPONENT histogram(col FLOAT64)
BEGIN
    FROM GROUP ROWS
    |> AGGREGATE mark_bar(x => bin(col), y => COUNT(*), id => 'bars') AS chart;
END;";

/// Bars of the count of each category of its rows, colored by the category.
const SWATCHES: &str = "CREATE TEMP COMPONENT swatches(cat STRING)
BEGIN
    FROM GROUP ROWS
    |> AGGREGATE COUNT(*) AS n GROUP BY cat
    |> AGGREGATE mark_bar(x => cat, y => n, fill => cat, id => 'swatch') AS chart;
END;";

#[tokio::test]
async fn a_guide_fits_scales_of_its_own_positions_and_shares_the_other_scales_of_its_host() {
    let plot =
        "mark_symbol(x => bill_length_mm, y => bill_depth_mm, fill => species, id => 'dots')";
    let alone = domains(
        &chart(&format!(
            "FROM penguins |> AGGREGATE layer({plot}) AS chart"
        ))
        .await,
    );
    for (component, call) in [
        (HISTOGRAM, "histogram(body_mass_g, id => 'mass')"),
        (SWATCHES, "swatches(species, id => 'kinds')"),
        // The column of the plot's `x`, whose scale the guide does not share.
        (HISTOGRAM, "histogram(bill_length_mm, id => 'length')"),
    ] {
        let joined = domains(
            &chart(&format!(
                "{component}\nFROM penguins |> AGGREGATE layer({plot}, controls => [{call}]) AS chart"
            ))
            .await,
        );
        // The host keeps each of its domains, and the guide adds a scale of each of its two
        // positions, and none of its `fill`, which is the host's.
        for domain in &alone {
            assert!(joined.contains(domain), "{call}: {domain} in {joined:#?}");
        }
        assert_eq!(joined.len(), alone.len() + 2, "{call}: {joined:#?}");
    }
}

/// The count of the chart's events, at the right end of a strip above its plot.
const METER: &str = "CREATE TEMP COMPONENT meter(OUT n INT64)
OPTIONS (orient = 'top')
BEGIN
    SET n = (FROM avenger.events |> AGGREGATE COUNT(*));
    FROM one_row
    |> SELECT FORMAT('%d events', IFNULL(n, 0)) AS label
    |> AGGREGATE mark_text(
        text => label, x => value(1), y => value(0.5), align => 'right', baseline => 'middle',
        height => 20, id => 'label') AS chart;
END;";

#[tokio::test]
async fn a_guide_of_direct_positions_changes_no_scale_of_its_plot() {
    let plot = "mark_symbol(x => bill_length_mm, y => body_mass_g, id => 'dots')";
    let alone = chart(&format!(
        "FROM penguins |> AGGREGATE layer({plot}) AS chart"
    ))
    .await;
    let joined = chart(&format!(
        "{METER}\nFROM penguins |> AGGREGATE layer({plot}, controls => [meter(id => 'meter')]) AS chart"
    ))
    .await;
    assert_eq!(domains(&joined), domains(&alone));
    let resolved = joined.resolve();
    let hosts: Vec<Option<usize>> = (resolved.tree.plots.iter()).map(|plot| plot.host).collect();
    assert_eq!(hosts, [None, Some(0)]);
}

/// A knob that writes `k` into its target and shows it.
const KNOB: &str = "CREATE TEMP COMPONENT knob(OUT v INT64, k INT64 NOT AGGREGATE)
BEGIN
    SET v = k;
    FROM one_row
    |> SELECT v
    |> AGGREGATE mark_text(x => value(0.5), y => value(0.5), text => CAST(v AS STRING), id => 'thumb') AS chart;
END;";

/// A panel whose view holds two knobs of `KNOB`, the first writing the panel's target and the
/// second a variable of its own.
const PANEL: &str = "CREATE TEMP COMPONENT panel(OUT total INT64)
BEGIN
    FROM one_row
    |> SELECT hconcat(knob(&total, 5, id => 'a'), knob(k => 7, id => 'b')) AS chart;
END;";

#[tokio::test]
async fn the_calls_of_the_view_of_a_component_are_private_parts_of_its_instance() {
    let text = format!(
        "DECLARE t INT64;\n{KNOB}\n{PANEL}\nFROM one_row |> SELECT panel(&t, id => 'p') AS chart"
    );
    let analysis = pass::analysis(&text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    // The bodies of the parts run after the body of the panel, above the statement of its call,
    // and the first part writes the script's variable through the panel's target.
    let plans: Vec<String> = (analysis.statements.iter())
        .map(|statement| match &statement.plan {
            StatementPlan::Variable { name, default, .. } => format!("{name} {default}"),
            StatementPlan::Query(_) => "query".to_string(),
            _ => "other".to_string(),
        })
        .collect();
    assert_eq!(
        plans,
        ["t true", "t false", "p.b.v true", "p.b.v false", "query"]
    );
    let chart = chart(&text).await;
    let resolved = chart.resolve();
    let layers: Vec<(String, String)> = (resolved.tree.layers.iter())
        .filter(|layer| !layer.identity.name().starts_with("root"))
        .map(|layer| (layer.identity.name(), layer.layer.component().to_string()))
        .collect();
    assert_eq!(
        layers,
        [
            ("p.a.thumb".to_string(), "p.a".to_string()),
            ("p.b.thumb".to_string(), "p.b".to_string())
        ]
    );
    let tables = tables(&chart);
    assert!(
        tables.iter().any(|table| table.contains("| 5 ")),
        "{tables:#?}"
    );
    assert!(
        tables.iter().any(|table| table.contains("| 7 ")),
        "{tables:#?}"
    );
}

#[test]
fn the_errors_of_the_calls_of_components_in_the_view_of_a_component() {
    let knob = "CREATE TEMP COMPONENT knob(k INT64 NOT AGGREGATE) BEGIN FROM one_row |> AGGREGATE mark_text(text => CAST(k AS STRING), id => 'thumb') AS chart; END;";
    let cases: Vec<(String, &str, &str)> = vec![
        (
            "CREATE TEMP COMPONENT loop_c() BEGIN FROM one_row |> SELECT loop_c(id => 'i') AS chart; END".to_string(),
            "Component loop_c calls itself, as loop_c calls loop_c",
            "loop_c(id => 'i')",
        ),
        (
            "CREATE TEMP COMPONENT a_c() BEGIN FROM one_row |> SELECT b_c() AS chart; END;\nCREATE TEMP COMPONENT b_c() BEGIN FROM one_row |> SELECT a_c() AS chart; END".to_string(),
            "Component b_c calls itself, as b_c calls a_c calls b_c",
            "a_c()",
        ),
        (
            format!("{knob}\nCREATE TEMP COMPONENT c() BEGIN CREATE TEMP TABLE t AS (FROM one_row |> SELECT knob(1) AS chart); FROM t |> SELECT chart; END"),
            "the view of component c, the last query of its body, calls components, and its other statements call none",
            "knob(1)",
        ),
        (
            format!("{knob}\nCREATE TEMP COMPONENT c() BEGIN FROM one_row |> AGGREGATE layer(mark_text(text => 'x', id => 'a'), knob(1, id => 'a')) AS chart; END;\nFROM one_row |> SELECT c(id => 'one') AS chart"),
            "In c: the id `a` names a mark of the view of component c and this instance of component knob, which its events would not tell apart",
            "c(id => 'one')",
        ),
        (
            "CREATE TEMP COMPONENT keys() OPTIONS (focusable = TRUE) BEGIN FROM one_row |> AGGREGATE mark_text(text => 'k') AS chart; END;\nCREATE TEMP COMPONENT c() BEGIN FROM one_row |> SELECT keys() AS chart; END;\nFROM one_row |> SELECT c(id => 'one') AS chart".to_string(),
            "In c: Component keys takes the keyboard focus, and reads the keys while component c has it, which takes no focus",
            "c(id => 'one')",
        ),
        (
            format!("{knob}\nCREATE TEMP COMPONENT c() BEGIN FROM one_row |> SELECT knob(1, size => 2) AS chart; END;\nFROM one_row |> SELECT c(id => 'x') AS chart"),
            "In c: Component knob has no parameter `size`",
            "c(id => 'x')",
        ),
    ];
    for (text, message, at) in cases {
        let analysis = pass::analysis(&text);
        let found: Vec<(String, String)> = (analysis.diagnostics.iter())
            .map(|diagnostic| {
                let range = std::ops::Range::<usize>::from(diagnostic.range);
                (diagnostic.message.clone(), text[range].to_string())
            })
            .collect();
        assert_eq!(found, [(message.to_string(), at.to_string())], "{text}");
    }
    // An error of a part of two instances stands once at the call of each.
    let text = format!("{knob}\nCREATE TEMP COMPONENT c() BEGIN FROM one_row |> SELECT knob(1, size => 2) AS chart; END;\nFROM one_row |> SELECT vconcat(c(id => 'x'), c(id => 'y')) AS chart");
    let analysis = pass::analysis(&text);
    assert_eq!(analysis.diagnostics.len(), 2, "{:?}", analysis.diagnostics);
}

#[test]
fn two_instances_keep_the_variables_of_their_private_parts_apart() {
    let text = format!(
        "DECLARE t INT64;\nDECLARE u INT64;\n{KNOB}\n{PANEL}\n\
         FROM one_row |> SELECT vconcat(panel(&t, id => 'p'), panel(&u, id => 'q')) AS chart"
    );
    let analysis = pass::analysis(&text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let mut names: Vec<&str> = (analysis.statements.iter())
        .filter_map(|statement| match &statement.plan {
            StatementPlan::Variable {
                name,
                default: true,
                ..
            } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    names.sort();
    assert_eq!(names, ["p.b.v", "q.b.v", "t", "u"]);
}

/// A module whose public slider and range slider share its private knob, which writes `k` into
/// its target.
const SLIDERS: &str = "MODULE sliders;
CREATE PRIVATE COMPONENT knob(OUT v INT64, k INT64 NOT AGGREGATE)
BEGIN
    SET v = k;
    FROM one_row
    |> SELECT v
    |> AGGREGATE mark_text(x => value(0.5), y => value(0.5), text => CONCAT('knob ', CAST(v AS STRING)), id => 'thumb') AS chart;
END;
CREATE PUBLIC COMPONENT one_knob(OUT v INT64)
BEGIN
    FROM one_row |> SELECT knob(&v, 3) AS chart;
END;
CREATE PUBLIC COMPONENT two_knobs(OUT lo INT64, OUT hi INT64)
BEGIN
    FROM one_row |> SELECT hconcat(knob(&lo, 1, id => 'lo'), knob(&hi, 9, id => 'hi')) AS chart;
END;
";

#[tokio::test]
async fn the_public_components_of_a_module_share_its_private_component() {
    let catalog = pass::catalog().with_module(&["sliders"], SLIDERS);
    let text = "DECLARE a INT64;\nDECLARE lo INT64;\nDECLARE hi INT64;\nIMPORT MODULE sliders;\n\
                FROM one_row |> SELECT vconcat(sliders.one_knob(&a, id => 'one'), sliders.two_knobs(&lo, &hi, id => 'two')) AS chart";
    let batches = pass::run_in(&pass::session(), &catalog, text)
        .await
        .unwrap_or_else(|errors| panic!("{text}: {errors:?}"));
    let charts = charts_of(&batches);
    let tables = tables(&charts[0]).join("\n");
    for shown in ["knob 3", "knob 1", "knob 9"] {
        assert!(tables.contains(shown), "{shown}: {tables}");
    }
    let resolved = charts[0].resolve();
    let ids: Vec<String> = (resolved.tree.layers.iter())
        .map(|layer| layer.identity.name())
        .filter(|name| !name.starts_with("root"))
        .collect();
    assert_eq!(ids, ["one.knob_1.thumb", "two.lo.thumb", "two.hi.thumb"]);
    // The script calls no private component of the module.
    let text = "IMPORT MODULE sliders;\nFROM one_row |> SELECT sliders.knob(k => 1) AS chart";
    let analysis = pass::analysis_in(&catalog, text);
    assert!(
        (analysis.diagnostics.iter()).any(|diagnostic| {
            diagnostic.help.as_deref() == Some("`knob` is private to the module `sliders`")
        }),
        "{:?}",
        analysis.diagnostics
    );
}

#[tokio::test]
async fn a_view_over_the_rows_of_its_call_calls_parts_with_columns_and_values_of_the_rows() {
    // The view of `strip` reads the rows of its call, and gives its part `ends` a column of them
    // and its part `knob` a value of the call.
    let text = format!(
        "{KNOB}
{PANEL}
CREATE TEMP COMPONENT ends(v FLOAT64) BEGIN
    FROM GROUP ROWS |> AGGREGATE mark_text(text => FORMAT('%.0f to %.0f', MIN(v), MAX(v)), id => 'label') AS chart;
END;
CREATE TEMP COMPONENT strip(v FLOAT64) BEGIN
    FROM GROUP ROWS |> AGGREGATE vconcat(ends(v, id => 'e'), knob(k => 4, id => 'k')) AS chart;
END;
FROM penguins |> WHERE body_mass_g IS NOT NULL |> AGGREGATE strip(body_mass_g, id => 's') AS chart"
    );
    let chart = chart(&text).await;
    let tables = tables(&chart).join("\n");
    assert!(tables.contains("2700 to 6300"), "{tables}");
    assert!(tables.contains("| 4 "), "{tables}");
}

#[test]
fn a_guide_part_of_a_guide_is_an_error() {
    let text = "CREATE TEMP COMPONENT tick() BEGIN FROM one_row |> AGGREGATE mark_rule(x => value(0.5), id => 'r') AS chart; END;
CREATE TEMP COMPONENT ruler() BEGIN FROM one_row |> AGGREGATE mark_rule(x => value(0.2), id => 'base', controls => [tick(id => 't')]) AS chart; END;
FROM penguins |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm, controls => [ruler(id => 'g')]) AS chart";
    let analysis = pass::analysis(text);
    let messages: Vec<&str> = (analysis.diagnostics.iter())
        .map(|diagnostic| diagnostic.message.as_str())
        .collect();
    assert_eq!(
        messages,
        ["In ruler: Component tick draws as a control of a plot of a view that draws as a control itself, and a control holds no controls"]
    );
}

#[test]
fn a_call_whose_id_names_an_instance_of_another_component_reports_the_clash() {
    let catalog = pass::catalog().with_module(&["sliders"], SLIDERS);
    let red = label_component("red");
    let cases = [
        (
            format!("DECLARE a INT64;\nIMPORT MODULE sliders;\n{red}\nFROM one_row |> SELECT red('a', id => 'x') AS chart;\nFROM one_row |> SELECT sliders.one_knob(&a, id => 'x') AS chart"),
            "the id `x` names an instance of component red, and this call calls component sliders.one_knob",
            "sliders.one_knob(&a, id => 'x')",
        ),
        (
            format!("DECLARE a INT64;\nIMPORT MODULE sliders;\n{red}\nFROM one_row |> SELECT sliders.one_knob(&a, id => 'x') AS chart;\nFROM one_row |> SELECT red('a', id => 'x') AS chart"),
            "the id `x` names an instance of component sliders.one_knob, and this call calls component red",
            "red('a', id => 'x')",
        ),
        (
            format!("DECLARE a INT64;\nIMPORT MODULE sliders.*;\n{red}\nFROM one_row |> SELECT red('a', id => 'x') AS chart;\nFROM one_row |> SELECT one_knob(&a, id => 'x') AS chart"),
            "the id `x` names an instance of component red, and this call calls component one_knob",
            "one_knob(&a, id => 'x')",
        ),
    ];
    for (text, message, at) in cases {
        let analysis = pass::analysis_in(&catalog, &text);
        let found: Vec<(String, String, Option<String>)> = (analysis.diagnostics.iter())
            .map(|diagnostic| {
                let range = std::ops::Range::<usize>::from(diagnostic.range);
                (
                    diagnostic.message.clone(),
                    text[range].to_string(),
                    diagnostic.help.clone(),
                )
            })
            .collect();
        assert_eq!(found.len(), 1, "{text}: {found:?}");
        assert_eq!(
            (found[0].0.as_str(), found[0].1.as_str()),
            (message, at),
            "{text}"
        );
        assert!(
            found[0]
                .2
                .as_deref()
                .is_some_and(|help| help.contains("cells of a file")),
            "{found:?}"
        );
    }
}

/// A component whose view holds two private parts that brush `sel` over the rows that `filter`
/// keeps, one part with its own id and one with a generated id, and a script statement that
/// reads the rows that `script_filter` keeps.
fn brushed_pair(filter: &str, script_filter: &str) -> String {
    format!(
        "DECLARE f SELECTION;\n{BRUSH_HISTOGRAM}\n\
         CREATE TEMP COMPONENT pair(INOUT sel SELECTION) BEGIN\n\
             FROM penguins |> WHERE {filter} |> AGGREGATE vconcat(brush_histogram(&sel, body_mass_g, id => 'a'), brush_histogram(&sel, body_mass_g)) AS chart;\n\
         END;\n\
         FROM one_row |> SELECT pair(&f, id => 'p') AS controls;\n\
         FROM penguins |> WHERE {script_filter} |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm) AS chart"
    )
}

/// The plan of the query of the statement `index` of `text`, which names the marks whose clauses
/// its reads of a selection skip.
fn query_plan(text: &str, index: usize) -> String {
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{text}: {:?}",
        analysis.diagnostics
    );
    match &analysis.statements[index].plan {
        StatementPlan::Query(plan) => plan.display_indent().to_string(),
        _ => panic!("statement {index} is a query"),
    }
}

#[tokio::test]
async fn exclude_of_an_instance_skips_the_clauses_of_the_marks_of_its_private_parts() {
    // The marks of the parts own their clauses by these ids.
    let text = format!(
        "DECLARE f SELECTION;\n{BRUSH_HISTOGRAM}\n\
         CREATE TEMP COMPONENT pair(INOUT sel SELECTION) BEGIN\n\
             FROM penguins |> AGGREGATE vconcat(brush_histogram(&sel, body_mass_g, id => 'a'), brush_histogram(&sel, body_mass_g)) AS chart;\n\
         END;\n\
         FROM one_row |> SELECT pair(&f, id => 'p') AS chart"
    );
    let chart = chart(&text).await;
    let resolved = chart.resolve();
    let ids: Vec<String> = (resolved.tree.layers.iter())
        .filter_map(|layer| layer.identity.given_id().map(String::from))
        .collect();
    assert_eq!(ids, ["p.a.bars", "p.brush_histogram_1.bars"]);
    // In the script, the id of the instance names every mark of its parts.
    let plan = query_plan(&brushed_pair("TRUE", "selected(f, exclude => 'p')"), 1);
    for id in ["p.a.bars", "p.brush_histogram_1.bars"] {
        assert!(plan.contains(id), "{id}: {plan}");
    }
    // In the body, the local id of a part names the marks of the part.
    let plan = query_plan(&brushed_pair("selected(sel, exclude => 'a')", "TRUE"), 0);
    assert!(plan.contains("p.a.bars"), "{plan}");
    assert!(!plan.contains("p.brush_histogram_1.bars"), "{plan}");
}

/// The body of a component `counter(OUT n INT64)` that counts the events through a window over
/// every event, a query that does not run incrementally, and shows the count.
const WINDOWED_BODY: &str = "
    SET n = (
        FROM avenger.events
        |> EXTEND COUNT(*) OVER (ORDER BY seq ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) AS seen
        |> AGGREGATE MAX(seen)
    );
    FROM one_row
    |> SELECT n
    |> AGGREGATE mark_text(x => value(0.5), y => value(0.5), text => CAST(n AS STRING), id => 'label') AS chart;
";

#[test]
fn a_warning_of_a_read_of_the_events_in_a_body_of_a_module_stands_at_the_call() {
    let module = format!(
        "MODULE windowed;\nCREATE PUBLIC COMPONENT counter(OUT n INT64) BEGIN{WINDOWED_BODY}END;"
    );
    let catalog = pass::catalog().with_module(&["windowed"], &module);
    let text = "DECLARE n INT64;\nIMPORT MODULE windowed;\nFROM one_row |> SELECT windowed.counter(&n, id => 'c') AS chart";
    let analysis = pass::analysis_in(&catalog, text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let warnings: Vec<(String, String)> = (analysis.warnings.iter())
        .map(|warning| {
            let range = std::ops::Range::<usize>::from(warning.range);
            (warning.message.clone(), text[range].to_string())
        })
        .collect();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].0.starts_with(
            "In counter: A query of this read of avenger.events does not run incrementally"
        ),
        "{warnings:?}"
    );
    assert_eq!(warnings[0].1, "windowed.counter(&n, id => 'c')");
    // A component of the script and a function warn at their calls too, as their errors stand.
    let cases = [
        (
            format!("DECLARE n INT64;\nCREATE TEMP COMPONENT counter(OUT n INT64) BEGIN{WINDOWED_BODY}END;\nFROM one_row |> SELECT counter(&n, id => 'c') AS chart"),
            "In counter: ",
            "counter(&n, id => 'c')",
        ),
        (
            "CREATE TEMP FUNCTION seen() AS ((FROM avenger.events |> EXTEND COUNT(*) OVER (ORDER BY seq ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) AS seen |> AGGREGATE MAX(seen)));\nFROM one_row |> SELECT seen() AS n".to_string(),
            "In seen: ",
            "seen()",
        ),
    ];
    for (text, prefix, at) in cases {
        let analysis = pass::analysis(&text);
        assert!(
            analysis.diagnostics.is_empty(),
            "{text}: {:?}",
            analysis.diagnostics
        );
        let warnings: Vec<(String, String)> = (analysis.warnings.iter())
            .map(|warning| {
                let range = std::ops::Range::<usize>::from(warning.range);
                (warning.message.clone(), text[range].to_string())
            })
            .collect();
        assert_eq!(warnings.len(), 1, "{text}: {warnings:?}");
        assert!(warnings[0].0.starts_with(prefix), "{warnings:?}");
        assert_eq!(warnings[0].1, at, "{text}");
    }
}

#[test]
fn a_read_of_the_new_events_in_a_view_of_a_module_is_an_error_at_the_call() {
    // Only a statement with a schedule reads avenger.new_events.
    let module = "MODULE fresh;\nCREATE PUBLIC COMPONENT fresh() BEGIN FROM avenger.new_events |> AGGREGATE mark_text(x => value(0.5), y => value(0.5), text => CAST(COUNT(*) AS STRING), id => 't') AS chart; END;";
    let catalog = pass::catalog().with_module(&["fresh"], module);
    let text = "IMPORT MODULE fresh;\nFROM one_row |> SELECT fresh.fresh(id => 'f') AS chart";
    let analysis = pass::analysis_in(&catalog, text);
    let errors: Vec<String> = (analysis.diagnostics.iter())
        .map(|diagnostic| text[std::ops::Range::<usize>::from(diagnostic.range)].to_string())
        .collect();
    assert_eq!(
        errors,
        ["fresh.fresh(id => 'f')"],
        "{:?}",
        analysis.diagnostics
    );
}

#[test]
fn two_writers_of_one_target_in_the_view_of_a_component_are_an_error() {
    let twin = |view: &str, body: &str| {
        format!(
            "DECLARE t INT64;\n{KNOB}\nCREATE TEMP COMPONENT twin(OUT total INT64) BEGIN {body}FROM one_row |> SELECT {view} AS chart; END;\nFROM one_row |> SELECT twin(&t, id => 'p') AS chart"
        )
    };
    let cases = [
        // Two parts write the parent's target.
        (
            twin("hconcat(knob(&total, 5, id => 'a'), knob(&total, 7, id => 'b'))", ""),
            "In twin: the instances `a` and `b` write `total`, and one writer sets a variable: give this call a variable of its own, or the `id` of the other call, as `id => 'a'`, so the two calls show one instance",
        ),
        // The parent sets its target in its body and passes it to a part.
        (
            twin("knob(&total, 5, id => 'a')", "SET total = 1; "),
            "In twin: the instance `a` writes `total`, which the body of component twin sets too, and one writer sets a variable: give the instance a variable of its own",
        ),
        // A widget of the parent's view sets the target that a part writes.
        (
            "DECLARE t INT64 DEFAULT 0;\nCREATE TEMP COMPONENT nudge(INOUT v INT64) BEGIN SET v = 5; FROM one_row |> SELECT v |> AGGREGATE mark_text(x => value(0.5), y => value(0.5), text => CAST(v AS STRING), id => 'thumb') AS chart; END;\nCREATE TEMP COMPONENT twin(INOUT total INT64) BEGIN FROM one_row |> AGGREGATE hconcat(nudge(&total, id => 'a'), slider(&total, domain => [0, 10], id => 's')) AS chart; END;\nFROM one_row |> SELECT twin(&t, id => 'p') AS chart".to_string(),
            "In twin: the widget `s` sets `total`, and the instance `a` writes it, and one writer sets a variable: give the instance a variable of its own",
        ),
    ];
    for (text, message) in cases {
        let analysis = pass::analysis(&text);
        let found: Vec<(String, String)> = (analysis.diagnostics.iter())
            .map(|diagnostic| {
                let range = std::ops::Range::<usize>::from(diagnostic.range);
                (diagnostic.message.clone(), text[range].to_string())
            })
            .collect();
        assert_eq!(
            found,
            [(message.to_string(), "twin(&t, id => 'p')".to_string())],
            "{text}"
        );
    }
    // One part that writes the target, with the parent passing it through, is one writer.
    let text = twin(
        "hconcat(knob(&total, 5, id => 'a'), knob(k => 7, id => 'b'))",
        "",
    );
    assert!(pass::analysis(&text).diagnostics.is_empty(), "{text}");
}

#[test]
fn a_default_of_a_variable_that_a_parent_passes_to_an_out_target_of_a_part_is_an_error() {
    let text = format!(
        "DECLARE t INT64 DEFAULT 0;\n{KNOB}\nCREATE TEMP COMPONENT twin(INOUT total INT64) BEGIN FROM one_row |> SELECT knob(&total, 5, id => 'a') AS chart; END;\nFROM one_row |> SELECT twin(&t, id => 'p') AS chart"
    );
    let analysis = pass::analysis(&text);
    let found: Vec<(String, Option<String>, String)> = (analysis.diagnostics.iter())
        .map(|diagnostic| {
            let range = std::ops::Range::<usize>::from(diagnostic.range);
            (
                diagnostic.message.clone(),
                diagnostic.help.clone(),
                text[range].to_string(),
            )
        })
        .collect();
    assert_eq!(
        found,
        [(
            "In twin: `total` is the OUT target `v` of the instance `a`, which writes its value, and the DECLARE of `t`, which `total` binds, has a DEFAULT".to_string(),
            Some("remove the DEFAULT of `t`, or make `v` of component knob INOUT, which starts from it".to_string()),
            "twin(&t, id => 'p')".to_string(),
        )]
    );
    // A target of another type is named as the view of the parent names it.
    let text = format!(
        "DECLARE t STRING;\n{KNOB}\nCREATE TEMP COMPONENT twin(OUT total ANY TYPE) BEGIN FROM one_row |> SELECT knob(&total, 5, id => 'a') AS chart; END;\nFROM one_row |> SELECT twin(&t, id => 'p') AS chart"
    );
    let messages: Vec<String> = (pass::analysis(&text).diagnostics.iter())
        .map(|diagnostic| diagnostic.message.clone())
        .collect();
    assert_eq!(
        messages,
        ["In twin: The target `v` of component knob is INT64, and `total` is STRING"]
    );
}

#[tokio::test]
async fn a_facet_of_the_charts_of_rows_that_show_one_instance_is_an_error() {
    // A call over the rows of a query without groups, as `EXTEND`, shows one instance in the
    // chart of each row, which a facet would lay out in each panel.
    let text = format!(
        "DECLARE t INT64;\n{KNOB}\n\
         FROM penguins\n\
         |> AGGREGATE COUNT(*) AS n GROUP BY species\n\
         |> EXTEND knob(&t, 1, id => 'one') AS chart\n\
         |> AGGREGATE facet_wrap(chart, species) AS chart"
    );
    assert!(pass::errors(&text).is_empty());
    let errors = pass::run(&text).await.expect_err("a facet of one instance");
    assert!(
        errors.iter().any(|error| error.contains(
            "show the one instance `one` of a component, whose state is the same in each"
        )),
        "{errors:?}"
    );
}

#[test]
fn a_call_of_a_tool_in_an_aggregate_with_group_by_is_an_error() {
    let text = format!(
        "DECLARE n INT64;\n{MARKER}\n\
         FROM penguins\n\
         |> AGGREGATE mark_symbol(x => body_mass_g, y => flipper_length_mm, tools => [marker(&n, 4000, id => 'far')]) AS chart GROUP BY species"
    );
    let errors = pass::errors(&text);
    assert_eq!(
        errors,
        [(
            "Tool marker has one instance with one state, so a call in an `AGGREGATE` with `GROUP BY` would show that one instance in the chart of each group".to_string(),
            "marker(&n, 4000, id => 'far')".to_string(),
        )]
    );
}

#[tokio::test]
async fn a_script_calls_the_public_tool_of_a_module_in_tools_array() {
    let module = "MODULE overlays;
CREATE PRIVATE TOOL inner_line(spot FLOAT64 NOT AGGREGATE)
BEGIN
    FROM one_row |> AGGREGATE mark_rule(x => spot, id => 'rule') AS chart;
END;
CREATE PUBLIC TOOL guide_line(spot FLOAT64 NOT AGGREGATE)
BEGIN
    FROM one_row |> AGGREGATE mark_rule(x => spot, id => 'rule') AS chart;
END;
";
    let catalog = pass::catalog().with_module(&["overlays"], module);
    for text in [
        "IMPORT MODULE overlays;\n\
         FROM penguins |> AGGREGATE mark_symbol(x => body_mass_g, y => flipper_length_mm, id => 'dots', tools => [navigate(), overlays.guide_line(4000, id => 'mark')]) AS chart",
        "IMPORT MODULE overlays.*;\n\
         FROM penguins |> AGGREGATE layer(mark_symbol(x => body_mass_g, y => flipper_length_mm, id => 'dots'), tools => [guide_line(4000, id => 'mark')]) AS chart",
    ] {
        let batches = pass::run_in(&pass::session(), &catalog, text)
            .await
            .unwrap_or_else(|errors| panic!("{text}: {errors:?}"));
        let charts = charts_of(&batches);
        let resolved = charts[0].resolve();
        let layers: Vec<(String, usize, bool)> = (resolved.tree.layers.iter())
            .map(|layer| {
                (
                    layer.identity.name(),
                    layer.plot,
                    layer.layer.fits_no_scale(),
                )
            })
            .collect();
        assert_eq!(
            layers,
            [
                ("dots".to_string(), 0, false),
                ("mark.rule".to_string(), 0, true),
            ],
            "{text}"
        );
    }
    // Private tool is not callable from importing script.
    let text = "IMPORT MODULE overlays;\n\
                FROM penguins |> AGGREGATE mark_symbol(x => body_mass_g, y => flipper_length_mm, tools => [overlays.inner_line(4000)]) AS chart";
    let analysis = pass::analysis_in(&catalog, text);
    assert!(
        (analysis.diagnostics.iter()).any(|diagnostic| {
            diagnostic.help.as_deref() == Some("`inner_line` is private to the module `overlays`")
        }),
        "{:?}",
        analysis.diagnostics
    );
}
