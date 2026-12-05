//! The built-in table `avenger.events`: its columns, the state before any event, and the warning
//! of a query that doesn't run incrementally.

mod pass;

use datafusion::arrow::util::pretty::pretty_format_batches;

/// The rows of the script `text`, as a table.
async fn table(text: &str) -> String {
    let batches = pass::run(text)
        .await
        .unwrap_or_else(|errors| panic!("{text}: {errors:?}"));
    pretty_format_batches(&batches).unwrap().to_string()
}

/// The values of the column of a table of one column, in the order of its rows.
fn values(table: &str) -> Vec<String> {
    (table.lines().skip(3))
        .filter(|line| line.starts_with('|'))
        .map(|line| line.trim_matches(|c| c == '|' || c == ' ').to_string())
        .collect()
}

/// The warnings of `text`, and the text at each.
fn warnings(text: &str) -> Vec<(String, String)> {
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    (analysis.warnings.iter())
        .map(|warning| {
            let range = std::ops::Range::<usize>::from(warning.range);
            (text[range].to_string(), warning.message.clone())
        })
        .collect()
}

#[test]
fn a_read_has_the_columns_that_every_script_reads() {
    let analysis = pass::analysis("FROM avenger.events");
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let plan = analysis.plan.unwrap();
    let columns: Vec<String> = (plan.schema().fields().iter())
        .map(|field| format!("{} {}", field.name(), field.data_type()))
        .collect();
    assert_eq!(
        columns,
        [
            "seq Int64",
            "ts Timestamp(µs, \"UTC\")",
            "type Utf8",
            "button Utf8",
            "key Utf8",
            "shift Boolean",
            "alt Boolean",
            "ctrl Boolean",
            "meta Boolean",
            "consumed Boolean",
            "px Float64",
            "py Float64",
            "mark Utf8",
            "instance Int64",
        ]
    );
    // The path is the table's whatever the case of its names, and behind a range variable.
    let analysis = pass::analysis("FROM Avenger.Events AS e |> SELECT e.seq, e.type");
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    // A column of the log that no script reads is not a column of the table.
    let errors = pass::errors("FROM avenger.events |> SELECT plot_marks");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].1, "plot_marks");
}

#[tokio::test]
async fn before_any_event_a_table_has_no_row_and_a_value_is_null() {
    let text = table("FROM avenger.events |> SELECT seq, type").await;
    assert_eq!(values(&text), [""; 0], "{text}");
    let script = "DECLARE latest STRING;\n\
                  SET latest = (FROM avenger.events |> ORDER BY seq DESC |> LIMIT 1 |> SELECT type);\n\
                  FROM one_row |> SELECT latest IS NULL AS none";
    assert_eq!(values(&table(script).await), ["true"]);
    let script = "DECLARE clicks INT64;\n\
                  SET clicks = (FROM avenger.events |> WHERE type = 'click' |> AGGREGATE COUNT(*));\n\
                  FROM one_row |> SELECT clicks";
    assert_eq!(values(&table(script).await), ["0"]);
}

#[test]
fn a_query_that_does_not_run_incrementally_has_a_warning_at_its_read() {
    // A window function before the front.
    let found = warnings(
        "FROM avenger.events\n\
         |> EXTEND ROW_NUMBER() OVER (ORDER BY seq) AS n\n\
         |> AGGREGATE MAX(n) AS n",
    );
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "avenger.events");
    assert!(
        found[0].1.starts_with(
            "A query of this read of avenger.events does not run incrementally, so it reads every event again at each frame of events: "
        ),
        "{found:?}"
    );
    // A join of the events before the front.
    let found = warnings(
        "FROM avenger.events AS e\n\
         |> JOIN t ON t.x = e.seq\n\
         |> AGGREGATE COUNT(*) AS n",
    );
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "avenger.events");
    // The value of a variable, at the read of its subquery.
    let found = warnings(
        "DECLARE n INT64;\n\
         SET n = (FROM avenger.events |> EXTEND LAG(seq) OVER (ORDER BY seq) AS last |> AGGREGATE MAX(last));\n\
         FROM one_row |> SELECT n",
    );
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "avenger.events");
}

#[test]
fn a_query_with_a_front_has_no_warning() {
    for text in [
        "FROM avenger.events |> ORDER BY seq DESC |> LIMIT 1",
        "FROM avenger.events |> WHERE type = 'click' |> AGGREGATE COUNT(*) AS n GROUP BY button",
        "DECLARE latest STRING;\n\
         SET latest = (FROM avenger.events |> ORDER BY seq DESC |> LIMIT 1 |> SELECT type);\n\
         FROM one_row |> SELECT latest",
        // The value of a chart's text.
        "DECLARE clicks INT64;\n\
         SET clicks = (FROM avenger.events |> WHERE type = 'click' |> AGGREGATE COUNT(*));\n\
         FROM one_row |> AGGREGATE mark_text(text => FORMAT('%d clicks', clicks)) AS chart",
        // A script that reads no event.
        "FROM t",
    ] {
        assert_eq!(warnings(text), [], "{text}");
    }
}
