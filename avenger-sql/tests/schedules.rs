//! The `SET` with a schedule, `SET name = value OPTIONS (every = ...)`: its two periods, the
//! run at the first tick that `immediate = TRUE` asks for, the rows of the events that
//! `events = TRUE` asks for, its errors, and a run of a script that happens once, which is the
//! first tick.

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
            StatementPlan::Variable { every, .. } => Some(every.clone()),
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
    let input = "FROM t |> SELECT text_input(&n) AS chart";
    let cases = [
        (
            "DECLARE n INT64;\nSET n = 1 OPTIONS (period = 5);\nFROM one_row |> SELECT n".into(),
            "a SET takes the options `every`, `enabled`, `immediate`, and `events`, not `period`",
            "period",
        ),
        // An option that a schedule does not take leaves `every` its own.
        (
            "DECLARE n INT64;\nSET n = 1 OPTIONS (period = 5, every = 6);\nFROM one_row |> SELECT n"
                .into(),
            "a SET takes the options `every`, `enabled`, `immediate`, and `events`, not `period`",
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
        // The run at the first tick is of a schedule, and `immediate` is a boolean literal.
        (
            "DECLARE n INT64;\nSET n = 1 OPTIONS (immediate = TRUE);\nFROM one_row |> SELECT n"
                .into(),
            "the OPTIONS of a SET hold its schedule: give them `every`",
            "OPTIONS (immediate = TRUE)",
        ),
        (
            "DECLARE n INT64;\nDECLARE now BOOL DEFAULT TRUE;\n\
             SET n = 1 OPTIONS (every = 5, immediate = now);\nFROM one_row |> SELECT n"
                .into(),
            "`immediate` is TRUE or FALSE",
            "now",
        ),
        (
            "DECLARE n INT64;\nSET n = 1 OPTIONS (every = 5, immediate = TRUE, immediate = TRUE);\n\
             FROM one_row |> SELECT n"
                .into(),
            "a SET sets `immediate` once",
            "immediate",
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
        // Schedule the inputs of a selection writer, never the writer itself.
        (
            "DECLARE b SELECTION;\nSET b = 1 OPTIONS (every = 5);\nFROM t".into(),
            "A selection SET accepts only the id option",
            "every",
        ),
        // The widget of a variable sets it.
        (
            format!("DECLARE n STRING DEFAULT 'a';\nIMPORT MODULE avenger.controls.text_input;\nSET n = CONCAT(n, 'x') OPTIONS (every = 5);\n{input}"),
            "the widget `text_input_1` sets `n`, so SET can't assign it",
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
            "the `DEFAULT` of `twice` reads `n`, which a SET with a schedule changes",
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

/// A statement with a schedule asks for a run at the first tick with `immediate = TRUE`, a
/// `SET` and a table.
#[test]
fn a_schedule_asks_for_a_run_at_the_first_tick() {
    let analysis = pass::analysis_in(
        &pass::catalog(),
        "DECLARE a, b, n INT64 DEFAULT 0;\n\
         SET (a, b) = (b, a + 1) OPTIONS (Immediate = true, every = 1000);\n\
         SET n = n + 1 OPTIONS (every = 5, immediate = FALSE);\n\
         CREATE TABLE soon (n INT64) OPTIONS (every = 16, IMMEDIATE = TRUE) AS (\n\
             FROM one_row |> SELECT 1 AS n\n\
         );\n\
         CREATE TABLE slow (n INT64) OPTIONS (every = 16) AS (FROM one_row |> SELECT 1 AS n);\n\
         FROM soon |> UNION ALL (FROM slow) |> SELECT n + a + b AS n",
    );
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let asks: Vec<bool> = (analysis.statements.iter())
        .filter_map(|statement| match &statement.plan {
            StatementPlan::Variable { immediate, .. } | StatementPlan::Table { immediate, .. } => {
                Some(*immediate)
            }
            _ => None,
        })
        .collect();
    assert_eq!(asks, [false, false, false, true, true, false, true, false]);
    // A statement of each frame runs at the first tick without the option.
    assert!(Every::Frame.runs_first(false) && Every::Millis(5).runs_first(true));
    assert!(!Every::Millis(5).runs_first(false));
}

/// A run of a script that happens once is the first tick of its statements with a schedule:
/// it runs a `SET` of each frame and a `SET` with `immediate`, as it runs every `SET` above a
/// query, and a `SET` of a period without `immediate` waits, so its variable keeps the value
/// before it, which the statements below it read. A `SET` of several variables reads the
/// values before it for each.
#[tokio::test]
async fn a_run_that_happens_once_is_the_first_tick_of_a_schedule() {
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
            "DECLARE n INT64 DEFAULT 0;\nSET n = n + 1 OPTIONS (every = 1000, immediate = TRUE);\n\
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
    assert_eq!(
        rows(
            "DECLARE n INT64 DEFAULT 2;
             CREATE FUNCTION square_next(n INT64) AS (WITH(x AS n+1, x*x));
             SET n = WITH(v AS square_next(n), v+v) OPTIONS (every = 'frame');
             FROM one_row |> SELECT n"
        )
        .await,
        ["18"]
    );
    // A `SET` that waits, and a variable that the script computes from its variable.
    assert_eq!(
        rows(
            "DECLARE n INT64 DEFAULT 0;\nDECLARE twice INT64;\n\
             SET n = n + 1 OPTIONS (every = 1000);\nSET twice = n * 2 + 1;\n\
             FROM one_row |> SELECT n, twice, avenger.previous.n"
        )
        .await,
        ["0", "1", "0"]
    );
    // The variable of a `SET` that waits and whose `DECLARE` has no `DEFAULT` is null.
    assert_eq!(
        rows(
            "DECLARE beat TIMESTAMP;\nSET beat = CURRENT_TIMESTAMP() OPTIONS (every = 100);\n\
             FROM one_row |> SELECT beat IS NULL, 2"
        )
        .await,
        ["true", "2"]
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

/// The names of the tables with a schedule of `text`, each with its period and the names of
/// its columns.
fn tables(text: &str) -> Vec<(String, Every, Vec<String>)> {
    let analysis = pass::analysis_in(&pass::catalog(), text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{text}: {:?}",
        analysis.diagnostics
    );
    (analysis.statements.iter())
        .filter_map(|statement| match &statement.plan {
            StatementPlan::Table {
                name,
                schema,
                every,
                ..
            } => {
                let columns = schema.fields().iter().map(|field| field.name().clone());
                Some((name.clone(), every.clone(), columns.collect()))
            }
            _ => None,
        })
        .collect()
}

#[test]
fn a_temporary_table_takes_a_schedule() {
    assert_eq!(
        tables(
            "CREATE TABLE steps (n INT64, speed FLOAT64) OPTIONS (every = 'frame') AS (\n\
                 FROM avenger.previous.steps\n\
                 |> SELECT n + 1 AS n, speed\n\
             );\n\
             CREATE TABLE slow (n INT64) options (EVERY = 250) AS (\n\
                 FROM steps |> SELECT n\n\
             );\n\
             FROM slow |> SELECT n"
        ),
        [
            (
                "steps".to_string(),
                Every::Frame,
                vec!["n".to_string(), "speed".to_string()]
            ),
            (
                "slow".to_string(),
                Every::Millis(250),
                vec!["n".to_string()]
            ),
        ]
    );
}

#[test]
fn a_column_of_a_table_with_a_schedule_takes_only_a_description() {
    let text = "CREATE TABLE steps (n INT64 OPTIONS (description = 'The step', title = 'Step')) \
                OPTIONS (every = 'frame') AS (FROM one_row |> SELECT 1 AS n);\n\
                FROM steps |> SELECT n";
    let errors = pass::errors(text);
    assert_eq!(errors.len(), 1, "{errors:?}");
    let (message, found) = &errors[0];
    assert!(
        message.contains("only a description") && message.contains("`title`"),
        "{message}"
    );
    assert_eq!(found, "OPTIONS (description = 'The step', title = 'Step')");
}

/// A statement above a table with a schedule reads the rows of its tick before, and a read of
/// the table scans the rows that a host holds: the plan of a reader holds no copy of the
/// query of the table.
#[test]
fn a_read_of_a_table_with_a_schedule_scans_the_rows_that_a_host_holds() {
    use avenger_sql::analysis::{scheduled_reads, Tick};
    let analysis = pass::analysis(
        "CREATE TABLE before AS (\n\
             FROM avenger.previous.steps |> SELECT n AS was\n\
         );\n\
         CREATE TABLE steps (n INT64) OPTIONS (every = 'frame') AS (\n\
             FROM avenger.previous.steps\n\
             |> SELECT n + 1 AS n\n\
             |> UNION ALL (FROM one_row |> SELECT 0 AS n)\n\
         );\n\
         FROM steps\n\
         |> CROSS JOIN before\n\
         |> SELECT n, was",
    );
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let plan = analysis.plan.as_ref().unwrap();
    assert_eq!(
        scheduled_reads(plan),
        [
            ("before".to_string(), Tick::Now),
            ("steps".to_string(), Tick::Now)
        ]
    );
    let text = format!("{}", plan.display_indent());
    assert_eq!(text.matches("TableScan").count(), 2, "{text}");
    assert!(!text.contains("Union"), "{text}");
    // The plan of the table reads its own rows of the tick before.
    let step = (analysis.statements.iter())
        .find_map(|statement| match &statement.plan {
            StatementPlan::Table { name, plan, .. } if name == "steps" => Some(plan),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        scheduled_reads(step),
        [("steps".to_string(), Tick::Previous)]
    );
}

/// `avenger.previous.name` in an expression is the value that a variable with a schedule held
/// when the latest tick began, above its `SET` and below it, with the type of its `DECLARE`.
#[test]
fn an_expression_reads_the_value_of_the_tick_before_of_a_variable() {
    use avenger_sql::analysis::previous_placeholder;
    let analysis = pass::analysis(
        "DECLARE state STRING DEFAULT 'Menu';\n\
         DECLARE left_menu BOOL DEFAULT avenger.previous.state = 'Menu' AND state != 'Menu';\n\
         SET state = 'Playing' OPTIONS (every = 1000);\n\
         FROM one_row |> SELECT state, avenger.previous.state AS was, left_menu",
    );
    // A `DEFAULT` is computed once, so it reads neither the value of a tick before nor a
    // variable with a schedule.
    let messages: Vec<&str> = (analysis.diagnostics.iter())
        .map(|diagnostic| diagnostic.message.as_str())
        .collect();
    assert_eq!(
        messages,
        [
            "the `DEFAULT` of `left_menu` reads `avenger.previous.state`, which changes at each tick, and a `DEFAULT` is computed once, when the script opens",
            "the `DEFAULT` of `left_menu` reads `state`, which a SET with a schedule changes, and a `DEFAULT` is computed once, when the script opens"
        ]
    );

    let analysis = pass::analysis(
        "DECLARE state STRING DEFAULT 'Menu';\n\
         DECLARE was_menu BOOL;\n\
         SET state = 'Playing' OPTIONS (every = 1000);\n\
         SET was_menu = avenger.previous.state = 'Menu';\n\
         FROM one_row |> SELECT state, avenger.previous.state AS was, was_menu",
    );
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let plan = format!("{}", analysis.plan.as_ref().unwrap().display_indent());
    assert!(
        plan.contains(&format!("${}", previous_placeholder("state"))),
        "{plan}"
    );
    let schema = analysis.plan.as_ref().unwrap().schema();
    assert_eq!(
        schema.field(1).data_type(),
        &datafusion::arrow::datatypes::DataType::Utf8View
    );
}

#[test]
fn a_misuse_of_a_table_with_a_schedule_is_an_error_at_its_place() {
    let step = "FROM avenger.previous.steps |> SELECT n + 1 AS n";
    let table = format!("CREATE TABLE steps (n INT64) OPTIONS (every = 16) AS ({step});\n");
    let cases: Vec<(String, &str, &str)> = vec![
        // The columns give a read above the statement its type.
        (
            format!("CREATE TABLE steps OPTIONS (every = 16) AS ({step});\nFROM steps"),
            "a table with a schedule takes its columns",
            "steps",
        ),
        (
            "CREATE TABLE steps (n INT64) OPTIONS (every = 16);\nFROM steps".into(),
            "a table with a schedule takes AS and a query",
            "CREATE TABLE steps (n INT64) OPTIONS (every = 16)",
        ),
        (
            format!("CREATE TABLE steps (n INT64) OPTIONS (every = 16, events = TRUE) AS ({step});\nFROM steps"),
            "the rows of a table with a schedule are no rows of the events",
            "events",
        ),
        (
            format!("CREATE TABLE steps (n INT64) OPTIONS (every = 0) AS ({step});\nFROM steps"),
            "`every` is a whole number of milliseconds, more than 0, or 'frame'",
            "0",
        ),
        (
            "CREATE TABLE steps (n INT64) OPTIONS (period = 5) AS (FROM one_row |> SELECT 1 AS n);\nFROM steps".into(),
            "a temporary table takes the options `every`, `enabled`, and `immediate`, not `period`",
            "period",
        ),
        (
            format!("CREATE TABLE steps (n INT64) OPTIONS (every = 16, immediate = 1) AS ({step});\nFROM steps"),
            "`immediate` is TRUE or FALSE",
            "1",
        ),
        (
            format!("CREATE TABLE steps (n INT64) OPTIONS (immediate = FALSE, every = 16, immediate = TRUE) AS ({step});\nFROM steps"),
            "a table sets `immediate` once",
            "immediate",
        ),
        (
            format!("CREATE OR REPLACE TABLE steps (n INT64) OPTIONS (every = 16) AS ({step});\nFROM steps"),
            "a table with a schedule takes no OR REPLACE and no IF NOT EXISTS",
            "CREATE OR REPLACE TABLE steps (n INT64) OPTIONS (every = 16) AS (FROM avenger.previous.steps |> SELECT n + 1 AS n)",
        ),
        // The table is the one table of its name.
        (
            format!("{table}CREATE OR REPLACE TABLE steps AS (FROM one_row |> SELECT 1 AS n);\nFROM steps"),
            "Table steps already exists",
            "steps",
        ),
        (
            format!("CREATE TABLE steps AS (FROM one_row |> SELECT 1 AS n);\n{table}FROM steps"),
            "`steps` is a table with a schedule, which is the one table of its name",
            "steps",
        ),
        // The plain name is the rows of now, below the statement of the table.
        (
            "CREATE TABLE steps (n INT64) OPTIONS (every = 16) AS (\
             FROM steps |> SELECT n + 1 AS n);\nFROM steps"
                .into(),
            "`steps` is the table of this statement, which has a schedule",
            "steps",
        ),
        (
            format!("FROM steps |> SELECT n;\n{table}FROM steps"),
            "`steps` is a table with a schedule whose statement is below this read",
            "steps",
        ),
        // The rows of a tick before are those of a table with a schedule.
        (
            "CREATE TABLE once AS (FROM one_row |> SELECT 1 AS n);\n\
             FROM avenger.previous.once"
                .into(),
            "`once` needs a column list",
            "avenger.previous.once",
        ),
        (
            "FROM avenger.previous.nothing".into(),
            "No typed temporary table has the name `nothing`",
            "avenger.previous.nothing",
        ),
        (
            format!("{table}FROM one_row |> SELECT avenger.previous.steps"),
            "`steps` is a table with a schedule: a FROM reads its rows of the tick before",
            "steps",
        ),
        // The value of a tick before is that of a variable with a schedule.
        (
            "DECLARE n INT64 DEFAULT 0;\nFROM one_row |> SELECT avenger.previous.n".into(),
            "`n` has no SET to supply its previous value",
            "n",
        ),
        (
            "FROM one_row |> SELECT avenger.previous.nothing".into(),
            "Undeclared variable: nothing",
            "nothing",
        ),
        // The events since the last tick are those of a statement with a schedule.
        (
            "FROM NEW_EVENTS(avenger.events) |> SELECT seq".into(),
            "NEW_EVENTS needs a statement",
            "NEW_EVENTS(avenger.events)",
        ),
        (
            "CREATE TABLE clicks AS (FROM NEW_EVENTS(avenger.events) |> SELECT seq);\n\
             CREATE TABLE steps (n INT64) OPTIONS (every = 16) AS (\
             FROM clicks |> SELECT seq AS n);\nFROM steps"
                .into(),
            "A table that keeps input state needs a column list",
            "clicks",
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

/// A statement with a schedule reads the events since its last tick, a table and a `SET`.
#[test]
fn a_statement_with_a_schedule_reads_the_new_events() {
    use avenger_sql::analysis::reads_new_events;
    let analysis = pass::analysis(
        "DECLARE clicks INT64 DEFAULT 0;\n\
         SET clicks = clicks + (FROM NEW_EVENTS(avenger.events) |> WHERE type = 'click' |> AGGREGATE count(*))\n\
             OPTIONS (every = 'frame');\n\
         CREATE TABLE balls (id INT64, stamp TIMESTAMP) OPTIONS (every = 'frame') AS (\n\
             FROM avenger.previous.balls\n\
             |> UNION ALL (\n\
                 FROM NEW_EVENTS(avenger.events)\n\
                 |> WHERE type = 'click'\n\
                 |> SELECT seq AS id, ts AS stamp\n\
             )\n\
         );\n\
         FROM balls |> AGGREGATE count(*) AS balls, any_value(clicks) AS clicks",
    );
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let reads: Vec<bool> = (analysis.statements.iter())
        .filter_map(|statement| match &statement.plan {
            StatementPlan::Variable { plan, .. } | StatementPlan::Table { plan, .. } => {
                Some(reads_new_events(plan))
            }
            StatementPlan::Query(plan) => Some(reads_new_events(plan)),
            StatementPlan::Clause(_) | StatementPlan::Definition => None,
        })
        .collect();
    assert_eq!(reads, [false, true, true, false]);
    assert_eq!(analysis.event_reads.len(), 2);
}

/// A run that happens once is the first tick: it runs each table of each frame and each
/// statement with `immediate` once, in the order of the script, between the statements of the
/// variables. No table holds a row of a tick before, a table reads the variables above it, and
/// a statement below a table reads the rows of the table's one run, a `SET` with a schedule
/// and one without among them. A statement of a period without `immediate` waits: its variable
/// keeps its value, and its table has no row.
#[tokio::test]
async fn a_run_that_happens_once_runs_the_tables_of_the_first_tick() {
    let script = |immediate: &str| {
        format!(
            "DECLARE first INT64 DEFAULT 5;\n\
             DECLARE most INT64 DEFAULT 0;\n\
             DECLARE total INT64 DEFAULT 0;\n\
             SET first = first * 2;\n\
             CREATE TABLE before AS (\n\
                 FROM avenger.previous.steps |> AGGREGATE count(*) AS was\n\
             );\n\
             CREATE TABLE steps (n INT64, label STRING) OPTIONS (every = 'frame') AS (\n\
                 FROM avenger.previous.steps\n\
                 |> SELECT n + 1 AS n, label\n\
                 |> UNION ALL (FROM UNNEST([first, first + 1]) AS n |> SELECT n, 'new' AS label)\n\
             );\n\
             SET most = (FROM steps |> AGGREGATE max(n));\n\
             SET total = total + (FROM steps |> AGGREGATE sum(n)) \
             OPTIONS (every = 1000{immediate});\n\
             CREATE TABLE twice (n INT64) OPTIONS (every = 500{immediate}) AS (\n\
                 FROM steps |> SELECT n * 2 + total AS n\n\
             );\n\
             FROM steps\n\
             |> CROSS JOIN before\n\
             |> SELECT\n\
                 n,\n\
                 label,\n\
                 was,\n\
                 most,\n\
                 total,\n\
                 IFNULL((FROM twice |> AGGREGATE max(n)), -1) AS twice\n\
             |> ORDER BY n"
        )
    };
    let cells = |line: &str| -> Vec<String> {
        (line
            .split('|')
            .map(str::trim)
            .filter(|cell| !cell.is_empty()))
        .map(String::from)
        .collect()
    };
    for (immediate, total, twice) in [(", immediate = TRUE", "21", "43"), ("", "0", "-1")] {
        let rows = pass::rows(&script(immediate)).await;
        let rows: Vec<Vec<String>> = (rows.iter())
            .filter(|line| line.starts_with('|') && !line.contains("label"))
            .map(|line| cells(line))
            .collect();
        assert_eq!(
            rows,
            [
                ["10", "new", "0", "11", total, twice],
                ["11", "new", "0", "11", total, twice]
            ],
            "{immediate}"
        );
    }
}

/// The period of a schedule is a literal, or an expression of an `INT64`, whose plan has one
/// row and one column: a host computes it when a period starts. The expression reads the
/// variables as the value of a `SET` with a schedule does, the variable of its own statement
/// among them, and the rows of the tables, those of its own table by the plain name.
#[test]
fn a_period_is_a_literal_or_an_expression_of_whole_milliseconds() {
    use datafusion::arrow::datatypes::DataType;
    // Whether the period of each statement with a schedule of `text` is a plan.
    let plans = |text: &str| -> Vec<bool> {
        let analysis = pass::analysis_in(&pass::catalog(), text);
        assert!(
            analysis.diagnostics.is_empty(),
            "{text}: {:?}",
            analysis.diagnostics
        );
        (analysis.statements.iter())
            .filter_map(|statement| match &statement.plan {
                StatementPlan::Variable { every, .. } => every.as_ref(),
                StatementPlan::Table { every, .. } => Some(every),
                _ => None,
            })
            .map(|every| match every {
                Every::Plan(plan) => {
                    let fields = plan.schema().fields();
                    assert_eq!(fields.len(), 1, "{text}");
                    assert_eq!(fields[0].data_type(), &DataType::Int64, "{text}");
                    true
                }
                Every::Input | Every::Millis(_) | Every::Frame | Every::OnChange => false,
            })
            .collect()
    };
    // A literal is no plan, and a host tests no expression for it.
    assert_eq!(
        plans(
            "DECLARE n INT64 DEFAULT 0;\nSET n = n + 1 OPTIONS (every = 1000);\n\
             FROM one_row |> SELECT n"
        ),
        [false]
    );
    // A variable above the statement, the variable of the statement, and a chance.
    assert_eq!(
        plans(
            "DECLARE wait INT64 DEFAULT 500;\nDECLARE n, m INT64 DEFAULT 0;\n\
             SET wait = wait + 100 OPTIONS (every = wait);\n\
             SET n = n + 1 OPTIONS (every = wait * 2);\n\
             SET m = m + 1 OPTIONS (every = CAST(1000 + rand() * 4000 AS INT64));\n\
             FROM one_row |> SELECT n, m, wait"
        ),
        [true, true, true]
    );
    // The values of one `SET` of several variables have its one period.
    assert_eq!(
        plans(
            "DECLARE a, b INT64 DEFAULT 1;\n\
             SET (a, b) = (b, a + b) OPTIONS (every = a + b);\nFROM one_row |> SELECT a, b"
        ),
        [true, true]
    );
    // A variable with a schedule below the statement, by its value of the tick before, and
    // the rows of a table: of one above, and of the table of the statement.
    assert_eq!(
        plans(
            "DECLARE n, m INT64 DEFAULT 0;\n\
             CREATE TABLE above (x INT64) OPTIONS (every = 'frame') AS (FROM t |> SELECT x);\n\
             SET n = n + 1 OPTIONS (every = 100 + avenger.previous.m);\n\
             SET m = m + 1 OPTIONS (every = (FROM above |> AGGREGATE 100 + count(*)));\n\
             CREATE TABLE own (x INT64)\n\
             OPTIONS (every = (FROM own |> AGGREGATE 100 + count(*))) AS (FROM t |> SELECT x);\n\
             FROM own |> AGGREGATE count(*) + any_value(n) + any_value(m)"
        ),
        [false, true, true, true]
    );
    let cases = [
        // The type of the expression.
        (
            "DECLARE n INT64;\nSET n = 1 OPTIONS (every = CONCAT('1', '0'));\n\
             FROM one_row |> SELECT n",
            "Expected type INT64; found STRING",
            "CONCAT('1', '0')",
        ),
        (
            "DECLARE n INT64;\nSET n = 1 OPTIONS (every = 1000 * rand());\n\
             FROM one_row |> SELECT n",
            "Expected type INT64; found FLOAT64",
            "1000 * rand()",
        ),
        // A read of a variable with a schedule above its statement.
        (
            "DECLARE n, m INT64 DEFAULT 0;\nSET n = n + 1 OPTIONS (every = 100 + m);\n\
             SET m = m + 1 OPTIONS (every = 50);\nFROM one_row |> SELECT n, m",
            "`m` is read above its SET with a schedule",
            "m",
        ),
        // The events since the last tick are those of a run of the statement.
        (
            "DECLARE n INT64;\n\
             SET n = 1 OPTIONS (every = (FROM NEW_EVENTS(avenger.events) |> AGGREGATE 100 + count(*)));\n\
             FROM one_row |> SELECT n",
            "`every` cannot read NEW_EVENTS",
            "NEW_EVENTS(avenger.events)",
        ),
    ];
    for (text, message, at) in cases {
        let errors = pass::errors(text);
        assert!(
            (errors.iter()).any(|(found, range)| found.contains(message) && range == at),
            "{text}: {errors:?}"
        );
        assert_eq!(errors.len(), 1, "{text}: {errors:?}");
    }
}

/// A statement whose period is an expression waits in a run that happens once, as a
/// statement with a period of a literal does, and runs with `immediate`.
#[tokio::test]
async fn a_period_of_an_expression_waits_in_a_run_that_happens_once() {
    let waits = "DECLARE wait INT64 DEFAULT 500;\nDECLARE n INT64 DEFAULT 0;\n\
                 SET n = n + 1 OPTIONS (every = wait);\nFROM one_row |> SELECT n";
    assert!(pass::rows(waits).await.contains(&"| 0 |".to_string()));
    let runs = "DECLARE wait INT64 DEFAULT 500;\nDECLARE n INT64 DEFAULT 0;\n\
                SET n = n + 1 OPTIONS (every = wait, immediate = TRUE);\n\
                FROM one_row |> SELECT n";
    assert!(pass::rows(runs).await.contains(&"| 1 |".to_string()));
}

/// The condition of a schedule, `enabled`, is an expression of a `BOOL`, whose plan has one
/// row and one column: a host computes it at each tick. It reads what the period of the
/// statement reads. `TRUE` is the default, and gives no plan.
#[test]
fn a_schedule_takes_a_condition() {
    use datafusion::arrow::datatypes::DataType;
    // Whether each statement with a schedule of `text` has a plan of its condition.
    let conditions = |text: &str| -> Vec<bool> {
        let analysis = pass::analysis_in(&pass::catalog(), text);
        assert!(
            analysis.diagnostics.is_empty(),
            "{text}: {:?}",
            analysis.diagnostics
        );
        (analysis.statements.iter())
            .filter_map(|statement| match &statement.plan {
                StatementPlan::Variable {
                    every: Some(_),
                    enabled,
                    ..
                } => Some(enabled),
                StatementPlan::Table { enabled, .. } => Some(enabled),
                _ => None,
            })
            .map(|enabled| match enabled {
                Some(plan) => {
                    let fields = plan.schema().fields();
                    assert_eq!(fields.len(), 1, "{text}");
                    assert_eq!(fields[0].data_type(), &DataType::Boolean, "{text}");
                    true
                }
                None => false,
            })
            .collect()
    };
    // No condition, `TRUE`, the variable of the statement, a variable above, and a chance.
    assert_eq!(
        conditions(
            "DECLARE playing BOOL DEFAULT TRUE;\nDECLARE done BOOL DEFAULT FALSE;\n\
             DECLARE a, b, c, d INT64 DEFAULT 0;\n\
             SET a = a + 1 OPTIONS (every = 100);\n\
             SET b = b + 1 OPTIONS (every = 100, enabled = TRUE);\n\
             SET done = TRUE OPTIONS (every = 100, enabled = NOT done);\n\
             SET c = c + 1 OPTIONS (every = 'frame', enabled = playing AND c < 3);\n\
             SET d = d + 1 OPTIONS (enabled = rand() < 0.5, every = 100, immediate = TRUE);\n\
             FROM one_row |> SELECT a, b, c, d, done"
        ),
        [false, false, true, true, true]
    );
    // The values of one `SET` of several variables have its one condition.
    assert_eq!(
        conditions(
            "DECLARE a, b INT64 DEFAULT 1;\n\
             SET (a, b) = (b, a + b) OPTIONS (every = 100, enabled = a < 100);\n\
             FROM one_row |> SELECT a, b"
        ),
        [true, true]
    );
    // A variable with a schedule below the statement, by its value of the tick before, the
    // rows of a table above, and the rows of the table of the statement.
    assert_eq!(
        conditions(
            "DECLARE n, m INT64 DEFAULT 0;\n\
             CREATE TABLE above (x INT64) OPTIONS (every = 'frame') AS (FROM t |> SELECT x);\n\
             SET n = n + 1 OPTIONS (every = 100, enabled = avenger.previous.m > 2);\n\
             SET m = m + 1\n\
             OPTIONS (every = 100, enabled = (FROM above |> AGGREGATE count(*)) > 0);\n\
             CREATE TABLE own (x INT64)\n\
             OPTIONS (every = 100, enabled = (FROM own |> AGGREGATE count(*)) = 0) AS (\n\
                 FROM t |> SELECT x\n\
             );\n\
             FROM own |> AGGREGATE count(*) + any_value(n) + any_value(m)"
        ),
        [false, true, true, true]
    );
    let cases = [
        (
            "DECLARE n INT64;\nSET n = 1 OPTIONS (every = 100, enabled = n);\n\
             FROM one_row |> SELECT n",
            "Expected type BOOL; found INT64",
            "n",
        ),
        (
            "DECLARE n INT64;\nSET n = 1 OPTIONS (every = 100, enabled = TRUE, enabled = n > 1);\n\
             FROM one_row |> SELECT n",
            "a SET sets `enabled` once",
            "enabled",
        ),
        (
            "CREATE TABLE steps (n INT64)\n\
             OPTIONS (every = 100, enabled = TRUE, enabled = FALSE) AS (FROM one_row |> SELECT 1);\n\
             FROM steps",
            "a table sets `enabled` once",
            "enabled",
        ),
        // A condition is of a schedule.
        (
            "DECLARE n INT64;\nSET n = 1 OPTIONS (enabled = n > 1);\nFROM one_row |> SELECT n",
            "the OPTIONS of a SET hold its schedule: give them `every`",
            "OPTIONS (enabled = n > 1)",
        ),
        // A read of a variable with a schedule above its statement.
        (
            "DECLARE n, m INT64 DEFAULT 0;\nSET n = n + 1 OPTIONS (every = 100, enabled = m > 2);\n\
             SET m = m + 1 OPTIONS (every = 50);\nFROM one_row |> SELECT n, m",
            "`m` is read above its SET with a schedule",
            "m",
        ),
        // The events since the last tick are those of a run of the statement.
        (
            "DECLARE n INT64;\n\
             SET n = 1 OPTIONS (\n\
                 every = 100,\n\
                 enabled = (FROM NEW_EVENTS(avenger.events) |> AGGREGATE count(*)) > 0\n\
             );\n\
             FROM one_row |> SELECT n",
            "`enabled` cannot read NEW_EVENTS",
            "NEW_EVENTS(avenger.events)",
        ),
    ];
    for (text, message, at) in cases {
        let errors = pass::errors(text);
        assert!(
            (errors.iter()).any(|(found, range)| found.contains(message) && range == at),
            "{text}: {errors:?}"
        );
        assert_eq!(errors.len(), 1, "{text}: {errors:?}");
    }
}

/// A run that happens once computes the condition of each statement, with the values and
/// the rows above the statement, and runs no statement that is not enabled: its variable
/// keeps its value, and its table has no row.
#[tokio::test]
async fn a_run_that_happens_once_runs_no_statement_that_is_not_enabled() {
    let text = "DECLARE ready BOOL DEFAULT TRUE;\n\
                DECLARE a, b, c, d INT64 DEFAULT 0;\n\
                SET a = a + 1 OPTIONS (every = 'frame', enabled = NOT ready);\n\
                SET b = b + 1 OPTIONS (every = 'frame', enabled = ready AND a = 0);\n\
                SET c = c + 1 OPTIONS (every = 100, immediate = TRUE, enabled = b = 1);\n\
                SET d = d + 1 OPTIONS (every = 100, immediate = TRUE, enabled = NULL);\n\
                CREATE TABLE off (n INT64) OPTIONS (every = 'frame', enabled = c = 0) AS (\n\
                    FROM one_row |> SELECT 7 AS n\n\
                );\n\
                CREATE TABLE once (n INT64)\n\
                OPTIONS (every = 'frame', enabled = (FROM once |> AGGREGATE count(*)) = 0) AS (\n\
                    FROM one_row |> SELECT 8 AS n\n\
                );\n\
                FROM one_row\n\
                |> SELECT\n\
                    a,\n\
                    b,\n\
                    c,\n\
                    d,\n\
                    (FROM off |> AGGREGATE count(*)) AS off,\n\
                    (FROM once |> AGGREGATE sum(n)) AS once";
    let rows = pass::rows(text).await;
    assert!(
        rows.contains(&"| 0 | 1 | 1 | 0 | 0   | 8    |".to_string()),
        "{rows:?}"
    );
}

/// A `DEFAULT` is computed once, so a `DEFAULT` that reads the rows of a table with a schedule
/// is an error at the read, as in the `DECLARE` of a later cell of a document.
#[test]
fn a_default_that_reads_a_table_with_a_schedule_is_an_error_at_the_read() {
    let text = "CREATE TABLE steps (n INT64) OPTIONS (every = 16) AS \
                (FROM avenger.previous.steps |> SELECT n + 1 AS n);\n\
                DECLARE count INT64 DEFAULT (FROM steps |> AGGREGATE COUNT(*));\n\
                FROM one_row |> SELECT count";
    let second = text.find("DECLARE").unwrap() as u32;
    let parse = avenger_sql_syntax::parse_cells(text, &[0.into(), second.into()]);
    assert!(parse.ok(), "{:?}", parse.diagnostics());
    let analysis = avenger_sql::analysis::analyze(
        &parse.syntax(),
        &pass::catalog(),
        &avenger_sql::library::Library::new(),
        &avenger_sql::analysis::Options::default(),
    );
    let errors: Vec<(&str, &str)> = (analysis.diagnostics.iter())
        .map(|found| {
            (
                found.message.as_str(),
                &text[std::ops::Range::from(found.range)],
            )
        })
        .collect();
    let message = "the `DEFAULT` of `count` reads `steps`, whose rows change at each tick of its schedule, and a `DEFAULT` is computed once, when the script opens";
    assert!(errors == [(message, "steps")], "{errors:?}");
}

/// A `DEFAULT` that stands below a scheduled `SET` (in the same script or in a later cell)
/// still cannot read the scheduled variable.
#[test]
fn a_default_below_a_scheduled_set_is_an_error_at_the_read() {
    let text = "DECLARE tick INT64 DEFAULT 0;\n\
                SET tick = tick + 1 OPTIONS (every = 16);\n\
                DECLARE snapshot INT64 DEFAULT tick;\n\
                FROM one_row |> SELECT snapshot";
    let second = text.find("DECLARE snapshot").unwrap() as u32;
    let parse = avenger_sql_syntax::parse_cells(text, &[0.into(), second.into()]);
    assert!(parse.ok(), "{:?}", parse.diagnostics());
    let analysis = avenger_sql::analysis::analyze(
        &parse.syntax(),
        &pass::catalog(),
        &avenger_sql::library::Library::new(),
        &avenger_sql::analysis::Options::default(),
    );
    let errors: Vec<(&str, &str)> = (analysis.diagnostics.iter())
        .map(|found| {
            (
                found.message.as_str(),
                &text[std::ops::Range::from(found.range)],
            )
        })
        .collect();
    let message = "the `DEFAULT` of `snapshot` reads `tick`, which a SET with a schedule changes, and a `DEFAULT` is computed once, when the script opens";
    assert_eq!(errors, [(message, "tick")]);
}

#[test]
fn inferred_schedules_follow_resolved_names_and_tuple_members() {
    assert_eq!(
        schedules(
            "DECLARE x, y, z INT64 DEFAULT 0;
        SET x=avenger.previous.y;
        SET (y,z)=(2,3);
        FROM one_row |> SELECT x,y,z"
        ),
        [
            None,
            None,
            None,
            Some(Every::Input),
            Some(Every::Input),
            Some(Every::Input)
        ]
    );
    assert_eq!(
        schedules(
            "DECLARE x INT64 DEFAULT 0;
        SET x=1;
        FROM one_row |> SELECT 'avenger.previous.x' AS example, x"
        ),
        [None, None]
    );
}

#[test]
fn an_inferred_table_checks_channel_options() {
    let errors=pass::errors("CREATE TABLE clicks (seq INT64 OPTIONS (title = 'Seq')) AS (FROM NEW_EVENTS(avenger.events) |> SELECT seq); FROM clicks");
    assert!(
        errors
            .iter()
            .any(|(message, _)| message.contains("takes only a description")),
        "{errors:?}"
    );
}

#[tokio::test]
async fn scheduled_array_updates_capture_script_inputs() {
    let batches=pass::run("DECLARE dx INT64 DEFAULT 5;
       DECLARE selected_index INT64 DEFAULT 1;
       DECLARE moved_index INT64;
       DECLARE players DEFAULT [STRUCT(1 AS x), STRUCT(2 AS x)];
       SET players = ARRAY_TRANSFORM(players, (p,i)->IF(i=selected_index,REPLACE_FIELDS(p,p.x+dx AS x),p))
           OPTIONS(every='frame', immediate=TRUE);
       SET moved_index = ARRAY_OFFSET(players, p->p.x>dx)
           OPTIONS(every='frame', immediate=TRUE);
       FROM one_row |> SELECT ARRAY_TRANSFORM(players,p->p.x) AS result, moved_index").await.unwrap();
    assert_eq!(pass::values::literal(batches[0].column(1), 0), "1");
    assert_eq!(pass::values::literal(batches[0].column(0), 0), "[1, 7]");
}

#[tokio::test]
async fn reduce_commands_in_order_against_prior_state() {
    let batches=pass::run("DECLARE player DEFAULT STRUCT(4 AS x,0 AS moves);
       DECLARE commands DEFAULT [5,-2];
       SET player=(commands).ARRAY_REDUCE(player,(s,dx)->REPLACE_FIELDS(s,LEAST(6,s.x+dx) AS x,s.moves+1 AS moves))
           OPTIONS(every='frame',immediate=TRUE);
       FROM one_row |> SELECT player.x AS pos,player.moves AS moves").await.unwrap();
    assert_eq!(pass::values::literal(batches[0].column(0), 0), "4");
    assert_eq!(pass::values::literal(batches[0].column(1), 0), "2");
}

#[test]
fn fps_schedules_only_a_called_component() {
    assert!(schedules(
        "IMPORT MODULE avenger.controls.fps; FROM one_row |> SELECT text_box('idle') AS chart"
    )
    .is_empty());
    for sql in ["IMPORT MODULE avenger.controls.fps; FROM one_row |> SELECT fps() AS chart",
        "IMPORT MODULE avenger.controls; FROM one_row |> SELECT layout(text_box('game'), item(controls.fps(), position=>'absolute')) AS chart"] {
        assert!(schedules(sql).contains(&Some(Every::Frame)));
    }
}
