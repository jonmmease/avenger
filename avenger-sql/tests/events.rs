//! The built-in table `avenger.events`: its columns, the state before any event, the outcome of
//! each read and the warnings of a query that doesn't run on the fast path, and the fields of
//! the marks that a statement names in the struct columns `keys` and `inverted` and of the
//! facets that it names in `facet`, over a
//! log whose rows a test writes, also of a mark or a facet that a statement below the read
//! defines, and the values of the variables that it names in `value`.

mod pass;

use std::sync::Arc;

use arrow::datatypes::DataType;
use avenger_chart::events::Event;
use avenger_sql::catalog::MemoryCatalog;
use avenger_streaming::EventLog;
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
            "wheel_x Float64",
            "wheel_y Float64",
            "mark_id Utf8",
            "mark_type Utf8",
            "mark_role Utf8",
            "instance Int64",
            "focused Utf8",
            "variable Utf8",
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

/// The place of `range` in `text`, as `2:4`: its line and its column, from 1.
fn place(text: &str, range: avenger_sql_syntax::TextRange) -> String {
    let before = &text[..usize::from(range.start())];
    let line = before.matches('\n').count() + 1;
    let column = before.chars().rev().take_while(|c| *c != '\n').count() + 1;
    format!("{line}:{column}")
}

/// The warnings of the events of `text`: the code of each, its place, and the text there.
fn event_warnings(text: &str) -> Vec<(&'static str, String, String)> {
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{text}: {:?}",
        analysis.diagnostics
    );
    (analysis.warnings.iter())
        .filter_map(|warning| {
            let avenger_sql::analysis::DiagnosticCode::Events(code) = warning.code? else {
                return None;
            };
            let range = std::ops::Range::<usize>::from(warning.range);
            Some((code, place(text, warning.range), text[range].to_string()))
        })
        .collect()
}

/// The line of each read of the events of `text`, after its place.
fn event_lines(text: &str) -> Vec<String> {
    let analysis = pass::analysis(text);
    (analysis.event_outcomes.iter())
        .map(|read| {
            let line = read.line(|range| place(text, range));
            format!("{}: {line}", place(text, read.range))
        })
        .collect()
}

const PRESSES: &str = "MATCH_RECOGNIZE(ORDER BY seq MEASURES MIN(seq) AS began PATTERN (press up) DEFINE press AS type = 'mouse_down', up AS type = 'mouse_up')";

#[test]
fn a_query_that_does_not_run_incrementally_has_a_warning_at_the_operator_of_its_cause() {
    // A window function before the front: the warning states the cause and the effect, and
    // its help the correction.
    let text = "FROM avenger.events\n\
                |> EXTEND LAG(px) OVER (ORDER BY seq) AS last\n\
                |> AGGREGATE MAX(last) AS last";
    let analysis = pass::analysis(text);
    assert_eq!(analysis.warnings.len(), 1, "{:?}", analysis.warnings);
    let warning = &analysis.warnings[0];
    assert_eq!(place(text, warning.range), "2:4");
    assert_eq!(
        warning.message,
        "This window reads every row of avenger.events, so the query does not run incrementally: each frame of events reads every event again"
    );
    assert_eq!(
        warning.help.as_deref(),
        Some("For the row before or after, use PREV or NEXT in a MATCH_RECOGNIZE ordered by seq. A window over the result of a front runs incrementally.")
    );
    assert_eq!(
        warning.code,
        Some(avenger_sql::analysis::DiagnosticCode::Events("window"))
    );
    assert_eq!(event_lines(text), ["1:6: batch: window at 2:4"]);

    // Each kind of reason stands at the operator that causes it, or at the read where no one
    // operator of the text does.
    let cases: &[(&str, &str, &str)] = &[
        (
            "FROM avenger.events |> WHERE type = 'click' |> SELECT seq",
            "no-front",
            "avenger.events",
        ),
        (
            "FROM avenger.events |> ORDER BY seq DESC",
            "order-without-limit",
            "avenger.events",
        ),
        (
            "FROM avenger.events |> ORDER BY ts DESC |> LIMIT 3",
            "order-key",
            "LIMIT 3",
        ),
        (
            "DECLARE n INT64;\nSET n = (FROM avenger.events |> AGGREGATE COUNT(*));\nFROM avenger.events |> ORDER BY seq DESC |> LIMIT n",
            "limit-not-literal",
            "LIMIT n",
        ),
        (
            "FROM avenger.events |> AGGREGATE ANY_VALUE(type HAVING MAX px) AS t",
            "window",
            "AGGREGATE ANY_VALUE(type HAVING MAX px) AS t",
        ),
        (
            "FROM avenger.events AS e\n|> JOIN t ON t.x = e.seq\n|> AGGREGATE COUNT(*) AS n",
            "join",
            "JOIN t ON t.x = e.seq",
        ),
        (
            "FROM avenger.events |> UNION ALL (FROM avenger.events) |> AGGREGATE COUNT(*) AS n",
            "set-operation",
            "UNION ALL (FROM avenger.events)",
        ),
        (
            "FROM avenger.events |> AGGREGATE COUNT(*) AS n GROUP BY ROLLUP(type, button)",
            "grouping-sets",
            "AGGREGATE COUNT(*) AS n GROUP BY ROLLUP(type, button)",
        ),
        (
            "FROM avenger.events |> CALL impute(type, [button], seq, value => 0)",
            "table-function",
            "CALL impute(type, [button], seq, value => 0)",
        ),
        (
            "FROM avenger.events |> WHERE seq > (FROM t |> AGGREGATE MAX(x)) |> AGGREGATE COUNT(*) AS n",
            "stage-subquery",
            "WHERE seq > (FROM t |> AGGREGATE MAX(x))",
        ),
        (
            "FROM avenger.events |> AGGREGATE COUNTIF(seq > (FROM t |> AGGREGATE MAX(x))) AS n",
            "front-subquery",
            "AGGREGATE COUNTIF(seq > (FROM t |> AGGREGATE MAX(x))) AS n",
        ),
        (
            "FROM avenger.events |> AGGREGATE MAX(ts) AS last |> SELECT CURRENT_TIMESTAMP() AS now, last",
            "changing-function",
            "SELECT CURRENT_TIMESTAMP() AS now, last",
        ),
        (
            "FROM t |> SELECT (FROM avenger.events |> WHERE seq = t.x |> AGGREGATE COUNT(*)) AS n",
            "correlated-read",
            "avenger.events",
        ),
        (
            "DECLARE brush SELECTION;\nFROM avenger.events |> WHERE brush |> AGGREGATE COUNT(*) AS n",
            "selection-state",
            "avenger.events",
        ),
        (
            "FROM avenger.events |> MATCH_RECOGNIZE(ORDER BY ts MEASURES COUNT(*) AS n PATTERN (a+) DEFINE a AS type = 'click')",
            "match-order",
            "MATCH_RECOGNIZE(ORDER BY ts MEASURES COUNT(*) AS n PATTERN (a+) DEFINE a AS type = 'click')",
        ),
        ("FROM avenger.events |> LIMIT 5", "operator", "LIMIT 5"),
        // The value of a variable, at the operator of its subquery.
        (
            "DECLARE n INT64;\nSET n = (FROM avenger.events |> EXTEND LAG(seq) OVER (ORDER BY seq) AS last |> AGGREGATE MAX(last));\nFROM one_row |> SELECT n",
            "window",
            "EXTEND LAG(seq) OVER (ORDER BY seq) AS last",
        ),
        // A chart of two marks reads the rows of the events at two places.
        (
            "FROM avenger.events\n|> AGGREGATE layer(mark_symbol(x => MAX(px), y => MAX(py)), mark_text(x => value(0.5), y => value(0.5), text => ANY_VALUE(type))) AS chart",
            "shared-input",
            "AGGREGATE layer(mark_symbol(x => MAX(px), y => MAX(py)), mark_text(x => value(0.5), y => value(0.5), text => ANY_VALUE(type))) AS chart",
        ),
    ];
    for (text, code, at) in cases {
        let found = event_warnings(text);
        let found: Vec<(&str, &str)> = (found.iter())
            .map(|(code, _, at)| (*code, at.as_str()))
            .collect();
        assert_eq!(found, [(*code, *at)], "{text}");
        let analysis = pass::analysis(text);
        let help = analysis.warnings[0].help.as_deref();
        assert!(help.is_some_and(|help| !help.is_empty()), "{text}");
    }
    // The message names the selection and the function as the script writes them.
    let analysis = pass::analysis(cases[13].0);
    assert!(
        analysis.warnings[0]
            .message
            .contains("`brush`, the state of a selection"),
        "{:?}",
        analysis.warnings
    );
}

