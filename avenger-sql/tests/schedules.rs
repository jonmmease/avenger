//! The `SET` with a schedule, `SET name = value OPTIONS (every = ...)`: its two periods, the
//! rows of the events that `events = TRUE` asks for, its errors, and its one run in a run of a
//! script that happens once.

mod pass;

use avenger_sql::analysis::{Every, StatementPlan};

/// The schedules of the statements of `text`, one for each plan of a variable.
fn schedules(text: &str) -> Vec<Option<Every>> {
    let analysis = pass::analysis_in(&pass::catalog(), text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{text}: {:?}",
        analysis.diagnostics
    );
    (analysis.statements.iter())
        .filter_map(|statement| match &statement.plan {
            StatementPlan::Variable { every, .. } => Some(*every),
            _ => None,
        })
        .collect()
}

#[test]
fn a_set_takes_a_period_of_milliseconds_or_of_a_frame() {
    assert_eq!(
        schedules(
            "DECLARE n INT64 DEFAULT 0;\nSET n = n + 1 OPTIONS (every = 1000);\n\
             FROM one_row |> SELECT n"
        ),
        [None, Some(Every::Millis(1000))]
    );
    // A clock, whose `DECLARE` has no `DEFAULT`, and a query on a schedule.
    assert_eq!(
        schedules(
            "DECLARE beat TIMESTAMP;\nDECLARE most INT64;\n\
             SET beat = CURRENT_TIMESTAMP() options (EVERY = 'Frame');\n\
             SET most = (FROM t |> AGGREGATE MAX(x)) OPTIONS (every = 60000);\n\
             FROM one_row |> SELECT beat, most"
        ),
        [None, None, Some(Every::Frame), Some(Every::Millis(60000))]
    );
    // The values of one `SET` of several variables have its one schedule.
    assert_eq!(
        schedules(
            "DECLARE height, speed FLOAT64 DEFAULT 0;\n\
             SET (height, speed) = (height + speed, speed - 1) OPTIONS (every = 16);\n\
             FROM one_row |> SELECT height, speed"
        ),
        [None, None, Some(Every::Millis(16)), Some(Every::Millis(16))]
    );
    // A read of the variable in the statement itself, and below it, is no error.
    assert_eq!(
        schedules(
            "DECLARE n INT64 DEFAULT 0;\nDECLARE twice INT64;\n\
             SET n = n + 1 OPTIONS (every = 1000);\nSET twice = n * 2;\n\
             FROM one_row |> SELECT twice"
        ),
        [None, None, Some(Every::Millis(1000)), None]
    );
}

#[test]
fn a_misuse_of_a_schedule_is_an_error_at_its_place() {
    let slider = "FROM t |> AGGREGATE slider(n, domain => [0, 9]) AS chart";
    let cases = [
        (
            "DECLARE n INT64;\nSET n = 1 OPTIONS (period = 5);\nFROM one_row |> SELECT n".into(),
            "a SET takes the options `every` and `events`, not `period`",
            "period",
        ),
        (
            "DECLARE n INT64;\nSET n = 1 OPTIONS ();\nFROM one_row |> SELECT n".into(),
            "the OPTIONS of a SET hold its schedule: give them `every`",
            "OPTIONS ()",
        ),
        (
            "DECLARE n INT64;\nSET n = 1 OPTIONS (every = 0);\nFROM one_row |> SELECT n".into(),
            "`every` is a whole number of milliseconds, more than 0, or 'frame'",
            "0",
        ),
        (
            "DECLARE n INT64;\nSET n = 1 OPTIONS (every = 1.5);\nFROM one_row |> SELECT n".into(),
            "`every` is a whole number of milliseconds, more than 0, or 'frame'",
            "1.5",
        ),
        (
            "DECLARE n INT64;\nSET n = 1 OPTIONS (every = 'second');\nFROM one_row |> SELECT n"
                .into(),
            "`every` is a whole number of milliseconds, more than 0, or 'frame'",
            "'second'",
        ),
        (
            "DECLARE n INT64;\nSET n = 1 OPTIONS (every = 5, every = 6);\nFROM one_row |> SELECT n"
                .into(),
            "a SET sets `every` once",
            "every",
        ),
        // The rows of the events are of a schedule, and `events` is a boolean literal.
        (
            "DECLARE n INT64;\nSET n = 1 OPTIONS (events = TRUE);\nFROM one_row |> SELECT n".into(),
            "the OPTIONS of a SET hold its schedule: give them `every`",
            "OPTIONS (events = TRUE)",
        ),
        (
            "DECLARE n INT64;\nSET n = 1 OPTIONS (every = 5, events = 1);\n\
             FROM one_row |> SELECT n"
                .into(),
            "`events` is TRUE or FALSE",
            "1",
        ),
        (
            "DECLARE n INT64;\nSET n = 1 OPTIONS (every = 5, events = TRUE, events = FALSE);\n\
             FROM one_row |> SELECT n"
                .into(),
            "a SET sets `events` once",
            "events",
        ),
        // A row holds the value as text, which gives no array back.
        (
            "DECLARE a ARRAY<INT64>;\nSET a = [1] OPTIONS (every = 5, events = TRUE);\n\
             FROM one_row |> SELECT a"
                .into(),
            "A row of the events holds no value of the type ARRAY<INT64>, the type of `a`",
            "TRUE",
        ),
        // A selection is no value, and its tools write it.
        (
            "DECLARE b SELECTION;\nSET b = 1 OPTIONS (every = 5);\nFROM t".into(),
            "`b` is a selection, which its tools write, so SET can't assign it",
            "b",
        ),
        // The widget of a variable sets it.
        (
            format!("DECLARE n INT64 DEFAULT 1;\nSET n = n + 1 OPTIONS (every = 5);\n{slider}"),
            "the widget `slider_1` sets `n`, so SET can't assign it",
            "n",
        ),
        // The statement is the one `SET` of its variable, above another and below it.
        (
            "DECLARE n INT64;\nSET n = n + 1 OPTIONS (every = 5);\nSET n = 3;\n\
             FROM one_row |> SELECT n"
                .into(),
            "`n` has a SET with a schedule, which is its one SET",
            "n",
        ),
        (
            "DECLARE n INT64;\nSET n = 3;\nSET n = n + 1 OPTIONS (every = 5);\n\
             FROM one_row |> SELECT n"
                .into(),
            "`n` has a SET with a schedule, which is its one SET",
            "n",
        ),
        (
            "DECLARE a, b INT64;\nSET a = 1 OPTIONS (every = 5);\n\
             SET (a, b) = (b, a) OPTIONS (every = 'frame');\nFROM one_row |> SELECT a"
                .into(),
            "`a` has a SET with a schedule, which is its one SET",
            "a",
        ),
        // A read of the variable stands below the statement.
        (
            "DECLARE n INT64 DEFAULT 0;\nDECLARE twice INT64 DEFAULT n * 2;\n\
             SET n = n + 1 OPTIONS (every = 5);\nFROM one_row |> SELECT twice"
                .into(),
            "`n` is read above its SET with a schedule",
            "n",
        ),
        (
            "DECLARE n INT64 DEFAULT 0;\nFROM one_row |> SELECT n;\n\
             SET n = n + 1 OPTIONS (every = 5);\nFROM one_row |> SELECT n"
                .into(),
            "`n` is read above its SET with a schedule",
            "n",
        ),
    ];
    for (text, message, at) in cases {
        let errors = pass::errors(&text);
        assert!(
            (errors.iter()).any(|(found, range)| found.contains(message) && range == at),
            "{text}: {errors:?}"
        );
        assert_eq!(errors.len(), 1, "{text}: {errors:?}");
    }
}

