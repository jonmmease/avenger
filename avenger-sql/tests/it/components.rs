//! Components: the checks of their definitions and their calls, and their instances, whose
//! bodies run as statements of the script above their calls and whose views take the place of
//! the calls.

use crate::pass;

use avenger_chart::{charts_from_arrow, Chart, Decode};
use avenger_sql::analysis::StatementPlan;
use datafusion::arrow::util::pretty::pretty_format_batches;

/// A button that counts its clicks into its target, and shows the count.
const CLICK_COUNTER: &str = "CREATE COMPONENT click_counter(
    OUT n_clicks STREAM (value INT64) DEFAULT NULL,
    color STRING DEFAULT 'steelblue' NOT AGGREGATE,
)
BEGIN
    DECLARE count INT64 DEFAULT 0;
    SET count = (
        FROM STREAM_NEW(avenger.events)
        |> WHERE event.type = 'click' AND event.mark_id = 'button'
        |> AGGREGATE COUNT(*)
    );
    INSERT INTO n_clicks
    FROM STREAM_NEW(avenger.events)
    |> WHERE event.type = 'click' AND event.mark_id = 'button'
    |> AGGREGATE COUNT(*) AS value;
    FROM one_row
    |> SELECT count AS n, color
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
        "DECLARE clicks INT64 WITH STREAM;\n{CLICK_COUNTER}\n\
         FROM UNNEST([1.0, 2.0, 3.0]) AS v\n\
         |> AGGREGATE vconcat(click_counter(&clicks, id => 'counter'), mark_bar(x => v, y => v)) AS chart"
    );
    let analysis = pass::analysis(&text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    // The body's INSERT writes the caller's stream before its reducer, and all run before the query.
    let plans: Vec<String> = (analysis.statements.iter())
        .map(|statement| match &statement.plan {
            StatementPlan::Variable { name, default, .. } => format!("{name} {default}"),
            StatementPlan::Insert { target, .. } => format!("insert {target}"),
            StatementPlan::Query(_) => "query".to_string(),
            _ => "other".to_string(),
        })
        .collect();
    let insert_pos = plans.iter().position(|p| p == "insert clicks").unwrap();
    let reduce_pos = plans.iter().position(|p| p == "clicks false").unwrap();
    let query_pos = plans.iter().position(|p| p == "query").unwrap();
    assert!(
        insert_pos < reduce_pos && reduce_pos < query_pos,
        "{plans:?}"
    );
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
    assert_eq!(names, ["click_counter_1.count", "click_counter_1.count"]);
    assert!(
        !analysis
            .statements
            .iter()
            .any(|s| matches!(s.plan, StatementPlan::Insert { .. })),
        "{:?}",
        analysis.statements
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
        format!(
            "DECLARE clicks INT64 WITH STREAM;\nDECLARE label STRING WITH STREAM;\n{CLICK_COUNTER}\nFROM one_row |> SELECT {call} AS chart"
        )
    };
    let cases: Vec<(String, &str, &str)> = vec![
        (
            counter("click_counter(&clicks, id => 'one', ID => 'two')"),
            "The call gives `id` twice",
            "ID => 'two'",
        ),
        (
            counter("click_counter(&clicks, orient => 'top', Orient => 'left')"),
            "The call gives `orient` twice",
            "Orient => 'left'",
        ),
        (
            counter("click_counter(&clicks, classes => [], CLASSES => NULL)"),
            "The call gives `classes` twice",
            "CLASSES => NULL",
        ),
        (
            counter("click_counter(clicks)"),
            "`clicks` is the target that component click_counter writes, and a call marks what it writes with `&`",
            "clicks",
        ),
        (
            counter("click_counter(&label)"),
            "OUT stream `n_clicks` writes INT64 to column `value`, which cannot widen losslessly to STRING",
            "label",
        ),
        (
            counter("click_counter(&nope)"),
            "No writable stream named `nope` exists in this scope",
            "nope",
        ),
        (
            counter("click_counter(&clicks, size => 2)"),
            "Component click_counter has no parameter `size`",
            "size => 2",
        ),
        (
            counter("click_counter(&clicks, color => (FROM STREAM_NEW(avenger.events) |> AGGREGATE CAST(COUNT(*) AS STRING)))"),
            "`color` of component click_counter is NOT AGGREGATE and cannot contain STREAM_NEW or STREAM_REDUCE",
            "STREAM_NEW(avenger.events)",
        ),
        (
            format!("DECLARE clicks INT64 DEFAULT 0;\n{CLICK_COUNTER}\nFROM one_row |> SELECT click_counter(&clicks) AS chart"),
            "Variable `clicks` is not a writable stream",
            "clicks",
        ),
        (
            "DECLARE shown BOOL WITH STREAM;\nCREATE COMPONENT toggle(OUT state STREAM (value BOOL)) BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;\nFROM one_row |> SELECT toggle() AS chart".to_string(),
            "Component toggle requires OUT stream argument `state`, as `&stream_name`",
            "toggle()",
        ),
        (
            "DECLARE shown INT64 DEFAULT 1;\nCREATE COMPONENT peek() BEGIN FROM one_row |> AGGREGATE mark_text(text => CAST(shown AS STRING)) AS chart; END;\nFROM one_row |> SELECT peek() AS chart".to_string(),
            "In peek: Unrecognized name: shown",
            "peek()",
        ),
        (
            "CREATE COMPONENT picked(brush SELECTION) BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END".to_string(),
            "a selection target is INOUT, since the caller's selection holds its clauses",
            "brush SELECTION",
        ),
        (
            "DECLARE n INT64;\nCREATE COMPONENT picked(INOUT brush SELECTION) BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;\nFROM one_row |> SELECT picked(&n) AS chart".to_string(),
            "the target `brush` of component picked is a selection, as `&name` after `DECLARE name SELECTION`",
            "n",
        ),
        (
            "CREATE COMPONENT picked() BEGIN DECLARE own SELECTION; FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;\nFROM one_row |> SELECT picked() AS chart".to_string(),
            "In picked: a component's body declares no SELECTION: its tools and SET statements write a selection of the caller, through a target",
            "picked()",
        ),
        (
            "CREATE FUNCTION f(brush SELECTION) AS (1)".to_string(),
            "`SELECTION` is not a type of avenger-sql",
            "SELECTION",
        ),
        (
            "CREATE COMPONENT words() BEGIN FROM one_row |> SELECT 'x' AS label; END;\nFROM one_row |> SELECT words() AS chart".to_string(),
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
            "The instance ID `one` is already declared in this scope",
            "click_counter(&clicks, id => 'one')",
        ),
        (
            format!("CREATE STREAM ro AS (FROM avenger.events |> SELECT 1 AS value);\n{CLICK_COUNTER}\nFROM one_row |> SELECT click_counter(&ro, id => 'one') AS chart"),
            "Stream `ro` is read-only; OUT stream `n_clicks` requires a writable stream",
            "ro",
        ),
        (
            format!("DECLARE clicks INT64 WITH STREAM;\n{CLICK_COUNTER}\nSET clicks = 3;\nFROM one_row |> SELECT click_counter(&clicks) AS chart"),
            "Variable `clicks` is declared WITH STREAM and cannot be assigned by SET",
            "clicks",
        ),
        (
            format!("DECLARE clicks INT64 WITH STREAM;\n{CLICK_COUNTER}\nFROM one_row |> SELECT click_counter(&clicks, id => 'one') AS chart;\nFROM one_row |> SELECT click_counter(id => 'one') AS chart"),
            "The instance ID `one` is already declared in this scope",
            "click_counter(id => 'one')",
        ),
        (
            format!("DECLARE p STRING WITH STREAM;\nDECLARE q STRING;\n{PICKER}\nSET q = (FROM STREAM_NEW(avenger.events) |> SELECT keys.dots.k |> LIMIT 1);\nFROM one_row |> SELECT picker(&p, id => 'one') AS chart"),
            "The mark `dots` is of the view of the instance `one` of the component picker, and the script reads no field of a mark of an instance: read it in the body of picker, and give the script what it needs through a target",
            "dots",
        ),
        (
            "CREATE COMPONENT tabled() BEGIN CREATE TABLE t OPTIONS (every = INTERVAL 1 SECOND) AS (FROM UNNEST([1]) AS x); FROM t |> AGGREGATE mark_bar(x => x, y => x) AS chart; END".to_string(),
            "A private table with a schedule needs a column list for its previous rows",
            "CREATE TABLE t OPTIONS (every = INTERVAL 1 SECOND) AS (FROM UNNEST([1]) AS x)",
        ),
        (
            "CREATE COMPONENT c() OPTIONS (placement = 'guide') BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END".to_string(),
            "a component takes no `placement` option",
            "placement = 'guide'",
        ),
        (
            "CREATE COMPONENT c() OPTIONS (placement = 'plot') BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END".to_string(),
            "a component takes no `placement` option",
            "placement = 'plot'",
        ),
        (
            "CREATE COMPONENT c() OPTIONS (orient = 'left', ORIENT = 'right') BEGIN FROM one_row |> SELECT text_box('test') AS chart; END".to_string(),
            "The definition gives `orient` twice",
            "ORIENT = 'right'",
        ),
        (
            "CREATE TOOL t() OPTIONS (orient = 'bogus') BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END".to_string(),
            "a tool draws over the plot, so it takes no `orient`",
            "orient = 'bogus'",
        ),
        (
            "CREATE TOOL t() BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END; FROM one_row |> AGGREGATE mark_symbol(x => 1, tools => [t(orient => 'left')]) AS chart".to_string(),
            "Tool t draws over the plot, so its call takes no `orient`",
            "orient => 'left'",
        ),
        (
            "CREATE TOOL t() BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;\nFROM one_row |> SELECT t() AS chart".to_string(),
            "Tool t draws over a plot, so a call goes in `tools => [...]` of a mark or a `layer`",
            "t()",
        ),
        (
            format!("DECLARE clicks INT64 WITH STREAM;\n{CLICK_COUNTER}\nFROM one_row |> AGGREGATE layer(mark_text(text => 'x'), click_counter(&clicks)) AS chart"),
            "Component click_counter draws in a cell of its own or in `controls => [...]` of a mark or a `layer`, not as a positional argument of `layer`",
            "click_counter(&clicks)",
        ),
        (
            format!("DECLARE clicks INT64 WITH STREAM;\n{CLICK_COUNTER}\nFROM one_row |> AGGREGATE mark_text(text => 'x', tools => [click_counter(&clicks)]) AS chart"),
            "Component click_counter is a component, not a tool, so it does not go in `tools => [...]`",
            "click_counter(&clicks)",
        ),
        (
            "CREATE COMPONENT doubled() BEGIN CREATE FUNCTION twice(v INT64) AS (v * 2); FROM one_row |> AGGREGATE mark_text(text => CAST(twice(2) AS STRING)) AS chart; END".to_string(),
            "avenger-sql takes no temporary function in the body of a component yet",
            "CREATE FUNCTION twice(v INT64) AS (v * 2)",
        ),
        (
            format!("DECLARE clicks INT64 WITH STREAM;\n{CLICK_COUNTER}\nFROM one_row |> SELECT click_counter(&clicks, color => 'red', id => 'one') AS chart;\nFROM one_row |> SELECT click_counter(&clicks, color => 'blue', id => 'one') AS chart"),
            "The instance ID `one` is already declared in this scope",
            "click_counter(&clicks, color => 'blue', id => 'one')",
        ),
        (
            "CREATE TOOL t() BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;\nFROM one_row |> AGGREGATE mark_text(text => 'a', tools => [t()], tools => [navigate()]) AS chart".to_string(),
            "Duplicate named argument: tools",
            "tools => [navigate()]",
        ),
        (
            "FROM one_row |> AGGREGATE mark_text(text => 'a', tools => [mark_rule(x => 1)]) AS chart".to_string(),
            "`mark_rule(...)` is a mark or composition, not a tool, so it does not go in `tools => [...]`",
            "mark_rule(x => 1)",
        ),
        (
            "IMPORT MODULE avenger.tools.*;\nFROM one_row |> AGGREGATE layer(tools => [navigate()]) AS chart".to_string(),
            "a `layer` with only `tools` or `controls` has no plot that holds them",
            "layer(tools => [navigate()])",
        ),
        (
            "FROM one_row |> AGGREGATE layer(controls => []) AS chart".to_string(),
            "a `layer` with only `tools` or `controls` has no plot that holds them",
            "layer(controls => [])",
        ),
    ];
    for (text, message, at) in cases {
        let errors = pass::errors(&text);
        let errors: Vec<(&str, &str)> = (errors.iter())
            .map(|(m, a)| (m.as_str(), a.as_str()))
            .collect();
        assert_eq!(errors, [(message, at)], "{text}");
    }
    // Multiple instances and grouped panels can share a writable OUT stream,
    // and NOT AGGREGATE parameters accept general scalar expressions.
    for valid in [
        counter("click_counter(&clicks, color => upper('red'))"),
        counter("vconcat(click_counter(&clicks, id => 'one'), click_counter(&clicks, id => 'two'))"),
        format!("DECLARE clicks INT64 WITH STREAM;\n{CLICK_COUNTER}\nFROM penguins |> AGGREGATE mark_symbol(x => body_mass_g, controls => [click_counter(&clicks)]) AS chart GROUP BY species"),
        "FROM one_row |> SELECT later() AS chart;\nCREATE COMPONENT later() BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END".to_string(),
    ] {
        assert_eq!(pass::errors(&valid), [], "{valid}");
    }
}