#[test]
fn a_count_of_a_constant_bounds_a_front_and_a_value_that_changes_does_not() {
    // The plan that runs holds the default of a variable that nothing sets as a literal.
    let constant =
        "DECLARE n INT64 DEFAULT 2;\nFROM avenger.events |> ORDER BY seq DESC |> LIMIT n";
    assert_eq!(event_warnings(constant), []);
    assert_eq!(
        event_lines(constant),
        ["2:6: fast: ORDER BY ... LIMIT front"]
    );
    // A `SET` of a constant is a constant too.
    let set =
        "DECLARE n INT64;\nSET n = 1 + 1;\nFROM avenger.events |> ORDER BY seq DESC |> LIMIT n";
    assert_eq!(event_warnings(set), []);
    // The value of a widget changes when a reader moves it.
    let widget = "DECLARE n INT64 DEFAULT 2;\n\
                  IMPORT MODULE avenger.controls.*;\n\
                  FROM one_row |> AGGREGATE slider(&n, domain => [1, 9], step => 1) AS chart;\n\
                  FROM avenger.events |> ORDER BY seq DESC |> LIMIT n";
    let found = event_warnings(widget);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(
        (found[0].0, found[0].2.as_str()),
        ("limit-not-literal", "LIMIT n")
    );
    // So does a value that reads the value of a widget.
    let derived = "DECLARE n INT64 DEFAULT 2;\n\
                   DECLARE twice INT64;\n\
                   IMPORT MODULE avenger.controls.*;\n\
                   FROM one_row |> AGGREGATE slider(&n, domain => [1, 9], step => 1) AS chart;\n\
                   SET twice = 2 * n;\n\
                   FROM avenger.events |> ORDER BY seq DESC |> LIMIT twice";
    let found = event_warnings(derived);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "limit-not-literal");
}

#[test]
fn a_read_with_a_front_at_a_cost_that_grows_has_a_warning_of_its_hazard() {
    let counted = "DECLARE n INT64;\nSET n = (FROM avenger.events |> AGGREGATE COUNT(*));\n";
    let cases: Vec<(String, &str, &str, &str)> = vec![
        (
            format!("{counted}FROM avenger.events |> {PRESSES} |> ORDER BY began DESC |> LIMIT n"),
            "latest-missed",
            "LIMIT n",
            "3:6: grows: MATCH_RECOGNIZE front, keeps every match, an ORDER BY ... LIMIT reads them all",
        ),
        (
            "FROM avenger.events\n|> MATCH_RECOGNIZE(ORDER BY seq MEASURES MIN(seq) AS began PATTERN (a b) DEFINE a AS mark_id = 'track', b AS type = 'mouse_up')\n|> ORDER BY began DESC |> LIMIT 1".to_string(),
            "match-per-frequent-event",
            "MATCH_RECOGNIZE(ORDER BY seq MEASURES MIN(seq) AS began PATTERN (a b) DEFINE a AS mark_id = 'track', b AS type = 'mouse_up')",
            "1:6: grows: MATCH_RECOGNIZE front, the rest keeps the latest match, a match for each pointer move",
        ),
        (
            "FROM avenger.events |> MATCH_RECOGNIZE(ORDER BY seq MEASURES MIN(seq) AS began PATTERN (press move+) DEFINE press AS type = 'mouse_down', move AS TRUE)".to_string(),
            "match-never-settles",
            "MATCH_RECOGNIZE(ORDER BY seq MEASURES MIN(seq) AS began PATTERN (press move+) DEFINE press AS type = 'mouse_down', move AS TRUE)",
            "1:6: grows: MATCH_RECOGNIZE front, keeps every match, a match that no row closes",
        ),
        (
            format!("{counted}FROM avenger.events |> WHERE seq <= n - 10 |> AGGREGATE COUNT(*) AS before"),
            "front-reads-variable",
            "avenger.events",
            "3:6: grows: AGGREGATE front, reads `n`, builds again for each new value",
        ),
        (
            "FROM avenger.events |> AGGREGATE COUNT(*) AS n GROUP BY seq".to_string(),
            "group-per-event",
            "AGGREGATE COUNT(*) AS n GROUP BY seq",
            "1:6: grows: AGGREGATE front by seq, a group for each event",
        ),
        (
            "DECLARE detail BOOL DEFAULT TRUE;\nFROM avenger.events |> AGGREGATE COUNT(*) AS n GROUP BY type |> IF detail THEN (|> WHERE n > 1) ELSE ()".to_string(),
            "rest-plans-each-frame",
            "IF detail THEN (|> WHERE n > 1) ELSE ()",
            "2:6: grows: AGGREGATE front by type, the rest plans again at each frame",
        ),
    ];
    for (text, code, at, line) in &cases {
        let found = event_warnings(text);
        let found: Vec<(&str, &str)> = (found.iter())
            .map(|(code, _, at)| (*code, at.as_str()))
            .collect();
        assert_eq!(found, [(*code, *at)], "{text}");
        let lines = event_lines(text);
        assert_eq!(lines.last().map(String::as_str), Some(*line), "{text}");
        let analysis = pass::analysis(text);
        let help = analysis.warnings[0].help.as_deref();
        assert!(help.is_some_and(|help| !help.is_empty()), "{text}");
    }
    // The message names the variable as the script writes it.
    let analysis = pass::analysis(&cases[3].0);
    assert!(
        analysis.warnings[0]
            .message
            .contains("reads `n`, which a statement over the events"),
        "{:?}",
        analysis.warnings
    );
    // A value that a widget sets changes when a reader moves the widget, so a front that reads
    // it has no warning.
    let widget = "DECLARE edge INT64 DEFAULT 2;\n\
                  IMPORT MODULE avenger.controls.*;\n\
                  FROM one_row |> AGGREGATE slider(&edge, domain => [1, 9], step => 1) AS chart;\n\
                  FROM avenger.events |> WHERE seq > edge |> AGGREGATE COUNT(*) AS n";
    assert_eq!(event_warnings(widget), []);
    assert_eq!(
        event_lines(widget),
        ["4:6: fast: AGGREGATE front, reads `edge` as a bound"]
    );
}

#[test]
fn a_front_reads_a_changing_variable_as_a_lower_bound_without_a_warning() {
    // The latest ten events: each new count builds the front from the events at the end.
    let counted = "DECLARE n INT64;\nSET n = (FROM avenger.events |> AGGREGATE COUNT(*));\n";
    let latest = format!(
        "{counted}FROM avenger.events |> WHERE seq > n - 10 |> AGGREGATE COUNT(*) AS latest"
    );
    assert_eq!(event_warnings(&latest), []);
    assert_eq!(
        event_lines(&latest).last().map(String::as_str),
        Some("3:6: fast: AGGREGATE front, reads `n` as a bound")
    );
    // The events since a time that a statement over the events sets, beside a condition on
    // another column and a variable of a widget in it.
    let since = "DECLARE since TIMESTAMP;\n\
                 DECLARE low FLOAT64 DEFAULT 0;\n\
                 IMPORT MODULE avenger.controls.*;\n\
                 FROM one_row |> AGGREGATE slider(&low, domain => [0, 9], step => 1) AS chart;\n\
                 SET since = (FROM avenger.events |> WHERE type = 'key_down' |> AGGREGATE MAX(ts));\n\
                 FROM avenger.events |> WHERE px > low AND ts >= since |> AGGREGATE COUNT(*) AS n";
    assert_eq!(event_warnings(since), []);
    assert_eq!(
        event_lines(since).last().map(String::as_str),
        Some("6:6: fast: AGGREGATE front, reads `low`, reads `since` as a bound")
    );
    // A variable that each frame sets builds the front at each frame, as a bound too, and so
    // does a variable that a `SET` gives its value.
    let moment = "DECLARE moment TIMESTAMP;\n\
                  SET moment = current_timestamp() OPTIONS (every = 'frame');\n";
    let recent =
        format!("{moment}FROM avenger.events |> WHERE ts >= moment - INTERVAL 1 SECOND |> AGGREGATE COUNT(*) AS n");
    let found = event_warnings(&recent);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(
        (found[0].0, found[0].2.as_str()),
        ("front-builds-each-frame", "avenger.events")
    );
    assert_eq!(
        event_lines(&recent),
        ["3:6: grows: AGGREGATE front, reads `moment` as a bound, builds again at each frame"]
    );
    let analysis = pass::analysis(&recent);
    assert!(
        analysis.warnings[0]
            .message
            .contains("reads `moment`, which a statement sets at each frame"),
        "{:?}",
        analysis.warnings
    );
    let derived = format!(
        "DECLARE start TIMESTAMP;\n{moment}SET start = moment - INTERVAL 1 SECOND;\n\
         FROM avenger.events |> WHERE ts >= start |> AGGREGATE COUNT(*) AS n"
    );
    let found = event_warnings(&derived);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "front-builds-each-frame");
    // A variable derived from an `every = 'frame'` temp table (or its `avenger.previous.*` view)
    // also emits `front-builds-each-frame`.
    for source in ["frame_clock", "avenger.previous.frame_clock"] {
        let from_table = format!(
            "DECLARE start TIMESTAMP;\n\
             CREATE TABLE frame_clock (ts TIMESTAMP) OPTIONS (every = 'frame') AS \
             (FROM UNNEST([1]) |> SELECT current_timestamp() AS ts);\n\
             SET start = (FROM {source} |> SELECT ts);\n\
             FROM avenger.events |> WHERE ts >= start |> AGGREGATE COUNT(*) AS n"
        );
        let found = event_warnings(&from_table);
        assert_eq!(found.len(), 1, "{source}: {found:?}");
        assert_eq!(found[0].0, "front-builds-each-frame", "{source}");
    }
    let through_table = format!(
        "DECLARE start TIMESTAMP;\n{moment}CREATE TABLE sample AS (FROM one_row |> SELECT moment AS ts);\n\
         SET start = (FROM sample |> SELECT ts);\n\
         FROM avenger.events |> WHERE ts >= start |> AGGREGATE COUNT(*) AS n"
    );
    let found = event_warnings(&through_table);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "front-builds-each-frame");
    // Two lower-bound variables pluralize as `reads ... as bounds`.
    let two_bounds = "\
        DECLARE lo INT64 DEFAULT 1;\n\
        DECLARE since TIMESTAMP DEFAULT TIMESTAMP '2026-01-01 00:00:00+00';\n\
        FROM avenger.events |> WHERE seq >= lo AND ts >= since |> AGGREGATE COUNT(*) AS n";
    assert_eq!(event_warnings(two_bounds), []);
    assert_eq!(
        event_lines(two_bounds),
        ["3:6: fast: AGGREGATE front, reads `lo` and `since` as bounds"]
    );
    // A period of a second builds the front once a second.
    let slow = moment.replace("'frame'", "1000");
    let slow =
        format!("{slow}FROM avenger.events |> WHERE ts >= moment - INTERVAL 1 SECOND |> AGGREGATE COUNT(*) AS n");
    assert_eq!(event_warnings(&slow), []);
    // A count of rows that follows a variable of each frame is no constant.
    let count = "DECLARE tick INT64 DEFAULT 0;\n\
                 DECLARE most INT64;\n\
                 SET tick = tick + 1 OPTIONS (every = 'frame');\n\
                 SET most = 1 + MOD(tick, 3);\n\
                 FROM avenger.events |> ORDER BY seq DESC |> LIMIT most";
    let found = event_warnings(count);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "limit-not-literal");
}