#[test]
fn a_schedule_asks_for_the_rows_of_its_variables() {
    let asks = |text: &str| -> Vec<bool> {
        let analysis = pass::analysis_in(&pass::catalog(), text);
        assert!(
            analysis.diagnostics.is_empty(),
            "{text}: {:?}",
            analysis.diagnostics
        );
        (analysis.statements.iter())
            .filter_map(|statement| match &statement.plan {
                StatementPlan::Variable { events, .. } => Some(*events),
                _ => None,
            })
            .collect()
    };
    assert_eq!(
        asks(
            "DECLARE gap FLOAT64 DEFAULT 0.5;\nDECLARE a, b INT64 DEFAULT 0;\n\
             DECLARE n INT64 DEFAULT 0;\n\
             SET gap = RAND() OPTIONS (every = 1500, events = TRUE);\n\
             SET (a, b) = (b, a + 1) OPTIONS (Events = true, every = 'frame');\n\
             SET n = n + 1 OPTIONS (every = 5, events = FALSE);\n\
             FROM one_row |> SELECT gap, a, b, n"
        ),
        [false, false, false, false, true, true, true, false]
    );
}

/// A run of a script that happens once runs a `SET` with a schedule once, as it runs every
/// `SET` above a query, and a `SET` of several variables reads the values before it for each.
#[tokio::test]
async fn a_run_that_happens_once_runs_a_schedule_once() {
    let rows = |text: &'static str| async move {
        let batches = pass::run_in(&pass::session(), &pass::catalog(), text)
            .await
            .unwrap_or_else(|errors| panic!("{text}: {errors:?}"));
        let row = &batches[0];
        (0..row.num_columns())
            .map(|column| {
                datafusion::arrow::util::display::array_value_to_string(row.column(column), 0)
                    .unwrap()
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        rows(
            "DECLARE n INT64 DEFAULT 0;\nSET n = n + 1 OPTIONS (every = 1000);\n\
             FROM one_row |> SELECT n"
        )
        .await,
        ["1"]
    );
    assert_eq!(
        rows(
            "DECLARE a INT64 DEFAULT 1;\nDECLARE b INT64 DEFAULT 2;\n\
             SET (a, b) = (b, a) OPTIONS (every = 'frame');\nFROM one_row |> SELECT a, b"
        )
        .await,
        ["2", "1"]
    );
    // Without a schedule too.
    assert_eq!(
        rows(
            "DECLARE a INT64 DEFAULT 1;\nDECLARE b INT64 DEFAULT 2;\n\
             SET (a, b) = (b, a);\nFROM one_row |> SELECT a, b"
        )
        .await,
        ["2", "1"]
    );
}