#[test]
fn two_instances_with_variables_of_their_own_run_their_bodies_one_after_the_other() {
    let text = format!(
        "DECLARE a INT64 WITH STREAM;\nDECLARE b INT64 WITH STREAM;\n{CLICK_COUNTER}\n\
         FROM one_row\n\
         |> SELECT vconcat(click_counter(&a, id => 'first'), click_counter(&b, id => 'second')) AS chart"
    );
    let analysis = pass::analysis(&text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    // Both instances insert into their respective streams before their reducers and the query.
    let plans: Vec<String> = (analysis.statements.iter())
        .map(|statement| match &statement.plan {
            StatementPlan::Variable { name, default, .. } => format!("{name} {default}"),
            StatementPlan::Insert { target, .. } => format!("insert {target}"),
            StatementPlan::Query(_) => "query".to_string(),
            _ => "other".to_string(),
        })
        .collect();
    for expected in [
        "a true", "b true", "insert a", "insert b", "a false", "b false", "query",
    ] {
        assert!(
            plans.contains(&expected.to_string()),
            "{expected}: {plans:?}"
        );
    }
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
        "DECLARE a INT64 WITH STREAM;\nDECLARE b INT64 WITH STREAM;\n{CLICK_COUNTER}\n\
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

#[test]
fn identical_declarations_still_conflict() {
    let call = "click_counter(&a, id => 'counter')";
    let text = format!(
        "DECLARE a INT64 WITH STREAM; {CLICK_COUNTER} FROM one_row |> SELECT {call} AS first; FROM one_row |> SELECT {call} AS second"
    );
    let analysis = pass::analysis(&text);
    let error = analysis
        .diagnostics
        .iter()
        .find(|d| d.message.contains("already declared"))
        .expect("second declaration");
    assert_eq!(usize::from(error.range.start()), text.rfind(call).unwrap());
    assert!(error.help.as_ref().unwrap().contains("first"));
}

#[test]
fn tool_ids_are_unique_across_statements_ignoring_case() {
    let text =
        "CREATE TOOL t() BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;
    FROM one_row |> AGGREGATE mark_text(text => 'a', tools => [t(id => 'Inspect')]) AS chart;
    FROM one_row |> AGGREGATE mark_text(text => 'b', tools => [t(id => 'inspect')]) AS chart";
    let analysis = pass::analysis(text);
    assert!(
        analysis
            .diagnostics
            .iter()
            .any(|d| d.message.contains("already declared")
                && usize::from(d.range.start()) == text.rfind("t(id").unwrap()),
        "{:?}",
        analysis.diagnostics
    );
}

#[test]
fn widgets_and_components_share_a_control_id_scope() {
    let widget = "FROM one_row |> SELECT text_input(&n, id=>'pick') AS chart";
    let component = "FROM one_row |> SELECT label_control(id=>'Pick') AS chart";
    for (first, second) in [(widget, component), (component, widget)] {
        let text = format!(
            "DECLARE n STRING DEFAULT ''; IMPORT MODULE avenger.controls.text_input;
            CREATE COMPONENT label_control() BEGIN
            FROM one_row |> AGGREGATE mark_text(text=>'label') AS chart; END;
            {first}; {second}"
        );
        let errors = pass::errors(&text);
        assert!(
            errors.iter().any(|(m, _)| m.contains("already declared")),
            "{errors:?}"
        );
    }
}

#[test]
fn a_widget_of_a_view_writes_the_target_of_its_instance() {
    let text = "DECLARE query STRING DEFAULT 'a' WITH STREAM;
IMPORT MODULE avenger.controls.text_input;
CREATE COMPONENT search_box(s STRING NOT AGGREGATE, OUT on_input STREAM (value STRING)) BEGIN
    FROM one_row |> SELECT text_input(s, &on_input) AS chart;
END;
FROM one_row |> SELECT search_box(query, &query) AS chart";
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    // A component of the view of a part of an instance writes the target of the instance.
    let text = "DECLARE query STRING DEFAULT 'a' WITH STREAM;
IMPORT MODULE avenger.controls.text_input;
CREATE COMPONENT search_box(s STRING NOT AGGREGATE, OUT on_input STREAM (value STRING)) BEGIN
    FROM one_row |> SELECT text_input(s, &on_input) AS chart;
END;
CREATE COMPONENT panel(s STRING NOT AGGREGATE, OUT on_input STREAM (value STRING)) BEGIN
    FROM one_row |> SELECT search_box(s, &on_input, id => 'a') AS chart;
END;
FROM one_row |> SELECT panel(query, &query) AS chart";
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
}

/// A component whose body reads the key of the latest click on the marks of its view.
const PICKER: &str = "CREATE COMPONENT picker(OUT picked STREAM (value STRING)) BEGIN
    INSERT INTO picked
    FROM STREAM_NEW(avenger.events)
    |> WHERE event.type = 'click' AND event.mark_id = 'dots'
    |> ORDER BY seq DESC
    |> LIMIT 1
    |> SELECT keys.dots.k AS value;
    FROM UNNEST(['x', 'y']) AS k
    |> AGGREGATE mark_symbol(x => k, y => k, id => 'dots', keys => ['k']) AS chart;
END;";

#[tokio::test]
async fn a_body_reads_the_fields_of_the_marks_of_its_view_by_their_own_ids() {
    let text = format!(
        "DECLARE a STRING WITH STREAM;\nDECLARE b STRING WITH STREAM;\n{PICKER}\n\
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
    let text = "DECLARE a INT64 WITH STREAM;
DECLARE b INT64 WITH STREAM;
CREATE COMPONENT timer(OUT last STREAM (value INT64)) BEGIN
    DECLARE t INT64 DEFAULT 0;
    SET t = avenger.previous.t + 1 OPTIONS (every = 1000);
    INSERT INTO last
    FROM STREAM_NEW(STREAM_CHANGES(t))
    |> ORDER BY seq DESC
    |> LIMIT 1
    |> SELECT value;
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
    let mut changes: Vec<String> = (analysis.statements.iter())
        .filter_map(|s| match &s.plan {
            StatementPlan::Changes { target, .. } => Some(target.clone()),
            _ => None,
        })
        .collect();
    changes.sort();
    assert_eq!(changes.len(), 2, "{changes:?}");
    assert!(changes[0].contains("one.t"), "{changes:?}");
    assert!(changes[1].contains("two.t"), "{changes:?}");
    chart(text).await;
}

#[tokio::test]
async fn the_widgets_of_two_instances_have_ids_of_their_own() {
    let text = "DECLARE x STRING DEFAULT 'a' WITH STREAM;
DECLARE y STRING DEFAULT 'b' WITH STREAM;
IMPORT MODULE avenger.controls.text_input;
CREATE COMPONENT search_box(s STRING NOT AGGREGATE, OUT on_input STREAM (value STRING)) BEGIN
    FROM one_row |> SELECT text_input(s, &on_input, id => 'knob') AS chart;
END;
FROM one_row |> SELECT vconcat(search_box(x, &x, id => 'one'), search_box(y, &y, id => 'two')) AS chart";
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let chart = chart(text).await;
    let resolved = chart.resolve();
    let ids: Vec<String> = resolved
        .tree
        .boxes
        .iter()
        .filter(|b| matches!(b.node, avenger_chart::proto::node::Node::Layout(l) if l.text_input.is_some()))
        .filter_map(|b| b.action_owner(&resolved.tree).map(|o| o.id))
        .collect();
    assert_eq!(ids, ["one.knob.editor", "two.knob.editor"]);
}

/// A strip of the values of a column of the rows of the call, whose clicks count into its
/// target, and which shows the count.
const STRIP: &str = "CREATE COMPONENT strip(
    OUT n_clicks STREAM (value INT64),
    v FLOAT64,
    color STRING DEFAULT 'steelblue' NOT AGGREGATE,
)
BEGIN
    DECLARE count INT64 DEFAULT 0;
    SET count = (
        FROM STREAM_NEW(avenger.events)
        |> WHERE event.type = 'click' AND event.mark_id = 'dots'
        |> AGGREGATE COUNT(*)
    );
    INSERT INTO n_clicks
    FROM STREAM_NEW(avenger.events)
    |> WHERE event.type = 'click' AND event.mark_id = 'dots'
    |> AGGREGATE COUNT(*) AS value;
    FROM GROUP ROWS
    |> AGGREGATE layer(
        mark_symbol(x => v, y => value(0.5), fill => value(color), id => 'dots'),
        mark_text(x => value(0.5), y => value(0.9), text => CAST(count AS STRING), id => 'count'),
    ) AS chart;
END;";

#[tokio::test]
async fn the_view_of_a_component_reads_the_rows_of_its_call() {
    let bare = format!(
        "DECLARE a INT64 WITH STREAM;\n{STRIP}\nFROM penguins |> AGGREGATE strip(&a, body_mass_g, id => 'mass') AS chart"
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
        "DECLARE a INT64 WITH STREAM;\nDECLARE b INT64 WITH STREAM;\n{STRIP}\n\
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

#[tokio::test]
async fn omitted_row_arguments_supply_null_on_each_input_row() {
    for (generics, ty) in [("", "INT64"), ("<T>", "T")] {
        let script = format!(
            "DECLARE result INT64 WITH STREAM;
             CREATE COMPONENT count_missing{generics}(n {ty} NOT AGGREGATE, OUT on_change STREAM (value {ty}), k INT64, v {ty} DEFAULT NULL)
             BEGIN
               INSERT INTO on_change FROM GROUP ROWS |> WHERE v IS NULL |> AGGREGATE COUNT(*) AS value;
               FROM one_row |> SELECT text_box(CAST(n AS STRING)) AS chart;
             END;
             FROM UNNEST([1, 2, 3]) AS i |> AGGREGATE count_missing(result, &result, i) AS chart;
             FROM one_row |> SELECT result"
        );
        let result = pass::table_text(&script).await;
        assert!(result.contains("| 3 "), "{result}");
    }
}

#[test]
fn fitted_controls_require_a_column_or_domain_even_with_a_title() {
    for (control, ty) in [
        ("radio", "INT64"),
        ("dropdown", "INT64"),
        ("checkboxes", "ARRAY<INT64>"),
        ("slider", "INT64"),
        ("range_slider", "STRUCT<low INT64, high INT64>"),
    ] {
        let sql = format!(
            "IMPORT MODULE avenger.controls.{control}; DECLARE picked {ty};
             FROM one_row |> AGGREGATE {control}(&picked, title => 'Pick') AS chart"
        );
        let errors = pass::errors(&sql);
        let expected = format!("{control} requires at least one of `col`, `domain`");
        assert!(
            errors
                .iter()
                .any(|(message, _)| message.contains(&expected)),
            "{errors:?}"
        );
    }
}

#[test]
fn a_temporal_slider_requires_the_native_import() {
    for (control, ty) in [
        ("slider", "DATE"),
        ("range_slider", "STRUCT<low DATE, high DATE>"),
    ] {
        let errors = analysis_messages(&format!(
            "IMPORT MODULE avenger.controls.{control};
             DECLARE day {ty};
             FROM one_row |> SELECT {control}(&day, domain => [DATE '2025-01-01', DATE '2025-02-01']) AS chart"
        ));
        assert!(
            errors
                .iter()
                .any(|e| e.contains("expected INT64 | FLOAT64")),
            "{errors:?}"
        );
    }
}

#[tokio::test]
async fn slider_bounds_must_be_finite_and_ordered() {
    for domain in ["[0.0, CAST('NaN' AS FLOAT64)]", "[2.0, 1.0]"] {
        let sql = format!(
            "IMPORT MODULE avenger.controls.slider; DECLARE n FLOAT64 WITH STREAM;
             FROM one_row |> SELECT slider(n, &n, domain => {domain}) AS chart"
        );
        let errors = pass::run(&sql).await.unwrap_err().join(" ");
        assert!(errors.contains("two finite, ordered bounds"), "{errors}");
    }
}

#[tokio::test]
async fn slider_readout_shows_the_target_even_outside_the_rail() {
    let labels = captions(
        "IMPORT MODULE avenger.controls.*;
         DECLARE n INT64 DEFAULT 120 WITH STREAM; DECLARE m INT64 WITH STREAM;
         DECLARE r STRUCT<low INT64, high INT64> DEFAULT (-2, 118) WITH STREAM;
         DECLARE unset STRUCT<low INT64, high INT64> WITH STREAM;
         FROM one_row |> SELECT layout(
           slider(n, &n, domain => [0, 100]), slider(m, &m, domain => [0, 100]),
           range_slider(r, &r, domain => [0, 100]), range_slider(unset, &unset, domain => [0, 100])) AS chart",
    )
    .await;
    assert_eq!(
        labels,
        ["n", "120", "m", "—", "r", "-2 – 118", "unset", "—"]
    );
}

#[test]
fn argument_alternatives_name_distinct_optional_inputs() {
    let script = |names: &str| {
        format!(
            "CREATE COMPONENT caption(
                a STRING DEFAULT NULL NOT AGGREGATE,
                b STRING DEFAULT NULL NOT AGGREGATE)
             OPTIONS (at_least_one_of = {names})
             BEGIN FROM one_row |> SELECT text_box(COALESCE(a, b)) AS chart; END;"
        )
    };
    for names in ["['a']", "['a', 'A']", "['a', 'missing']", "['a', 1]"] {
        let errors = pass::errors(&script(names));
        assert!(
            errors
                .iter()
                .any(|(message, _)| message.contains("at_least_one_of")),
            "{names}: {errors:?}"
        );
    }
    let definition = script("['A', 'b']");
    for args in ["'first'", "b => 'second'", "'first', b => 'second'"] {
        let errors = pass::errors(&format!(
            "{definition} FROM one_row |> SELECT caption({args}) AS chart"
        ));
        assert!(errors.is_empty(), "{args}: {errors:?}");
    }
}

#[test]
fn the_errors_of_the_row_parameters_of_components() {
    let strip = |call: &str| format!("DECLARE a INT64 WITH STREAM;\n{STRIP}\n{call}");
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
            "CREATE COMPONENT c(v FLOAT64) BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END".to_string(),
            "Component c takes the row parameter `v`, so read it with `FROM GROUP ROWS` in the body or view",
            "FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart",
        ),
        (
            "CREATE COMPONENT c() BEGIN FROM GROUP ROWS |> AGGREGATE mark_text(text => 'x') AS chart; END".to_string(),
            "Component c takes no row parameter, so it has no rows of the call to read",
            "GROUP ROWS",
        ),
        (
            "CREATE COMPONENT c(v INT64 DEFAULT NULL COLUMN) BEGIN FROM GROUP ROWS |> AGGREGATE mark_symbol(x => v) AS chart; END".to_string(),
            "`v` is a row parameter of the component, a column of the rows of the call. Only a non-COLUMN row parameter can use DEFAULT NULL",
            "NULL",
        ),
        (
            "CREATE COMPONENT c(v FLOAT64 DEFAULT 1) BEGIN FROM GROUP ROWS |> AGGREGATE mark_symbol(x => v) AS chart; END".to_string(),
            "`v` is a row parameter of the component, a column of the rows of the call. Only a non-COLUMN row parameter can use DEFAULT NULL",
            "1",
        ),
        (
            "DECLARE a FLOAT64 WITH STREAM;\nCREATE COMPONENT c(OUT m STREAM (value FLOAT64), v FLOAT64) BEGIN INSERT INTO m FROM one_row |> SELECT v AS value; FROM GROUP ROWS |> AGGREGATE mark_symbol(x => v) AS chart; END;\nFROM penguins |> AGGREGATE c(&a, body_mass_g) AS chart".to_string(),
            "In c: `v` is a row parameter of component c, a column available through FROM GROUP ROWS",
            "c(&a, body_mass_g)",
        ),
        (
            "CREATE COMPONENT c(v FLOAT64) BEGIN DECLARE x INT64 DEFAULT (FROM GROUP ROWS |> AGGREGATE COUNT(*)); FROM GROUP ROWS |> AGGREGATE mark_symbol(x => v) AS chart; END".to_string(),
            "Read GROUP ROWS in a reactive variable SET, a private table or view, or the final view",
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
    let text = "DECLARE a STRING WITH STREAM;
CREATE COMPONENT picker(OUT picked STREAM (value STRING), k STRING) BEGIN
    INSERT INTO picked
    FROM STREAM_NEW(avenger.events)
    |> WHERE event.type = 'click' AND event.mark_id = 'dots'
    |> ORDER BY seq DESC
    |> LIMIT 1
    |> SELECT keys.dots.k AS value;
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

#[tokio::test]
async fn the_tables_of_a_body_belong_to_its_instance() {
    let tagged = "CREATE COMPONENT tagged(tag STRING NOT AGGREGATE) BEGIN
    CREATE TABLE words AS (FROM UNNEST([tag, CONCAT(tag, '!')]) AS word);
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
const MARKER: &str =
    "CREATE TOOL marker(OUT n_clicks STREAM (value INT64), spot FLOAT64 NOT AGGREGATE)
BEGIN
    INSERT INTO n_clicks
    FROM STREAM_NEW(avenger.events)
    |> WHERE event.type = 'click' AND event.mark_id = 'rule'
    |> AGGREGATE COUNT(*) AS value;
    FROM one_row
    |> AGGREGATE layer(
        mark_rule(x => spot, id => 'rule'),
        mark_text(x => spot, y => -1000, text => 'far', id => 'label'),
    ) AS chart;
END;";

fn evaluator(chart: &Chart) -> avenger_chart_eval::ChartEvaluator {
    styled_evaluator(chart, "")
}

fn styled_evaluator(chart: &Chart, css: &str) -> avenger_chart_eval::ChartEvaluator {
    use avenger_chart_eval::{ChartEvaluator, Registry};
    use avenger_style::{Cascade, Env, ParseOptions, Sheet, SourceId, StyleTable};
    let mut no_files = |url: &str, _: Option<&str>| Err(format!("no file `{url}`"));
    let options = ParseOptions {
        allow_import: true,
        ..Default::default()
    };
    let (sheet, _) = Sheet::load(
        &format!("@import 'std:base.css'; {css}"),
        None,
        SourceId(1),
        options,
        &mut no_files,
    );
    let cascade = std::sync::Arc::new(Cascade::new(
        &StyleTable::new().with_author(sheet, Env::new()),
    ));
    ChartEvaluator::new(chart.clone(), cascade, label_engine(), Registry::new()).unwrap()
}

fn label_engine() -> avenger_typst_label::LabelEngine {
    avenger_typst_label::LabelEngine::new(avenger_typst_label::EngineOptions {
        fonts: avenger_render_fixtures::scene::fonts(),
    })
    .with_number_formatting(std::sync::Arc::new(
        avenger_format_number_googlesql::GoogleSqlNumberFormatProvider::new(),
    ))
    .with_datetime_formatting(std::sync::Arc::new(
        avenger_format_datetime_googlesql::GoogleSqlDateTimeFormatProvider::new(),
    ))
}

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

#[tokio::test]
async fn a_plot_tool_draws_on_the_scales_of_its_host_and_fits_none_of_them() {
    let host = "mark_symbol(x => body_mass_g, y => flipper_length_mm, id => 'dots')";
    let alone = chart(&format!(
        "FROM penguins |> AGGREGATE layer({host}) AS chart"
    ))
    .await;
    let text = format!(
        "DECLARE n INT64 WITH STREAM;\n{MARKER}\n\
         FROM penguins |> AGGREGATE layer({host}, tools => [marker(&n, 100000, id => 'far')]) AS chart"
    );
    let joined = chart(&text).await;
    // The marks of the instance join the plot of the host, with identities of their own, and fit
    // no scale.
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
        ]
    );
    assert_eq!(domains(&joined), domains(&alone));
    // A host whose scale has an explicit domain takes the tool, whose scale has none.
    let explicit = "mark_rect(x => x(0, scale => scale(domain => [0, 800])), x2 => 800, y => y(0, scale => scale(domain => [0, 600])), y2 => 600, id => 'frame')";
    let alone = chart(&format!(
        "FROM one_row |> AGGREGATE layer({explicit}) AS chart"
    ))
    .await;
    let text = format!(
        "DECLARE n INT64 WITH STREAM;\n{MARKER}\n\
         FROM one_row |> AGGREGATE layer({explicit}, tools => [marker(&n, 5000, id => 'far')]) AS chart"
    );
    let joined = chart(&text).await;
    assert_eq!(domains(&joined), domains(&alone));
}

#[tokio::test]
async fn component_in_controls_draws_as_guide_and_allows_axis_false() {
    let text = "DECLARE n INT64 WITH STREAM;
CREATE COMPONENT pill(OUT clicks STREAM (value INT64))
OPTIONS (orient = 'top')
BEGIN
    INSERT INTO clicks
    FROM STREAM_NEW(avenger.events)
    |> WHERE event.type = 'click' AND event.mark_id = 'box'
    |> AGGREGATE COUNT(*) AS value;
    FROM one_row
    |> AGGREGATE mark_text(x => x(0, axis => FALSE), y => y(0, axis => NULL), text => 'ok', id => 'box') AS chart;
END;
FROM penguins
|> AGGREGATE mark_symbol(
    x => body_mass_g,
    y => flipper_length_mm,
    controls => [pill(&n, id => 'hdr')],
) AS chart";
    let built = chart(text).await;
    let resolved = built.resolve();
    assert_eq!(resolved.tree.plots.len(), 2);
    assert!(resolved.tree.plots[0].host.is_none());
    assert_eq!(resolved.tree.plots[1].host, Some(0));
}

#[test]
fn component_body_private_table_and_script_out_default_isolation() {
    // 1) A body's private temp table name is kept separate from `Bindings::names` so it never
    //    collides with a body variable or leaks into `avenger.events.variable`.
    let table_and_var = "DECLARE out_v INT64 WITH STREAM;
CREATE COMPONENT c(OUT res STREAM (value INT64)) BEGIN
    DECLARE scratch INT64 DEFAULT 5;
    CREATE TABLE scratch AS (FROM UNNEST([10, 20]) AS n);
    INSERT INTO res FROM one_row |> SELECT (FROM scratch |> AGGREGATE SUM(n)) + scratch AS value;
    FROM one_row |> AGGREGATE mark_text(text => CAST(scratch AS STRING)) AS chart;
END;
FROM one_row |> SELECT c(&out_v) AS chart";
    let analysis = pass::analysis(table_and_var);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );

    // 2) An OUT script stream with the same name as a private variable with a DEFAULT inside
    //    an earlier component instance's body does not collide.
    let same_name = "DECLARE v INT64 WITH STREAM;
CREATE COMPONENT first_c() BEGIN
    DECLARE v INT64 DEFAULT 1;
    FROM one_row |> AGGREGATE mark_text(text => CAST(v AS STRING)) AS chart;
END;
CREATE COMPONENT second_c(OUT out_v STREAM (value INT64)) BEGIN
    INSERT INTO out_v VALUES (2);
    FROM one_row |> AGGREGATE mark_text(text => 'ok') AS chart;
END;
FROM one_row |> SELECT vconcat(first_c(), second_c(&v)) AS chart";
    let analysis = pass::analysis(same_name);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
}

#[test]
fn self_filter_warning_stays_in_pipeline_and_handles_quoted_target() {
    // Backtick-quoted target triggers warning in the same pipeline.
    let warned = "DECLARE `cut` FLOAT64 DEFAULT 0 WITH STREAM;
CREATE COMPONENT range_ctl(val FLOAT64, bound FLOAT64 NOT AGGREGATE, OUT on_change STREAM (value FLOAT64)) BEGIN
    FROM GROUP ROWS |> AGGREGATE mark_bar(x => val, y => COUNT(*)) AS chart;
END;
FROM penguins
|> WHERE body_mass_g > `cut`
|> AGGREGATE range_ctl(body_mass_g, `cut`, &`cut`) AS chart";
    let analysis = pass::analysis(warned);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    assert_eq!(analysis.warnings.len(), 1, "{:?}", analysis.warnings);

    // A WHERE in an earlier UNION ALL branch does not falsely warn on a component call in another
    // branch.
    let unioned = "DECLARE cut FLOAT64 DEFAULT 0 WITH STREAM;
CREATE COMPONENT range_ctl(val FLOAT64, bound FLOAT64 NOT AGGREGATE, OUT on_change STREAM (value FLOAT64)) BEGIN
    FROM GROUP ROWS |> AGGREGATE mark_bar(x => val, y => COUNT(*)) AS chart;
END;
FROM penguins
|> WHERE body_mass_g > cut
|> AGGREGATE mark_bar(x => species, y => COUNT(*)) AS chart
|> UNION ALL (
    FROM penguins
    |> AGGREGATE range_ctl(body_mass_g, cut, &cut) AS chart
)";
    let analysis = pass::analysis(unioned);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn lift_preserves_sql_tools_on_lifted_marks() {
    let text = format!(
        "DECLARE n INT64 WITH STREAM;\nIMPORT MODULE avenger.tools.*;\n{MARKER}\n\
         FROM penguins\n\
         |> AGGREGATE mark_bar(\n\
             x => species,\n\
             y => COUNT(*),\n\
             tools => [navigate(), marker(&n, 10, id => 'far')],\n\
         ) AS chart"
    );
    let analysis = pass::analysis(&text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let lifted = analysis.lift(&text).expect("lifted");
    assert!(
        lifted.text.contains("tools => [navigate()]"),
        "expected built-in tool preserved in lifted branch:\n{}",
        lifted.text
    );
    assert!(
        lifted
            .text
            .contains("layer(__lifting_0.__mark, tools => [marker(&n, 10, id => 'far')])"),
        "expected SQL tool wrapped around lifted mark:\n{}",
        lifted.text
    );
    // The lifted script itself must analyze cleanly without errors.
    let reanalyzed = pass::analysis(&lifted.text);
    assert!(
        reanalyzed.diagnostics.is_empty(),
        "lifted script errors: {:?}\n{}",
        reanalyzed.diagnostics,
        lifted.text
    );
}

/// A histogram whose brush writes the selection of its caller through the column of its call.
const BRUSH_HISTOGRAM: &str = "CREATE COMPONENT brush_histogram(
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
        "DECLARE f SELECTION;\nIMPORT MODULE avenger.tools.*;\n{BRUSH_HISTOGRAM}\n\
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
    for exclude in ["'mass'", "'MASS'", "'mass.bars'", "['mass', 'flipper']"] {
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
            "`bars` is not the `id` of a mark whose select tool writes `f`, which `exclude` names"
                .to_string(),
            "'bars'".to_string()
        )]
    );
}

#[test]
fn a_restyle_by_a_selection_of_two_columns_in_the_view_of_a_component_is_an_error() {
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

#[tokio::test]
async fn anonymous_marks_and_column_options_and_widgets_in_components_propagate_selection_fields() {
    // 1) Two instances of a component with an anonymous mark (no explicit `id =>`) each record
    //    their own selection field instead of deduplicating against the first instance.
    let anon = "DECLARE f SELECTION;
IMPORT MODULE avenger.tools.*;
CREATE COMPONENT anon_hist(INOUT sel SELECTION, v FLOAT64) BEGIN
    FROM GROUP ROWS
    |> AGGREGATE mark_bar(
        x => bin(v), y => COUNT(*),
        tools => [select(&sel, type => interval(channels => ['x']))]) AS chart;
END;
FROM penguins
|> AGGREGATE vconcat(
    anon_hist(&f, body_mass_g, id => 'mass'),
    anon_hist(&f, flipper_length_mm, id => 'flipper'),
) AS controls;
FROM penguins |> WHERE selected(f, exclude => 'mass') |> AGGREGATE COUNT(*) AS n";
    let analysis = pass::analysis(anon);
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

    // 2) A column with OPTIONS (...) passed to a component retains its `selection_field`.
    let with_opts = "DECLARE f SELECTION;
IMPORT MODULE avenger.tools.*;
CREATE TABLE p (body_mass_g FLOAT64 OPTIONS (title = 'Mass (g)')) AS (
    FROM penguins
    |> SELECT body_mass_g
);
CREATE COMPONENT hist(INOUT sel SELECTION, v FLOAT64) BEGIN
    FROM GROUP ROWS
    |> AGGREGATE mark_bar(
        x => bin(v), y => COUNT(*),
        tools => [select(&sel, type => interval(channels => ['x']))],
        id => 'bars') AS chart;
END;
FROM p |> AGGREGATE hist(&f, body_mass_g, id => 'm') AS controls;
FROM p |> WHERE f |> AGGREGATE COUNT(*) AS n";
    let analysis = pass::analysis(with_opts);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    assert_eq!(
        analysis.selections[0].fields,
        Some(vec!["body_mass_g".to_string()])
    );

    // A component can still write a selection, but its nested widget needs a variable.
    let with_widget = "DECLARE f SELECTION;
IMPORT MODULE avenger.controls.text_input;
CREATE COMPONENT text_ctl(INOUT sel SELECTION) BEGIN
    FROM one_row |> SELECT text_input(&sel) AS chart;
END;
FROM penguins |> SELECT text_ctl(&f, id => 'm') AS controls";
    assert!(
        !pass::errors(with_widget).is_empty(),
        "passing SELECTION to text_input(&sel) should fail"
    );

    // 4) An invalid component body referencing an outer script selection does not record a bogus
    //    write that poisons the script's reads of that selection.
    let invalid_outer = "DECLARE outer_sel SELECTION;
IMPORT MODULE avenger.tools.*;
CREATE COMPONENT bad(v FLOAT64) BEGIN
    FROM GROUP ROWS
    |> AGGREGATE mark_bar(
        x => bin(v), y => COUNT(*),
        tools => [select(&outer_sel, type => interval(channels => ['x']))],
        id => 'bars') AS chart;
END;
FROM penguins |> AGGREGATE bad(body_mass_g) AS controls;
FROM one_row |> WHERE outer_sel |> AGGREGATE COUNT(*) AS n";
    let analysis = pass::analysis(invalid_outer);
    assert!(
        analysis.selections[0].fields == Some(Vec::new()),
        "bogus write leaked into outer_sel: {:?}",
        analysis.selections[0].fields
    );
}

/// A component that picks a value of the rows of its call into its target, whatever the type.
const ANY_PICKER: &str = "CREATE COMPONENT picker<T>(OUT picked STREAM (value T), k T) BEGIN
    INSERT INTO picked
    FROM STREAM_NEW(avenger.events)
    |> WHERE event.type = 'click' AND event.mark_id = 'dots'
    |> ORDER BY seq DESC
    |> LIMIT 1
    |> SELECT keys.dots.k AS value;
    FROM GROUP ROWS
    |> AGGREGATE mark_symbol(x => k, y => k, id => 'dots', keys => ['k']) AS chart;
END;";

#[tokio::test]
async fn a_parameter_of_any_type_takes_the_type_of_the_argument_or_the_target_of_each_instance() {
    let text = format!(
        "DECLARE a STRING WITH STREAM;\nDECLARE b INT64 WITH STREAM;\n{ANY_PICKER}\n\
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
    // An OUT stream of INT64 widens losslessly when bound to a FLOAT64 target stream.
    let widened = "DECLARE f FLOAT64 WITH STREAM;
CREATE COMPONENT setter(OUT v STREAM (value INT64)) BEGIN INSERT INTO v VALUES (2); FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;
FROM one_row |> SELECT setter(&f) AS chart";
    let analysis = pass::analysis(widened);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    // Generic value + OUT stream reads and writes caller variables of different types across instances.
    let inout = "DECLARE n INT64 DEFAULT 1 WITH STREAM;
DECLARE s STRING DEFAULT 'hi' WITH STREAM;
CREATE COMPONENT echo<T>(v T NOT AGGREGATE, OUT on_change STREAM (value T)) BEGIN
    INSERT INTO on_change VALUES (avenger.previous.v);
    FROM UNNEST([CAST(v AS STRING)]) AS word |> AGGREGATE mark_text(x => word, text => word, id => 'label') AS chart;
END;
FROM one_row |> SELECT vconcat(echo(n, &n, id => 'num'), echo(s, &s, id => 'str')) AS chart";
    let analysis = pass::analysis(inout);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let texts = tables(&chart(inout).await).join("\n");
    for value in ["| 1 ", "| hi "] {
        assert!(texts.contains(value), "{value}: {texts}");
    }
    // A NOT AGGREGATE parameter of ANY TYPE keeps the type of its argument, or of its DEFAULT.
    let shown = "CREATE COMPONENT shown(t ANY TYPE DEFAULT 1 NOT AGGREGATE) BEGIN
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
    let text = "DECLARE n INT64 WITH STREAM;
CREATE COMPONENT setter(OUT v STREAM (value FLOAT64)) BEGIN INSERT INTO v VALUES (2.5); FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;
FROM one_row |> SELECT setter(&n) AS chart";
    let messages = analysis_messages(text);
    assert_eq!(
        messages,
        ["OUT stream `v` writes FLOAT64 to column `value`, which cannot widen losslessly to INT64"]
    );
    // Even if the caller's stream happens to be named `{id}.{param}`, the type mismatch still
    // checks the caller stream.
    let colliding = "DECLARE `one.v` INT64 WITH STREAM;
CREATE COMPONENT setter(OUT v STREAM (value FLOAT64)) BEGIN INSERT INTO v VALUES (2.5); FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;
FROM one_row |> SELECT setter(&`one.v`, id => 'one') AS chart";
    let messages = analysis_messages(colliding);
    assert_eq!(
        messages,
        ["OUT stream `v` writes FLOAT64 to column `value`, which cannot widen losslessly to INT64"]
    );
}

#[test]
fn the_errors_of_the_parameters_of_any_type_stand_at_the_call_whose_types_give_them() {
    let cases: Vec<(String, &str, &str)> = vec![
        (
            "DECLARE n INT64 WITH STREAM;\nCREATE COMPONENT setter(OUT v STREAM (value FLOAT64)) BEGIN INSERT INTO v VALUES (2.5); FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;\nFROM one_row |> SELECT setter(&n) AS chart".to_string(),
            "OUT stream `v` writes FLOAT64 to column `value`, which cannot widen losslessly to INT64",
            "n",
        ),
        (
            "CREATE COMPONENT setter(OUT v STREAM (value INT64)) BEGIN INSERT INTO v VALUES (2); FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;\nFROM one_row |> SELECT setter() AS chart".to_string(),
            "Component setter requires OUT stream argument `v`, as `&stream_name`",
            "setter()",
        ),
        (
            "CREATE COMPONENT doubled(t ANY TYPE NOT AGGREGATE) BEGIN FROM one_row |> AGGREGATE mark_text(text => CAST(t * 2 AS STRING)) AS chart; END;\nFROM one_row |> SELECT vconcat(doubled(2, id => 'a'), doubled('b', id => 'b')) AS chart".to_string(),
            "In doubled: No matching signature for operator * for argument types: STRING, INT64",
            "doubled('b', id => 'b')",
        ),
        (
            "CREATE COMPONENT strip(v ANY TYPE) BEGIN FROM GROUP ROWS |> AGGREGATE mark_symbol(x => v * 2, y => value(0.5), id => 'dots') AS chart; END;\nFROM penguins |> AGGREGATE vconcat(strip(body_mass_g), strip(species)) AS chart".to_string(),
            "In strip: No matching signature for operator * for argument types: STRING, INT64",
            "strip(species)",
        ),
        (
            "DECLARE a STRING WITH STREAM;\nCREATE COMPONENT echo<T>(OUT picked STREAM (value T), k T) BEGIN INSERT INTO picked FROM GROUP ROWS |> LIMIT 1 |> SELECT k AS value; FROM GROUP ROWS |> AGGREGATE mark_symbol(x => k, y => k, id => 'dots') AS chart; END;\nFROM penguins |> AGGREGATE echo(&a, body_mass_g, id => 'one') AS chart".to_string(),
            "Cannot infer T from STRING, FLOAT64. Supply compatible types or a CAST",
            "echo(&a, body_mass_g, id => 'one')",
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

/// A module of a button that counts its clicks into its target, whose text a private function
/// of the module gives, and a private component.
const WIDGETS: &str = "MODULE widgets;
CREATE PRIVATE FUNCTION label(n INT64) AS (CONCAT('clicks: ', CAST(n AS STRING)));
CREATE PUBLIC COMPONENT counter(OUT n_clicks STREAM (value INT64) DEFAULT NULL)
BEGIN
    DECLARE count INT64 DEFAULT 0;
    SET count = (
        FROM STREAM_NEW(avenger.events)
        |> WHERE event.type = 'click' AND event.mark_id = 'button'
        |> AGGREGATE COUNT(*)
    );
    INSERT INTO n_clicks
    FROM STREAM_NEW(avenger.events)
    |> WHERE event.type = 'click' AND event.mark_id = 'button'
    |> AGGREGATE COUNT(*) AS value;
    FROM one_row
    |> SELECT label(count) AS text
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
        "DECLARE clicks INT64 WITH STREAM;\nIMPORT MODULE widgets;\nFROM one_row |> SELECT widgets.counter(&clicks) AS chart",
        "DECLARE clicks INT64 WITH STREAM;\nIMPORT MODULE widgets AS w;\nFROM one_row |> SELECT w.counter(&clicks) AS chart",
        "DECLARE clicks INT64 WITH STREAM;\nIMPORT MODULE widgets.*;\nFROM one_row |> SELECT counter(&clicks) AS chart",
        "DECLARE clicks INT64 WITH STREAM;\nIMPORT MODULE widgets.counter AS clicker;\nFROM one_row |> SELECT clicker(&clicks) AS chart",
    ];
    for text in calls {
        let batches = pass::run_in(&pass::session(), &widgets_catalog(), text)
            .await
            .unwrap_or_else(|errors| panic!("{text}: {errors:?}"));
        let charts = charts_of(&batches);
        assert_eq!(charts.len(), 1, "{text}");
        let resolved = charts[0].resolve();
        let scope = &resolved.tree.plots[0].components[0];
        assert_eq!(scope.module.as_deref(), Some("widgets"), "{text}");
        assert_eq!(scope.type_name, "counter");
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
            "IMPORT MODULE probes;\nCREATE TABLE words AS (FROM UNNEST(['a']) AS word);\nFROM one_row |> SELECT probes.probe() AS chart",
            "In probe: Table not found: words",
        ),
        (
            module("FROM one_row |> AGGREGATE mark_text(text => shout('a')) AS chart;"),
            "IMPORT MODULE probes;\nCREATE FUNCTION shout(s STRING) AS (UPPER(s));\nFROM one_row |> SELECT probes.probe() AS chart",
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
CREATE FUNCTION twice(x FLOAT64) AS (x * 2);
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

#[tokio::test]
async fn module_public_tool_and_any_type_component_and_import_precedence() {
    // 1) PUBLIC TOOL in a module called in `tools => [m.marker()]` and PUBLIC COMPONENT with ANY TYPE.
    let tools_mod = "MODULE extras;
CREATE PUBLIC TOOL marker(x FLOAT64 NOT AGGREGATE)
BEGIN
    FROM one_row |> AGGREGATE mark_rule(x => x, id => 'line') AS chart;
END;
CREATE PUBLIC COMPONENT show_any(v ANY TYPE NOT AGGREGATE)
BEGIN
    FROM UNNEST([CAST(v AS STRING)]) AS word
    |> AGGREGATE mark_text(x => word, text => word, id => 'lbl') AS chart;
END;
";
    let catalog = pass::catalog().with_module(&["extras"], tools_mod);
    let script = "IMPORT MODULE extras;
FROM penguins
|> AGGREGATE mark_symbol(
    x => body_mass_g,
    y => flipper_length_mm,
    tools => [extras.marker(3500.0)],
    controls => [extras.show_any('hello', id => 'a'), extras.show_any(42, id => 'b')],
) AS chart";
    let batches = pass::run_in(&pass::session(), &catalog, script)
        .await
        .unwrap_or_else(|errors| panic!("{script}: {errors:?}"));
    let charts = charts_of(&batches);
    let joined = tables(&charts[0]).join("\n");
    assert!(joined.contains("| hello "), "{joined}");
    assert!(joined.contains("| 42 "), "{joined}");

    // 2) `callables()` precedence matches `in_scope()`: single-item import `b.box` beats wildcard
    //    `a.*` for BOTH body and view (no mixing `a.box`'s body with `b.box`'s view).
    let mod_a = "MODULE a;
CREATE PUBLIC COMPONENT box(OUT out_v STREAM (value STRING))
BEGIN
    DECLARE lbl STRING DEFAULT 'from_a';
    INSERT INTO out_v VALUES (lbl);
    FROM UNNEST([lbl]) AS word |> AGGREGATE mark_text(x => word, text => word) AS chart;
END;
";
    let mod_b = "MODULE b;
CREATE PUBLIC COMPONENT box(OUT out_v STREAM (value STRING))
BEGIN
    DECLARE lbl STRING DEFAULT 'from_b';
    INSERT INTO out_v VALUES (lbl);
    FROM UNNEST([lbl]) AS word |> AGGREGATE mark_text(x => word, text => word) AS chart;
END;
";
    let catalog = pass::catalog()
        .with_module(&["a"], mod_a)
        .with_module(&["b"], mod_b);
    let prec_script = "DECLARE v STRING WITH STREAM;
IMPORT MODULE a.*;
IMPORT MODULE b.box;
FROM one_row |> SELECT box(&v) AS chart";
    let batches = pass::run_in(&pass::session(), &catalog, prec_script)
        .await
        .unwrap_or_else(|errors| panic!("{prec_script}: {errors:?}"));
    let charts = charts_of(&batches);
    let joined = tables(&charts[0]).join("\n");
    assert!(joined.contains("| from_b "), "{joined}");
    assert!(!joined.contains("from_a"), "{joined}");
}

#[test]
fn module_component_post_pass_checks_do_not_panic_and_report_at_script_call() {
    // A module much longer than the importing script triggers post-pass checks (`check_selections`,
    // `check_ids`, `check_variables`) on ranges whose byte offsets exceed the script's length.
    let padding = "-- ".to_string() + &"x".repeat(400) + "\n";
    let long_mod = format!(
        "MODULE longmod;\nIMPORT MODULE avenger.tools.*;\nIMPORT MODULE avenger.controls.text_input;\n{padding}\
CREATE PUBLIC COMPONENT bad_sel(INOUT sel SELECTION) BEGIN
    FROM penguins
    |> WHERE sel
    |> AGGREGATE mark_bar(
        x => bin(body_mass_g), y => COUNT(*),
        tools => [select(&sel, type => interval(channels => ['x']))],
        id => 'bars') AS chart;
END;
CREATE PUBLIC COMPONENT bad_widget(n STRING NOT AGGREGATE, OUT on_input STREAM (value STRING)) BEGIN
    FROM one_row |> SELECT text_input(n, &on_input, id => 'dup') AS chart;
END;
CREATE PUBLIC COMPONENT bad_id() BEGIN
    DECLARE flag STRING DEFAULT '' WITH STREAM;
    FROM one_row |> AGGREGATE layer(
        mark_rect(x => value(0), x2 => value(1), y => value(0), y2 => value(1), id => 'same'),
        controls => [text_input(flag, &flag, id => 'same')],
    ) AS chart;
END;
"
    );
    let catalog = pass::catalog().with_module(&["longmod"], &long_mod);

    // 1) Self-filtering selection warning inside a long module must not panic in `query_of`.
    let s1 = "DECLARE f SELECTION;
IMPORT MODULE longmod;
FROM one_row |> SELECT longmod.bad_sel(&f) AS chart";
    let a1 = pass::analysis_in(&catalog, s1);
    assert!(a1.diagnostics.is_empty(), "{:?}", a1.diagnostics);
    assert_eq!(a1.warnings.len(), 1, "{:?}", a1.warnings);
    assert!(
        usize::from(a1.warnings[0].range.end()) <= s1.len(),
        "warning range out of script bounds: {:?}",
        a1.warnings[0].range
    );

    // 3) Duplicate mark/widget id inside a long module must report at the script call.
    let s3 = "IMPORT MODULE longmod;
FROM one_row |> SELECT longmod.bad_id() AS chart";
    let a3 = pass::analysis_in(&catalog, s3);
    assert_eq!(a3.diagnostics.len(), 1, "{:?}", a3.diagnostics);
    assert!(
        usize::from(a3.diagnostics[0].range.end()) <= s3.len(),
        "diagnostic range out of script bounds: {:?}",
        a3.diagnostics[0].range
    );
    assert!(
        a3.diagnostics[0].message.contains("same"),
        "{:?}",
        a3.diagnostics
    );

    // 4) Function/component name collision is scoped to the module:
    //    - same module: error
    //    - script function + imported module component with same name: allowed!
    let colliding = "MODULE col;
CREATE PUBLIC FUNCTION f() AS (1);
CREATE PUBLIC COMPONENT f() BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;
";
    let root = avenger_sql_syntax::parse_module(colliding).syntax();
    let mod_analysis = avenger_sql::analyze_module(
        &root,
        &pass::catalog(),
        &avenger_sql::library::Library::new(),
        &avenger_sql::analysis::Options::default(),
    );
    assert!(
        mod_analysis
            .diagnostics
            .iter()
            .any(|d| d.message.contains("has the name of a function")),
        "{:?}",
        mod_analysis.diagnostics
    );

    let non_colliding_script = "IMPORT MODULE widgets;
CREATE FUNCTION counter() AS (1);
FROM one_row |> SELECT widgets.counter() AS chart";
    let a4 = pass::analysis_in(&widgets_catalog(), non_colliding_script);
    assert!(
        a4.diagnostics.is_empty(),
        "script function should not collide with imported module component: {:?}",
        a4.diagnostics
    );
}

#[test]
fn activation_keys_are_declared_on_the_focus_owner() {
    for option in [
        "activation_keys = ['Space']",
        "focusable = TRUE, activation_keys = ['Escape']",
        "focusable = TRUE, activation_keys = ['Space', 'Space']",
        "focusable = TRUE, activation_keys = 'Space'",
    ] {
        let sql = key_counter(&format!("OPTIONS ({option})"));
        assert!(
            pass::errors(&sql)
                .iter()
                .any(|(error, _)| error.contains("activation_keys")),
            "{sql}"
        );
    }
}

fn key_counter(options: &str) -> String {
    format!(
        "CREATE COMPONENT key_counter(OUT presses STREAM (value INT64)) {options}
BEGIN
  INSERT INTO presses
  FROM STREAM_NEW(avenger.events) |> WHERE event.type = 'key_press' |> AGGREGATE COUNT(*) AS value;
  FROM one_row |> AGGREGATE mark_text(text => 'keys', id => 'label') AS chart;
END;"
    )
}

#[test]
fn a_body_reads_the_keys_only_of_a_component_that_takes_the_keyboard_focus() {
    let text = format!(
        "DECLARE n INT64 WITH STREAM;\n{}\nFROM one_row |> SELECT key_counter(&n) AS chart",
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
            "event.type = 'key_press'",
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
    // A non-focusable component whose body queries a non-event table with `type = 'focus'`
    // does not trigger the keyboard-event error.
    let non_event = "\
CREATE COMPONENT filter_by_type()
BEGIN
  CREATE TABLE items AS (FROM UNNEST(['focus', 'other']) AS type);
  FROM items |> WHERE type = 'focus' |> AGGREGATE mark_text(text => type) AS chart;
END;
FROM one_row |> SELECT filter_by_type() AS chart";
    let analysis = pass::analysis(non_event);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
}

#[tokio::test]
async fn a_focusable_component_has_one_ring_unless_it_draws_its_own() {
    let rings = |options: &'static str| async move {
        let text = format!(
            "DECLARE n INT64 WITH STREAM;\n{}\nFROM one_row |> SELECT key_counter(&n) AS chart",
            key_counter(options)
        );
        let mut evaluator = evaluator(&chart(&text).await);
        let evaluated = evaluator
            .evaluate(&avenger_style::HostInputs::sized(400.0, 300.0))
            .unwrap();
        evaluated
            .boxes
            .iter()
            .map(|b| b.ring.map(|ring| (ring.width, ring.offset)))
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

#[tokio::test]
async fn a_focus_transition_names_the_current_body_with_a_dot() {
    use avenger_chart::events::{types, Event};
    let text = "\
DECLARE seen STRING WITH STREAM;
CREATE COMPONENT watcher(OUT last_focus_mark STREAM (value STRING))
OPTIONS (focusable = TRUE)
BEGIN
  DECLARE last_mark STRING;
  SET last_mark = (
    FROM STREAM_NEW(avenger.events)
    |> WHERE event.type IN ('focus', 'blur')
    |> ORDER BY seq DESC
    |> LIMIT 1
    |> SELECT event.mark_id
  );
  INSERT INTO last_focus_mark
  FROM STREAM_NEW(avenger.events)
  |> WHERE event.type IN ('focus', 'blur')
  |> ORDER BY seq DESC
  |> LIMIT 1
  |> SELECT event.mark_id AS value;
  FROM one_row |> SELECT IFNULL(last_mark, 'none') AS seen_mark |> AGGREGATE mark_text(text => seen_mark) AS chart;
END;
FROM one_row |> SELECT watcher(&seen, id => 'my_watch') AS chart";
    for ty in [types::FOCUS, types::BLUR] {
        let events = [Event {
            ty: ty.to_string(),
            mark_id: Some("my_watch".to_string()),
            focused: (ty == types::FOCUS).then(|| "my_watch".to_string()),
            ..Event::default()
        }];
        let batches = pass::run_delivery(text, &events).await;
        let chart = &charts_of(&batches)[0];
        let mark = chart
            .tables()
            .iter()
            .find_map(|t| t.column_by_name("seen_mark"))
            .unwrap();
        assert_eq!(
            datafusion::arrow::util::display::array_value_to_string(mark, 0).unwrap(),
            "."
        );
    }
}

#[tokio::test]
async fn a_parent_reads_relative_domains_even_when_the_parts_can_take_focus() {
    use avenger_chart::events::{types, Event};
    let sql = "
DECLARE seen STRING WITH STREAM;
CREATE COMPONENT point_view() OPTIONS (focusable = TRUE)
BEGIN
  FROM UNNEST([1.0, 2.0]) AS v |> AGGREGATE mark_symbol(x => v, id => 'points') AS chart;
END;
CREATE COMPONENT pair(OUT result STREAM (value STRING)) OPTIONS (focusable = TRUE)
BEGIN
  DECLARE res STRING;
  SET res = (
    FROM STREAM_NEW(avenger.events)
    |> WHERE event.type = 'key_press'
    |> LIMIT 1
    |> SELECT FORMAT('ends %.0f %.0f', domain.`lo.points`.x[OFFSET(0)], domain.`hi.points`.x[OFFSET(1)])
  );
  INSERT INTO result
  FROM STREAM_NEW(avenger.events)
  |> WHERE event.type = 'key_press'
  |> LIMIT 1
  |> SELECT FORMAT('ends %.0f %.0f', domain.`lo.points`.x[OFFSET(0)], domain.`hi.points`.x[OFFSET(1)]) AS value;
  FROM one_row |> AGGREGATE hconcat(point_view(id => 'lo'), point_view(id => 'hi'),
    mark_text(text => IFNULL(res, 'none'))) AS chart;
END;
FROM one_row |> SELECT pair(&seen, id => 'range') AS chart";
    let outer = format!(
        "{sql}; DECLARE leaked FLOAT64; SET leaked = (FROM STREAM_NEW(avenger.events) |> SELECT domain.`range.lo.points`.x[OFFSET(0)] |> LIMIT 1)"
    );
    let error = pass::run(&outer).await.unwrap_err().join(" ");
    assert!(error.contains("private mark"), "{error}");
    let event = Event {
        ty: types::KEY_PRESS.into(),
        focused: Some("range".into()),
        domain_marks: vec![
            Some("range.lo.points".into()),
            Some("range.hi.points".into()),
        ],
        domain_texts: vec![
            Some(vec![Some("12".into()), Some("24".into())]),
            None,
            Some(vec![Some("55".into()), Some("66".into())]),
            None,
        ],
        ..Event::default()
    };
    let batches = pass::run_delivery(sql, &[event]).await;
    let chart = &charts_of(&batches)[0];
    let rendered = format!("{:?}", chart.values());
    assert!(rendered.contains("ends 12 66"), "{rendered}");
}

#[tokio::test]
async fn focused_distinguishes_self_from_a_part_with_the_same_name_as_the_caller() {
    use avenger_chart::events::{types, Event};
    let sql = "
DECLARE seen STRING WITH STREAM;
CREATE COMPONENT focus_part() OPTIONS (focusable = TRUE)
BEGIN
  FROM one_row |> SELECT text_box('button') AS chart;
END;
CREATE COMPONENT pair(OUT result STREAM (value STRING)) OPTIONS (focusable = TRUE)
BEGIN
  DECLARE res STRING;
  SET res = (FROM STREAM_NEW(avenger.events)
    |> WHERE event.type = 'focus'
    |> AGGREGATE STRING_AGG(IFNULL(event.focused, '-'), '/' ORDER BY seq));
  INSERT INTO result
  FROM STREAM_NEW(avenger.events)
  |> WHERE event.type = 'focus'
  |> AGGREGATE STRING_AGG(IFNULL(event.focused, '-'), '/' ORDER BY seq) AS value;
  FROM one_row |> AGGREGATE hconcat(focus_part(id => 'lo'), focus_part(id => 'long'),
    mark_text(text => IFNULL(res, 'none'))) AS chart;
END;
FROM one_row |> SELECT pair(&seen, id => 'lo') AS chart";
    let events = ["", ".lo", ".long.gain", ".gain"].map(|suffix| Event {
        ty: types::FOCUS.into(),
        mark_id: Some("lo".into()),
        focused: Some(format!("lo{suffix}")),
        ..Event::default()
    });
    let batches = pass::run_delivery(sql, &events).await;
    let chart = &charts_of(&batches)[0];
    let rendered = format!("{:?}", chart.values());
    assert!(rendered.contains("./lo/long/gain"), "{rendered}");
}

#[tokio::test]
async fn navigation_belongs_to_the_host_plot() {
    let sql = "IMPORT MODULE avenger.tools.*;
        CREATE TOOL pan() BEGIN
          FROM one_row |> AGGREGATE mark_symbol(x => 1, tools => [navigate()]) AS chart;
        END;
        FROM one_row |> AGGREGATE mark_symbol(x => 1, tools => [pan()]) AS chart";
    let error = pass::run(sql).await.unwrap_err().join(" ");
    assert!(error.contains("navigate() on the host plot"), "{error}");
}

#[tokio::test]
async fn raw_pointer_rows_follow_the_tool_visibility_at_capture_time() {
    use avenger_chart::events::{types, Event};
    let sql = "
DECLARE a INT64 WITH STREAM;
DECLARE b INT64 WITH STREAM;
DECLARE total INT64;
CREATE TOOL watcher(OUT n STREAM (value INT64))
BEGIN
  INSERT INTO n
  FROM STREAM_NEW(avenger.events)
  |> AGGREGATE SUM(IF(event.type = 'mouse_cancel', 10, 1)) AS value;
  FROM one_row |> AGGREGATE mark_text(text => 'watching') AS chart;
END;
SET total = (FROM STREAM_NEW(avenger.events) |> AGGREGATE COUNT(*));
FROM one_row |> AGGREGATE mark_text(text => 'host',
  tools => [watcher(&a, id => 'first'), watcher(&b, id => 'second')]) AS chart;
FROM one_row |> SELECT a, b, total";
    let press = Event {
        ty: types::MOUSE_DOWN.into(),
        ..Default::default()
    };
    let rows = [
        press.clone(),
        Event {
            ty: types::MOUSE_CANCEL.into(),
            cancel_tool: Some("first".into()),
            ..Default::default()
        },
        Event {
            tool_recipients: Some(vec!["second".into()]),
            ..press.clone()
        },
        Event {
            tool_recipients: Some(vec![]),
            ..press
        },
        Event {
            ty: types::RELOAD.into(),
            ..Default::default()
        },
    ];
    let batches = pass::run_delivery(sql, &rows).await;
    let batch = batches.last().unwrap();
    use datafusion::arrow::array::AsArray;
    use datafusion::arrow::datatypes::Int64Type;
    let counts = [0, 1, 2].map(|i| batch.column(i).as_primitive::<Int64Type>().value(0));
    assert_eq!(counts, [12, 3, 4]);
}

/// A knob that writes `k` into its target and shows it.
const KNOB: &str = "CREATE COMPONENT knob(k INT64 NOT AGGREGATE, OUT v STREAM (value INT64) DEFAULT NULL)
BEGIN
    DECLARE val INT64 DEFAULT k;
    INSERT INTO v VALUES (val);
    FROM one_row
    |> SELECT val
    |> AGGREGATE mark_text(x => value(0.5), y => value(0.5), text => CAST(val AS STRING), id => 'thumb') AS chart;
END;";

/// A panel whose view holds two knobs of `KNOB`, the first writing the panel's target and the
/// second omitting the optional OUT stream.
const PANEL: &str = "CREATE COMPONENT panel(OUT total STREAM (value INT64))
BEGIN
    FROM one_row
    |> SELECT hconcat(knob(5, &total, id => 'a'), knob(7, id => 'b')) AS chart;
END;";

fn label_component(name: &str) -> String {
    format!(
        "CREATE COMPONENT {name}(s STRING NOT AGGREGATE) BEGIN \
         FROM one_row |> AGGREGATE mark_text(text => s, id => 'label') AS chart; END;"
    )
}

#[tokio::test]
async fn the_calls_of_the_view_of_a_component_are_private_parts_of_its_instance() {
    let text = format!(
        "DECLARE t INT64 WITH STREAM;\n{KNOB}\n{PANEL}\nFROM one_row |> SELECT panel(&t, id => 'p') AS chart"
    );
    let analysis = pass::analysis(&text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    // The bodies of the parts run before the query, and the first part inserts into the script's
    // stream through the panel's OUT stream parameter.
    let plans: Vec<String> = (analysis.statements.iter())
        .map(|statement| match &statement.plan {
            StatementPlan::Variable { name, default, .. } => format!("{name} {default}"),
            StatementPlan::Insert { target, .. } => format!("insert {target}"),
            StatementPlan::Query(_) => "query".to_string(),
            _ => "other".to_string(),
        })
        .collect();
    for expected in [
        "t true",
        "p.a.val true",
        "p.b.val true",
        "insert t",
        "t false",
        "query",
    ] {
        assert!(
            plans.contains(&expected.to_string()),
            "{expected}: {plans:?}"
        );
    }
    let insert_pos = plans.iter().position(|p| p == "insert t").unwrap();
    let reduce_pos = plans.iter().position(|p| p == "t false").unwrap();
    let query_pos = plans.iter().position(|p| p == "query").unwrap();
    assert!(
        insert_pos < reduce_pos && reduce_pos < query_pos,
        "{plans:?}"
    );
    let chart = chart(&text).await;
    let resolved = chart.resolve();
    let layers: Vec<(String, String)> = (resolved.tree.layers.iter())
        .filter(|layer| !layer.identity.name().starts_with("root"))
        .map(|layer| {
            (
                layer.identity.name(),
                resolved.tree.plots[layer.plot]
                    .components
                    .iter()
                    .map(|s| s.id.as_str())
                    .collect::<Vec<_>>()
                    .join("."),
            )
        })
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
    let knob = "CREATE COMPONENT knob(k INT64 NOT AGGREGATE) BEGIN FROM one_row |> AGGREGATE mark_text(text => CAST(k AS STRING), id => 'thumb') AS chart; END;";
    let cases: Vec<(String, &str, &str)> = vec![
        (
            "CREATE COMPONENT loop_c() BEGIN FROM one_row |> SELECT loop_c(id => 'i') AS chart; END".to_string(),
            "Component loop_c calls itself, as loop_c calls loop_c",
            "loop_c(id => 'i')",
        ),
        (
            "CREATE COMPONENT a_c() BEGIN FROM one_row |> SELECT b_c() AS chart; END;\nCREATE COMPONENT b_c() BEGIN FROM one_row |> SELECT a_c() AS chart; END".to_string(),
            "Component b_c calls itself, as b_c calls a_c calls b_c",
            "a_c()",
        ),
        (
            format!("{knob}\nCREATE COMPONENT c() BEGIN CREATE TABLE t AS (FROM one_row |> SELECT knob(1) AS chart); FROM t |> SELECT chart; END"),
            "the view of component c, the last query of its body, calls components, and its other statements call none",
            "knob(1)",
        ),
        (
            format!("{knob}\nCREATE COMPONENT c() BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x', id => 'a', controls => [knob(1, id => 'a')]) AS chart; END;\nFROM one_row |> SELECT c(id => 'one') AS chart"),
            "In c: the id `a` names a mark of the view of component c and this instance of component knob, which its events would not tell apart",
            "c(id => 'one')",
        ),
        (
            format!("{knob}\nCREATE COMPONENT c() BEGIN FROM one_row |> SELECT knob(1, size => 2) AS chart; END;\nFROM one_row |> SELECT c(id => 'x') AS chart"),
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
    let text = format!(
        "{knob}\nCREATE COMPONENT c() BEGIN FROM one_row |> SELECT knob(1, size => 2) AS chart; END;\nFROM one_row |> SELECT vconcat(c(id => 'x'), c(id => 'y')) AS chart"
    );
    let analysis = pass::analysis(&text);
    assert_eq!(analysis.diagnostics.len(), 2, "{:?}", analysis.diagnostics);
}

#[test]
fn two_instances_keep_the_variables_of_their_private_parts_apart() {
    let text = format!(
        "DECLARE t INT64 WITH STREAM;\nDECLARE u INT64 WITH STREAM;\n{KNOB}\n{PANEL}\n\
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
    assert_eq!(
        names,
        ["p.a.val", "p.b.val", "q.a.val", "q.b.val", "t", "u"]
    );
}

/// A module whose public slider and range slider share its private knob, which writes `k` into
/// its target.
const SLIDERS: &str = "MODULE sliders;
CREATE PRIVATE COMPONENT knob(k INT64 NOT AGGREGATE, OUT v STREAM (value INT64) DEFAULT NULL)
BEGIN
    DECLARE val INT64 DEFAULT k;
    INSERT INTO v VALUES (val);
    FROM one_row
    |> SELECT val
    |> AGGREGATE mark_text(x => value(0.5), y => value(0.5), text => CONCAT('knob ', CAST(val AS STRING)), id => 'thumb') AS chart;
END;
CREATE PUBLIC COMPONENT one_knob(OUT v STREAM (value INT64))
BEGIN
    FROM one_row |> SELECT knob(3, &v) AS chart;
END;
CREATE PUBLIC COMPONENT two_knobs(OUT lo STREAM (value INT64), OUT hi STREAM (value INT64))
BEGIN
    FROM one_row |> SELECT hconcat(knob(1, &lo, id => 'lo'), knob(9, &hi, id => 'hi')) AS chart;
END;
";

#[tokio::test]
async fn the_public_components_of_a_module_share_its_private_component() {
    let catalog = pass::catalog().with_module(&["sliders"], SLIDERS);
    let text = "DECLARE a INT64 WITH STREAM;\nDECLARE lo INT64 WITH STREAM;\nDECLARE hi INT64 WITH STREAM;\nIMPORT MODULE sliders;\n\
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
    let scopes = &resolved.tree.plots[0].components;
    assert_eq!(scopes[1].type_name, "knob");
    assert_eq!(scopes[1].module.as_deref(), Some("sliders"));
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
    let text = format!(
        "{KNOB}
{PANEL}
CREATE COMPONENT ends(v FLOAT64) BEGIN
    FROM GROUP ROWS |> AGGREGATE mark_text(text => FORMAT('%.0f to %.0f', MIN(v), MAX(v)), id => 'label') AS chart;
END;
CREATE COMPONENT strip(v FLOAT64) BEGIN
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
    let text = "CREATE COMPONENT tick() BEGIN FROM one_row |> AGGREGATE mark_rule(x => value(0.5), id => 'r') AS chart; END;
CREATE COMPONENT ruler() BEGIN FROM one_row |> AGGREGATE mark_rule(x => value(0.2), id => 'base', controls => [tick(id => 't')]) AS chart; END;
FROM penguins |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm, controls => [ruler(id => 'g')]) AS chart";
    let analysis = pass::analysis(text);
    let messages: Vec<&str> = (analysis.diagnostics.iter())
        .map(|diagnostic| diagnostic.message.as_str())
        .collect();
    assert_eq!(
        messages,
        [
            "In ruler: Component tick draws in `controls => [...]` of a view that draws as a control itself, and a control holds no controls"
        ]
    );
}

#[test]
fn a_call_whose_id_names_an_instance_of_another_component_reports_the_clash() {
    let catalog = pass::catalog().with_module(&["sliders"], SLIDERS);
    let red = label_component("red");
    let cases = [
        (
            format!(
                "DECLARE a INT64 WITH STREAM;\nIMPORT MODULE sliders;\n{red}\nFROM one_row |> SELECT red('a', id => 'x') AS chart;\nFROM one_row |> SELECT sliders.one_knob(&a, id => 'x') AS chart"
            ),
            "The instance ID `x` is already declared in this scope",
            "sliders.one_knob(&a, id => 'x')",
        ),
        (
            format!(
                "DECLARE a INT64 WITH STREAM;\nIMPORT MODULE sliders;\n{red}\nFROM one_row |> SELECT sliders.one_knob(&a, id => 'x') AS chart;\nFROM one_row |> SELECT red('a', id => 'x') AS chart"
            ),
            "The instance ID `x` is already declared in this scope",
            "red('a', id => 'x')",
        ),
        (
            format!(
                "DECLARE a INT64 WITH STREAM;\nIMPORT MODULE sliders.*;\n{red}\nFROM one_row |> SELECT red('a', id => 'x') AS chart;\nFROM one_row |> SELECT one_knob(&a, id => 'x') AS chart"
            ),
            "The instance ID `x` is already declared in this scope",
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
                .is_some_and(|help| help.contains("first call")),
            "{found:?}"
        );
    }
}

/// A component whose view holds two private parts that brush `sel` over the rows that `filter`
/// keeps, one part with its own id and one with a generated id, and a script statement that
/// reads the rows that `script_filter` keeps.
fn brushed_pair(filter: &str, script_filter: &str) -> String {
    format!(
        "DECLARE f SELECTION;\nIMPORT MODULE avenger.tools.*;\n{BRUSH_HISTOGRAM}\n\
         CREATE COMPONENT pair(INOUT sel SELECTION) BEGIN\n\
             FROM penguins |> WHERE {filter} |> AGGREGATE vconcat(brush_histogram(&sel, body_mass_g, id => 'a'), brush_histogram(&sel, body_mass_g)) AS chart;\n\
         END;\n\
         FROM one_row |> SELECT pair(&f, id => 'p') AS controls;\n\
         FROM penguins |> WHERE {script_filter} |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm) AS chart"
    )
}

/// The plan of the query `index` of `text` (counting only query statements), which names the
/// marks whose clauses its reads of a selection skip.
fn query_plan(text: &str, index: usize) -> String {
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{text}: {:?}",
        analysis.diagnostics
    );
    analysis
        .statements
        .iter()
        .filter_map(|stmt| match &stmt.plan {
            StatementPlan::Query(plan) => Some(plan.display_indent().to_string()),
            _ => None,
        })
        .nth(index)
        .unwrap_or_else(|| panic!("query {index} exists"))
}

#[tokio::test]
async fn exclude_of_an_instance_skips_the_clauses_of_the_marks_of_its_private_parts() {
    let text = format!(
        "DECLARE f SELECTION;\nIMPORT MODULE avenger.tools.*;\n{BRUSH_HISTOGRAM}\n\
         CREATE COMPONENT pair(INOUT sel SELECTION) BEGIN\n\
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
    // In the script, the instance id (case-insensitively) excludes all descendant marks via prefix
    // matching at runtime.
    let plan = query_plan(&brushed_pair("TRUE", "selected(f, exclude => 'P')"), 1);
    assert!(plan.contains("List([p])"), "{plan}");
    // In the body, the local id of a part (case-insensitively) resolves to its canonical qualified
    // instance id `p.a`.
    let plan = query_plan(&brushed_pair("selected(sel, exclude => 'A')", "TRUE"), 0);
    assert!(plan.contains("List([p.a])"), "{plan}");
    assert!(!plan.contains("p.brush_histogram_1"), "{plan}");
    assert!(avenger_selection::owner_matches("p", "p.a.bars"));
    assert!(avenger_selection::owner_matches(
        "p",
        "p.brush_histogram_1.bars"
    ));
    assert!(avenger_selection::owner_matches("p.a", "p.a.bars"));
    assert!(!avenger_selection::owner_matches(
        "p.a",
        "p.brush_histogram_1.bars"
    ));
}

#[test]
fn a_component_cannot_read_raw_history_from_a_module() {
    let module = "MODULE hidden; CREATE PUBLIC COMPONENT counter(OUT n STREAM (value INT64)) BEGIN
        INSERT INTO n FROM avenger.events |> AGGREGATE COUNT(*) AS value;
        FROM one_row |> AGGREGATE mark_text(text=>'ok') AS chart;
    END;";
    let catalog = pass::catalog().with_module(&["hidden"], module);
    let text = "DECLARE n INT64 WITH STREAM; IMPORT MODULE hidden; FROM one_row |> SELECT hidden.counter(&n, id=>'c') AS chart";
    let a = pass::analysis_in(&catalog, text);
    assert!(
        a.diagnostics
            .iter()
            .any(|e| (e.message.contains("avenger.events is a stream")
                || e.message.contains("cannot be scanned directly"))
                && text[std::ops::Range::<usize>::from(e.range)].contains("counter")),
        "{:?}",
        a.diagnostics
    );
}
#[test]
fn a_read_of_the_new_events_in_a_view_of_a_module_is_an_error_at_the_call() {
    let module = "MODULE fresh;\nCREATE PUBLIC COMPONENT fresh() BEGIN FROM STREAM_NEW(avenger.events) |> AGGREGATE mark_text(x => value(0.5), y => value(0.5), text => CAST(COUNT(*) AS STRING), id => 't') AS chart; END;";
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
    // Under the streams model, multiple writers to the same OUT stream compose cleanly.
    let twin = |view: &str, body: &str| {
        format!(
            "DECLARE t INT64 WITH STREAM;\n{KNOB}\nCREATE COMPONENT twin(OUT total STREAM (value INT64)) BEGIN {body}FROM one_row |> SELECT {view} AS chart; END;\nFROM one_row |> SELECT twin(&t, id => 'p') AS chart"
        )
    };
    for text in [
        twin("hconcat(knob(5, &total, id => 'a'), knob(7, &total, id => 'b'))", ""),
        twin("knob(5, &total, id => 'a')", "INSERT INTO total VALUES (1); "),
        "DECLARE t STRING DEFAULT '' WITH STREAM;\nIMPORT MODULE avenger.controls.text_input;\nCREATE COMPONENT nudge(OUT v STREAM (value STRING)) BEGIN INSERT INTO v VALUES ('hi'); FROM one_row |> AGGREGATE mark_text(x => value(0.5), y => value(0.5), text => 'hi', id => 'thumb') AS chart; END;\nCREATE COMPONENT twin(val STRING NOT AGGREGATE, OUT total STREAM (value STRING)) BEGIN FROM one_row |> SELECT hconcat(nudge(&total, id => 'a'), text_input(val, &total, id => 's')) AS chart; END;\nFROM one_row |> SELECT twin(t, &t, id => 'p') AS chart".to_string(),
        twin("hconcat(knob(5, &total, id => 'a'), knob(7, id => 'b'))", ""),
    ] {
        let analysis = pass::analysis(&text);
        assert!(
            analysis.diagnostics.is_empty(),
            "{text}: {:?}",
            analysis.diagnostics
        );
    }
    // Two SET statements targeting the same variable inside a component body remain an error.
    let dup_set = "CREATE COMPONENT bad() BEGIN DECLARE x INT64; SET x = 1; SET x = 2; FROM one_row |> AGGREGATE mark_text(text => CAST(x AS STRING)) AS chart; END;\nFROM one_row |> SELECT bad(id => 'p') AS chart";
    let errors = pass::errors(dup_set);
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].0.contains("already has a defining SET"),
        "{errors:?}"
    );
}

#[test]
fn a_default_of_a_variable_that_a_parent_passes_to_an_out_target_of_a_part_is_an_error() {
    // A plain variable (without WITH STREAM) passed to a parent's OUT stream target is an error.
    let text = format!(
        "DECLARE t INT64 DEFAULT 0;\n{KNOB}\nCREATE COMPONENT twin(OUT total STREAM (value INT64)) BEGIN FROM one_row |> SELECT knob(5, &total, id => 'a') AS chart; END;\nFROM one_row |> SELECT twin(&t, id => 'p') AS chart"
    );
    let analysis = pass::analysis(&text);
    let found: Vec<(String, String)> = (analysis.diagnostics.iter())
        .map(|diagnostic| {
            let range = std::ops::Range::<usize>::from(diagnostic.range);
            (diagnostic.message.clone(), text[range].to_string())
        })
        .collect();
    assert_eq!(
        found,
        [(
            "Variable `t` is not a writable stream".to_string(),
            "t".to_string(),
        )]
    );
    // A parent-local variable without WITH STREAM passed to an OUT stream of a part must report
    // the local name `local_v` without leaking the mangled `p.local_v`.
    let text = format!(
        "{KNOB}\nCREATE COMPONENT twin() BEGIN DECLARE local_v INT64 DEFAULT 0; FROM one_row |> SELECT knob(5, &local_v, id => 'a') AS chart; END;\nFROM one_row |> SELECT twin(id => 'p') AS chart"
    );
    let analysis = pass::analysis(&text);
    assert_eq!(analysis.diagnostics.len(), 1, "{:?}", analysis.diagnostics);
    assert!(
        !analysis.diagnostics[0].message.contains("p.local_v"),
        "{:?}",
        analysis.diagnostics[0]
    );
    assert!(
        analysis.diagnostics[0]
            .message
            .contains("Variable `local_v` is not a writable stream"),
        "{:?}",
        analysis.diagnostics[0]
    );
    // A forwarded OUT stream of an incompatible column type is rejected at the call.
    let text = format!(
        "DECLARE t STRING WITH STREAM;\n{KNOB}\nCREATE COMPONENT twin(OUT total STREAM (value STRING)) BEGIN FROM one_row |> SELECT knob(5, &total, id => 'a') AS chart; END;\nFROM one_row |> SELECT twin(&t, id => 'p') AS chart"
    );
    let messages: Vec<String> = analysis_messages(&text);
    assert_eq!(
        messages,
        ["In twin: OUT stream `v` writes INT64 to `value`, which cannot widen losslessly to STRING"]
    );
}

fn analysis_messages(text: &str) -> Vec<String> {
    pass::analysis(text)
        .diagnostics
        .into_iter()
        .map(|diagnostic| diagnostic.message)
        .collect()
}

#[test]
fn component_cycle_ignores_functions_with_the_same_name() {
    let text = "CREATE FUNCTION helper(n INT64) AS (n + 1);
CREATE COMPONENT outer_c() BEGIN
    FROM one_row |> AGGREGATE mark_text(text => CAST(helper(1) AS STRING), id => 't') AS chart;
END;
FROM one_row |> SELECT outer_c(id => 'o') AS chart";
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
}

#[tokio::test]
async fn standard_tools_crosshair_and_controls_playback_analyze_and_build() {
    // Zero-arg crosshair and target-bound crosshair via module import.
    let zero_arg = "IMPORT MODULE avenger.tools.*;
FROM UNNEST([STRUCT(10.0 AS a, 20.0 AS b), STRUCT(30.0, 40.0)])
|> AGGREGATE mark_symbol(x => a, y => b, tools => [crosshair()]) AS chart";
    let analysis = pass::analysis(zero_arg);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let built = chart(zero_arg).await;
    assert_eq!(built.resolve().tree.plots.len(), 1);

    let resolved = built.resolve();
    let scope = resolved
        .tree
        .layers
        .iter()
        .find_map(|l| l.layer.scopes().first())
        .unwrap();
    assert_eq!(scope.type_name, "crosshair");
    assert_eq!(scope.module.as_deref(), Some("avenger.tools"));

    let bound = "DECLARE cx FLOAT64 WITH STREAM;
DECLARE cy FLOAT64 WITH STREAM;
IMPORT MODULE avenger.tools;
FROM UNNEST([STRUCT(10.0 AS a, 20.0 AS b), STRUCT(30.0, 40.0)])
|> AGGREGATE mark_symbol(
    x => a,
    y => b,
    tools => [tools.crosshair(&cx, &cy, axes => 'x', readout => FALSE, id => 'inspect')],
) AS chart";
    let analysis = pass::analysis(bound);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    chart(bound).await;

    // Playback scrubber as a plot control and as a standalone cell.
    let control = "DECLARE yr FLOAT64 DEFAULT 1960 WITH STREAM;
IMPORT MODULE avenger.controls;
FROM UNNEST([STRUCT(1950.0 AS year, 1.0 AS v), STRUCT(2000.0, 2.0)])
|> AGGREGATE mark_symbol(
    x => year,
    y => v,
    controls => [controls.playback(yr, &yr, year, step => 5, every => 200, title => 'Year', id => 'play')],
) AS chart";
    let analysis = pass::analysis(control);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    chart(control).await;

    let standalone = "DECLARE t FLOAT64 DEFAULT 0 WITH STREAM;
IMPORT MODULE avenger.controls.*;
FROM UNNEST([0.0, 10.0]) AS step_val
|> AGGREGATE playback(t, &t, step_val, domain => [0.0, 10.0], step => 1, loop => FALSE, id => 'p') AS chart";
    let analysis = pass::analysis(standalone);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    chart(standalone).await;
}

#[tokio::test]
async fn create_tool_emits_tool_scope_and_create_component_emits_component_scope() {
    use avenger_chart::proto::ScopeKind;
    let text = "CREATE TOOL mean_rule(spot FLOAT64 NOT AGGREGATE)
OPTIONS (focusable = TRUE)
BEGIN
    FROM one_row
    |> AGGREGATE layer(
        mark_rule(x => spot, id => 'rule'),
        mark_text(x => spot, text => 'Mean', id => 'caption')
    ) AS chart;
END;
CREATE COMPONENT badge()
BEGIN
    FROM one_row
    |> AGGREGATE mark_text(x => value(0.5), y => value(0.5), text => 'ok', id => 'label') AS chart;
END;
FROM UNNEST([STRUCT(10.0 AS a, 20.0 AS b), STRUCT(30.0, 40.0)])
|> AGGREGATE mark_symbol(
    title => 'Observations',
    x => a,
    y => b,
    tools => [mean_rule(20.0, id => 'mean', classes => ['Guide'])],
    controls => [badge(id => 'tag', classes => ['Guide'], orient => 'top')],
) AS chart";
    let built = chart(text).await;
    let resolved = built.resolve();
    let tool = resolved
        .tree
        .layers
        .iter()
        .find_map(|l| l.layer.scopes().iter().find(|s| s.id == "mean"))
        .unwrap();
    assert_eq!(tool.classes, ["Guide"]);
    assert_eq!(tool.type_name, "mean_rule");
    assert_eq!(tool.module, None);
    type ScopedLayer<'a> = (String, Vec<(&'a str, ScopeKind)>, bool);
    let scoped: Vec<ScopedLayer<'_>> = (resolved.tree.layers.iter())
        .filter(|layer| {
            !layer.layer.scopes().is_empty()
                || !resolved.tree.plots[layer.plot].components.is_empty()
        })
        .map(|layer| {
            let scopes = resolved.tree.plots[layer.plot]
                .components
                .iter()
                .map(|s| (s.id.as_str(), ScopeKind::Component))
                .chain(
                    layer
                        .layer
                        .scopes()
                        .iter()
                        .map(|s| (s.id.as_str(), ScopeKind::Tool)),
                )
                .collect();
            (
                layer.identity.name(),
                scopes,
                layer.layer.scopes().iter().any(|s| s.focusable()),
            )
        })
        .collect();
    assert_eq!(
        scoped,
        [
            (
                "mean.rule".to_string(),
                vec![("mean", ScopeKind::Tool)],
                true,
            ),
            (
                "mean.caption".to_string(),
                vec![("mean", ScopeKind::Tool)],
                true,
            ),
            (
                "tag.label".to_string(),
                vec![("tag", ScopeKind::Component)],
                false,
            ),
        ]
    );
    // The two marks share a focusable tool. An opacity rule on one mark
    // leaves the title, top control and plot allocation unchanged.
    let mut styled = styled_evaluator(
        &built,
        "tool.Guide[type=mean_rule] mark#rule { opacity: 0.25; }",
    );
    let mut baseline = evaluator(&built);
    let tree = styled.style_tree();
    assert_eq!(
        tree.nodes()
            .filter(|&id| tree.node(id).element == avenger_style::Element::Tool)
            .count(),
        1
    );
    let rule = tree
        .nodes()
        .find(|&node| tree.node(node).id.as_deref() == Some("rule"))
        .unwrap();
    for host in [
        avenger_style::HostInputs::default(),
        avenger_style::HostInputs::sized(420., 300.),
    ] {
        assert_eq!(
            styled.styles(&host)[rule].number(avenger_style::Property::Opacity),
            Some(0.25)
        );
        let actual = styled.evaluate(&host).unwrap();
        let expected = baseline.evaluate(&host).unwrap();
        assert_eq!(actual.plots[0].rect, expected.plots[0].rect);
        assert_eq!(actual.plots[1].rect, expected.plots[1].rect);
        assert!(actual.plots[1].rect[1] < actual.plots[0].rect[1]);
    }
}

#[tokio::test]
async fn component_inputs_give_an_empty_array_its_element_type() {
    for ty in ["STRING", "BYTES", "STRUCT<age INT64>"] {
        for (options, source, op, arg) in [
            ("", "GROUP ROWS", "AGGREGATE", "[]"),
            ("NOT AGGREGATE", "one_row", "SELECT", "[]"),
            ("DEFAULT [] NOT AGGREGATE", "one_row", "SELECT", ""),
        ] {
            let sql = format!("CREATE COMPONENT show_len(xs ARRAY<{ty}> {options}) BEGIN
                FROM {source} |> AGGREGATE mark_text(text => CAST(ARRAY_LENGTH(xs) AS STRING)) AS chart;
                END;
                FROM one_row |> {op} show_len({arg}) AS chart");
            chart(&sql).await;
        }
    }
}

#[tokio::test]
async fn selection_writers_bind_each_histograms_field() {
    let sql = "
DECLARE picked SELECTION OPTIONS (resolution = 'intersect');

CREATE VIEW birds AS (
  FROM UNNEST([1, 2, 3, 4]) AS bird
  |> SELECT bird, IF(bird <= 2, 4000, 5000) AS grams, IF(bird IN (1, 3), 200, 215) AS mm
);
CREATE COMPONENT range_histogram(
  INOUT sel SELECTION,
  v INT64 COLUMN,
  lo INT64 NOT AGGREGATE,
  hi INT64 NOT AGGREGATE,
  enabled BOOL DEFAULT TRUE NOT AGGREGATE
) BEGIN
  SET sel = IF(enabled, v BETWEEN lo AND hi, NULL) OPTIONS (id = 'range');

  FROM GROUP ROWS
  |> AGGREGATE mark_bar(x => bin(v), y => COUNT(*)) AS chart;
END;

FROM birds
|> WHERE selected(picked, exclude => 'mass')
|> AGGREGATE range_histogram(&picked, grams, 3500, 4500, id => 'mass') AS chart;

FROM birds
|> WHERE selected(picked, exclude => 'fin')
|> AGGREGATE range_histogram(&picked, mm, 190, 205, id => 'fin') AS chart;

FROM birds |> WHERE picked |> SELECT bird |> ORDER BY bird
";
    let analysis = pass::analysis(sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let writers: Vec<_> = analysis
        .statements
        .iter()
        .filter_map(|s| match &s.plan {
            StatementPlan::Clause(plan) => {
                Some((plan.id.as_str(), plan.conditions[0].field.as_str()))
            }
            _ => None,
        })
        .collect();
    assert_eq!(writers, [("mass.range", "grams"), ("fin.range", "mm")]);
    let rows = pass::run(sql).await.unwrap();
    assert_eq!(
        pretty_format_batches(&rows).unwrap().to_string(),
        "+------+\n| bird |\n+------+\n| 1    |\n+------+"
    );
}

#[test]
fn column_parameters_require_named_sources_even_without_a_selection() {
    let sql = "CREATE COMPONENT strip(v INT64 COLUMN, w INT64) BEGIN
        FROM GROUP ROWS |> AGGREGATE mark_symbol(x=>v,y=>w) AS chart;
        END;
        FROM t |> EXTEND x + 1 AS k |> AGGREGATE strip(k, x+2) AS chart";
    assert!(pass::errors(sql).is_empty(), "{:?}", pass::errors(sql));
    for arg in ["x+1", "1"] {
        let bad = sql.replace("strip(k,", &format!("strip({arg},"));
        let errors = pass::errors(&bad);
        assert!(
            errors
                .iter()
                .any(|(msg, _)| msg.contains("needs a named column")),
            "{errors:?}"
        );
    }
}

#[tokio::test]
async fn only_ordinary_row_parameters_require_group_rows() {
    let sql = "CREATE COMPONENT c(v INT64 COLUMN) BEGIN
        FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart;
        END; FROM t |> WHERE FALSE |> AGGREGATE c(x) AS chart";
    chart(sql).await;
    let extra = sql.replace("c(x) AS chart", "c(x) AS chart, 1 AS n");
    assert!(pass::errors(&extra)
        .iter()
        .any(|(msg, at)| msg.contains("non-aggregate") && at == "1 AS n"));
    let mixed = sql
        .replace("v INT64 COLUMN", "v INT64 COLUMN, w INT64")
        .replace("c(x)", "c(x, x)");
    let errors = pass::errors(&mixed);
    assert!(
        errors
            .iter()
            .any(|(msg, _)| msg.contains("row parameter `w`")),
        "{errors:?}"
    );
}

#[test]
fn selection_fields_require_column_in_the_definition_and_each_forwarder() {
    let inner = "CREATE COMPONENT inner_plot(INOUT sel SELECTION, v ANY TYPE COLUMN) BEGIN
        SET sel = v = 2;
        FROM GROUP ROWS |> AGGREGATE mark_symbol(x=>v) AS chart;
        END;";
    let plain = inner.replace(" COLUMN", "");
    assert!(pass::errors(&plain).is_empty());
    let errors = pass::errors(&format!(
        "DECLARE picked SELECTION; {plain} FROM t |> AGGREGATE inner_plot(&picked, x) AS chart"
    ));
    assert!(
        errors
            .iter()
            .any(|(msg, _)| msg.contains("requires a COLUMN parameter")),
        "{errors:?}"
    );
    for arg in ["x", "x+1"] {
        let bad = format!(
            "DECLARE picked SELECTION; {inner}
            CREATE COMPONENT panel(INOUT sel SELECTION, arg ANY TYPE) BEGIN
            FROM GROUP ROWS |> AGGREGATE inner_plot(&sel, arg) AS chart;
            END;
            FROM t |> AGGREGATE panel(&picked, {arg}) AS chart"
        );
        let errors = pass::errors(&bad);
        assert!(
            errors
                .iter()
                .any(|(msg, _)| msg.contains("Forwarding `arg`")),
            "{arg}: {errors:?}"
        );
    }
}

const FIELD_TOOL: &str =
    "CREATE TOOL threshold(INOUT sel SELECTION, v ANY TYPE COLUMN, lo INT64 NOT AGGREGATE)
BEGIN
    DECLARE high INT64 DEFAULT 2;
    SET sel = lo <= v AND v <= high;
    FROM one_row |> AGGREGATE mark_rule(x => lo, id => 'set_sel') AS chart;
END;";

#[tokio::test]
async fn a_field_only_tool_needs_no_input_rows_and_checks_the_source_even_without_readers() {
    let text = format!("DECLARE picked SELECTION; DECLARE v INT64; {FIELD_TOOL}
        FROM t |> WHERE FALSE
        |> AGGREGATE mark_bar(x => x, y => COUNT(*), tools => [threshold(&picked, x, 2, id => 'mass')]) AS chart;");
    assert_eq!(
        pass::rows(&format!("{text} FROM t |> WHERE picked |> SELECT x")).await,
        pass::rows("FROM t |> WHERE x=2 |> SELECT x").await
    );
    let a = pass::analysis(&text);
    // A printed SELECT layer(...) would put the tool's column out of scope.
    assert_eq!(a.lift(&text).unwrap().text, text);
    assert!(a
        .statements
        .iter()
        .any(|s| matches!(&s.plan,StatementPlan::Clause(c) if c.id=="mass.set_sel_2")));
    for (arg, msg) in [("x+1", "named column"), ("s", "losslessly")] {
        let invalid = text.replace("&picked, x,", &format!("&picked, {arg},"));
        let errors = pass::errors(&invalid);
        assert!(
            errors.iter().any(|(error, _)| error.contains(msg)),
            "{errors:?}"
        );
    }
}

#[test]
fn a_repeated_tool_requires_one_set_of_panel_keys() {
    for grouping in ["ROLLUP(x)", "CUBE(x)", "GROUPING SETS ((x), ())"] {
        let sql = format!(
            "DECLARE picked SELECTION; {FIELD_TOOL}
            FROM t |> AGGREGATE mark_symbol(x => x,
              tools => [threshold(&picked, x, 2)]) AS chart GROUP BY {grouping}"
        );
        let errors = pass::errors(&sql);
        assert!(
            errors
                .iter()
                .any(|(msg, _)| msg.contains("do not support ROLLUP")),
            "{grouping}: {errors:?}"
        );
    }
}

#[tokio::test]
async fn nested_writers_forward_the_field_and_reserve_their_owner_before_the_first_read() {
    let catalog = pass::catalog().with_module(
        &["controls"],
        "MODULE controls;
        CREATE PRIVATE COMPONENT inner_plot(INOUT s SELECTION, v ANY TYPE COLUMN) BEGIN
          SET s = v = 2 OPTIONS (id='range');
          FROM GROUP ROWS |> AGGREGATE mark_bar(x=>v,y=>COUNT(*)) AS chart;
        END;
        CREATE PUBLIC COMPONENT panel(INOUT sel SELECTION, arg ANY TYPE COLUMN) BEGIN
          FROM GROUP ROWS |> AGGREGATE inner_plot(&sel, arg, id=>'part') AS chart;
        END;",
    );
    let head = "IMPORT MODULE controls; DECLARE picked SELECTION;
        FROM t |> WHERE selected(picked, exclude=>'MASS.PART.RANGE') |> SELECT x;";
    let call = "FROM t |> AGGREGATE controls.panel(&picked,x,id=>'mass') AS chart;";
    let sql = format!("{head}{call} FROM t |> WHERE picked |> SELECT x");
    let a = pass::analysis_in(&catalog, &sql);
    assert!(a.diagnostics.is_empty(), "{:?}", a.diagnostics);
    let first = a
        .statements
        .iter()
        .find_map(|s| match &s.plan {
            StatementPlan::Query(q) => Some(q),
            _ => None,
        })
        .unwrap();
    assert!(first
        .display_indent()
        .to_string()
        .contains("mass.part.range"));
    let rows = pass::run_in(&pass::session(), &catalog, &sql)
        .await
        .unwrap();
    assert_eq!(rows[0].num_rows(), 1);
    let bad = format!(
        "{head}{call}FROM t |> SELECT x AS other |> AGGREGATE controls.panel(&picked,other,id=>'mass') AS chart;"
    );
    let a = pass::analysis_in(&catalog, &bad);
    assert!(
        a.diagnostics
            .iter()
            .any(|d| d.message.contains("already declared")
                && usize::from(d.range.start()) >= head.len() + call.len()),
        "{:?}",
        a.diagnostics
    );
}

#[test]
fn a_module_writer_reports_its_call_and_keeps_the_selection_target_local() {
    for (body, want) in [
        ("SET picked = v > 0;", "picked"),
        ("SET sel = IF(v > 0, v = 2, NULL);", "row parameter"),
        ("SET sel = v BETWEEN 0 AND v;", "row parameter"),
        ("SET sel = v > 0 OPTIONS (id='bars');", "names a"),
        ("SET sel = v > 0 OPTIONS (every=100);", "only the id"),
        (
            "DECLARE n INT64 DEFAULT (
               FROM UNNEST([1]) AS x |> WHERE sel |> AGGREGATE COUNT(*)
             );
             SET sel = v > n;",
            "before its SET",
        ),
    ] {
        let module = format!(
            "MODULE plots;
            CREATE PUBLIC COMPONENT panel(INOUT sel SELECTION, v INT64 COLUMN) BEGIN
            {body}
            FROM GROUP ROWS |> AGGREGATE mark_bar(x=>v, y=>COUNT(*), id=>'bars') AS chart;
            END;"
        );
        let catalog = pass::catalog().with_module(&["plots"], &module);
        let call = "plots.panel(&picked,x,id=>'mine')";
        let sql = format!(
            "IMPORT MODULE plots; DECLARE picked SELECTION; FROM t |> AGGREGATE {call} AS chart"
        );
        let a = pass::analysis_in(&catalog, &sql);
        assert!(
            a.diagnostics.iter().any(|d| {
                d.message.contains(want) && &sql[std::ops::Range::<usize>::from(d.range)] == call
            }),
            "{body}: {:?}",
            a.diagnostics
        );
    }
}

#[tokio::test]
async fn excluding_a_component_stops_at_the_dot_and_excluding_all_differs_from_empty() {
    let sql = "DECLARE picked SELECTION OPTIONS (resolution='intersect');
        CREATE COMPONENT plot(INOUT sel SELECTION, v INT64 COLUMN, lo INT64 NOT AGGREGATE) BEGIN
          SET sel = v >= lo;
          FROM GROUP ROWS |> AGGREGATE mark_bar(x=>v,y=>COUNT(*)) AS chart;
        END;
        FROM t |> AGGREGATE plot(&picked,x,3,id=>'mass') AS chart;
        FROM t |> AGGREGATE plot(&picked,x,2,id=>'mass2') AS chart;
        FROM t |> WHERE selected(picked,empty=>'none',exclude=>'MASS') |> SELECT x";
    assert_eq!(
        pass::rows(sql).await,
        pass::rows("FROM t |> WHERE x >= 2 |> SELECT x").await
    );
    let all = sql.replace("'MASS'", "['MASS','mass2.SET_SEL']");
    assert_eq!(
        pass::rows(&all).await,
        pass::rows("FROM t |> SELECT x").await
    );
    assert!(pass::errors(&sql.replace("'MASS'", "'set_sel'"))
        .iter()
        .any(|(msg, _)| msg.contains("does not name")));
}

#[tokio::test]
async fn repeated_components_bind_their_own_previous_tables() {
    let sql = "CREATE COMPONENT counter(step INT64 NOT AGGREGATE)
        BEGIN
          CREATE TABLE counts (n INT64) OPTIONS (every = 'frame') AS (
             FROM avenger.previous.counts |> AGGREGATE IFNULL(MAX(n),0) + step AS n
          );
          FROM counts |> AGGREGATE mark_text(text => CAST(n AS STRING)) AS chart;
        END;
        FROM one_row |> SELECT hconcat(counter(2, id => 'fast'), counter(1, id => 'slow')) AS chart";
    let analysis = pass::analysis(sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let names: Vec<_> = analysis
        .statements
        .iter()
        .filter_map(|s| match &s.plan {
            StatementPlan::Table { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(names, ["fast.counts", "slow.counts"]);
    chart(sql).await;
}

#[tokio::test]
async fn grouped_components_share_the_filtered_input_only_within_one_panel() {
    let sql = "CREATE COMPONENT dots(v INT64) BEGIN
          FROM GROUP ROWS |> AGGREGATE mark_symbol(x => v) AS chart;
        END;
        FROM UNNEST([1, 2, 3]) AS i |> EXTEND MOD(i, 2) AS k
        |> AGGREGATE dots(i) AS chart, COUNT(*) AS n, SUM(i) AS total GROUP BY k
        |> SELECT k, n, total";
    assert_eq!(
        pass::rows(sql).await,
        pass::rows(
            "FROM UNNEST([1, 2, 3]) AS i
            |> AGGREGATE COUNT(*) AS n, SUM(i) AS total GROUP BY MOD(i, 2) AS k"
        )
        .await
    );
}

#[tokio::test]
async fn grouped_interval_panels_match_sql_groups() {
    let component = "DECLARE picked SELECTION;
        CREATE COMPONENT dots(INOUT sel SELECTION, v INT64 COLUMN) BEGIN
          SET sel = v > 0;
          FROM GROUP ROWS |> AGGREGATE mark_symbol(x => v) AS chart;
        END;";
    for key in ["d", "STRUCT(d AS span)", "[d]"] {
        let source = format!(
            "FROM UNNEST([INTERVAL 1 DAY, INTERVAL 24 HOUR, INTERVAL 2 DAY, NULL, NULL])
             AS d WITH OFFSET AS i |> SELECT i, {key} AS duration"
        );
        let grouped = format!(
            "{component} {source}
             |> AGGREGATE dots(&picked, i, id => 'plot') AS chart, COUNT(*) AS n, SUM(i) AS total
                GROUP BY duration
             |> SELECT n, total"
        );
        let reference = format!(
            "{source} |> AGGREGATE COUNT(*) AS n, SUM(i) AS total GROUP BY duration
             |> SELECT n, total"
        );
        assert_eq!(
            pass::rows(&grouped).await,
            pass::rows(&reference).await,
            "{key}"
        );
    }
}

#[tokio::test]
async fn grouped_interval_exclusion_skips_the_writer_for_both_representations() {
    let sql = "DECLARE picked SELECTION;
        CREATE COMPONENT dots(INOUT sel SELECTION, v INT64 COLUMN) BEGIN
          SET sel = v > 100;
          FROM GROUP ROWS |> AGGREGATE mark_symbol(x => v) AS chart;
        END;
        FROM UNNEST([INTERVAL 1 DAY]) AS d WITH OFFSET AS i
        |> AGGREGATE dots(&picked, i, id => 'plot') AS chart GROUP BY d;
        FROM UNNEST([INTERVAL 1 DAY, INTERVAL 24 HOUR, INTERVAL 2 DAY]) AS d WITH OFFSET AS i
        |> WHERE selected(picked, exclude_partition => 'plot') |> SELECT i";
    assert_eq!(
        pass::rows(sql).await,
        pass::rows("FROM UNNEST([0,1]) AS i |> SELECT i").await
    );
}

#[tokio::test]
async fn state_rows_feed_private_views_tables_and_tuple_sets() {
    let text = "DECLARE n INT64 WITH STREAM;
    DECLARE total INT64 WITH STREAM;
    CREATE COMPONENT summary(OUT size_n STREAM (value INT64), OUT amount STREAM (value INT64), v ANY TYPE) BEGIN
      DECLARE local_n INT64;
      DECLARE local_amount INT64;
      CREATE VIEW choices AS (FROM GROUP ROWS AS g |> SELECT g.v AS v);
      CREATE TABLE local_data (v INT64) AS (FROM choices);
      SET (local_n, local_amount) = ((FROM local_data |> AGGREGATE COUNT(*)), (FROM GROUP ROWS |> AGGREGATE SUM(v)));
      INSERT INTO size_n VALUES (local_n);
      INSERT INTO amount VALUES (local_amount);
      FROM one_row |> AGGREGATE mark_text(text=>CAST(local_amount AS STRING)) AS chart;
    END;
    FROM t |> WHERE x>1 |> AGGREGATE summary(&n, &total, x*2) AS chart;
    FROM one_row |> SELECT n, total";
    let result = pass::table_text(text).await;
    assert!(result.contains("| 2 | 10"), "{result}");
}

const INPUT_SUMMARY: &str = "CREATE COMPONENT tally(result INT64 NOT AGGREGATE, OUT on_change STREAM (value INT64), v INT64) BEGIN
    CREATE VIEW visible AS (FROM GROUP ROWS |> WHERE v IS NOT NULL);
    INSERT INTO on_change FROM visible |> AGGREGATE COUNT(*) AS value;
    FROM visible |> AGGREGATE mark_text(text=>CAST(result AS STRING)) AS chart;
END;";

#[test]
fn state_rows_reject_current_feedback_through_views_and_sibling_calls() {
    for calls in [
        "tally(n, &n, x, id=>'writer')",
        "hconcat(tally(n, &n, x, id=>'writer'), tally(m, &m, x, id=>'reader'))",
        "hconcat(tally(m, &m, x, id=>'reader'), tally(n, &n, x, id=>'writer'))",
    ] {
        let text = format!(
            "DECLARE n INT64 DEFAULT 1 WITH STREAM; DECLARE m INT64 DEFAULT 1 WITH STREAM; {INPUT_SUMMARY}
            CREATE VIEW subset AS (FROM t |> WHERE x>=n);
            FROM subset |> AGGREGATE {calls} AS chart"
        );
        let errors = pass::errors(&text);
        assert!(
            errors.iter().any(|(m, _)| m.contains("cycle")
                || m.contains("Cycle")
                || m.contains("depends on")),
            "{text}: {errors:?}"
        );
    }
}

#[test]
fn state_rows_allow_current_upstream_data_and_explicit_snapshots() {
    for condition in ["x>=cutoff", "x>=avenger.previous.cutoff"] {
        let text = format!(
            "DECLARE n INT64 DEFAULT 1 WITH STREAM; DECLARE cutoff INT64 DEFAULT 1; SET cutoff=avenger.previous.cutoff+1 OPTIONS(every=100); {INPUT_SUMMARY}
            FROM t |> WHERE {condition} |> AGGREGATE tally(n,&n,x) AS chart"
        );
        assert_eq!(pass::errors(&text), [], "{text}");
    }
}

#[test]
fn state_rows_do_not_escape_into_timers_defaults_streams_or_selection_writers() {
    for stmt in [
        "SET n=(FROM derived |> AGGREGATE COUNT(*)) OPTIONS(every=100)",
        "CREATE TABLE timed (v INT64) OPTIONS(every=100) AS (FROM derived)",
        "CREATE STREAM bad AS (FROM derived)",
        "CREATE STREAM bad AS (FROM avenger.events |> WHERE EXISTS(FROM derived))",
        "SET pick = x > (FROM derived |> AGGREGATE COUNT(*))",
    ] {
        let sql = format!(
            "DECLARE sel SELECTION;
            CREATE COMPONENT sample(INOUT pick SELECTION, x INT64 COLUMN) BEGIN
            DECLARE n INT64;
            CREATE VIEW raw_rows AS (FROM GROUP ROWS |> SELECT x AS v);
            CREATE VIEW derived AS (FROM raw_rows);
            {stmt};
            FROM one_row |> AGGREGATE mark_text(text=>'ok') AS chart;
            END; FROM t |> AGGREGATE sample(&sel,x) AS chart"
        );
        let errors = pass::errors(&sql);
        assert!(
            errors.iter().any(|(m, _)| m.contains("GROUP ROWS")
                || m.contains("stream")
                || m.contains("Subqueries and windows")),
            "{stmt}: {errors:?}"
        );
    }
}

#[tokio::test]
async fn state_rows_in_nested_components_and_separate_panels() {
    let text = "CREATE COMPONENT label_count(v INT64) BEGIN
        DECLARE n INT64;
        SET n=(FROM GROUP ROWS |> AGGREGATE SUM(v));
        FROM one_row |> SELECT FORMAT('total %d',n) AS label |> AGGREGATE mark_text(text=>label) AS chart;
    END;
    CREATE COMPONENT pair(v INT64) BEGIN
        FROM GROUP ROWS |> AGGREGATE label_count(v*10, id=>'inner') AS chart;
    END;
    FROM t |> EXTEND MOD(x,2) AS k
    |> AGGREGATE pair(x, id=>'parent') AS chart GROUP BY k
    |> AGGREGATE facet_wrap(chart,k) AS chart";
    let hosted = text.replace(
        "label_count(v*10, id=>'inner')",
        "mark_symbol(x => v, controls => [label_count(v*10, id=>'inner')])",
    );
    for query in [text, &hosted] {
        let values = tables(&chart(query).await).join(" ");
        assert!(
            values.contains("total 20") && values.contains("total 40"),
            "{values}"
        );
    }
}

#[tokio::test]
async fn state_rows_only_read_the_projected_columns_and_do_not_add_a_table() {
    let text = "DECLARE n INT64 DEFAULT 0 WITH STREAM;
        CREATE COMPONENT summary(total INT64 NOT AGGREGATE, OUT on_change STREAM (value INT64), v FLOAT64) BEGIN
          INSERT INTO on_change FROM GROUP ROWS AS g |> WHERE g.v>1.5 |> AGGREGATE COUNT(*) AS value;
          FROM one_row |> AGGREGATE mark_text(text=>CAST(total AS STRING)) AS chart;
        END;
        FROM t |> AGGREGATE summary(n, &n, x) AS chart";
    let a = pass::analysis(text);
    assert!(a.diagnostics.is_empty(), "{:?}", a.diagnostics);
    assert!(!a
        .statements
        .iter()
        .any(|s| matches!(s.plan, StatementPlan::Table { .. })));
    let view = a.plan.as_ref().unwrap().display_indent().to_string();
    assert!(!view.contains("TableScan: t"), "{view}");
    chart(text).await;
    chart(&text.replace("FROM t", "FROM t |> WHERE FALSE")).await;
}

#[test]
fn state_rows_respect_selection_publication_even_with_exclusion() {
    for filter in ["f", "selected(f,exclude=>'writer')"] {
        let text = format!(
            "DECLARE f SELECTION; DECLARE n INT64 DEFAULT 0 WITH STREAM;
            SET f=x=1 OPTIONS(id='writer'); {INPUT_SUMMARY}
            FROM t |> WHERE {filter} |> AGGREGATE tally(n,&n,x) AS chart"
        );
        let errors = pass::errors(&text);
        assert!(
            errors
                .iter()
                .any(|(m, _)| m.contains("before its SET writers")),
            "{errors:?}"
        );
    }
    let text = format!(
        "DECLARE f SELECTION; DECLARE n INT64 DEFAULT 0 WITH STREAM; {INPUT_SUMMARY}
        FROM t |> WHERE f |> AGGREGATE tally(n,&n,x) AS chart"
    );
    assert_eq!(pass::errors(&text), []);
}

#[tokio::test]
async fn state_rows_in_tools_follow_the_host_filter_and_keep_the_host_scales() {
    let host = "mark_symbol(x=>body_mass_g,y=>flipper_length_mm,id=>'dots')";
    let input = "FROM penguins |> WHERE body_mass_g > 4000";
    let alone = chart(&format!("{input} |> AGGREGATE layer({host}) AS chart")).await;
    let text = format!(
        "CREATE TOOL snap<T>(v T, initial T NOT AGGREGATE) BEGIN
        DECLARE nearest T DEFAULT initial;
        SET nearest = (FROM GROUP ROWS |> ORDER BY ABS(v-4200) |> LIMIT 1 |> SELECT v);
        FROM one_row |> AGGREGATE mark_rule(x=>nearest, id=>'rule') AS chart;
        END;
        {input} |> AGGREGATE layer({host}, tools=>[snap(body_mass_g,4200.0,id=>'snap')]) AS chart"
    );
    let joined = chart(&text).await;
    assert_eq!(domains(&joined), domains(&alone));
    assert!(joined
        .resolve()
        .tree
        .layers
        .iter()
        .any(|l| l.identity.name() == "snap.rule" && l.layer.fits_no_scale()));
}

#[tokio::test]
async fn state_rows_materialize_only_on_request_and_timers_can_read_the_result() {
    let text = "DECLARE n FLOAT64 WITH STREAM;
        CREATE COMPONENT sample(OUT total STREAM (value FLOAT64), v FLOAT64) BEGIN
            DECLARE tick_value FLOAT64 DEFAULT 0;
            DECLARE local_total FLOAT64;
            CREATE TABLE held AS (FROM GROUP ROWS);
            SET tick_value=(FROM held |> AGGREGATE SUM(v)) OPTIONS(every=10);
            SET local_total=(FROM held |> AGGREGATE SUM(v));
            INSERT INTO total VALUES (local_total);
            FROM held |> AGGREGATE SUM(v) AS again
            |> SELECT IF(again=local_total,'shared','different') AS result
            |> AGGREGATE mark_text(text=>result) AS chart;
        END;
        FROM t |> AGGREGATE sample(&n,RAND()) AS chart";
    let a = pass::analysis(text);
    assert!(a.diagnostics.is_empty(), "{:?}", a.diagnostics);
    assert_eq!(
        a.statements
            .iter()
            .filter(|s| matches!(s.plan, StatementPlan::Table { .. }))
            .count(),
        1
    );
    let data = tables(&chart(text).await);
    assert!(data.iter().any(|t| t.contains("shared")), "{data:?}");
}

#[tokio::test]
async fn state_rows_in_module_instances_keep_caller_expressions_and_local_names_separate() {
    let module = "MODULE summaries;
        CREATE PUBLIC COMPONENT count_rows(OUT total STREAM (value INT64), quantity ANY TYPE) BEGIN
            CREATE VIEW local_items AS (FROM GROUP ROWS AS g |> WHERE g.quantity>2);
            INSERT INTO total FROM local_items |> AGGREGATE COUNT(*) AS value;
            FROM local_items |> AGGREGATE mark_text(text=>CAST(quantity AS STRING)) AS chart;
        END;";
    let catalog = pass::catalog().with_module(&["summaries"], module);
    let sql = "IMPORT MODULE summaries;
        DECLARE a INT64 WITH STREAM;
        DECLARE b INT64 WITH STREAM;
        CREATE FUNCTION twice(x INT64) AS (x*2);
        FROM t |> AGGREGATE hconcat(
            summaries.count_rows(&a,x,id=>'single'),
            summaries.count_rows(&b,twice(x),id=>'double')
        ) AS chart;
        FROM one_row |> SELECT a*10+b AS result";
    let batches = pass::run_in(&pass::session(), &catalog, sql).await.unwrap();
    let result = pretty_format_batches(&batches).unwrap().to_string();
    assert!(result.contains("| 12"), "{result}");
}

#[tokio::test]
async fn state_rows_preserve_nested_aggregate_ownership() {
    let sql = "DECLARE n INT64 WITH STREAM;
        CREATE COMPONENT count_rows(OUT total STREAM (value INT64), v INT64) BEGIN
            DECLARE local_total INT64;
            SET local_total=(FROM GROUP ROWS |> WHERE v>1 |> AGGREGATE
                (FROM GROUP ROWS |> AGGREGATE COUNT(*)));
            INSERT INTO total VALUES (local_total);
            FROM one_row |> AGGREGATE mark_text(text=>CAST(local_total AS STRING)) AS chart;
        END;
        FROM t |> AGGREGATE count_rows(&n,x) AS chart;
        FROM one_row |> SELECT n";
    assert_eq!(
        pass::rows(sql).await,
        pass::rows("FROM one_row |> SELECT 2 AS n").await
    );
}

#[test]
fn state_rows_allow_an_input_driven_table_only_with_declared_columns() {
    // An unscheduled input-driven table without `avenger.previous` infers its columns.
    let inferred = "CREATE COMPONENT tally(v INT64) BEGIN
        CREATE TABLE seen AS (
            FROM GROUP ROWS |> WHERE v>(FROM STREAM_NEW(avenger.events) |> AGGREGATE COUNT(*))
            |> AGGREGATE COUNT(*) AS n
        );
        FROM seen |> AGGREGATE mark_text(text=>CAST(n AS STRING)) AS chart;
        END;
        FROM t |> AGGREGATE tally(x) AS chart";
    assert_eq!(pass::errors(inferred), []);
    // A stateful table reading `avenger.previous.seen` requires an explicit column list.
    let sql = "CREATE COMPONENT tally(v INT64) BEGIN
        CREATE TABLE seen (n INT64) AS (
            FROM avenger.previous.seen
            |> UNION ALL (
                FROM GROUP ROWS |> WHERE v>(FROM STREAM_NEW(avenger.events) |> AGGREGATE COUNT(*))
                |> AGGREGATE COUNT(*) AS n
            )
        );
        FROM seen |> AGGREGATE mark_text(text=>CAST(n AS STRING)) AS chart;
        END;
        FROM t |> AGGREGATE tally(x) AS chart";
    assert_eq!(pass::errors(sql), []);
    let errors = pass::errors(&sql.replace("seen (n INT64)", "seen"));
    assert!(
        errors
            .iter()
            .any(|(m, _)| m.contains("No typed temporary table has the name `seen`")),
        "{errors:?}"
    );
}

#[test]
fn state_rows_follow_only_the_last_assignment_of_an_upstream_filter() {
    for (assignments, feedback) in [
        ("SET limit_x=2;", false),
        ("SET limit_x=avenger.previous.n;", false),
        (
            "SET limit_x=1 OPTIONS(every=16,enabled=avenger.previous.n>0);",
            false,
        ),
        ("SET limit_x=1 OPTIONS(every=16,enabled=n>0);", true),
        ("SET limit_x=n;", true),
        ("SET (limit_x,other)=(avenger.previous.other,2);", false),
        ("SET (limit_x,other)=(n,2);", true),
    ] {
        let text = format!(
            "DECLARE n INT64 DEFAULT 1 WITH STREAM; DECLARE limit_x INT64 DEFAULT 1; DECLARE other INT64 DEFAULT 1; {INPUT_SUMMARY}
            {assignments} FROM t |> WHERE x>=limit_x |> AGGREGATE tally(n,&n,x) AS chart"
        );
        let errors = pass::errors(&text);
        if feedback {
            assert!(
                errors.iter().any(|(m, _)| m.contains("cycle")
                    || m.contains("Cycle")
                    || m.contains("in the same aggregate")),
                "{text}: {errors:?}"
            );
        } else {
            assert!(errors.is_empty(), "{text}: {errors:?}");
        }
    }
}

#[tokio::test]
async fn state_rows_can_join_and_correlate_independent_reads() {
    for (source, count) in [
        ("FROM GROUP ROWS JOIN t ON v=x", 3),
        (
            "FROM GROUP ROWS |> EXTEND v AS ov |> WHERE EXISTS (FROM GROUP ROWS |> WHERE v < ov)",
            2,
        ),
    ] {
        let text = format!("DECLARE n INT64 WITH STREAM;
        CREATE COMPONENT counter(OUT result STREAM (value INT64), v INT64) BEGIN
          DECLARE local_res INT64;
          SET local_res=({source} |> AGGREGATE COUNT(*));
          INSERT INTO result VALUES (local_res);
          FROM GROUP ROWS JOIN t ON v=x |> AGGREGATE mark_text(text=>CAST(local_res AS STRING)) AS chart;
        END;
        FROM t |> AGGREGATE counter(&n,x) AS chart;
        FROM one_row |> SELECT n AS counted");
        let values = pass::table_text(&text).await;
        assert!(values.contains(&format!("| {count} ")), "{values}");
    }
}

#[test]
fn state_rows_cannot_capture_a_callers_scalar_local() {
    let text = format!(
        "DECLARE n INT64 DEFAULT 0 WITH STREAM; {INPUT_SUMMARY}
       FROM t |> AGGREGATE WITH(offset_x AS 10, tally(n, &n, x+offset_x)) AS chart"
    );
    let errors = pass::errors(&text);
    assert!(
        errors
            .iter()
            .any(|(m, _)| m.contains("local to the calling query")),
        "{errors:?}"
    );
}

#[test]
fn state_rows_can_follow_a_parent_assignment_in_a_child_aggregate() {
    let text = "DECLARE n INT64 WITH STREAM;
        CREATE COMPONENT child(v INT64) BEGIN
            DECLARE m INT64;
            SET m=(FROM GROUP ROWS |> AGGREGATE COUNT(*));
            FROM one_row |> AGGREGATE mark_text(text=>CAST(m AS STRING)) AS chart;
        END;
        CREATE COMPONENT parent(OUT result STREAM (value INT64), x INT64) BEGIN
            DECLARE local_res INT64;
            SET local_res=(FROM GROUP ROWS |> AGGREGATE COUNT(*));
            INSERT INTO result VALUES (local_res);
            FROM GROUP ROWS |> WHERE x>local_res |> AGGREGATE child(x) AS chart;
        END;
        FROM t |> AGGREGATE parent(&n,x) AS chart";
    assert_eq!(pass::errors(text), []);
}

#[test]
fn state_rows_allow_a_typed_table_to_wait_on_a_forward_mark_key() {
    let text = "CREATE COMPONENT choices<T>(v T, initial T NOT AGGREGATE) BEGIN
        DECLARE items ARRAY<T> DEFAULT ARRAY<T>[];
        SET items=ARRAY(FROM GROUP ROWS |> SELECT DISTINCT v);
        CREATE STREAM clicks AS (
            FROM avenger.events |> WHERE event.type='click' AND event.mark_id='opt'
            |> SELECT keys.opt.v AS clicked
        );
        CREATE TABLE latest (clicked T) AS (FROM STREAM_NEW(clicks) |> SELECT clicked);
        FROM UNNEST(items) AS v |> AGGREGATE layer(
            mark_text(id=>'opt',keys=>['v'],text=>CAST(v AS STRING)),
            mark_text(text=>CAST((FROM latest |> LIMIT 1 |> SELECT clicked) AS STRING))
        ) AS chart;
    END;
    FROM t |> AGGREGATE choices(x,0) AS chart";
    assert_eq!(pass::errors(text), []);
}

#[test]
fn state_rows_distinguish_separate_aggregates_in_one_query() {
    let sql = |arg: &str| {
        format!(
            "DECLARE a INT64 DEFAULT 1 WITH STREAM; DECLARE b INT64 DEFAULT 1 WITH STREAM; {INPUT_SUMMARY}
        FROM (FROM t |> AGGREGATE tally(a, &a, {arg}, id=>'first') AS left_chart)
        CROSS JOIN (FROM t |> AGGREGATE tally(b, &b, x+a, id=>'second') AS right_chart)"
        )
    };
    assert_eq!(pass::errors(&sql("x")), []);
    // Only when the first call reads `b` does a cycle close between `a` and `b`.
    let errors = pass::errors(&sql("x+b"));
    assert!(!errors.is_empty(), "{errors:?}");
    assert!(
        errors
            .iter()
            .any(|(m, _)| m.contains("cycle") || m.contains("Cycle") || m.contains("depends on")),
        "{errors:?}"
    );
}

#[test]
fn state_rows_ignore_reads_in_inactive_pipe_branches() {
    let text = "CREATE COMPONENT label() BEGIN
        DECLARE n INT64;
        SET n=(FROM one_row |> IF FALSE THEN (|> WHERE EXISTS(FROM GROUP ROWS)) |> AGGREGATE COUNT(*));
        FROM one_row |> AGGREGATE mark_text(text=>CAST(n AS STRING)) AS chart;
    END;
    FROM one_row |> SELECT label() AS chart";
    assert_eq!(pass::errors(text), []);
}

#[tokio::test]
async fn only_requested_host_scales_are_read_without_fitting_or_merging() {
    use avenger_chart::proto::Channel;
    let head = "CREATE COMPONENT sample()
        OPTIONS (inherit_scales = ['color', 'size'])
        BEGIN
          FROM UNNEST(['local']) AS k
          |> AGGREGATE layout(
              mark_symbol(color => color(k, scale => scale(range => ['red']), legend => title('Local')), size => size(datum(80)), id => 'dot'),
              mark_symbol(color => value('green'), id => 'direct')
          ) AS chart;
        END;";
    let call = "sample(id => 'sample')";
    let standalone = chart(&format!(
        "{head} FROM one_row |> SELECT {call} AS c |> SELECT layout(c, flex_direction => 'column') AS chart"
    ))
    .await;
    assert!(standalone
        .resolve()
        .tree
        .plots
        .iter()
        .all(|p| p.host.is_none()));
    for channel in ["color", "fill"] {
        let text = format!("{head} FROM UNNEST(['host']) AS k |> AGGREGATE layer(
            mark_symbol({channel} => {channel}(k, scale => scale(range => ['blue']), legend => title('Host'))),
            mark_symbol({channel} => k),
            controls => [{call}]) AS chart");
        let built = chart(&text).await;
        let resolved = built.resolve();
        let color = resolved
            .scales
            .iter()
            .find(|g| g.channel == Channel::Color)
            .unwrap();
        let size = resolved
            .scales
            .iter()
            .find(|g| g.channel == Channel::Size)
            .unwrap();
        assert!(size.members[0].fits);
        assert_eq!(color.members.len(), if channel == "color" { 3 } else { 1 });
        assert_eq!(color.members.last().unwrap().fits, channel == "fill");
        assert_eq!(
            color.legend.as_ref().unwrap().title.as_ref().unwrap().text,
            if channel == "fill" { "Local" } else { "Host" }
        );
    }
    let mismatch = format!(
        "{head} FROM penguins
        |> AGGREGATE mark_symbol(color => body_mass_g, controls => [{call}]) AS chart"
    );
    let msg = format!("{:?}", pass::run(&mismatch).await.unwrap_err());
    assert!(
        msg.contains("cannot inherit `color`") && msg.contains("sample"),
        "{msg}"
    );
    let text = format!(
        "{head} FROM UNNEST(['host']) AS k
        |> AGGREGATE layer(
            mark_symbol(color => k), mark_symbol(color => k),
            resolve => resolve(color => 'independent'),
            controls => [{call}]) AS chart"
    );
    let msg = format!("{:?}", pass::run(&text).await.unwrap_err());
    assert!(
        msg.contains("multiple independent scales") && msg.contains("sample"),
        "{msg}"
    );
}

#[test]
fn control_options_reject_invalid_channels() {
    for option in [
        "['x']",
        "['text']",
        "['color','color']",
        "['unknown']",
        "['color'], inherit_scales = ['size']",
        "'fill'",
    ] {
        let sql = format!(
            "CREATE COMPONENT tags() OPTIONS(inherit_scales = {option})
            BEGIN FROM one_row |> SELECT text_box('here') AS chart; END;"
        );
        assert!(
            pass::analysis(&sql)
                .diagnostics
                .iter()
                .any(|d| d.message.contains("inherit_scales")),
            "{option}"
        );
    }
}

#[test]
fn a_control_requires_an_eligible_direct_call() {
    for bad in [
        "mark_symbol(x => x)",
        "layer(mark_symbol(x => x))",
        "layout_agg(text_box(x))",
        "hconcat(text_box(1))",
        "x",
        "42",
        "IF(TRUE, text_box(1), NULL)",
    ] {
        let sql = format!("FROM t |> AGGREGATE mark_symbol(x => x, controls => [{bad}]) AS chart");
        let errors = pass::errors(&sql);
        assert!(
            errors
                .iter()
                .any(|(msg, at)| msg.contains("controls") && at == bad),
            "{bad} {errors:?}"
        );
    }
    let bad = "FROM t |> AGGREGATE mark_symbol(x => x, controls => [layout(mark_symbol(x => x, controls => [text_box(1)]))]) AS chart";
    assert!(pass::errors(bad)
        .iter()
        .any(|(m, _)| m.contains("controls of its own")));
}

#[tokio::test]
async fn a_projected_chart_cannot_bypass_the_control_root_check() {
    for other in ["mark_rule(x => x)", "layout_agg(text_box(x))"] {
        let sql = format!(
            "FROM t |> AGGREGATE mark_symbol(x => x) AS host, {other} AS other
            |> SELECT layer(host, controls => [other]) AS chart"
        );
        let error = pass::run(&sql).await.unwrap_err().join(" ");
        assert!(error.contains("chart column in `controls`"), "{error}");
    }
}

#[tokio::test]
async fn an_inline_box_only_disappears_when_all_its_children_do() {
    use avenger_chart::proto::node::Node;
    let result = chart(
        "FROM t |> AGGREGATE mark_symbol(x => x, controls => [
        layout(), layout(NULL), layout(classes => ['swatch']),
        layout(item(NULL, reserve => TRUE))
    ]) AS chart",
    )
    .await;
    let resolved = result.resolve();
    let views = &resolved.tree.plots[0].plot.controls;
    assert_eq!(views.len(), 3);
    assert!(matches!(&views[1].node, Some(Node::Layout(l)) if l.classes == ["swatch"]));
    assert!(matches!(&views[2].node, Some(Node::Layout(l)) if l.children.len() == 1));
}

#[tokio::test]
async fn an_inline_layout_preserves_component_ids_and_widget_ownership() {
    use avenger_chart::resolve::ControlRef;
    let sql = "IMPORT MODULE avenger.controls.*;
        DECLARE b STRING DEFAULT 'on' WITH STREAM;
        DECLARE enabled STRING DEFAULT 'on' WITH STREAM;
        CREATE COMPONENT chip()
        OPTIONS (focusable = TRUE)
        BEGIN FROM one_row |> SELECT text_box('Go') AS chart; END;
        FROM t |> AGGREGATE mark_symbol(x => x, controls => [
            layout(chip(id => 'inside'), text_input(b, &b, id => 'leaf')),
            text_input(enabled, &enabled, id => 'sibling'),
            chip(id => 'outside')
        ]) AS chart";
    let result = chart(sql).await;
    let resolved = result.resolve();
    let host = &resolved.tree.plots[0];
    assert!(matches!(
        host.controls.as_slice(),
        [
            ControlRef::View { .. },
            ControlRef::View { .. },
            ControlRef::View { .. }
        ]
    ));
    let text_inputs: Vec<String> = resolved
        .tree
        .boxes
        .iter()
        .filter(|b| matches!(b.node, avenger_chart::proto::node::Node::Layout(l) if l.text_input.is_some()))
        .filter_map(|b| b.action_owner(&resolved.tree).map(|o| o.id))
        .collect();
    assert_eq!(text_inputs, ["leaf.editor", "sibling.editor"]);
    let Some(avenger_chart::proto::node::Node::Layout(row)) = &host.plot.controls[0].node else {
        panic!()
    };
    let child = &row.children[0];
    assert!(child.guide.is_none());
    let Some(avenger_chart::proto::node::Node::Component(scope)) = &child.node else {
        panic!()
    };
    assert!(scope.scope.as_ref().unwrap().focusable());
    assert_eq!(scope.scope.as_ref().unwrap().id, "inside");
    let grouped = chart(
        "IMPORT MODULE avenger.controls.checkbox;
        DECLARE enabled BOOL DEFAULT TRUE WITH STREAM;
        CREATE COMPONENT switches(flag BOOL NOT AGGREGATE, OUT on_change STREAM (value BOOL))
        BEGIN
            FROM one_row |> SELECT layout(checkbox(flag, &on_change, id => 'check')) AS chart;
        END;
        FROM t |> AGGREGATE mark_symbol(x => x, controls => [
            switches(enabled, &enabled, id => 'group')
        ]) AS chart",
    )
    .await;
    let grouped = grouped.resolve();
    assert!(grouped.tree.boxes.iter().any(|b| matches!(
        b.components.as_slice(),
        [group, check] if group.id == "group" && check.id == "check"
            && check.type_name == "checkbox" && check.focusable()
    )));

    // Grouped panels can share a writable OUT stream.
    let repeated = "IMPORT MODULE avenger.controls.text_input;
        DECLARE b STRING DEFAULT 'on' WITH STREAM;
        FROM t |> EXTEND MOD(x,2) AS k
        |> AGGREGATE mark_symbol(x => x, controls => [layout(text_input(b, &b, id => 'leaf'))]) AS chart GROUP BY k
        |> AGGREGATE facet_wrap(chart,k) AS chart";
    chart(repeated).await;
}

#[tokio::test]
async fn each_panel_owns_the_widget_on_its_component_plot() {
    let cards = chart(
        "IMPORT MODULE avenger.controls.text_input;
        CREATE COMPONENT card(v INT64)
        BEGIN
            DECLARE enabled STRING DEFAULT 'on' WITH STREAM;
            FROM GROUP ROWS |> AGGREGATE mark_symbol(x => v, controls => [
                text_input(enabled, &enabled, id => 'switch')
            ]) AS chart;
        END;
        FROM t |> EXTEND MOD(x, 2) AS k
        |> AGGREGATE card(x, id => 'card') AS chart GROUP BY k
        |> AGGREGATE facet_wrap(chart, k) AS chart",
    )
    .await;
    let resolved = cards.resolve();
    let inputs: Vec<_> = resolved
        .tree
        .boxes
        .iter()
        .filter(|b| matches!(b.node, avenger_chart::proto::node::Node::Layout(l) if l.text_input.is_some()))
        .filter_map(|b| b.action_owner(&resolved.tree))
        .collect();
    assert_eq!(inputs.len(), 2);
    assert_ne!(inputs[0], inputs[1]);
}

#[tokio::test]
async fn an_inline_toolbar_is_one_view_on_a_mark_or_a_layer() {
    let toolbar = include_str!("../../../examples/canvas/toolbar.av.sql");
    for sql in [
        toolbar.replace("controls => [", "controls => [text_box('Progress'),"),
        toolbar
            .replace(
                "AGGREGATE mark_canvas_rect(",
                "AGGREGATE layer(mark_canvas_rect(",
            )
            .replace("controls => [", "), controls => [text_box('Progress'),"),
    ] {
        let result = chart(&sql).await;
        let tree = result.resolve();
        let host = tree.tree.plots[0].plot;
        assert_eq!(host.controls.len(), 2);
        assert_eq!(tree.tree.plots.len(), 3);
        assert_eq!(tree.tree.plots[1].host, Some(0));
        assert_eq!(tree.tree.plots[2].host, Some(0));
        for node in &host.controls {
            assert_eq!(
                node.guide.as_ref().unwrap().orient(),
                avenger_chart::proto::Side::Unspecified
            );
        }
    }
}

#[tokio::test]
async fn an_inline_group_keeps_local_marks_and_group_rows() {
    use datafusion::arrow::array::Int64Array;
    let result = chart(
        "FROM UNNEST([1, 2, 100, 200]) AS x
        |> EXTEND IF(x < 10, 'near', 'far') AS k, x * 10 AS local_x
        |> AGGREGATE mark_symbol(x => x, controls => [
          layout(layer(
            mark_symbol(x => local_x, id => 'points', keys => ['local_x']),
            mark_rule(x => local_x, interactive => FALSE)
          )),
          text_box(COUNT(*))
        ]) AS chart GROUP BY k |> AGGREGATE facet_wrap(chart, k) AS chart",
    )
    .await;
    let resolved = result.resolve();
    assert_eq!(resolved.tree.plots.len(), 4);
    for (i, panel) in resolved.tree.plots.chunks_exact(2).enumerate() {
        assert_eq!(panel[1].host, Some(2 * i));
        assert_eq!(panel[1].identity.panel_key(), panel[0].identity.panel_key());
        assert_eq!(panel[1].layers.len(), 2);
        let values = |layer: usize, name: &str| {
            let column = resolved.tree.layers[layer]
                .table
                .column_by_name(name)
                .unwrap();
            let mut xs = column
                .as_any()
                .downcast_ref::<Int64Array>()
                .unwrap()
                .values()
                .to_vec();
            xs.sort_unstable();
            xs
        };
        let host = values(panel[0].layers.start, "x");
        assert!(host == [1, 2] || host == [100, 200]);
        let expected: Vec<_> = host.iter().map(|x| x * 10).collect();
        for layer in panel[1].layers.clone() {
            assert_eq!(values(layer, "local_x"), expected);
        }
    }
    // The hosts share an axis. Each inset shares only its own pair of layers.
    let mut groups: Vec<Vec<_>> = resolved
        .scales
        .iter()
        .filter(|g| g.channel == avenger_chart::proto::Channel::X)
        .map(|g| {
            g.members
                .iter()
                .map(|m| resolved.tree.layers[m.layer].plot)
                .collect()
        })
        .collect();
    groups.sort();
    assert_eq!(groups, [[0, 2], [1, 1], [3, 3]]);
    for expr in ["text_box(x)", "layout(mark_symbol(x => SUM(SUM(x))))"] {
        let sql = format!("FROM t |> AGGREGATE mark_symbol(x => x, controls => [{expr}]) AS chart");
        assert!(!pass::errors(&sql).is_empty(), "{sql}");
    }
}

#[tokio::test]
async fn a_hosted_layout_can_position_a_label_over_projected_input_rows() {
    let sql = "CREATE COMPONENT status(v INT64)
        BEGIN
          FROM GROUP ROWS |> AGGREGATE layout(
            mark_rule(x => v),
            item(text_box('badge'), position => 'absolute', right => 2, top => 2)
          ) AS chart;
        END;
        FROM t |> EXTEND MOD(x, 2) AS k
        |> AGGREGATE mark_symbol(x => x, controls => [
            status(x*2, id => 'twice'), status(x*3, id => 'triple')
        ]) AS chart GROUP BY k
        |> AGGREGATE facet_wrap(chart, k) AS chart";
    let result = chart(sql).await;
    let resolved = result.resolve();
    assert_eq!(resolved.tree.plots.len(), 6);
    for (i, panel) in resolved.tree.plots.chunks_exact(3).enumerate() {
        assert_eq!(panel[0].plot.controls.len(), 2);
        for guide in &panel[1..] {
            assert_eq!(guide.host, Some(i * 3));
            assert_eq!(guide.identity.panel_key(), panel[0].identity.panel_key());
        }
    }
    let duplicate = sql.replace("'triple'", "'twice'");
    assert!(pass::analysis(&duplicate).diagnostics.iter().any(|d| d
        .message
        .contains("instance ID `twice` is already declared")));
}

#[tokio::test]
async fn empty_hosted_views_leave_no_slot_but_a_childless_box_does() {
    for (query, slots) in [
        ("FROM one_row |> SELECT layout(NULL) AS chart", 0),
        (
            "FROM one_row |> WHERE FALSE |> AGGREGATE layout_agg(text_box('a')) AS chart",
            0,
        ),
        ("FROM one_row |> SELECT layout() AS chart", 1),
    ] {
        let sql = format!(
            "CREATE COMPONENT banner() BEGIN {query}; END;
            FROM t |> AGGREGATE mark_symbol(x => x, controls => [banner(id => 'b')]) AS chart"
        );
        let chart = chart(&sql).await;
        assert_eq!(chart.resolve().tree.plots[0].plot.controls.len(), slots);
    }
}

#[tokio::test]
async fn a_component_concat_occupies_one_control_slot() {
    let head = "CREATE COMPONENT status()
        BEGIN FROM one_row |> SELECT hconcat(text_box('a'), text_box('b')) AS chart; END;";
    chart(&format!(
        "{head} FROM one_row |> SELECT status(id => 'badge') AS chart"
    ))
    .await;
    let sql = format!(
        "{head} FROM one_row
        |> AGGREGATE mark_symbol(x => 1, controls => [status(id => 'badge')]) AS chart"
    );
    let result = chart(&sql).await;
    assert_eq!(result.resolve().tree.plots[0].controls.len(), 1);
    evaluator(&result)
        .evaluate(&avenger_style::HostInputs::default())
        .unwrap();
}

#[tokio::test]
async fn item_places_each_kind_of_hosted_control_once() {
    let sql = "IMPORT MODULE avenger.controls.checkbox;
        DECLARE b BOOL DEFAULT FALSE WITH STREAM;
        CREATE COMPONENT badge() OPTIONS (orient = 'top')
        BEGIN FROM one_row |> SELECT text_box('hello') AS chart; END;
        CREATE COMPONENT points()
        BEGIN FROM one_row |> AGGREGATE mark_symbol(x => 1) AS chart; END;
        FROM t |> AGGREGATE mark_symbol(x => x, controls => [
          item(layout(item(text_box(COUNT(*)), flex_grow => 1), position => 'relative'), position => 'absolute', right => '10%'),
          item(checkbox(b, &b, id => 'check'), left => 0, classes => ['switch']),
          item(badge(id => 'label'), top => 'auto'),
          item(points(id => 'dots'), width => 120, height => 40),
          item(text_box('last'), bottom => -4)
        ]) AS chart";
    let result = chart(sql).await;
    let resolved = result.resolve();
    let plot = resolved.tree.plots[0].plot;
    let view = |i: usize| plot.controls[i].guide.as_ref().unwrap();
    assert_eq!(view(0).item.as_ref().unwrap().right, "10%");
    assert_eq!(view(2).orient(), avenger_chart::proto::Side::Top);
    assert_eq!(view(2).item.as_ref().unwrap().top, "auto");
    assert_eq!(view(4).item.as_ref().unwrap().bottom, "-4px");
    assert_eq!(view(1).item.as_ref().unwrap().classes, ["switch"]);
    assert_eq!(
        plot.controls[3]
            .guide
            .as_ref()
            .unwrap()
            .item
            .as_ref()
            .unwrap()
            .width,
        Some(120.)
    );
    assert_eq!(resolved.tree.plots[0].controls.len(), 5);
}

#[test]
fn hosted_items_reject_layout_only_options_at_the_argument() {
    for option in [
        "flex_grow => 0",
        "flex_shrink => 1",
        "flex_basis => 'auto'",
        "row => 1",
        "column => 1",
        "row_span => 1",
        "column_span => 1",
        "reserve => FALSE",
    ] {
        let sql = format!("FROM t |> AGGREGATE mark_symbol(x => x, controls => [item(text_box(1), {option})]) AS chart");
        let errors = pass::errors(&sql);
        assert!(
            errors
                .iter()
                .any(|(msg, at)| msg.contains("controls") && at == option),
            "{option} {errors:?}"
        );
    }
    for child in ["item(layout())", "mark_symbol(x => x)", "42", "x"] {
        let sql = format!("FROM t |> AGGREGATE mark_symbol(x => x, controls => [item({child}, top => 4)]) AS chart");
        assert!(!pass::errors(&sql).is_empty(), "{sql}");
    }
}

#[tokio::test]
async fn each_instance_binds_its_state_before_a_previous_read() {
    use datafusion::arrow::datatypes::DataType;
    let sql = "CREATE TYPE ValueOf<X> AS X;
        CREATE TYPE RecentItems<X> AS ARRAY<X>;
        CREATE COMPONENT picker<T>(initial T NOT AGGREGATE) BEGIN
        DECLARE selected T DEFAULT initial;
        DECLARE recent RecentItems<T> DEFAULT ARRAY<T>[];
        CREATE TABLE snapshot (v T) AS (FROM avenger.previous.history |> SELECT v);
        CREATE TABLE history (v ValueOf<T>) OPTIONS (every = 'frame') AS (FROM one_row |> SELECT selected AS v);
        FROM snapshot |> AGGREGATE mark_text(text=>CAST(v AS STRING)) AS chart;
    END;
    FROM one_row |> SELECT hconcat(picker(7, id=>'num'),picker('hi', id=>'text')) AS chart";
    let analysis = pass::analysis(sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let mut fields = 0;
    for s in &analysis.statements {
        let (name, ty) = match &s.plan {
            StatementPlan::Table { name, schema, .. } => (name, schema.field(0).data_type()),
            StatementPlan::Variable { name, plan, .. } => {
                (name, plan.schema().field(0).data_type())
            }
            _ => continue,
        };
        let ty = if name.ends_with(".recent") {
            let DataType::List(element) = ty else {
                panic!("{ty:?}")
            };
            element.data_type()
        } else {
            ty
        };
        let expected = if name.starts_with("num.") {
            DataType::Int64
        } else {
            DataType::Utf8View
        };
        assert_eq!(ty, &expected, "{name}");
        fields += 1;
    }
    assert_eq!(fields, 8);
    chart(sql).await;
}

#[test]
fn private_declarations_cannot_infer_types_from_rows() {
    for decl in [
        "DECLARE selected T;",
        "CREATE TABLE history (v STRUCT<item T>);",
        "CREATE TABLE history (v T) AS (FROM GROUP ROWS |> SELECT v);",
    ] {
        let sql = format!(
            "CREATE COMPONENT picker<T>(v T) BEGIN {decl}
            FROM GROUP ROWS |> AGGREGATE mark_text(text=>CAST(v AS STRING)) AS chart;
        END;
        FROM t |> AGGREGATE picker(x) AS chart"
        );
        let errors = pass::errors(&sql);
        assert!(
            errors
                .iter()
                .any(|e| e.0.contains("only known in the view")),
            "{errors:?}"
        );
    }
}

#[test]
fn previous_rows_can_be_read_only_by_the_final_view() {
    let text = "CREATE COMPONENT picker<T>(initial T NOT AGGREGATE) BEGIN
        CREATE TABLE history (v T) AS (FROM one_row |> SELECT initial AS v);
        FROM avenger.previous.history |> AGGREGATE mark_text(text=>CAST(v AS STRING)) AS chart;
    END;
    FROM one_row |> SELECT picker(7) AS chart";
    assert_eq!(pass::errors(text), []);
}

#[test]
fn a_chart_does_not_turn_into_a_binary_state_variable() {
    for (out, statement) in [
        (", OUT saved STREAM (value T) DEFAULT NULL", ""),
        ("", "DECLARE copy DEFAULT initial;"),
        (
            "",
            "CREATE TABLE saved AS (FROM one_row |> SELECT initial AS c);",
        ),
    ] {
        let sql = format!(
            "CREATE FUNCTION null_of<T>(x T) RETURNS T AS (NULL);
        CREATE COMPONENT holder<T>(initial T NOT AGGREGATE{out}) BEGIN
            {statement}
            FROM one_row |> AGGREGATE mark_text(text=>'ok') AS chart;
        END;
        FROM one_row |> SELECT holder(initial => null_of(text_box('hi'))) AS chart"
        );
        let errors = pass::errors(&sql);
        assert!(
            errors
                .iter()
                .any(|e| e.0.contains("chart cannot be a private state type")
                    || e.0.contains("chart cannot be a stream column type")),
            "{sql}: {errors:?}"
        );
    }
}

#[tokio::test]
async fn a_reexport_keeps_the_defining_module_for_same_named_components() {
    let catalog = pass::catalog()
        .with_module(&["team", "ui"], "MODULE Team.UI; CREATE PUBLIC COMPONENT Badge() BEGIN FROM one_row |> SELECT text_box('ok') AS chart; END;")
        .with_module(&["other"], "MODULE other; CREATE PUBLIC COMPONENT Badge() BEGIN FROM one_row |> SELECT text_box('ok') AS chart; END;")
        .with_module(&["cards"], "MODULE cards; IMPORT PUBLIC MODULE team.ui.Badge AS tag;");
    let sql = "IMPORT MODULE cards AS c; IMPORT MODULE other.*;
        FROM one_row |> SELECT layout(c.tag(id => 'one'), Badge(id => 'two')) AS chart";
    let batches = pass::run_in(&pass::session(), &catalog, sql).await.unwrap();
    let charts = charts_of(&batches);
    let eval = evaluator(&charts[0]);
    let tree = eval.style_tree();
    let scopes: Vec<_> = tree
        .nodes()
        .map(|node| tree.node(node))
        .filter(|node| node.element == avenger_style::Element::Component)
        .map(|node| (node.attribute_str("type"), node.attribute_str("module")))
        .collect();
    assert_eq!(
        scopes,
        [
            (Some("badge"), Some("team.ui")),
            (Some("badge"), Some("other"))
        ]
    );
}

#[tokio::test]
async fn classes_belong_to_the_named_occurrence_even_on_a_direct_return() {
    use avenger_chart::proto::node::Node;
    let result = chart("CREATE COMPONENT Badge(caption STRING NOT AGGREGATE)
        BEGIN FROM one_row |> SELECT text_box(caption, id => 'caption') AS chart; END;
        CREATE COMPONENT status()
        BEGIN FROM one_row |> SELECT Badge('Ready', id => 'child', classes => ['Inner']) AS chart; END;
        FROM one_row |> SELECT layout(
          status(id => 'Build', classes => ['Primary', 'compact']),
          Badge('Waiting', id => 'deploy', classes => NULL),
          Badge('Idle', classes => []),
          Badge('Typed', classes => ARRAY<STRING>[]),
          Badge('Null', classes => CAST(NULL AS ARRAY<STRING>))
        ) AS chart").await;
    let Some(Node::Layout(row)) = &result.root().node else {
        panic!()
    };
    let scopes = |i: usize| {
        let mut scopes = Vec::new();
        let mut child = &row.children[i];
        while let Some(Node::Component(c)) = &child.node {
            scopes.push(c.scope.as_ref().unwrap());
            child = &c.children[0];
        }
        scopes
    };
    assert_eq!(scopes(0).len(), 2);
    assert_eq!(scopes(0)[0].id, "Build");
    assert_eq!(scopes(0)[0].classes, ["Primary", "compact"]);
    assert_eq!(scopes(0)[1].classes, ["Inner"]);
    assert_eq!(scopes(0)[1].type_name, "badge");
    assert_eq!(scopes(0)[1].module, None);
    for i in 1..5 {
        assert!(scopes(i)[0].classes.is_empty());
    }
    let Some(Node::Component(outer)) = &row.children[0].node else {
        panic!()
    };
    let Some(Node::Component(inner)) = &outer.children[0].node else {
        panic!()
    };
    let Some(Node::Text(label)) = &inner.children[0].node else {
        panic!()
    };
    assert_eq!(label.id, "caption");
    assert!(label.classes.is_empty());
}

#[test]
fn component_option_names_are_reserved_and_classes_are_tokens() {
    for kind in ["COMPONENT", "TOOL"] {
        let sql = format!("CREATE {kind} badge(ClAsSeS STRING) BEGIN FROM one_row |> AGGREGATE mark_text(text => 'ok') AS chart; END;");
        assert!(
            pass::errors(&sql)
                .iter()
                .any(|(message, _)| message.contains("names an option")),
            "{sql}"
        );
    }
    for value in [
        "['']",
        "['two words']",
        "['a', NULL]",
        "[1]",
        "ARRAY<INT64>[]",
        "CAST(NULL AS STRING)",
        "CAST(NULL AS ARRAY<INT64>)",
        "'only'",
    ] {
        let sql = format!("CREATE COMPONENT badge() BEGIN FROM one_row |> SELECT text_box('ok') AS chart; END; FROM one_row |> SELECT badge(classes => {value}) AS chart");
        assert!(
            pass::errors(&sql)
                .iter()
                .any(|(message, at)| message.contains("`classes`") && at == value),
            "{sql}"
        );
    }
}

#[test]
fn bad_options_do_not_hide_other_call_errors() {
    let errors = pass::errors(
        "CREATE COMPONENT badge() BEGIN FROM one_row |> SELECT text_box('ok') AS chart; END;
        FROM one_row |> SELECT layout(
            badge(id => 'bad id'),
            badge(id => 'bad id', classes => [1], unknown => 2)
        ) AS chart",
    );
    assert_eq!(
        errors.iter().filter(|(_, at)| at == "'bad id'").count(),
        2,
        "{errors:?}"
    );
    for range in ["[1]", "unknown => 2"] {
        assert!(errors.iter().any(|(_, at)| at == range), "{errors:?}");
    }
}

#[tokio::test]
async fn orders_and_revenue_share_navigation_at_different_plot_widths() {
    use avenger_chart::proto::Channel;
    use avenger_style::HostInputs;
    let example = include_str!("../../../examples/canvas/orders.av.sql");
    let chart = chart(example).await;
    let mut eval = styled_evaluator(
        &chart,
        include_str!("../../../examples/canvas/styles/main.css"),
    );
    let host = HostInputs::sized(720., 480.);
    let out = eval.evaluate(&host).unwrap();
    assert_eq!(out.plots.len(), 2);
    assert!(
        out.plots[0].rect[2] > out.plots[1].rect[2] + 30.,
        "{:?}",
        out.plots.iter().map(|p| p.rect).collect::<Vec<_>>()
    );
    assert_eq!(
        eval.scale_identity(0, Channel::X),
        eval.scale_identity(1, Channel::X)
    );
    assert_ne!(
        eval.scale_identity(0, Channel::Y),
        eval.scale_identity(1, Channel::Y)
    );
    let svg = avenger_svg::SvgRenderer::new()
        .render_scene_graph(&out.scene, &label_engine())
        .unwrap();
    use avenger_render_fixtures::raster::{assert_baseline, svg_to_png};
    assert_baseline(
        env!("CARGO_MANIFEST_DIR"),
        &svg_to_png(&svg, 2.),
        "component-cards",
    );
    for (i, domain) in [(1, (3., 9.)), (0, (6., 14.))] {
        let view = eval.scale_view_mut(i, Channel::X).unwrap();
        *view = view.clone().with_domain_interval(domain);
        let saved = eval.scale_views();
        assert_eq!(saved.len(), 1);
        eval.clear_scale_views();
        assert!(eval.set_scale_view(&saved[0].0, saved[0].1.clone()));
        let out = eval.evaluate(&HostInputs::sized(640., 480.)).unwrap();
        for plot in &out.plots {
            let x = plot.coords.scale(0).unwrap();
            assert_eq!(x.numeric_interval_domain().unwrap(), domain);
            assert!(
                (x.invert_scalar(plot.rect[2] as f64 * 0.5).unwrap() - (domain.0 + domain.1) / 2.)
                    .abs()
                    < 1e-5
            );
        }
    }
}

#[tokio::test]
async fn a_component_keeps_its_border_and_padding_inside_its_width() {
    let sql = "CREATE COMPONENT card() OPTIONS (focusable = TRUE)
        BEGIN FROM one_row |> SELECT layout(id => 'body', interactive => TRUE) AS chart; END;
        FROM one_row |> SELECT layout(card(id => 'summary')) AS chart";
    let chart = chart(sql).await;
    let mut eval = styled_evaluator(
        &chart,
        "component#summary { width: 200px; padding: 16px; border: 4px solid transparent; }
         component#summary > layout#body { height: 24px; }",
    );
    let out = eval
        .evaluate(&avenger_style::HostInputs::sized(500., 200.))
        .unwrap();
    let [card, body] = out.boxes.as_slice() else {
        panic!("{:?}", out.boxes)
    };
    assert_eq!(card.rect[2], 200.);
    assert_eq!(body.rect[0], card.rect[0] + 20.);
    assert_eq!(body.rect[2], 160.);
    assert_eq!(body.rect[3], 24.);

    let mut hidden = styled_evaluator(
        &chart,
        "component#summary { padding: 10px; }
         component#summary > layout#body { display: none; width: 200px; }",
    );
    let out = hidden
        .evaluate(&avenger_style::HostInputs::sized(500., 200.))
        .unwrap();
    let [card] = out.boxes.as_slice() else {
        panic!("{:?}", out.boxes)
    };
    assert_eq!(card.rect[2], 20.);
}

#[tokio::test]
async fn controls_omit_empty_wrapper_layout_and_accept_class_selectors() {
    // 1. Untitled text_input returns widgets.text_field directly (no extra column layout).
    let tf_untitled = "IMPORT MODULE avenger.controls.text_input;
        DECLARE name STRING DEFAULT 'Ada' WITH STREAM;
        FROM one_row |> SELECT text_input(name, &name, title => '', classes => ['invalid']) AS chart";
    let tf_chart = chart(tf_untitled).await;
    let tf_resolved = tf_chart.resolve();
    let tf_layouts: Vec<_> = tf_resolved
        .tree
        .boxes
        .iter()
        .filter(|b| matches!(b.node, avenger_chart::proto::node::Node::Layout(_)))
        .collect();
    assert_eq!(
        tf_layouts.len(),
        1,
        "untitled text_input should not add a wrapper layout"
    );
    let mut tf_default = styled_evaluator(&tf_chart, "");
    let tf_default_out = tf_default
        .evaluate(&avenger_style::HostInputs::sized(300., 120.))
        .unwrap();
    let tf_default_box = tf_default_out
        .boxes
        .iter()
        .find(|b| b.text_input.is_some())
        .expect("default text_input box");
    let mut tf_eval = styled_evaluator(
        &tf_chart,
        "component.invalid layout.text-input { border-width: 5px; }",
    );
    let tf_out = tf_eval
        .evaluate(&avenger_style::HostInputs::sized(300., 120.))
        .unwrap();
    let tf_box = tf_out
        .boxes
        .iter()
        .find(|b| b.text_input.is_some())
        .expect("text_input box");
    assert!(
        (tf_box.rect[3] - tf_default_box.rect[3] - 8.0).abs() < 0.5,
        "expected component.invalid layout.text-input border-width 5px (vs default 1px) to grow height by 8px: {} vs {}",
        tf_box.rect[3],
        tf_default_box.rect[3]
    );

    // 2. Untitled listbox returns widgets.listbox directly (no extra column layout) and applies component.wide.
    let lb_untitled = "IMPORT MODULE avenger.controls.listbox;
        DECLARE pick STRING DEFAULT 'a' WITH STREAM;
        FROM UNNEST(['a', 'b']) AS x
        |> AGGREGATE listbox(pick, &pick, col => x, title => '', classes => ['wide']) AS chart";
    let lb_chart = chart(lb_untitled).await;
    let lb_resolved = lb_chart.resolve();
    let lb_layouts: Vec<_> = lb_resolved
        .tree
        .boxes
        .iter()
        .filter(|b| matches!(b.node, avenger_chart::proto::node::Node::Layout(_)))
        .collect();
    assert_eq!(
        lb_layouts.len(),
        1,
        "untitled listbox should not add a wrapper layout"
    );
    let mut lb_eval =
        styled_evaluator(&lb_chart, "component.wide layout.listbox { width: 260px; }");
    let lb_out = lb_eval
        .evaluate(&avenger_style::HostInputs::sized(400., 240.))
        .unwrap();
    let lb_box = lb_out
        .boxes
        .iter()
        .find(|b| b.listbox.is_some())
        .expect("listbox box");
    assert_eq!(lb_box.rect[2], 260.);

    // 3. controls.button accepts classes => ['compact'] and styles layout.button.
    let btn_sql = "IMPORT MODULE avenger.controls.button;
        CREATE STREAM clicks (value BOOL);
        FROM one_row |> SELECT button('Go', &clicks, classes => ['compact']) AS chart";
    let btn_chart = chart(btn_sql).await;
    let mut btn_eval = styled_evaluator(
        &btn_chart,
        "component.compact layout.button { padding: 20px; }",
    );
    let btn_out = btn_eval
        .evaluate(&avenger_style::HostInputs::sized(300., 120.))
        .unwrap();
    let btn_box = btn_out
        .boxes
        .iter()
        .find(|b| b.action.is_some())
        .expect("button box");
    assert!(
        btn_box.rect[3] >= 40.,
        "expected padding: 20px to grow button height >= 40px, got {:?}",
        btn_box.rect
    );
}

#[tokio::test]
async fn hosted_orientation_uses_the_cascade_on_the_component_itself() {
    for (option, css, above) in [
        ("", "", false),
        ("", "orient: top", true),
        (", orient => 'bottom'", "orient: top", false),
        (", orient => 'bottom'", "orient: top !important", true),
    ] {
        let sql = format!("CREATE COMPONENT badge() OPTIONS (focusable = TRUE)
            BEGIN FROM one_row |> SELECT text_box('Sales') AS chart; END;
            FROM t |> AGGREGATE mark_symbol(x => x, controls => [badge(id => 'b'{option})]) AS chart");
        let chart = chart(&sql).await;
        let mut eval = styled_evaluator(&chart, &format!("plot > component[guide] {{ {css} }}"));
        let out = eval
            .evaluate(&avenger_style::HostInputs::sized(500., 300.))
            .unwrap();
        let rect = out.boxes[0].rect;
        let plot = out.plots[0].rect;
        assert_eq!(
            rect[1] + rect[3] <= plot[1],
            above,
            "{option} {css} {rect:?} {plot:?}"
        );
    }
}

#[tokio::test]
async fn facet_headers_stay_outside_the_card_border() {
    let chart = chart(
        "CREATE COMPONENT card(v INT64 COLUMN) OPTIONS (focusable = TRUE)
        BEGIN FROM GROUP ROWS |> AGGREGATE mark_symbol(x => v) AS chart; END;
        FROM UNNEST([1, 2]) AS x |> EXTEND x AS k
        |> AGGREGATE card(x, id => 'summary') AS chart GROUP BY k
        |> AGGREGATE facet_wrap(chart, k) AS chart",
    )
    .await;
    let draw = |header: &str| {
        styled_evaluator(
            &chart,
            &format!("component {{ padding: 8px; border: 3px solid red; }} {header}"),
        )
        .evaluate(&avenger_style::HostInputs::sized(620., 260.))
        .unwrap()
    };
    let out = draw("");
    let bare = draw("facet { display: none; }");
    assert_eq!(out.boxes.len(), 2);
    assert_eq!(bare.boxes.len(), 2);
    for (card, plain) in out.boxes.iter().zip(&bare.boxes) {
        assert!(card.rect[1] > plain.rect[1] + 5., "{card:?} {plain:?}");
        assert_eq!(card.panel, plain.panel);
    }
}

#[tokio::test]
async fn a_positioned_component_anchors_its_child_to_the_padding_edge() {
    let chart = chart(
        "CREATE COMPONENT card() OPTIONS (focusable = TRUE)
        BEGIN FROM one_row |> SELECT layout(
            layout(id => 'badge', interactive => TRUE)
        ) AS chart; END;
        FROM one_row |> SELECT layout(card(id => 'summary')) AS chart",
    )
    .await;
    let mut eval = styled_evaluator(
        &chart,
        "component#summary { position: relative; left: 17px; width: 180px; height: 80px;
                              padding: 10px; border: 3px solid red; }
         layout#badge { position: absolute; top: 2px; right: 5px; width: 20px; height: 12px; }",
    );
    for width in [420., 300.] {
        let out = eval
            .evaluate(&avenger_style::HostInputs::sized(width, 180.))
            .unwrap();
        let [card, badge] = out.boxes.as_slice() else {
            panic!("{:?}", out.boxes)
        };
        assert_eq!(
            badge.rect[0] + badge.rect[2],
            card.rect[0] + card.rect[2] - 8.
        );
        assert_eq!(badge.rect[1], card.rect[1] + 5.);
    }
}

#[tokio::test]
async fn a_hosted_component_changes_sides_with_the_container() {
    let chart = chart(
        "CREATE COMPONENT badge() OPTIONS (focusable = TRUE)
        BEGIN FROM one_row |> SELECT text_box('Sales') AS chart; END;
        FROM t |> AGGREGATE mark_symbol(x => x, controls => [badge(id => 'b')]) AS chart",
    )
    .await;
    let mut eval = styled_evaluator(
        &chart,
        "@container (width >= 400px) { plot > component[guide] { orient: right; } }",
    );
    for width in [500., 320., 500.] {
        let out = eval
            .evaluate(&avenger_style::HostInputs::sized(width, 300.))
            .unwrap();
        let [badge] = out.boxes.as_slice() else {
            panic!("{:?}", out.boxes)
        };
        let [x, y, w, h] = out.plots[0].rect;
        if width >= 400. {
            assert!(badge.rect[0] >= x + w, "{badge:?}");
        } else {
            assert!(badge.rect[1] >= y + h, "{badge:?}");
        }
    }
}

async fn captions(sql: &str) -> Vec<String> {
    let chart = chart(sql).await;
    chart
        .resolve()
        .tree
        .boxes
        .iter()
        .filter_map(|b| {
            let avenger_chart::proto::node::Node::Text(text) = b.node else {
                return None;
            };
            let value = chart.value(text.value.as_ref().unwrap());
            Some(
                datafusion::arrow::util::display::array_value_to_string(value.as_ref(), 0).unwrap(),
            )
        })
        .collect()
}

#[tokio::test]
async fn argument_title_follows_targets_and_constants_through_wrappers() {
    let sql = "DECLARE show_grid BOOL WITH STREAM;
    DECLARE label_text STRING;
    CREATE COMPONENT badge(target BOOL NOT AGGREGATE, OUT on_change STREAM (value BOOL), caption STRING DEFAULT 'default' NOT AGGREGATE)
    BEGIN
        INSERT INTO on_change VALUES (NOT IFNULL(avenger.previous.target, FALSE));
        FROM one_row |> SELECT layout(
            text_box(ARGUMENT_TITLE(`TARGET`)),
            text_box(ARGUMENT_TITLE(on_change)),
            text_box(IFNULL(ARGUMENT_TITLE(caption), 'none'))) AS chart;
    END;
    CREATE COMPONENT nested(enabled BOOL NOT AGGREGATE, OUT on_change STREAM (value BOOL), title STRING DEFAULT 'fallback' NOT AGGREGATE)
    BEGIN FROM one_row |> SELECT badge(enabled, &on_change, title) AS chart; END;
    CREATE COMPONENT settings(flag BOOL NOT AGGREGATE, OUT on_change STREAM (value BOOL), label STRING DEFAULT NULL NOT AGGREGATE)
    BEGIN FROM one_row |> SELECT nested(flag, &on_change, label) AS chart; END;
    FROM one_row |> SELECT settings(show_grid, &show_grid, label => label_text) AS chart";
    assert_eq!(
        captions(sql).await,
        ["show_grid", "show_grid", "label_text"]
    );
    for arg in ["", ", 'fixed'", ", NULL"] {
        assert_eq!(
            captions(&sql.replace(", label => label_text", arg)).await,
            ["show_grid", "show_grid", "none"]
        );
    }
}

#[tokio::test]
async fn argument_title_uses_channel_records_without_scanning_group_rows() {
    let definition = "CREATE COMPONENT badge<T>(v T) BEGIN
        FROM one_row |> SELECT text_box(IFNULL(ARGUMENT_TITLE(v), 'none')) AS chart;
    END;";
    for (argument, title) in [
        ("x", "x"),
        ("x * 2", "x * 2"),
        ("42", "none"),
        ("CAST(NULL AS INT64)", "none"),
        ("x(x, title => 'Explicit')", "Explicit"),
        ("x(x, title => '')", ""),
    ] {
        let sql = format!("{definition} FROM t |> AGGREGATE badge({argument}) AS chart");
        assert_eq!(captions(&sql).await, [title], "{argument}");
    }
    let sql = format!("CREATE TABLE known (mass INT64 OPTIONS (title = 'Mass (g)')) AS (FROM t |> SELECT x AS mass);
        {definition}
        CREATE COMPONENT wrapper(weight INT64 COLUMN) BEGIN
            FROM GROUP ROWS |> AGGREGATE badge(weight) AS chart;
        END;
        FROM known |> AGGREGATE wrapper(mass) AS chart");
    assert_eq!(captions(&sql).await, ["Mass (g)"]);
    let errors = pass::errors(&format!(
        "{definition} FROM t |> AGGREGATE badge(x(x, axis => axis(grid => TRUE))) AS chart"
    ));
    assert!(
        errors.iter().any(|(m, _)| m.contains("no `axis`")),
        "{errors:?}"
    );
}

#[tokio::test]
async fn argument_title_is_available_to_state_before_the_view() {
    let sql = "CREATE COMPONENT label(v INT64) BEGIN
        DECLARE caption STRING;
        SET caption = ARGUMENT_TITLE(v);
        FROM one_row |> SELECT text_box(caption) AS chart;
    END;
    FROM t |> AGGREGATE label(x(x, title => 'Mass')) AS chart";
    assert_eq!(captions(sql).await, ["Mass"]);
}

#[tokio::test]
async fn argument_titles_are_local_to_projected_inputs() {
    let sql = "CREATE COMPONENT label(v INT64) BEGIN
        CREATE TABLE held AS (FROM GROUP ROWS |> SELECT ARGUMENT_TITLE(v) AS caption |> LIMIT 1);
        FROM held |> SELECT text_box(caption) AS chart;
    END;
    FROM t |> AGGREGATE layout(
        label(x(x, title => 'First')), label(x(x, title => 'Second'))) AS chart";
    assert_eq!(captions(sql).await, ["First", "Second"]);
}

#[test]
fn argument_title_only_accepts_a_bare_formal() {
    for argument in [
        "",
        "a,a",
        "'a'",
        "a + 1",
        "other",
        "t.a",
        "&a",
        "*",
        "DISTINCT a",
    ] {
        let sql = format!(
            "CREATE COMPONENT badge(a INT64 NOT AGGREGATE) BEGIN
           FROM one_row |> SELECT text_box(ARGUMENT_TITLE({argument})) AS chart; END;"
        );
        let errors = pass::errors(&sql);
        assert!(
            errors.iter().any(|(m, _)| m.contains("ARGUMENT_TITLE")),
            "{argument}: {errors:?}"
        );
    }
    let errors = pass::errors("FROM t |> SELECT ARGUMENT_TITLE(x) AS title");
    assert!(
        errors.iter().any(|(m, _)| m.contains("only available")),
        "{errors:?}"
    );
}

#[tokio::test]
async fn argument_title_distinguishes_omitted_targets_and_selection_names() {
    let sql = "DECLARE picked SELECTION;
        CREATE COMPONENT badge(INOUT filter_set SELECTION, OUT count_value STREAM (value INT64) DEFAULT NULL) BEGIN
            INSERT INTO count_value VALUES (1);
            FROM one_row |> SELECT layout(
                text_box(ARGUMENT_TITLE(filter_set)),
                text_box(COALESCE(ARGUMENT_TITLE(count_value), 'anonymous'))) AS chart;
        END;
        FROM one_row |> SELECT badge(&picked) AS chart";
    assert_eq!(captions(sql).await, ["picked", "anonymous"]);
}

#[tokio::test]
async fn argument_title_in_a_child_argument_waits_for_its_parent() {
    let sql = "CREATE COMPONENT label(caption STRING NOT AGGREGATE) BEGIN
        FROM one_row |> SELECT text_box(caption) AS chart;
    END;
    CREATE COMPONENT outer_label(measure INT64) BEGIN
        FROM one_row |> SELECT label(ARGUMENT_TITLE(measure)) AS chart;
    END;
    FROM t |> AGGREGATE outer_label(x) AS chart";
    assert_eq!(captions(sql).await, ["x"]);
}

#[tokio::test]
async fn argument_title_crosses_from_a_scalar_to_a_row_formal() {
    let sql = "DECLARE quantity INT64 DEFAULT 3;
        CREATE COMPONENT badge(v INT64) BEGIN
            FROM one_row |> SELECT text_box(IFNULL(ARGUMENT_TITLE(v), 'none')) AS chart;
        END;
        CREATE COMPONENT outer_label(n INT64 DEFAULT 3 NOT AGGREGATE) BEGIN
            FROM one_row |> AGGREGATE badge(n) AS chart;
        END;
        FROM one_row |> SELECT layout(outer_label(quantity), outer_label()) AS chart";
    for value in ["n", "(n)", "x((n))"] {
        let query = sql.replace("badge(n)", &format!("badge({value})"));
        assert_eq!(captions(&query).await, ["quantity", "none"], "{value}");
    }
}

#[tokio::test]
async fn checkbox_forwards_the_target_name_and_respects_plain_label_overrides() {
    let sql = "IMPORT MODULE avenger.controls AS c;
        DECLARE show_grid BOOL WITH STREAM;
        DECLARE dots BOOL DEFAULT TRUE WITH STREAM;
        DECLARE lines BOOL DEFAULT FALSE WITH STREAM;
        DECLARE band BOOL WITH STREAM;
        CREATE COMPONENT settings(enabled BOOL NOT AGGREGATE, OUT on_change STREAM (value BOOL))
        BEGIN
            FROM one_row |> SELECT c.checkbox(value => enabled, on_change => &on_change, id => 'flag') AS chart;
        END;
        FROM one_row |> SELECT layout(
            settings(show_grid, &show_grid),
            c.checkbox(dots, &dots, label => ''),
            c.checkbox(lines, &lines, label => 'A_b *C*', classes => ['gate']),
            c.checkbox(band, &band, label => NULL)
        ) AS chart";
    assert_eq!(captions(sql).await, ["show_grid", "A_b *C*", "band"]);
}

#[test]
fn checkbox_rejects_non_boolean_targets_and_obsolete_options() {
    for call in [
        "checkbox(number, &number)",
        "checkbox(flag, &flag, title => 'Title')",
        "checkbox(flag, &flag, width => 120)",
    ] {
        let sql = format!(
            "IMPORT MODULE avenger.controls.*;
            DECLARE flag BOOL WITH STREAM; DECLARE number INT64 WITH STREAM;
            FROM one_row |> SELECT {call} AS chart"
        );
        assert!(!pass::errors(&sql).is_empty(), "{sql}");
    }
}

#[tokio::test]
async fn checkbox_beside_a_facet_has_one_shared_writer() {
    let sql = "IMPORT MODULE avenger.controls.*;
        DECLARE enabled BOOL WITH STREAM;
        FROM t |> EXTEND MOD(x, 2) AS k
        |> AGGREGATE mark_symbol(x => x) AS p GROUP BY k
        |> AGGREGATE vconcat(checkbox(enabled, &enabled), facet_wrap(p, k)) AS chart";
    assert_eq!(captions(sql).await, ["enabled"]);
    let repeated = "IMPORT MODULE avenger.controls.*;
        DECLARE flag BOOL WITH STREAM;
        FROM t |> EXTEND MOD(x,2) AS k
        |> AGGREGATE mark_symbol(x => x, controls => [checkbox(flag, &flag)]) AS p GROUP BY k
        |> AGGREGATE facet_wrap(p,k) AS chart";
    assert_eq!(pass::errors(repeated), []);
}

#[tokio::test]
async fn text_input_rejects_multiline_values() {
    let sql = "IMPORT MODULE avenger.controls.text_input;
        FROM one_row |> SELECT text_input('a\\nb', title => '') AS chart";
    let errors = pass::run(sql).await.unwrap_err().join(" ");
    assert!(errors.contains("single-line"), "{errors}");
}

#[tokio::test]
async fn popup_and_listbox_reject_invalid_children_and_options() {
    for (sql, reason) in [
        (
            "IMPORT MODULE avenger.controls.button;
            CREATE STREAM clicks (value BOOL);
            FROM one_row |> SELECT popup(button('Open', &clicks), text_box('Contents')) AS chart",
            "trigger cannot contain another control",
        ),
        (
            "FROM one_row |> SELECT popup(text_box('Open'), popup(text_box('More'), text_box('Contents'))) AS chart",
            "a popup cannot contain another popup",
        ),
        ("FROM one_row |> SELECT popup(text_box('Open'),text_box('Content'),mode=>'select',close_session=>'x') AS chart","requires a form popup"),
        ("FROM one_row |> SELECT popup(text_box('Open'),text_box('Content'),mode=>'select') AS chart","requires one direct listbox"),
        (
            "IMPORT MODULE avenger.controls.listbox;
            DECLARE picked STRING DEFAULT 'a' WITH STREAM;
            FROM UNNEST([
                STRUCT('a' AS code, 'A' AS label),
                STRUCT('a' AS code, 'B' AS label)
            ]) AS r
            |> AGGREGATE listbox(picked, &picked, col => r.code, label => r.label) AS chart",
            "conflicting option metadata",
        ),
    ] {
        let errors = pass::run(sql).await.unwrap_err().join(" ");
        assert!(errors.contains(reason), "{sql}: {errors}");
    }
}

#[tokio::test]
async fn components_support_open_struct_in_parameters() {
    let sql = "
        CREATE TYPE CircleBody AS STRUCT<x FLOAT64, y FLOAT64, r FLOAT64>;
        CREATE TYPE RockBody AS STRUCT<x FLOAT64, y FLOAT64, r FLOAT64, angle FLOAT64>;

        CREATE COMPONENT body_plot<T: INT64 | FLOAT64>(
            body STRUCT<x T, y T, ...>,
            cfg STRUCT<label STRING, ...> DEFAULT NULL NOT AGGREGATE,
        )
        BEGIN
            FROM GROUP ROWS AS g
            |> SET body.x = body.x + 1
            |> AGGREGATE mark_symbol(
                x => g.body.x,
                y => body.y,
                title => IF(cfg IS NULL, 'default', cfg.label),
            ) AS chart;
        END;

        FROM UNNEST([
            NEW CircleBody { x: 1.0, y: 2.0, r: 4.0 },
            NEW CircleBody { x: 3.0, y: 4.0, r: 5.0 },
        ]) AS c
        |> SELECT c AS body
        |> AGGREGATE body_plot(
            body,
            cfg => STRUCT('circles' AS label, 42 AS extra),
            id => 'c',
        ) AS chart;
    ";
    let analysis = pass::analysis(sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let _ = chart(sql).await;

    // Also works with a COLUMN row parameter and omitted DEFAULT NULL NOT AGGREGATE param.
    let col_sql = "
        CREATE TYPE RockBody AS STRUCT<x FLOAT64, y FLOAT64, r FLOAT64, angle FLOAT64>;

        CREATE COMPONENT rock_plot(
            body STRUCT<x FLOAT64, y FLOAT64, ...> COLUMN,
            cfg STRUCT<label STRING, ...> DEFAULT NULL NOT AGGREGATE,
        )
        BEGIN
            FROM GROUP ROWS
            |> AGGREGATE mark_symbol(
                x => body.x,
                y => body.y,
                title => IF(cfg IS NULL, 'rocks', cfg.label),
            ) AS chart;
        END;

        FROM UNNEST([NEW RockBody { x: 1.0, y: 2.0, r: 5.0, angle: 0.5 }]) AS r
        |> SELECT r AS body
        |> AGGREGATE rock_plot(body, id => 'r') AS chart;
    ";
    let analysis = pass::analysis(col_sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let _ = chart(col_sql).await;
}

#[test]
fn component_open_struct_parameter_errors() {
    for (sql, expected) in [
        (
            "CREATE COMPONENT bad_read(body STRUCT<x FLOAT64, ...>)
            BEGIN
                FROM GROUP ROWS |> AGGREGATE mark_symbol(x => body.x, y => body.r) AS chart;
            END;
            FROM one_row |> SELECT STRUCT(1.0 AS x, 5.0 AS r) AS b |> AGGREGATE bad_read(b) AS chart",
            "Field r is not declared in open struct bound",
        ),
        (
            "CREATE COMPONENT bad_qualified(body STRUCT<x FLOAT64, ...>)
            BEGIN
                FROM GROUP ROWS AS g |> AGGREGATE mark_symbol(x => g.body.x, y => g.body.r) AS chart;
            END;
            FROM one_row |> SELECT STRUCT(1.0 AS x, 5.0 AS r) AS b |> AGGREGATE bad_qualified(b) AS chart",
            "Field r is not declared in open struct bound",
        ),
        (
            "CREATE COMPONENT bad_set(body STRUCT<x FLOAT64, ...>)
            BEGIN
                FROM GROUP ROWS |> SET body.r = 0.0 |> AGGREGATE mark_symbol(x => body.x, y => body.x) AS chart;
            END;
            FROM one_row |> SELECT STRUCT(1.0 AS x, 5.0 AS r) AS b |> AGGREGATE bad_set(b) AS chart",
            "Field r is not declared in open struct bound",
        ),
        (
            "CREATE COMPONENT bad_scalar(cfg STRUCT<label STRING, ...> NOT AGGREGATE)
            BEGIN
                FROM one_row |> AGGREGATE mark_text(x => value(0), y => value(0), text => cfg.secret) AS chart;
            END;
            FROM one_row |> SELECT bad_scalar(STRUCT('hi' AS label, 'no' AS secret)) AS chart",
            "Field secret is not declared in open struct bound",
        ),
        (
            "CREATE COMPONENT bad_out(OUT s STRUCT<x FLOAT64, ...>)
            BEGIN
                FROM one_row |> AGGREGATE mark_point(x => value(0), y => value(0)) AS chart;
            END;",
            "OUT parameters must be STREAM (...)",
        ),
        (
            "CREATE COMPONENT bad_inout(INOUT s STRUCT<x FLOAT64, ...>)
            BEGIN
                FROM one_row |> AGGREGATE mark_point(x => value(0), y => value(0)) AS chart;
            END;",
            "INOUT parameters are only supported for SELECTION",
        ),
        (
            "CREATE COMPONENT bad_default(
                cfg STRUCT<label STRING, ...> DEFAULT STRUCT('hi' AS label) NOT AGGREGATE
            )
            BEGIN
                FROM one_row |> AGGREGATE mark_point(x => value(0), y => value(0)) AS chart;
            END;",
            "Open STRUCT<..., ...> parameters only accept DEFAULT NULL",
        ),
    ] {
        let parsed = avenger_sql_syntax::parse(sql);
        let errors: Vec<String> = if parsed.ok() {
            pass::errors(sql).into_iter().map(|e| e.0).collect()
        } else {
            parsed
                .diagnostics()
                .iter()
                .map(|d| d.message.clone())
                .collect()
        };
        assert!(
            errors.iter().any(|e| e.contains(expected)),
            "expected `{expected}` in {errors:?} for:\n{sql}"
        );
    }
}

#[test]
fn generic_in_var_omitted_optional_param_infers_from_out_target() {
    let header = "
        CREATE COMPONENT btn<T>(
            label STRING NOT AGGREGATE,
            OUT on_click STREAM (value T) DEFAULT NULL,
            value T DEFAULT NULL NOT AGGREGATE,
        )
        BEGIN
            INSERT INTO on_click
            FROM STREAM_NEW(avenger.events)
            |> WHERE event.type = 'activate' AND event.mark_id = 'b'
            |> SELECT avenger.previous.value AS value;
            FROM one_row
            |> SELECT text_box(label) AS chart;
        END;
    ";

    let ok_omitted = format!(
        "{header}
        CREATE STREAM clicks (value BOOL);
        FROM one_row |> SELECT btn('Count', &clicks) AS chart;"
    );
    let analysis = pass::analysis(&ok_omitted);
    assert!(
        analysis.diagnostics.is_empty(),
        "expected omitted value to infer T = BOOL from &clicks: {:?}",
        analysis.diagnostics
    );

    let ok_supplied = format!(
        "{header}
        CREATE STREAM actions (value STRING);
        FROM one_row |> SELECT btn('Create', &actions, value => 'create') AS chart;"
    );
    let analysis = pass::analysis(&ok_supplied);
    assert!(
        analysis.diagnostics.is_empty(),
        "expected supplied value to infer T = STRING: {:?}",
        analysis.diagnostics
    );

    let bad_mismatch = format!(
        "{header}
        CREATE STREAM clicks (value BOOL);
        FROM one_row |> SELECT btn('Bad', &clicks, value => 'x') AS chart;"
    );
    let errors = pass::errors(&bad_mismatch);
    assert!(
        !errors.is_empty(),
        "expected type error when value => 'x' writes to clicks (value BOOL)"
    );

    let bad_neither = format!(
        "{header}
        FROM one_row |> SELECT btn('Orphan') AS chart;"
    );
    let errors = pass::errors(&bad_neither);
    assert!(
        errors.iter().any(|e| e.0.contains("Cannot infer T")),
        "expected `Cannot infer T` in {errors:?}"
    );
}

#[test]
fn internal_widgets_gate_and_migration_diagnostics() {
    let gate = pass::analysis("IMPORT MODULE avenger.internal.widgets;");
    assert_eq!(gate.diagnostics.len(), 1, "{:?}", gate.diagnostics);
    assert!(
        gate.diagnostics[0]
            .message
            .contains("internal to the standard library"),
        "{:?}",
        gate.diagnostics[0]
    );
    assert!(
        gate.diagnostics[0]
            .help
            .as_deref()
            .is_some_and(|h| h.contains("avenger.controls")),
        "{:?}",
        gate.diagnostics[0]
    );

    for bad in [
        "IMPORT MODULE avenger.internal.widgets.button;",
        "IMPORT MODULE avenger.internal.widgets.*;",
    ] {
        let diag = pass::analysis(bad);
        assert!(
            diag.diagnostics
                .iter()
                .any(|d| d.message.contains("internal to the standard library")),
            "{bad}: {:?}",
            diag.diagnostics
        );
    }

    let bare_tf = pass::analysis("FROM one_row |> SELECT text_field('hi') AS chart");
    assert_eq!(bare_tf.diagnostics.len(), 1, "{:?}", bare_tf.diagnostics);
    assert!(
        bare_tf.diagnostics[0]
            .help
            .as_deref()
            .is_some_and(|h| h.contains("avenger.controls.text_input")),
        "{:?}",
        bare_tf.diagnostics[0]
    );

    let chart_label = pass::analysis(
        "IMPORT MODULE avenger.controls.button;
        CREATE STREAM clicks (value BOOL);
        FROM one_row |> SELECT button(text_box('X'), &clicks) AS chart",
    );
    assert!(!chart_label.diagnostics.is_empty());
    assert!(
        chart_label.diagnostics[0]
            .help
            .as_deref()
            .is_some_and(|h| h.contains("content =>")),
        "{:?}",
        chart_label.diagnostics
    );

    // Without &clicks or value, the chart-in-label diagnostic fires before `Cannot infer T`.
    let bare_chart_label = pass::analysis(
        "IMPORT MODULE avenger.controls.button;
        FROM one_row |> SELECT button(text_box('X'), id => 'x') AS chart",
    );
    assert!(
        bare_chart_label
            .diagnostics
            .iter()
            .any(|d| d.help.as_deref().is_some_and(|h| h.contains("content =>"))),
        "{:?}",
        bare_chart_label.diagnostics
    );

    // Non-`content` ANY TYPE parameters must not be suggested as chart slots.
    let custom_any = pass::analysis(
        "CREATE COMPONENT custom_btn(label STRING NOT AGGREGATE, payload ANY TYPE DEFAULT NULL NOT AGGREGATE)
        BEGIN
            FROM one_row |> SELECT text_box(label) AS chart;
        END;
        FROM one_row |> SELECT custom_btn(text_box('X')) AS chart",
    );
    assert!(
        custom_any
            .diagnostics
            .iter()
            .any(|d| d.message.contains("not a chart")),
        "{:?}",
        custom_any.diagnostics
    );
    assert!(
        custom_any
            .diagnostics
            .iter()
            .all(|d| !d.help.as_deref().is_some_and(|h| h.contains("payload =>"))),
        "{:?}",
        custom_any.diagnostics
    );

    // Public `controls.listbox` must not be misclassified as a primitive mark ID by `written_ids`.
    let wrapped_listbox = pass::analysis(
        "IMPORT MODULE avenger.controls;
        CREATE COMPONENT panel(pick STRING NOT AGGREGATE, OUT on_pick STREAM (value STRING))
        BEGIN
            FROM UNNEST(['a', 'b']) AS x
            |> AGGREGATE controls.listbox(pick, &on_pick, col => x, id => 'sizes') AS chart;
        END;
        DECLARE p STRING DEFAULT 'a' WITH STREAM;
        FROM one_row |> SELECT layout(panel(p, &p, id => 'left'), text_box('ok')) AS chart",
    );
    assert!(
        wrapped_listbox.diagnostics.is_empty(),
        "{:?}",
        wrapped_listbox.diagnostics
    );
    assert!(
        wrapped_listbox
            .event_marks
            .iter()
            .all(|m| !m.id.ends_with(".sizes")),
        "{:?}",
        wrapped_listbox.event_marks
    );
}

#[tokio::test]
async fn listbox_clear_label_highlights_clear_row_when_value_is_null() {
    let sql = "IMPORT MODULE avenger.controls.listbox;
        DECLARE pick STRING DEFAULT NULL WITH STREAM;
        FROM UNNEST(['a', 'b']) AS x
        |> AGGREGATE listbox(pick, &pick, col => x, clear_label => 'All') AS chart";
    let built = chart(sql).await;
    let resolved = built.resolve();
    let lb = resolved
        .tree
        .boxes
        .iter()
        .find_map(|b| match &b.node {
            avenger_chart::proto::node::Node::Layout(l) => l.listbox.as_ref(),
            _ => None,
        })
        .expect("listbox node");
    assert_eq!(lb.options.len(), 3);
    assert_eq!(lb.options[0].label, "All");
    assert_eq!(lb.selected.as_deref(), Some(lb.options[0].token.as_str()));
}

#[tokio::test]
async fn optional_inout_selection_default_null() {
    // Omitting an optional INOUT SELECTION binds a private selection; passing &picked writes it.
    let omitted = "CREATE COMPONENT filter_tag(
            k STRING COLUMN,
            INOUT sel SELECTION DEFAULT NULL
        ) BEGIN
            SET sel = k = 'a';
            FROM GROUP ROWS |> AGGREGATE mark_text(text => k) AS chart;
        END;
        FROM UNNEST(['a', 'b']) AS item
        |> AGGREGATE filter_tag(item, id => 'f1') AS chart";
    let analysis = pass::analysis(omitted);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let _ = chart(omitted).await;

    // Passing &picked narrows downstream queries reading picked.
    let bound = "DECLARE picked SELECTION;
        CREATE COMPONENT filter_tag(
            k STRING COLUMN,
            INOUT sel SELECTION DEFAULT NULL
        ) BEGIN
            SET sel = k = 'a';
            FROM GROUP ROWS |> AGGREGATE mark_text(text => k) AS chart;
        END;
        FROM UNNEST(['a', 'b']) AS item
        |> AGGREGATE filter_tag(item, &picked, id => 'f1') AS chart;
        FROM UNNEST(['a', 'b']) AS item |> WHERE picked |> SELECT item";
    let bound_analysis = pass::analysis(bound);
    assert!(
        bound_analysis.diagnostics.is_empty(),
        "{:?}",
        bound_analysis.diagnostics
    );

    // Non-NULL DEFAULT on a SELECTION parameter is rejected.
    let bad_default = "CREATE COMPONENT bad_sel(INOUT sel SELECTION DEFAULT TRUE) BEGIN
            FROM one_row |> SELECT text_box('x') AS chart;
        END;
        FROM one_row |> SELECT bad_sel() AS chart";
    let bad_errors = pass::errors(bad_default);
    assert!(
        bad_errors
            .iter()
            .any(|(m, _)| m.contains("Selection parameters only accept DEFAULT NULL")),
        "{bad_errors:?}"
    );

    // Required INOUT SELECTION (no DEFAULT NULL) still errors when omitted.
    let required = "CREATE COMPONENT req_sel(INOUT sel SELECTION) BEGIN
            FROM one_row |> SELECT text_box('x') AS chart;
        END;
        FROM one_row |> SELECT req_sel() AS chart";
    let req_errors = pass::errors(required);
    assert!(
        req_errors
            .iter()
            .any(|(m, _)| m.contains("reads and writes its target `sel`")),
        "{req_errors:?}"
    );
}
#[test]
fn component_and_module_stylesheet_options_and_stdlib_css_parse_cleanly() {
    use avenger_sql::library::standard;
    use avenger_style::{ParseOptions, SourceId, Stylesheet, StylesheetScope};

    // Every embedded standard module and component CSS parses with zero diagnostics.
    for module in standard::MODULES {
        let mod_name = module.path.join(".").to_ascii_lowercase();
        let parsed = avenger_sql_syntax::parse_module(module.text);
        assert!(
            parsed.diagnostics().is_empty(),
            "{mod_name}: {:?}",
            parsed.diagnostics()
        );
        let root = parsed.syntax();
        if let Some((path, _)) = avenger_sql::analysis::module_stylesheet(&root) {
            let css = standard::stylesheet(&module.names(), &path)
                .unwrap_or_else(|| panic!("missing embedded stylesheet {path} in {mod_name}"));
            let (_, diags) = Stylesheet::parse(
                css,
                SourceId(1),
                ParseOptions {
                    allow_import: true,
                    scope: Some(StylesheetScope::Module {
                        module: mod_name.clone(),
                    }),
                    ..Default::default()
                },
            );
            assert!(diags.is_empty(), "{mod_name} {path}: {diags:#?}");
        }
        for (name, is_tool, path, _) in avenger_sql::analysis::declared_component_stylesheets(&root)
        {
            let css = standard::stylesheet(&module.names(), &path)
                .unwrap_or_else(|| panic!("missing embedded stylesheet {path} in {mod_name}"));
            let (_, diags) = Stylesheet::parse(
                css,
                SourceId(1),
                ParseOptions {
                    allow_import: true,
                    scope: Some(StylesheetScope::Component {
                        is_tool,
                        module: Some(mod_name.clone()),
                        type_name: name.to_ascii_lowercase(),
                    }),
                    ..Default::default()
                },
            );
            assert!(diags.is_empty(), "{mod_name}.{name} {path}: {diags:#?}");
        }
    }

    // Standard control usage collects module sheet once before component sheets (including aliases).
    let script = "
        IMPORT MODULE avenger.controls.checkbox AS cb;
        IMPORT MODULE avenger.controls.slider;
        IMPORT MODULE avenger.tools.crosshair;
        CREATE COMPONENT wrapper() OPTIONS (stylesheet = './local/wrapper.css') BEGIN
            DECLARE flag BOOL DEFAULT FALSE WITH STREAM;
            FROM one_row |> SELECT cb(flag, &flag) AS chart;
        END;
        DECLARE b BOOL DEFAULT FALSE WITH STREAM;
        DECLARE n INT64 DEFAULT 5 WITH STREAM;
        FROM one_row |> SELECT hconcat(wrapper(), slider(n, &n, domain => [0, 10]), cb(b, &b, id => 'c2')) AS chart
    ";
    let analysis = pass::analysis(script);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let summary: Vec<_> = analysis
        .component_stylesheets
        .iter()
        .map(|s| {
            (
                s.module.as_deref(),
                s.component.as_deref(),
                s.is_tool,
                s.path.as_str(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            (
                Some("avenger.controls"),
                None,
                false,
                "./controls/common.css"
            ),
            (
                Some("avenger.controls"),
                Some("checkbox"),
                false,
                "./controls/checkbox.css"
            ),
            (None, Some("wrapper"), false, "./local/wrapper.css"),
            (
                Some("avenger.controls"),
                Some("slider"),
                false,
                "./controls/slider.css"
            ),
        ]
    );

    // Invalid and duplicate stylesheet options produce diagnostics (components, tools, and modules).
    let empty_err = pass::errors(
        "CREATE COMPONENT bad() OPTIONS (stylesheet = '') BEGIN FROM one_row |> SELECT text_box('x') AS chart; END;",
    );
    assert!(
        empty_err
            .iter()
            .any(|(m, _)| m.contains("non-empty string literal")),
        "{empty_err:?}"
    );
    let dup_err = pass::errors(
        "CREATE COMPONENT dup() OPTIONS (stylesheet = 'a.css', stylesheet = 'b.css') BEGIN FROM one_row |> SELECT text_box('x') AS chart; END;",
    );
    assert!(
        dup_err.iter().any(|(m, _)| m.contains("twice")),
        "{dup_err:?}"
    );
    let bad_mod_cat = pass::catalog().with_module(
        &["team", "bad"],
        "MODULE team.bad OPTIONS (stylesheet = '');",
    );
    let mod_empty = pass::analysis_in(&bad_mod_cat, "IMPORT MODULE team.bad;");
    assert!(
        mod_empty
            .diagnostics
            .iter()
            .any(|d| d.message.contains("cannot be empty")),
        "{:?}",
        mod_empty.diagnostics
    );
    let dup_mod_cat = pass::catalog().with_module(
        &["team", "dup"],
        "MODULE team.dup OPTIONS (stylesheet = 'a.css', stylesheet = 'b.css');",
    );
    let mod_dup = pass::analysis_in(&dup_mod_cat, "IMPORT MODULE team.dup;");
    assert!(
        mod_dup
            .diagnostics
            .iter()
            .any(|d| d.message.contains("twice")),
        "{:?}",
        mod_dup.diagnostics
    );
}

#[test]
fn component_string_enum_parameters_are_checked_at_compile_time() {
    let bad_control = "IMPORT MODULE avenger.controls.*;
        DECLARE picked STRING DEFAULT 'a';
        FROM UNNEST(['a', 'b']) AS item
        |> AGGREGATE mark_bar(x => item, y => COUNT(*)) AS chart
        |> SELECT vconcat(chart, listbox(picked, domain => ['a', 'b'], sort => 'bogus')) AS chart";
    let errs = pass::errors(bad_control);
    assert!(
        errs.iter()
            .any(|(m, _)| m.contains("'ascending' | 'descending'")),
        "{errs:?}"
    );
    let bad_tool = "IMPORT MODULE avenger.tools.*;
        FROM UNNEST([1.0, 2.0]) AS v
        |> AGGREGATE mark_symbol(x => v, y => v, tools => [crosshair(axes => 'z')]) AS chart";
    let errs = pass::errors(bad_tool);
    assert!(
        errs.iter().any(|(m, _)| m.contains("'x' | 'xy' | 'y'")),
        "{errs:?}"
    );
}

#[tokio::test]
async fn dual_mode_controls_run_in_select_with_explicit_domain() {
    let script = "IMPORT MODULE avenger.controls.*;
        DECLARE s INT64 DEFAULT 5 WITH STREAM;
        DECLARE r STRUCT<low INT64, high INT64> DEFAULT (2, 8) WITH STREAM;
        DECLARE rad STRING DEFAULT 'a' WITH STREAM;
        DECLARE chk ARRAY<STRING> DEFAULT ['a'] WITH STREAM;
        DECLARE dd STRING DEFAULT 'a' WITH STREAM;
        DECLARE lb STRING DEFAULT 'a' WITH STREAM;
        DECLARE pb FLOAT64 DEFAULT 2.0 WITH STREAM;
        FROM one_row |> SELECT
            slider(s, &s, domain => [0, 10]) AS c1,
            range_slider(r, &r, domain => [0, 10]) AS c2,
            radio(rad, &rad, domain => ['a', 'b']) AS c3,
            checkboxes(chk, &chk, domain => ['a', 'b']) AS c4,
            dropdown(dd, &dd, domain => ['a', 'b']) AS c5,
            listbox(lb, &lb, domain => ['a', 'b']) AS c6,
            playback(pb, &pb, domain => [0.0, 10.0]) AS c7";
    let batches = pass::run(script)
        .await
        .unwrap_or_else(|errors| panic!("{errors:?}"));
    assert_eq!(batches.iter().map(|b| b.num_rows()).sum::<usize>(), 1);
}

#[tokio::test]
async fn standalone_aggregate_accepts_non_row_component_calls() {
    for sql in [
        "IMPORT MODULE avenger.controls.slider;
         DECLARE n INT64 DEFAULT 5 WITH STREAM;
         FROM one_row |> AGGREGATE slider(n, &n, domain => [0, 10]) AS chart",
        "IMPORT MODULE avenger.controls.slider;
         DECLARE n INT64 DEFAULT 5 WITH STREAM;
         FROM t |> WHERE FALSE |> AGGREGATE slider(n, &n, domain => [0, 10]) AS chart",
        "IMPORT MODULE avenger.controls.checkbox;
         DECLARE b BOOL DEFAULT FALSE WITH STREAM;
         FROM one_row |> AGGREGATE checkbox(b, &b) AS chart",
        "IMPORT MODULE avenger.controls.*;
         DECLARE n INT64 DEFAULT 5 WITH STREAM;
         DECLARE b BOOL DEFAULT FALSE WITH STREAM;
         FROM one_row |> AGGREGATE hconcat(slider(n, &n, domain => [0, 10]), checkbox(b, &b)) AS chart",
    ] {
        let batches = pass::run(sql)
            .await
            .unwrap_or_else(|errors| panic!("{sql}: {errors:?}"));
        assert_eq!(batches.iter().map(|b| b.num_rows()).sum::<usize>(), 1, "{sql}");
    }
    let bad = "IMPORT MODULE avenger.controls.slider;
        DECLARE n INT64 DEFAULT 5 WITH STREAM;
        FROM one_row |> AGGREGATE slider(n, &n, domain => [0, 10]) AS chart, 1 AS bad";
    let errors = pass::errors(bad);
    assert!(
        errors.iter().any(|(m, at)| m
            .contains("Pipe AGGREGATE cannot include non-aggregate expressions")
            && at == "1 AS bad"),
        "{errors:?}"
    );
}

#[test]
fn select_rejects_any_supplied_row_argument() {
    for (name, body) in [
        ("column", "FROM t |> SELECT slider(v, &v, x) AS chart"),
        ("literal", "FROM t |> SELECT listbox(p, &p, 'a') AS chart"),
        (
            "variable",
            "FROM one_row |> SELECT slider(v, &v, cutoff) AS chart",
        ),
        (
            "explicit null",
            "FROM one_row |> SELECT slider(v, &v, col => NULL, domain => [0, 10]) AS chart",
        ),
    ] {
        let sql = format!(
            "IMPORT MODULE avenger.controls.*;
             DECLARE v INT64 DEFAULT 5 WITH STREAM;
             DECLARE p STRING DEFAULT 'a' WITH STREAM;
             DECLARE cutoff INT64 DEFAULT 3;
             {body}"
        );
        let errors = pass::errors(&sql);
        assert!(
            errors.iter().any(|(m, _)| m.contains(
                "reads the rows of its call, so a call goes in the items of a pipe AGGREGATE"
            )),
            "{name}: {errors:?}"
        );
    }
}

#[tokio::test]
async fn omitted_all_row_arguments_bind_zero_row_group_rows() {
    let script = "DECLARE count_out INT64 WITH STREAM;
        DECLARE items_out ARRAY<INT64> WITH STREAM;
        CREATE COMPONENT probe(
            OUT count_stream STREAM (value INT64),
            OUT items_stream STREAM (value ARRAY<INT64>),
            v INT64 DEFAULT NULL
        ) BEGIN
            INSERT INTO count_stream FROM GROUP ROWS |> AGGREGATE COUNT(*) AS value;
            INSERT INTO items_stream FROM one_row |> SELECT ARRAY(FROM GROUP ROWS |> SELECT v) AS value;
            FROM one_row |> SELECT text_box('ok') AS chart;
        END;
        FROM one_row |> SELECT probe(&count_out, &items_out) AS chart;
        FROM one_row |> SELECT count_out, ARRAY_LENGTH(items_out) AS n_items";
    let result = pass::table_text(script).await;
    assert!(result.contains("| 0 "), "{result}");
    assert!(result.contains("| 0         | 0       |"), "{result}");
}

#[tokio::test]
async fn explicit_domain_control_in_self_filtered_aggregate_has_no_feedback_cycle() {
    let script = "IMPORT MODULE avenger.controls.slider;
        DECLARE min_x INT64 DEFAULT 1 WITH STREAM;
        FROM t |> WHERE x >= min_x
        |> AGGREGATE mark_symbol(
            x => x,
            controls => [slider(min_x, &min_x, domain => [0, 10])]
        ) AS chart";
    let analysis = pass::analysis(script);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
}

#[test]
fn generic_type_only_on_omitted_row_parameter_fails_inference() {
    let sql = "CREATE COMPONENT needs_t<T>(v T DEFAULT NULL) BEGIN
            FROM GROUP ROWS |> AGGREGATE mark_text(text => CAST(v AS STRING)) AS chart;
        END;
        FROM one_row |> SELECT needs_t() AS chart";
    let errors = pass::errors(sql);
    assert!(
        errors.iter().any(|(m, _)| m.contains("Cannot infer T")),
        "{errors:?}"
    );
}

#[tokio::test]
async fn nested_components_can_call_slider_in_select() {
    let script = "IMPORT MODULE avenger.controls.slider;
        DECLARE n INT64 DEFAULT 5 WITH STREAM;
        CREATE COMPONENT scalar_host(v INT64 NOT AGGREGATE, OUT on_change STREAM (value INT64)) BEGIN
            FROM one_row |> SELECT slider(v, &on_change, domain => [0, 10]) AS chart;
        END;
        CREATE COMPONENT row_host(x INT64, v INT64 NOT AGGREGATE, OUT on_change STREAM (value INT64)) BEGIN
            FROM GROUP ROWS |> AGGREGATE layout(
                mark_symbol(x => x),
                slider(v, &on_change, domain => [0, 10])
            ) AS chart;
        END;
        FROM one_row |> SELECT scalar_host(n, &n) AS chart;
        FROM t |> AGGREGATE row_host(x, n, &n) AS chart";
    let batches = pass::run(script)
        .await
        .unwrap_or_else(|errors| panic!("{errors:?}"));
    assert_eq!(batches.iter().map(|b| b.num_rows()).sum::<usize>(), 1);
}

#[tokio::test]
async fn row_free_builtin_marks_run_in_select_and_reject_row_inputs() {
    for sql in [
        "FROM one_row |> SELECT mark_rule(x => value(0)) AS chart",
        "FROM one_row |> SELECT mark_canvas_rect(x => 1, y => 1, width => 12, height => 12, coord => canvas(view_box => [14, 14])) AS chart",
        "DECLARE cutoff FLOAT64 DEFAULT 5.0; FROM one_row |> SELECT mark_rule(x => cutoff) AS chart",
        "FROM one_row |> SELECT layer(mark_rule(x => value(0)), mark_text(text => 'hi')) AS chart",
        "IMPORT MODULE avenger.controls.slider; DECLARE n INT64 DEFAULT 5 WITH STREAM; FROM one_row |> SELECT mark_rule(x => value(0), controls => [slider(n, &n, domain => [0, 10])]) AS chart",
        "FROM t |> AGGREGATE mark_rule(x => value(0)) AS chart",
    ] {
        let batches = pass::run(sql)
            .await
            .unwrap_or_else(|errors| panic!("{sql}: {errors:?}"));
        assert_eq!(batches.iter().map(|b| b.num_rows()).sum::<usize>(), 1, "{sql}");
    }
    for (sql, expected) in [
        ("FROM t |> SELECT mark_symbol(x => x, y => x) AS chart", "not allowed in pipe SELECT"),
        ("FROM t |> SELECT mark_rule(x => value(0) WHERE x > 0) AS chart", "not allowed in pipe SELECT"),
        ("FROM t |> SELECT mark_rule(x => value(0) ORDER BY x) AS chart", "not allowed in pipe SELECT"),
        ("FROM t |> SELECT mark_rule(x => value(0), detail => x) AS chart", "not allowed in pipe SELECT"),
        ("FROM t |> SELECT mark_rule(x => value(0), keys => ['x']) AS chart", "not allowed in pipe SELECT"),
        (
            "FROM t |> SELECT mark_rule(x => (FROM t AS u |> WHERE u.x = t.x |> SELECT u.x |> LIMIT 1)) AS chart",
            "correlated subquery is not supported",
        ),
    ] {
        let errors = pass::errors(sql);
        assert!(
            errors.iter().any(|(m, _)| m.contains(expected)),
            "{sql}: {errors:?}"
        );
    }
}

#[tokio::test]
async fn bare_select_runs_controls_layout_and_component_views() {
    let script = "IMPORT MODULE avenger.controls.*;
        DECLARE bins INT64 DEFAULT 10 WITH STREAM;
        DECLARE flag BOOL DEFAULT FALSE WITH STREAM;
        CREATE COMPONENT badge() BEGIN
            SELECT text_box('ok') AS chart;
        END;
        SELECT layout(
            slider(bins, &bins, domain => [2, 40]),
            checkbox(flag, &flag),
            badge()
        ) AS chart";
    let batches = pass::run(script)
        .await
        .unwrap_or_else(|errors| panic!("{errors:?}"));
    assert_eq!(batches.iter().map(|b| b.num_rows()).sum::<usize>(), 1);
}