#[test]
fn each_read_of_the_events_has_its_outcome() {
    // The fronts of the reads that run incrementally.
    for (text, line) in [
        (
            "FROM avenger.events |> WHERE type = 'mouse_wheel' AND NOT shift |> AGGREGATE SUM(wheel_y) AS travel",
            "1:6: fast: AGGREGATE front",
        ),
        (
            "FROM avenger.events |> WHERE type = 'click' |> AGGREGATE COUNT(*) AS n GROUP BY button, key",
            "1:6: fast: AGGREGATE front by button, key",
        ),
        (
            "FROM avenger.events |> SELECT type, button |> DISTINCT",
            "1:6: fast: DISTINCT front",
        ),
        (
            "FROM avenger.events |> ORDER BY seq DESC |> LIMIT 1",
            "1:6: fast: ORDER BY ... LIMIT front",
        ),
    ] {
        assert_eq!(event_lines(text), [line], "{text}");
    }
    let presses =
        format!("FROM avenger.events |> WHERE type IN ('mouse_down', 'mouse_up') |> {PRESSES}");
    assert_eq!(
        event_lines(&presses),
        ["1:6: fast: MATCH_RECOGNIZE front, keeps every match"]
    );
    assert_eq!(
        event_lines(&format!("{presses} |> ORDER BY began DESC |> LIMIT 1")),
        ["1:6: fast: MATCH_RECOGNIZE front, the rest keeps the latest match"]
    );
    // A table holds the latest match for both readers, so the reads of
    // the latest match are equal, and another reduction of the events stands beside them.
    let latest = format!(
        "CREATE TABLE press AS ({presses} |> ORDER BY began DESC |> LIMIT 1);\n\
         FROM press |> CROSS JOIN (FROM press |> SELECT began AS other)\n\
         |> CROSS JOIN (FROM avenger.events |> AGGREGATE COUNT(*) AS n);\n\
         FROM press |> SELECT began"
    );
    assert_eq!(event_warnings(&latest), []);
    assert_eq!(
        event_lines(&latest),
        [
            "1:29: fast: MATCH_RECOGNIZE front, the rest keeps the latest match",
            "3:21: fast: AGGREGATE front"
        ]
    );
    // A view of every match that two reads limit to counts that differ gives each read its own
    // `Latest` consumer, so the front keeps only the latest matches with no warning.
    let differ = format!(
        "CREATE VIEW press AS ({presses});\n\
         FROM press |> ORDER BY began DESC |> LIMIT 1\n\
         |> CROSS JOIN (FROM press |> ORDER BY began DESC |> LIMIT 2 |> SELECT began AS other)"
    );
    assert_eq!(event_warnings(&differ), []);
    assert_eq!(
        event_lines(&differ),
        ["1:28: fast: MATCH_RECOGNIZE front, the rest keeps the latest match"]
    );
    let materialized = differ.replace("CREATE VIEW", "CREATE TABLE");
    assert_eq!(
        event_lines(&materialized),
        ["1:29: fast: MATCH_RECOGNIZE front, keeps every match"]
    );
    // An ineligible non-literal LIMIT alongside an eligible LIMIT still emits `latest-missed` and
    // keeps every match.
    let non_literal = format!(
        "DECLARE k INT64 DEFAULT 2;\n\
         SET k = (FROM avenger.events |> AGGREGATE COUNT(*));\n\
         CREATE VIEW press AS ({presses});\n\
         FROM press |> ORDER BY began DESC |> LIMIT 1\n\
         |> CROSS JOIN (FROM press |> ORDER BY began DESC |> LIMIT k |> SELECT began AS other)"
    );
    let found = event_warnings(&non_literal);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, "latest-missed");
    assert_eq!(
        event_lines(&non_literal)[1],
        "3:28: grows: MATCH_RECOGNIZE front, keeps every match, an ORDER BY ... LIMIT reads them all"
    );

    // Changing parameter read inside `Latest` stages appears in `EventRead::variables` and emits
    // a `front-reads-variable` warning.
    let latest_var = format!(
        "DECLARE edge INT64 DEFAULT 0;\n\
         SET edge = (FROM avenger.events |> AGGREGATE COUNT(*));\n\
         {presses} |> WHERE began > edge |> ORDER BY began DESC |> LIMIT 1"
    );
    let analysis = pass::analysis(&latest_var);
    let reads = &analysis.event_outcomes;
    assert_eq!(reads.len(), 2, "{reads:?}");
    assert_eq!(reads[1].variables, ["edge"]);
    let warnings = event_warnings(&latest_var);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0].0, "front-reads-variable");
    assert!(
        analysis
            .warnings
            .iter()
            .any(|d| d.message.contains("`edge`")),
        "{:?}",
        analysis.warnings
    );

    // Two reasons of one query, each at its operator, and each read with its own.
    let two = "FROM avenger.events |> EXTEND LAG(seq) OVER (ORDER BY seq) AS last |> AGGREGATE MAX(last) AS m\n\
               |> CROSS JOIN (FROM avenger.events |> ORDER BY ts |> LIMIT 1 |> SELECT type)";
    let found = event_warnings(two);
    let found: Vec<(&str, &str)> = (found.iter())
        .map(|(code, at, _)| (*code, at.as_str()))
        .collect();
    assert_eq!(found, [("window", "1:24"), ("order-key", "2:54")]);
    assert_eq!(
        event_lines(two),
        [
            "1:6: batch: window at 1:24",
            "2:21: batch: order-key at 2:54"
        ]
    );

    // A read with a front in a query that another read keeps from the fast path: one
    // warning, at the cause, and the line of each read names it.
    let other = "FROM avenger.events |> AGGREGATE COUNT(*) AS n GROUP BY type\n\
                 |> CROSS JOIN (FROM avenger.events |> EXTEND LAG(seq) OVER (ORDER BY seq) AS last |> AGGREGATE MAX(last) AS m)";
    assert_eq!(event_warnings(other).len(), 1);
    assert_eq!(
        event_lines(other),
        ["1:6: batch: window at 2:39", "2:21: batch: window at 2:39"]
    );

    // A join above a materialized table cannot change its streaming front.
    let table =
        "CREATE TABLE counts AS (FROM avenger.events |> AGGREGATE COUNT(*) AS n GROUP BY type);\n\
                 FROM counts |> WHERE n > 1;\n";
    assert_eq!(event_lines(table), ["1:30: fast: AGGREGATE front by type"]);
    let read_twice =
        format!("{table}FROM counts |> CROSS JOIN (FROM avenger.events |> SELECT seq)");
    assert_eq!(
        event_lines(&read_twice),
        [
            "1:30: fast: AGGREGATE front by type",
            "3:33: batch: join at 3:16"
        ]
    );
    assert_eq!(event_warnings(&read_twice).len(), 1);

    // A read in a body stands at its call, with the prefix of the call.
    let body = "CREATE FUNCTION counted() AS ((FROM avenger.events |> AGGREGATE COUNT(*)));\n\
                FROM one_row |> SELECT counted() AS n";
    assert_eq!(
        event_lines(body),
        ["2:24: fast: In counted: AGGREGATE front"]
    );

    // A read of `avenger.previous.<var>` inside a front inherits its schedule (`Param::EachFrame`
    // for `every = 'frame'`): as a lower bound it emits `front-builds-each-frame`, and elsewhere
    // it emits `front-reads-variable`.
    let prev_bound = "DECLARE since INT64 DEFAULT 0;\n\
        SET since = COALESCE((FROM avenger.events |> WHERE seq > avenger.previous.since |> AGGREGATE MAX(seq)), 0) OPTIONS (every = 'frame');\n\
        FROM one_row |> SELECT since";
    let prev_warns = event_warnings(prev_bound);
    assert_eq!(prev_warns.len(), 1, "{prev_warns:?}");
    assert_eq!(prev_warns[0].0, "front-builds-each-frame");

    let prev_non_bound = "DECLARE kind STRING DEFAULT '';\n\
        SET kind = COALESCE((FROM avenger.events |> WHERE type = avenger.previous.kind |> AGGREGATE ANY_VALUE(type)), '') OPTIONS (every = 'frame');\n\
        FROM one_row |> SELECT kind";
    let prev_non_bound_warns = event_warnings(prev_non_bound);
    assert_eq!(prev_non_bound_warns.len(), 1, "{prev_non_bound_warns:?}");
    assert_eq!(prev_non_bound_warns[0].0, "front-reads-variable");

    // A `layer(...)` (`SharedNode`) over a `latest` MATCH_RECOGNIZE LIMIT is inlined and `fast`.
    let layer_over_latest = "FROM avenger.events |> WHERE type IN ('mouse_down', 'mouse_up')\n\
        |> MATCH_RECOGNIZE(ORDER BY seq MEASURES MAX(seq) AS last, ANY_VALUE(type) AS ty PATTERN (a b) DEFINE a AS type = 'mouse_down', b AS type = 'mouse_up')\n\
        |> ORDER BY last DESC |> LIMIT 1\n\
        |> AGGREGATE layer(mark_text(text => ty), mark_symbol(x => last, y => last)) AS chart";
    assert_eq!(event_warnings(layer_over_latest), []);
    assert_eq!(
        event_lines(layer_over_latest),
        ["1:6: fast: MATCH_RECOGNIZE front, the rest keeps the latest match"]
    );

    // A query with one uncorrelated read and one correlated read warns only at the correlated read.
    let mixed_corr = "FROM avenger.events |> AGGREGATE COUNT(*) AS total\n\
        |> CROSS JOIN (FROM t |> SELECT (FROM avenger.events |> WHERE seq = t.x |> AGGREGATE COUNT(*)) AS n)";
    let corr_warns = event_warnings(mixed_corr);
    assert_eq!(corr_warns.len(), 1, "{corr_warns:?}");
    assert_eq!(corr_warns[0].0, "correlated-read");
    assert_eq!(
        event_lines(mixed_corr),
        [
            "1:6: batch: correlated-read at 2:39",
            "2:39: batch: correlated-read at 2:39",
        ]
    );

    // Merging a `Grows` plan and a `Batch` plan on the same view does not leak hazards into
    // the `Batch` read's causes.
    let mixed_temp =
        "CREATE VIEW by_seq AS (FROM avenger.events |> AGGREGATE COUNT(*) AS n GROUP BY seq);\n\
        FROM by_seq |> WHERE n > 0;\n\
        FROM by_seq |> CROSS JOIN (FROM avenger.events |> SELECT seq AS s)";
    let analysis = pass::analysis(mixed_temp);
    assert_eq!(
        analysis.event_outcomes[0].outcome,
        avenger_sql::analysis::EventOutcome::Batch
    );
    assert!(
        analysis.event_outcomes[0]
            .causes
            .iter()
            .all(|cause| cause.class != avenger_sql::analysis::EventCauseClass::Hazard),
        "{:?}",
        analysis.event_outcomes[0].causes
    );

    // A constant `DECLARE` parameter in LIMIT matches baked runtime (`fast`).
    let const_param_limit = "DECLARE n INT64 DEFAULT 2;\n\
        FROM avenger.events |> ORDER BY seq DESC |> LIMIT n";
    assert_eq!(event_warnings(const_param_limit), []);
    assert_eq!(
        event_lines(const_param_limit),
        ["2:6: fast: ORDER BY ... LIMIT front"]
    );

    // A read of the events since the last tick has no outcome.
    let new = "DECLARE clicks INT64 DEFAULT 0;\n\
               SET clicks = clicks + (FROM avenger.new_events |> WHERE type = 'click' |> AGGREGATE COUNT(*)) OPTIONS (every = 100);\n\
               FROM one_row |> SELECT clicks";
    let analysis = pass::analysis(new);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    assert_eq!(analysis.event_reads.len(), 1);
    assert_eq!(analysis.event_outcomes, []);
    assert_eq!(analysis.warnings, []);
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

/// The event of the type `ty` on `mark`, with the texts `keys` of the keys of its instance, over
/// a plot of the layers `plot_marks` with the texts `inverted` of the position through the
/// scales of each.
fn event(
    ty: &str,
    mark: Option<&str>,
    keys: &[&str],
    plot_marks: &[Option<&str>],
    inverted: &[&str],
) -> Event {
    let texts = |values: &[&str]| values.iter().map(|value| Some(value.to_string())).collect();
    Event {
        ty: ty.to_string(),
        mark_id: mark.map(String::from),
        instance: mark.map(|_| 0),
        key_texts: texts(keys),
        plot_marks: (plot_marks.iter())
            .map(|mark| mark.map(String::from))
            .collect(),
        inverted_texts: texts(inverted),
        ..Event::default()
    }
}

/// The catalog of the tests with the log of `events` as the table `avenger.events`.
async fn logged(events: &[Event]) -> MemoryCatalog {
    let log = EventLog::new(avenger_chart::events::schema()).unwrap();
    log.append(avenger_chart::events::frame(events))
        .await
        .unwrap();
    pass::catalog().with_table(&["avenger", "events"], log.table())
}

/// The rows of the script `text` over `catalog`, as a table.
async fn table_in(catalog: &MemoryCatalog, text: &str) -> String {
    let batches = pass::run_in(&pass::session(), catalog, text)
        .await
        .unwrap_or_else(|errors| panic!("{text}: {errors:?}"));
    pretty_format_batches(&batches).unwrap().to_string()
}

/// The type `ty` as a test reads it: the fields of a struct in braces.
fn shape(ty: &DataType) -> String {
    match ty {
        DataType::Struct(fields) => {
            let fields: Vec<String> = (fields.iter())
                .map(|field| format!("{}: {}", field.name(), shape(field.data_type())))
                .collect();
            format!("{{{}}}", fields.join(", "))
        }
        ty => ty.to_string(),
    }
}

/// The names and the types of the columns of the last query of `text`, which has no error.
fn columns(text: &str) -> Vec<String> {
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let plan = analysis.plan.unwrap();
    (plan.schema().fields().iter())
        .map(|field| format!("{} {}", field.name(), shape(field.data_type())))
        .collect()
}

/// A scatter of the penguins with the id `dots` and two keys, and bars with the id `bars` and
/// one key.
const MARKS: &str = "\
FROM penguins
|> AGGREGATE mark_symbol(
     x => bill_length_mm, y => island, id => 'dots', keys => ['species', 'body_mass_g']
   ) AS chart;
FROM penguins
|> AGGREGATE mark_bar(x => species, y => COUNT(*), id => 'bars', keys => ['species']) AS chart;
";

#[test]
fn a_read_holds_the_fields_of_the_marks_that_its_statement_names() {
    // The keys have the names and the types of their columns, and a position has a
    // floating-point number for a numeric column and the type of another column.
    let found = columns(&format!(
        "{MARKS}FROM avenger.events |> SELECT keys.dots, inverted.dots, inverted.bars"
    ));
    assert_eq!(
        found,
        [
            "dots {species: Utf8, body_mass_g: Float64}",
            "dots {x: Float64, y: Utf8}",
            "bars {x: Utf8, y: Float64}",
        ]
    );
    // A statement has a struct column only where it names a mark in it, and a field only of
    // the marks that it names.
    let found = columns(&format!(
        "{MARKS}FROM avenger.events |> WHERE keys.bars.species = 'Adelie' |> SELECT keys"
    ));
    assert_eq!(found, ["keys {bars: {species: Utf8}}"]);
    let errors = pass::errors(&format!("{MARKS}FROM avenger.events |> SELECT inverted"));
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].1, "inverted");
    // A polar mark and a mark of a map have the channels of their coordinate systems.
    let found = columns(
        "FROM penguins
         |> AGGREGATE mark_polar_bar(theta => species, radius => COUNT(*), id => 'wedges') AS chart;
         FROM penguins
         |> AGGREGATE mark_geo_symbol(
              longitude => bill_length_mm, latitude => bill_depth_mm, id => 'quakes',
              coord => geo(projection => 'equal_earth')
            ) AS chart;
         FROM avenger.events |> SELECT inverted.wedges, inverted.quakes",
    );
    assert_eq!(
        found,
        [
            "wedges {theta: Utf8, radius: Float64}",
            "quakes {longitude: Float64, latitude: Float64}",
        ]
    );
}

#[test]
fn a_path_reads_a_field_behind_a_range_variable_in_backticks_and_through_a_wildcard() {
    let script = "\
FROM penguins
|> AGGREGATE mark_symbol(
     x => bill_length_mm, y => bill_depth_mm, id => 'my-dots', keys => ['species', 'island']
   ) AS chart;
FROM avenger.events AS e
|> SELECT e.keys.`my-dots`.species, E.Keys.`MY-DOTS`.island AS place, e.inverted.`my-dots`.*";
    assert_eq!(
        columns(script),
        ["species Utf8", "place Utf8", "x Float64", "y Float64"]
    );
    // The measures of a pattern read the fields behind its variables.
    let script = format!(
        "{MARKS}FROM avenger.events
|> MATCH_RECOGNIZE(
     ORDER BY seq
     MEASURES
       ANY_VALUE(press.keys.dots.species) AS species,
       MAX(drag.inverted.dots.x) AS reach
     PATTERN (press drag+)
     DEFINE
       press AS type = 'mouse_down' AND mark_id = 'dots',
       drag AS type = 'cursor_moved'
   )"
    );
    assert_eq!(columns(&script), ["species Utf8", "reach Float64"]);
}

#[tokio::test]
async fn a_field_is_set_in_the_rows_of_its_mark() {
    let layers = [Some("dots"), None, Some("bars")];
    let positions = ["41.5", "Biscoe", "41.5", "Biscoe", "Gentoo", "12"];
    let click = |mark: Option<&str>, keys: &[&str]| event("click", mark, keys, &layers, &positions);
    let catalog = logged(&[
        // A click on a dot, on a bar, and on no instance of the plot of the two marks.
        click(Some("dots"), &["Adelie", "3750"]),
        click(Some("bars"), &["Gentoo"]),
        click(None, &[]),
        // A move outside of every plot.
        event("cursor_moved", None, &[], &[], &[]),
    ])
    .await;
    // The keys of the two marks have other columns, of other types.
    let rows = table_in(
        &catalog,
        &format!(
            "{MARKS}FROM avenger.events
|> SELECT seq, keys.dots.species AS dot, keys.dots.body_mass_g AS mass, keys.bars.species AS bar
|> ORDER BY seq"
        ),
    )
    .await;
    assert_eq!(
        rows,
        "\
+-----+--------+--------+--------+
| seq | dot    | mass   | bar    |
+-----+--------+--------+--------+
| 1   | Adelie | 3750.0 |        |
| 2   |        |        | Gentoo |
| 3   |        |        |        |
| 4   |        |        |        |
+-----+--------+--------+--------+"
    );
    // A position is set for each named mark of the plot under the pointer, at the place of
    // the mark among the layers of the plot.
    let rows = table_in(
        &catalog,
        &format!(
            "{MARKS}FROM avenger.events
|> SELECT seq, inverted.dots.x, inverted.dots.y, inverted.bars.x AS bar, inverted.bars.y AS count,
     inverted.dots IS NULL AS outside
|> ORDER BY seq"
        ),
    )
    .await;
    assert_eq!(
        rows,
        "\
+-----+------+--------+--------+-------+---------+
| seq | x    | y      | bar    | count | outside |
+-----+------+--------+--------+-------+---------+
| 1   | 41.5 | Biscoe | Gentoo | 12.0  | false   |
| 2   | 41.5 | Biscoe | Gentoo | 12.0  | false   |
| 3   | 41.5 | Biscoe | Gentoo | 12.0  | false   |
| 4   |      |        |        |       | true    |
+-----+------+--------+--------+-------+---------+"
    );
}

#[tokio::test]
async fn a_read_holds_the_domains_of_the_positions_of_the_marks_that_it_names() {
    // A domain is an array of the type of the position.
    let found = columns(&format!(
        "{MARKS}FROM avenger.events |> SELECT domain.dots, domain.bars"
    ));
    assert_eq!(
        found,
        [
            "dots {x: List(Float64), y: List(Utf8)}",
            "bars {x: List(Utf8), y: List(Float64)}",
        ]
    );
    let text = |value: &str| Some(value.to_string());
    let events = [
        Event {
            ty: "key_press".to_string(),
            domain_marks: vec![text("dots"), None],
            domain_texts: vec![
                Some(vec![text("32.1"), text("59.6")]),
                Some(vec![text("Biscoe"), text("Dream"), text("Torgersen")]),
                None,
                None,
            ],
            ..Event::default()
        },
        Event {
            ty: "key_press".to_string(),
            ..Event::default()
        },
    ];
    let rows = table_in(
        &logged(&events).await,
        &format!(
            "{MARKS}FROM avenger.events
|> SELECT seq, domain.dots.x, ARRAY_LENGTH(domain.dots.y) AS islands, domain.bars IS NULL AS no_bars
|> ORDER BY seq"
        ),
    )
    .await;
    assert_eq!(
        rows,
        "\
+-----+--------------+---------+---------+
| seq | x            | islands | no_bars |
+-----+--------------+---------+---------+
| 1   | [32.1, 59.6] | 3       | true    |
| 2   |              |         | true    |
+-----+--------------+---------+---------+"
    );
}

#[test]
fn the_keys_of_two_marks_of_the_same_keys_coalesce() {
    let script = "\
FROM penguins
|> AGGREGATE mark_bar(x => species, y => COUNT(*), id => 'bars', keys => ['species']) AS chart;
FROM penguins
|> AGGREGATE mark_text(x => species, text => species, id => 'crumbs', keys => ['species'])
   AS chart;
FROM avenger.events
|> SELECT COALESCE(keys.bars, keys.crumbs).species AS species";
    assert_eq!(columns(script), ["species Utf8"]);
}

/// The values of the column at `place` of the table `table`, in the order of its rows.
fn pass_values(table: &str, place: usize) -> Vec<String> {
    (table.lines().skip(3))
        .filter(|line| line.starts_with('|'))
        .map(|line| line.split('|').nth(place + 1).unwrap().trim().to_string())
        .collect()
}

#[tokio::test]
async fn the_text_of_a_key_casts_back_to_its_value() {
    use arrow::compute::cast;
    // A key of each type, whose text the log holds as Arrow casts the value.
    let script = "\
FROM t
|> EXTEND
     DATE '2024-02-29' AS d,
     TIMESTAMP '2024-02-29 13:45:10.123456+00' AS moment,
     0.1 + 0.2 AS f,
     x > 1 AS b
|> AGGREGATE mark_symbol(x => x, y => f, id => 'dots', keys => ['x', 's', 'd', 'moment', 'f', 'b'])
   AS chart;
FROM avenger.events
|> SELECT
     keys.dots.x = 9007199254740993 AS x,
     keys.dots.s = 'a|b, c' AS s,
     keys.dots.d = DATE '2024-02-29' AS d,
     keys.dots.moment = TIMESTAMP '2024-02-29 13:45:10.123456+00' AS moment,
     keys.dots.f = 0.1 + 0.2 AS f,
     keys.dots.b AS b";
    let value = |array: arrow::array::ArrayRef| -> String {
        let text = cast(&array, &DataType::Utf8).unwrap();
        let text = text.as_any().downcast_ref::<arrow::array::StringArray>();
        text.unwrap().value(0).to_string()
    };
    let moment = arrow::array::TimestampMicrosecondArray::from(vec![1_709_214_310_123_456])
        .with_timezone("UTC");
    let keys = [
        value(Arc::new(arrow::array::Int64Array::from(vec![
            9_007_199_254_740_993,
        ]))),
        "a|b, c".to_string(),
        value(Arc::new(arrow::array::Date32Array::from(vec![19_782]))),
        value(Arc::new(moment)),
        value(Arc::new(arrow::array::Float64Array::from(vec![0.1 + 0.2]))),
        value(Arc::new(arrow::array::BooleanArray::from(vec![true]))),
    ];
    let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
    let catalog = logged(&[event("click", Some("dots"), &keys, &[], &[])]).await;
    let rows = table_in(&catalog, script).await;
    let values: Vec<String> = (0..6)
        .map(|place| pass_values(&rows, place)[0].clone())
        .collect();
    assert_eq!(values, ["true"; 6], "{rows}");
}

/// The texts of a position are those that a chart app writes: a number as Arrow casts a
/// floating-point number, a time as it casts a timestamp of microseconds at the offset of UTC,
/// and a category as its text.
#[tokio::test]
async fn the_text_of_a_position_casts_back_to_its_value() {
    use arrow::compute::cast;
    let script = "\
FROM t
|> EXTEND DATE '2024-02-29' AS d
|> AGGREGATE mark_symbol(x => d, y => x, id => 'days') AS chart;
FROM t
|> EXTEND TIMESTAMP '2024-02-29 13:45:10.123456+00' AS moment
|> AGGREGATE mark_symbol(x => moment, y => s, id => 'moments') AS chart;
FROM avenger.events
|> SELECT
     inverted.days.x = TIMESTAMP '2024-02-29 06:00:00+00' AS day,
     inverted.days.y = 0.1 + 0.2 AS number,
     inverted.moments.x = TIMESTAMP '2024-02-29 13:45:10.123456+00' AS moment,
     inverted.moments.y = 'a|b, c' AS category";
    let value = |array: arrow::array::ArrayRef| -> String {
        let text = cast(&array, &DataType::Utf8).unwrap();
        let text = text.as_any().downcast_ref::<arrow::array::StringArray>();
        text.unwrap().value(0).to_string()
    };
    let time = |micros: i64| {
        let time = arrow::array::TimestampMicrosecondArray::from(vec![micros]);
        value(Arc::new(time.with_timezone("+00:00")))
    };
    // A time in a domain of dates holds the time of day.
    let day = time(1_709_186_400_000_000);
    let number = value(Arc::new(arrow::array::Float64Array::from(vec![0.1 + 0.2])));
    let moment = time(1_709_214_310_123_456);
    let events = [
        event("click", None, &[], &[Some("days")], &[&day, &number]),
        event("click", None, &[], &[Some("moments")], &[&moment, "a|b, c"]),
    ];
    let rows = table_in(&logged(&events).await, script).await;
    let values: Vec<Vec<String>> = (0..4).map(|place| pass_values(&rows, place)).collect();
    assert_eq!(values[0], ["true", ""], "{rows}");
    assert_eq!(values[1], ["true", ""], "{rows}");
    assert_eq!(values[2], ["", "true"], "{rows}");
    assert_eq!(values[3], ["", "true"], "{rows}");
}

/// The one error of `text`, and the text at it.
fn error(text: &str) -> (String, String) {
    let errors = pass::errors(text);
    assert_eq!(errors.len(), 1, "{errors:?}");
    let (message, at) = errors.into_iter().next().unwrap();
    (at, message)
}

#[test]
fn a_path_that_names_no_field_has_the_reason_at_the_name() {
    // A name that is the id of no mark.
    let (at, message) = error(&format!(
        "{MARKS}FROM avenger.events |> SELECT keys.dot.species"
    ));
    assert_eq!(at, "dot");
    assert_eq!(
        message,
        "No mark has the id `dot`, which this path names in `keys`: the marks of the script with an `id` are `dots` and `bars`"
    );
    // Beside a mark that the statement names, and behind a range variable.
    let (at, _) = error(&format!(
        "{MARKS}FROM avenger.events AS e |> SELECT e.inverted.dots.x, e.inverted.lines.x"
    ));
    assert_eq!(at, "lines");
    let (at, message) =
        error("FROM avenger.events |> WHERE inverted.dots.x > 1 |> AGGREGATE COUNT(*)");
    assert_eq!(at, "dots");
    assert!(
        message.ends_with("the script defines no mark with an `id`"),
        "{message}"
    );
    // A mark of a statement below the read that has an error.
    let errors = pass::errors(
        "FROM avenger.events |> SELECT keys.dots.species;
         FROM penguins
         |> AGGREGATE mark_symbol(
              x => bill_length_mm, y => depth, id => 'dots', keys => ['species']
            ) AS chart",
    );
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert_eq!(errors[0].1, "dots");
    assert_eq!(
        errors[0].0,
        "The mark `dots` is of a statement below this read that has an error, so the read has no field of the mark"
    );
    assert_eq!(errors[1].1, "depth");
    // A mark without keys has a position and no keys.
    let lines = "FROM penguins
         |> AGGREGATE mark_line(x => bill_length_mm, y => bill_depth_mm, id => 'lines') AS chart;";
    let (at, message) = error(&format!(
        "{lines}FROM avenger.events |> SELECT inverted.lines.x, keys.lines"
    ));
    assert_eq!(at, "lines");
    assert_eq!(
        message,
        "The mark `lines` has no keys, so `keys` has no field of it: give the mark its keys, as `keys => ['id']`"
    );
    // A field of a mark that the mark does not have keeps its error.
    let (at, message) = error(&format!(
        "{MARKS}FROM avenger.events |> SELECT keys.dots.island"
    ));
    assert_eq!(at, "island");
    assert!(
        message.starts_with("Field name island does not exist in STRUCT<"),
        "{message}"
    );
}

#[test]
fn two_marks_of_one_id_have_one_field_when_they_have_the_same_fields() {
    let mark = |id: &str, key: &str| {
        format!(
            "FROM penguins
             |> AGGREGATE mark_symbol(
                  x => bill_length_mm, y => bill_depth_mm, id => '{id}', keys => ['{key}']
                ) AS chart;"
        )
    };
    let read = "FROM avenger.events |> SELECT keys.dots.species";
    let same = format!(
        "{}{}{read}",
        mark("dots", "species"),
        mark("dots", "species")
    );
    assert_eq!(columns(&same), ["species Utf8"]);
    let (at, message) = error(&format!(
        "{}{}FROM avenger.events |> SELECT keys.dots",
        mark("dots", "species"),
        mark("dots", "island")
    ));
    assert_eq!(at, "dots");
    assert_eq!(
        message,
        "Two marks have the id `dots`, and their keys or their coordinate systems differ, so the field has no one type: give one of the marks another `id`"
    );
    // Two ids that differ only in case are one name of a field.
    let (at, message) = error(&format!(
        "{}{}{read}",
        mark("dots", "species"),
        mark("Dots", "species")
    ));
    assert_eq!(at, "dots");
    assert_eq!(
        message,
        "The ids `dots` and `Dots` of two marks differ only in case, and the name of a field ignores case: give one of the marks another `id`"
    );
}

#[test]
fn a_struct_column_without_a_mark_has_the_help_of_its_rule() {
    let help = ": a read of avenger.events has the column `keys` in a statement that names a mark in it, as `keys.bars`, so the statement that reads avenger.events names the mark";
    // An alias of the whole struct names no mark.
    let (at, message) = error(&format!(
        "{MARKS}FROM avenger.events |> EXTEND keys AS k |> SELECT k.bars.species"
    ));
    assert_eq!(at, "keys");
    assert_eq!(message, format!("Unrecognized name: keys{help}"));
    // A temporary table has the columns of its own statement.
    let (at, message) = error(&format!(
        "{MARKS}CREATE TABLE clicks AS (FROM avenger.events |> WHERE type = 'click');
         FROM clicks |> SELECT keys.bars.species"
    ));
    assert_eq!(at, "keys");
    assert_eq!(message, format!("Unrecognized name: keys{help}"));
    // A script that reads no event has the plain error.
    let (_, message) = error("FROM t |> SELECT keys.bars");
    assert_eq!(message, "Unrecognized name: keys");
}

/// Bars of the penguins with the id `bars` and the key `species`, of the rows that `filter`
/// keeps.
fn bars(filter: &str) -> String {
    format!(
        "FROM penguins
         |> WHERE {filter}
         |> AGGREGATE mark_bar(x => species, y => COUNT(*), id => 'bars', keys => ['species'])
            AS chart"
    )
}

/// The latest click on the bars, as a query of one value.
const PICKED: &str = "FROM avenger.events
|> WHERE type = 'click' AND mark_id = 'bars'
|> ORDER BY seq DESC
|> LIMIT 1
|> SELECT keys.bars.species";

#[tokio::test]
async fn a_chart_reads_a_typed_variable_whose_set_names_the_mark_of_the_chart() {
    let script = format!(
        "DECLARE picked STRING;
         SET picked = ({PICKED});
         CREATE TABLE chart AS ({});
         FROM one |> SELECT picked",
        bars("picked IS NULL OR species = picked")
    );
    let analysis = pass::analysis(&script);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
    let marks: Vec<&str> = (analysis.event_marks.iter())
        .map(|mark| mark.id.as_str())
        .collect();
    assert_eq!(marks, ["bars"]);
    // The read holds the keys of the mark below it: the variable is the key of the latest click.
    let click = |species: &str| event("click", Some("bars"), &[species], &[Some("bars")], &[]);
    let catalog = logged(&[click("Adelie"), click("Gentoo")]).await;
    let rows = table_in(&catalog, &script).await;
    assert_eq!(values(&rows), ["Gentoo"], "{rows}");
    // Before any event, the variable is NULL.
    let rows = table(&script).await;
    assert_eq!(values(&rows), [""], "{rows}");
    // A `DEFAULT` is computed once, so a `DEFAULT` that reads the events is an error at the
    // read, with a help that moves the read to a `SET`.
    let script = format!(
        "DECLARE picked STRING DEFAULT ({PICKED});
         {}",
        bars("species = picked")
    );
    let analysis = pass::analysis(&script);
    let found: Vec<(&str, Option<&str>)> = (analysis.diagnostics.iter())
        .map(|found| (found.message.as_str(), found.help.as_deref()))
        .collect();
    assert_eq!(
        found,
        [(
            "the `DEFAULT` of `picked` reads `avenger.events`, which grows while the script is open, and a `DEFAULT` is computed once, when the script opens",
            Some("declare `picked` with its type and no `DEFAULT`, and give it its value with a SET below, which follows what it reads: `SET picked = ...`")
        )]
    );
}

#[test]
fn a_chart_reads_a_table_with_columns_whose_query_names_the_mark_of_the_chart() {
    // The read is behind two tables without columns, and the table that the chart reads
    // declares its columns.
    let script = format!(
        "CREATE TABLE clicks AS (
           FROM avenger.events
           |> WHERE type = 'click'
           |> SELECT seq, keys.bars.species AS species
         );
         CREATE TABLE latest AS (FROM clicks |> ORDER BY seq DESC |> LIMIT 1);
         CREATE TABLE picked (species STRING) AS (FROM latest |> SELECT species);
         {}",
        bars("species IN (FROM picked |> SELECT species)")
    );
    assert_eq!(pass::errors(&script), []);
    // The statement of the mark does not read the result of the read, so no table declares its
    // columns.
    let script = format!(
        "CREATE TABLE clicks AS (
           FROM avenger.events |> WHERE type = 'click' |> SELECT keys.bars.species AS species
         );
         {};
         FROM clicks |> AGGREGATE COUNT(*) AS n GROUP BY species",
        bars("TRUE")
    );
    assert_eq!(pass::errors(&script), []);
    assert_eq!(columns(&script), ["species Utf8", "n Int64"]);
}

#[test]
fn a_read_waits_for_a_mark_above_it_whose_statement_waits() {
    // The dots read the events of the bars below them, a table with columns reads the events
    // of the dots, and the bars read the table.
    let script = "\
FROM penguins
|> WHERE species = (FROM avenger.events |> ORDER BY seq DESC |> LIMIT 1 |> SELECT keys.bars.species)
|> AGGREGATE mark_symbol(
     x => bill_length_mm, y => bill_depth_mm, id => 'dots', keys => ['body_mass_g']
   ) AS chart;
CREATE TABLE picked (mass FLOAT64) AS (
  FROM avenger.events |> ORDER BY seq DESC |> LIMIT 1 |> SELECT keys.dots.body_mass_g
);
FROM penguins
|> WHERE body_mass_g > (FROM picked |> SELECT mass)
|> AGGREGATE mark_bar(x => species, y => COUNT(*), id => 'bars', keys => ['species']) AS chart";
    assert_eq!(pass::errors(script), []);
    // A mark above the read whose statement has an error.
    let errors = pass::errors(
        "FROM penguins
         |> AGGREGATE mark_symbol(
              x => bill_length_mm, y => depth, id => 'dots', keys => ['species']
            ) AS chart;
         FROM avenger.events |> SELECT keys.dots.species",
    );
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert_eq!(errors[0].1, "depth");
    assert_eq!(errors[1].1, "dots");
    assert_eq!(
        errors[1].0,
        "The mark `dots` is of a statement above this read that has an error, so the read has no field of the mark"
    );
}

#[test]
fn a_cycle_with_no_declaration_has_the_declaration_to_add() {
    // A `DECLARE` without a type whose `DEFAULT` names a mark below it, which reads the
    // variable.
    let errors = pass::errors(&format!(
        "DECLARE picked DEFAULT ({PICKED});
         {}",
        bars("species = picked")
    ));
    assert_eq!(errors[0].1, "bars", "{errors:?}");
    assert_eq!(
        errors[0].0,
        "The statement of the mark `bars` reads the variable `picked`, and `picked` takes its type from this read of the events of the mark: declare `picked` with a type, and read the events in a `SET`, as `DECLARE picked STRING; SET picked = ...`"
    );
    // A way of tables without columns from the statement of the mark back to the read.
    let errors = pass::errors(&format!(
        "CREATE TABLE clicks AS (
           FROM avenger.events
           |> WHERE type = 'click'
           |> SELECT seq, keys.bars.species AS species
         );
         CREATE TABLE latest AS (FROM clicks |> ORDER BY seq DESC |> LIMIT 1);
         {}",
        bars("species IN (FROM latest |> SELECT species)")
    ));
    assert_eq!(errors[0].1, "bars", "{errors:?}");
    assert_eq!(
        errors[0].0,
        "The statement of the mark `bars` reads the table `latest`, and the columns of `latest` take their types from this read of the events of the mark: declare the columns of `latest`, as `CREATE TABLE latest (column TYPE, ...) AS ...`"
    );
    // A statement that reads the events of its own mark.
    let (at, message) = error(&bars(&format!("species = ({PICKED})")));
    assert_eq!(at, "bars");
    assert_eq!(
        message,
        "The statement of the mark `bars` reads the events of the mark, and a statement can't wait for its own marks: read the events in a statement above it, in the `SET` of a variable whose `DECLARE` has a type or in a temporary table that declares its columns"
    );
}

#[test]
fn the_generated_ids_of_a_script_of_several_rounds_are_those_of_one_round() {
    let dots = "FROM penguins
         |> AGGREGATE mark_symbol(
              x => bill_length_mm, y => bill_depth_mm, tools => [select(&f)]
            ) AS chart";
    let analysis = pass::analysis(&format!(
        "DECLARE f SELECTION;
         DECLARE picked STRING;
         IMPORT MODULE avenger.tools.*;
         SET picked = ({PICKED});
         {dots};
         {};
         {dots}",
        bars("picked IS NULL OR species = picked")
    ));
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let marks: Vec<&str> = (analysis.event_marks.iter())
        .map(|mark| mark.id.as_str())
        .collect();
    assert_eq!(marks, ["mark_symbol_1", "bars", "mark_symbol_2"]);
}

/// Dots of the penguins in the panels of a row facet `by_sex` around a column facet `by_island`.
const PANELS: &str = "\
FROM penguins
|> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm, id => 'dots') AS chart
   GROUP BY island, sex
|> AGGREGATE facet_column(chart, island, id => 'by_island') AS chart GROUP BY sex
|> AGGREGATE facet_row(chart, sex, id => 'by_sex') AS chart";

#[test]
fn a_read_holds_the_key_of_each_facet_that_its_statement_names() {
    // A row facet around a column facet, each with the name and the type of its key.
    let found = columns(&format!(
        "{PANELS};
         FROM avenger.events |> SELECT facet.by_sex, facet.by_island.island, facet"
    ));
    assert_eq!(
        found,
        [
            "by_sex {sex: Utf8}",
            "island Utf8",
            "facet {by_sex: {sex: Utf8}, by_island: {island: Utf8}}",
        ]
    );
    // A wrap, whose key is of another type, over the charts of a temporary table.
    let found = columns(
        "CREATE TABLE charts AS (
           FROM penguins
           |> EXTEND body_mass_g > 4000 AS heavy
           |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm) AS chart
              GROUP BY heavy
         );
         FROM charts |> AGGREGATE facet_wrap(chart, heavy, id => 'weights') AS chart;
         FROM avenger.events |> SELECT facet.weights",
    );
    assert_eq!(found, ["weights {heavy: Boolean}"]);
    // A facet below the read.
    let found = columns(&format!(
        "CREATE TABLE panels AS (FROM avenger.events |> SELECT facet.by_island.island);
         {PANELS};
         FROM panels"
    ));
    assert_eq!(found, ["island Utf8"]);
    // A statement that names no facet does not have the column, and a facet without an `id`
    // has no field.
    let analysis = pass::analysis(
        "FROM penguins
         |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm) AS chart
            GROUP BY island
         |> AGGREGATE facet_column(chart, island) AS chart;
         FROM avenger.events |> SELECT *",
    );
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    assert!(analysis.event_facets.is_empty());
    let plan = analysis.plan.unwrap();
    assert!(plan.schema().field_with_unqualified_name("facet").is_err());
}

#[tokio::test]
async fn a_field_of_a_facet_is_set_in_the_rows_of_its_panels() {
    let texts = |values: &[&str]| values.iter().map(|value| Some(value.to_string())).collect();
    let panel = |facets: &[&str], keys: &[&str]| Event {
        ty: "click".to_string(),
        plot_facets: texts(facets),
        facet_texts: texts(keys),
        ..Event::default()
    };
    let catalog = logged(&[
        panel(&["by_sex", "by_island"], &["female", "Biscoe"]),
        // A plot under one of the facets, and a plot under none.
        panel(&["by_island"], &["Dream"]),
        panel(&[], &[]),
    ])
    .await;
    let rows = table_in(
        &catalog,
        &format!(
            "{PANELS};
             FROM avenger.events
             |> SELECT
                  seq, facet.by_sex.sex, facet.by_island.island, facet.by_sex IS NULL AS outside
             |> ORDER BY seq"
        ),
    )
    .await;
    assert_eq!(pass_values(&rows, 1), ["female", "", ""], "{rows}");
    assert_eq!(pass_values(&rows, 2), ["Biscoe", "Dream", ""], "{rows}");
    assert_eq!(pass_values(&rows, 3), ["false", "true", "true"], "{rows}");
}

#[test]
fn a_faceted_chart_reads_a_typed_variable_whose_set_names_its_facet() {
    let script = "DECLARE picked STRING;
         SET picked = (
           FROM avenger.events
           |> WHERE type = 'click'
           |> ORDER BY seq DESC
           |> LIMIT 1
           |> SELECT facet.by_island.island
         );
         FROM penguins
         |> WHERE picked IS NULL OR island != picked
         |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm) AS chart
            GROUP BY island
         |> AGGREGATE facet_column(chart, island, id => 'by_island') AS chart";
    let analysis = pass::analysis(script);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
    let facets: Vec<(&str, String)> = (analysis.event_facets.iter())
        .map(|facet| (facet.id.as_str(), shape(&facet.field_type())))
        .collect();
    assert_eq!(facets, [("by_island", "{island: Utf8}".to_string())]);
    // Without the type of the variable, the read and the facet wait for each other.
    let errors = pass::errors(
        &script
            .replace("DECLARE picked STRING;", "")
            .replace("SET picked = (", "DECLARE picked DEFAULT ("),
    );
    assert_eq!(errors[0].1, "by_island", "{errors:?}");
    assert_eq!(
        errors[0].0,
        "The statement of the facet `by_island` reads the variable `picked`, and `picked` takes its type from this read of the events of the facet: declare `picked` with a type, and read the events in a `SET`, as `DECLARE picked STRING; SET picked = ...`"
    );
}

#[test]
fn a_path_that_names_no_facet_has_the_reason_at_the_name() {
    // A name that is the id of no facet.
    let (at, message) = error(&format!(
        "{PANELS};
         FROM avenger.events |> SELECT facet.by_species"
    ));
    assert_eq!(at, "by_species");
    assert_eq!(
        message,
        "No facet has the id `by_species`, which this path names in `facet`: the facets of the script with an `id` are `by_island` and `by_sex`"
    );
    // The id of a mark.
    let (at, message) = error(&format!(
        "{PANELS};
         FROM avenger.events |> SELECT facet.dots"
    ));
    assert_eq!(at, "dots");
    assert!(
        message.ends_with(
            ". `dots` is the `id` of a mark, whose fields are in `keys`, `inverted`, and `domain`"
        ),
        "{message}"
    );
    // Two facets of one id whose keys differ.
    let facet = |key: &str| {
        format!(
            "FROM penguins
             |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm) AS chart
                GROUP BY {key}
             |> AGGREGATE facet_column(chart, {key}, id => 'panels') AS chart;"
        )
    };
    let read = "FROM avenger.events |> SELECT facet.panels";
    let (at, message) = error(&format!("{}{}{read}", facet("island"), facet("sex")));
    assert_eq!(at, "panels");
    assert_eq!(
        message,
        "Two facets have the id `panels`, and their keys differ in name or in type, so the field has no one type: give one of the facets another `id`"
    );
    assert_eq!(
        columns(&format!("{}{}{read}", facet("island"), facet("island"))),
        ["panels {island: Utf8}"]
    );
    // The whole struct behind an alias has the help of the rule.
    let (at, message) = error(&format!(
        "{PANELS};
         FROM avenger.events |> EXTEND facet AS f |> SELECT f.by_island"
    ));
    assert_eq!(at, "facet");
    assert_eq!(
        message,
        "Unrecognized name: facet: a read of avenger.events has the column `facet` in a statement that names a facet in it, as `facet.panels`, so the statement that reads avenger.events names the facet"
    );
}

/// A script whose `SET`s with a schedule ask for the rows of `gap` and of `crashed`, below a
/// read of those rows, and whose variable `n` makes no row.
const ROWS: &str = "\
DECLARE gap FLOAT64 DEFAULT 0.5;
DECLARE crashed BOOL DEFAULT FALSE;
DECLARE since TIMESTAMP;
DECLARE n INT64 DEFAULT 0;
SET since = (
  FROM avenger.events
  |> WHERE type = 'click' OR (variable = 'crashed' AND value.crashed)
  |> ORDER BY seq DESC
  |> LIMIT 1
  |> SELECT ts
);
SET gap = RAND() OPTIONS (every = 1500, events = TRUE);
SET crashed = gap > 0.9 OPTIONS (every = 'frame', events = TRUE);
SET n = n + 1 OPTIONS (every = 1000);
";

/// A row of the type `set` of `variable`, with the text `value` of its new value.
fn set(variable: &str, value: Option<&str>) -> Event {
    Event {
        ty: "set".to_string(),
        variable: Some(variable.to_string()),
        value_text: value.map(String::from),
        ..Event::default()
    }
}

#[test]
fn a_read_holds_the_value_of_each_variable_that_its_statement_names() {
    // The field has the type of the variable's `DECLARE`, in a read above the `SET` and below
    // it, whatever the case of the name.
    assert_eq!(
        columns(&format!(
            "{ROWS}FROM avenger.events AS e
|> WHERE variable = 'gap'
|> SELECT ts, variable, value.gap, e.value.Crashed AS crashed"
        )),
        [
            "ts Timestamp(µs, \"UTC\")",
            "variable Utf8",
            "gap Float64",
            "crashed Boolean"
        ]
    );
    // A statement that names no variable in `value` has no such column, and one that names a
    // variable reads the struct of the variables that it names.
    assert_eq!(
        columns(&format!(
            "{ROWS}FROM avenger.events |> WHERE value.gap > 0.5 |> SELECT value"
        )),
        ["value {gap: Float64}"]
    );
    // The chart function `value` stands beside the column.
    let analysis = pass::analysis(&format!(
        "{ROWS}FROM avenger.events
|> WHERE variable = 'gap'
|> AGGREGATE mark_symbol(x => value.gap, y => value(0.5)) AS chart"
    ));
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    // A struct column `value` of another table is that table's.
    let analysis = pass::analysis(&format!(
        "{ROWS}FROM t |> EXTEND STRUCT(x AS n) AS value |> SELECT value.n"
    ));
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
}

#[tokio::test]
async fn a_field_of_a_variable_is_set_in_the_rows_of_its_variable() {
    let catalog = logged(&[
        event("click", None, &[], &[], &[]),
        set("gap", Some("0.30000000000000004")),
        set("crashed", Some("true")),
        // A variable can take NULL, so `variable` tells the row and the field does not.
        set("gap", None),
    ])
    .await;
    let rows = table_in(
        &catalog,
        &format!(
            "{ROWS}FROM avenger.events
|> SELECT seq, type, variable, value.gap = 0.1 + 0.2 AS gap, value.crashed AS crashed
|> ORDER BY seq"
        ),
    )
    .await;
    assert_eq!(
        rows,
        "\
+-----+-------+----------+------+---------+
| seq | type  | variable | gap  | crashed |
+-----+-------+----------+------+---------+
| 1   | click |          |      |         |
| 2   | set   | gap      | true |         |
| 3   | set   | crashed  |      | true    |
| 4   | set   | gap      |      |         |
+-----+-------+----------+------+---------+"
    );
    // A value of each type casts back from its text.
    let script = "\
DECLARE count INT64;
DECLARE name STRING;
DECLARE day DATE;
DECLARE beat TIMESTAMP;
SET (count, name, day, beat) = (1, 'a', CURRENT_DATE(), CURRENT_TIMESTAMP())
  OPTIONS (every = 1000, events = TRUE);
FROM avenger.events
|> AGGREGATE
     LOGICAL_OR(value.count = 9007199254740993) AS count,
     LOGICAL_OR(value.name = 'a|b, c') AS name,
     LOGICAL_OR(value.day = DATE '2024-02-29') AS day,
     LOGICAL_OR(value.beat = TIMESTAMP '2024-02-29 13:45:10.123456+00') AS beat";
    let text = |array: arrow::array::ArrayRef| -> String {
        let text = arrow::compute::cast(&array, &DataType::Utf8).unwrap();
        let text = text.as_any().downcast_ref::<arrow::array::StringArray>();
        text.unwrap().value(0).to_string()
    };
    let beat = arrow::array::TimestampMicrosecondArray::from(vec![1_709_214_310_123_456])
        .with_timezone("UTC");
    let catalog = logged(&[
        set("count", Some("9007199254740993")),
        set("name", Some("a|b, c")),
        set(
            "day",
            Some(&text(Arc::new(arrow::array::Date32Array::from(vec![
                19_782,
            ])))),
        ),
        set("beat", Some(&text(Arc::new(beat)))),
    ])
    .await;
    let rows = table_in(&catalog, script).await;
    let values: Vec<String> = (0..4)
        .map(|place| pass_values(&rows, place)[0].clone())
        .collect();
    assert_eq!(values, ["true"; 4], "{rows}");
}

#[test]
fn a_path_that_names_a_variable_without_rows_has_the_reason_at_the_name() {
    // A name that is no variable.
    let (at, message) = error(&format!("{ROWS}FROM avenger.events |> SELECT value.gaps"));
    assert_eq!(at, "gaps");
    assert_eq!(
        message,
        "No variable has the name `gaps`, which this path names in `value`: the variables of \
         the script that make rows are `gap` and `crashed`"
    );
    // A variable of a schedule that asks for no rows, a variable that a script computes, and
    // the variable of a widget.
    let slider = "FROM t |> AGGREGATE slider(&level, domain => [0, 9]) AS chart;";
    for (script, name) in [
        (format!("{ROWS}FROM avenger.events |> SELECT value.n"), "n"),
        (
            format!("{ROWS}FROM avenger.events |> SELECT value.since"),
            "since",
        ),
        (
            format!(
                "DECLARE level INT64 DEFAULT 1;\nIMPORT MODULE avenger.controls.*;\n{slider}\n\
                 FROM avenger.events |> SELECT value.level"
            ),
            "level",
        ),
    ] {
        let (at, message) = error(&script);
        assert_eq!(at, name, "{script}");
        assert!(
            message.starts_with(&format!(
                "The variable `{name}` makes no row of the events, so `value` has no field of it"
            )),
            "{message}"
        );
    }
}

/// A `SET` whose read of the events reads its own variable, as the value before, runs with a
/// chart that reads the variable: before any event and after one.
#[tokio::test]
async fn a_set_that_reads_its_own_variable_in_a_read_of_the_events_runs_with_a_chart() {
    let script = "DECLARE v INT64 DEFAULT 5;
         SET v = IFNULL((
           FROM avenger.events
           |> WHERE type = 'click'
           |> ORDER BY seq DESC
           |> LIMIT 1
           |> SELECT seq + v
         ), v);
         FROM UNNEST([1.0, 2.0]) AS m
         |> EXTEND v AS cur
         |> AGGREGATE mark_symbol(x => m, y => cur, id => 'track') AS chart";
    pass::run(script)
        .await
        .unwrap_or_else(|errors| panic!("{errors:?}"));
    let catalog = logged(&[event("click", None, &[], &[], &[])]).await;
    pass::run_in(&pass::session(), &catalog, script)
        .await
        .unwrap_or_else(|errors| panic!("{errors:?}"));
}

#[test]
fn stack_events_expose_typed_keys_but_no_positions() {
    let script="FROM penguins |> SELECT flex_row(text_box(species),id=>'choice',interactive=>TRUE,keys=>['species']) AS chart;";
    assert_eq!(
        columns(&format!(
            "{script} FROM avenger.events |> SELECT keys.choice"
        )),
        ["choice {species: Utf8}"]
    );
    for field in ["inverted", "domain"] {
        let (_, message) = error(&format!(
            "{script} FROM avenger.events |> SELECT {field}.choice"
        ));
        assert!(message.contains("no positions"), "{message}");
    }
    let (_, message) = error(
        "FROM one_row |> SELECT flex_row(text_box('A'),id=>'box') AS chart; FROM avenger.events |> SELECT keys.box",
    );
    assert!(message.contains("interactive"), "{message}");
}
