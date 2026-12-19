//! The parts of a script: one statement with what it reads, planned from the analysis of the
//! whole script, and the errors that belong to it.

mod pass;

use avenger_sql::{
    analysis::{Options, Overrides},
    data::ScriptTables,
    AnalyzedScript,
};
use avenger_sql_syntax::{ast, ast::AstNode, TextRange};

/// The analysis of the script `text`, with its errors.
fn script(text: &str) -> AnalyzedScript {
    let parse = avenger_sql_syntax::parse(text);
    AnalyzedScript::new(&parse, &pass::catalog(), &Options::default())
}

/// The range of the statement of `text` that starts with `starts`.
fn statement(text: &str, starts: &str) -> TextRange {
    let root = ast::Script::cast(avenger_sql_syntax::parse(text).syntax()).unwrap();
    let found = root.stmts().find(|stmt| {
        let range = stmt.syntax().text_range();
        text[range].trim_start().starts_with(starts)
    });
    let found = found.unwrap_or_else(|| panic!("{text} has no statement {starts}"));
    found.syntax().text_range()
}

/// The messages of the errors of the part of the statement of `text` that starts with `starts`.
fn errors(text: &str, starts: &str) -> Vec<String> {
    (script(text)
        .errors(statement(text, starts), None)
        .into_iter())
    .map(|error| error.message)
    .collect()
}

/// The number of rows of the part of the query of `text` that starts with `starts`, or the
/// error of its run.
async fn rows(text: &str, starts: &str) -> Result<usize, String> {
    let ctx = pass::session();
    let script = script(text);
    let range = statement(text, starts);
    let part = script.errors(range, None);
    assert!(part.is_empty(), "{text}: {part:?}");
    let run = async {
        let tables = ScriptTables::default();
        let query = (script.analysis)
            .planned_statement(range, &tables, &ctx, &Overrides::new())
            .await?;
        query.dataframe(&ctx).await?.collect().await
    };
    let batches = run.await.map_err(|error| error.to_string())?;
    Ok(batches.iter().map(|batch| batch.num_rows()).sum())
}

#[tokio::test]
async fn a_query_runs_beside_a_statement_with_an_error_that_it_does_not_read() {
    let text = "CREATE TABLE broken AS (FROM nope);\nFROM t |> WHERE x > 1";
    assert_eq!(script(text).diagnostics().len(), 1);
    assert_eq!(rows(text, "FROM t").await, Ok(2));
    // The whole script is the part of its last query.
    let script = script(text);
    assert_eq!(script.last_query(), Some(statement(text, "FROM t")));
}

#[test]
fn a_failed_definition_fails_a_query_that_names_its_table() {
    // The catalog holds a table `t`, so the query plans without an error of its own, and its
    // rows would be those of another table than the one that the script means.
    let text = "CREATE TABLE t AS (FROM nope);\nFROM t |> WHERE x > 1";
    let errors = errors(text, "FROM t");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("nope"), "{errors:?}");
}

#[tokio::test]
async fn a_failed_set_fails_a_query_that_reads_its_variable() {
    let text = "DECLARE n INT64 DEFAULT 1;\nDECLARE m INT64 DEFAULT 2;\nSET n = nope;\n\
                FROM t |> LIMIT n;\nFROM u |> LIMIT m";
    let errors = errors(text, "FROM t");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("nope"), "{errors:?}");
    // A query that reads another variable runs.
    assert_eq!(rows(text, "FROM u").await, Ok(2));
}

#[test]
fn duplicate_relations_fail_the_query_that_reads_them() {
    let text = "CREATE TABLE a AS (FROM t);\nCREATE VIEW a AS (FROM t);\nFROM a";
    let diagnostics = errors(text, "FROM a");
    assert_eq!(diagnostics, ["Table a already exists"]);
}

#[test]
fn a_chain_of_failed_definitions_reports_the_first_cause() {
    let text = "CREATE TABLE a AS (FROM nope);\nCREATE TABLE b AS (FROM a);\n\
                FROM b |> LIMIT 1;\nFROM t";
    let errors = errors(text, "FROM b");
    assert_eq!(errors.len(), 3, "{errors:?}");
    assert!(errors[0].contains("nope"), "{errors:?}");
    assert!(self::errors(text, "FROM t").is_empty());
}

#[tokio::test]
async fn an_error_of_a_check_of_the_whole_script_fails_the_statements_that_read_its_statement() {
    let slider = "FROM penguins |> AGGREGATE slider(&bins, domain => [5, 50]) AS chart";
    let text = format!(
        "DECLARE bins INT64 DEFAULT 20;\nIMPORT MODULE avenger.native.slider;\n{slider};\nSET bins = 30;\n\
         FROM t |> LIMIT bins;\nFROM u"
    );
    // The error stands at the `SET`, which has a plan.
    let all = script(&text).diagnostics();
    assert_eq!(all.len(), 1, "{all:?}");
    assert_eq!(&text[all[0].range], "bins");
    // The query that reads the variable after the `SET` fails.
    let errors = errors(&text, "FROM t");
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("SET can't assign it"), "{errors:?}");
    // The query of the widget, before the `SET`, and a query that does not read the variable
    // have no error.
    assert!(self::errors(&text, "FROM penguins").is_empty());
    assert_eq!(rows(&text, "FROM u").await, Ok(3));
}

#[tokio::test]
async fn a_syntax_error_inside_a_statement_is_an_error_of_that_statement() {
    let text = "FROM t |> WHERE;\nFROM u";
    assert_eq!(errors(text, "FROM t").len(), 1);
    assert_eq!(rows(text, "FROM u").await, Ok(3));
    // An error at the `;` of a statement, after its last token, is the statement's error.
    let text = "DECLARE n INT64 DEFAULT 1;\nSET n = ;\nFROM t |> LIMIT n;\nFROM u";
    assert_eq!(errors(text, "FROM t").len(), 1);
    assert_eq!(rows(text, "FROM u").await, Ok(3));
}

#[tokio::test]
async fn text_that_is_no_statement_fails_every_statement_after_it() {
    let text = "FROM t;\nSE n = 3;\nFROM u";
    assert_eq!(rows(text, "FROM t").await, Ok(3));
    assert_eq!(errors(text, "FROM u").len(), 1);
    // A statement of GoogleSQL that avenger-sql does not run has no node.
    let text = "FROM t;\nDROP TABLE t;\nFROM u";
    assert_eq!(rows(text, "FROM t").await, Ok(3));
    assert_eq!(errors(text, "FROM u").len(), 1);
}

#[tokio::test]
async fn a_set_after_a_statement_does_not_apply_to_it() {
    let text = "DECLARE n INT64 DEFAULT 1;\nFROM t |> LIMIT n;\nSET n = 2;\nFROM u |> LIMIT n";
    assert_eq!(rows(text, "FROM t").await, Ok(1));
    assert_eq!(rows(text, "FROM u").await, Ok(2));
}

#[tokio::test]
async fn a_part_evaluates_only_the_variables_that_it_reads() {
    // The `DEFAULT` of `bad` fails when it runs, and no query reads it.
    let text = "DECLARE bad INT64 DEFAULT (FROM t |> AGGREGATE MAX(CAST(s AS INT64)));\n\
                DECLARE n INT64 DEFAULT 1;\nDECLARE twice INT64 DEFAULT n * 2;\n\
                FROM t |> LIMIT twice;\nFROM u |> LIMIT bad";
    assert_eq!(rows(text, "FROM t").await, Ok(2));
    assert!(rows(text, "FROM u").await.is_err());
    // A whole script evaluates the variables that its last query reads.
    let text = text.replace(";\nFROM u |> LIMIT bad", "");
    let batches = pass::run(&text).await.unwrap();
    assert_eq!(
        batches.iter().map(|batch| batch.num_rows()).sum::<usize>(),
        2
    );
}

#[tokio::test]
async fn a_part_holds_the_variable_of_a_widget_that_its_rows_do_not_read() {
    let text = "DECLARE bins INT64 DEFAULT 20;\n\
                IMPORT MODULE avenger.native.slider;\n\
                FROM penguins |> AGGREGATE slider(&bins, domain => [5, 50]) AS chart;\nFROM u";
    let (ctx, script) = (pass::session(), script(text));
    let range = statement(text, "FROM penguins");
    let query = (script.analysis)
        .planned_statement(range, &ScriptTables::default(), &ctx, &Overrides::new())
        .await
        .unwrap();
    // The chart of the widget holds the first value of the variable, and the rows of the
    // query do not depend on it.
    let names: Vec<&str> = (query.variables.iter())
        .map(|variable| variable.name.as_str())
        .collect();
    assert_eq!(names, ["bins"]);
    assert!(query.variable_reads.is_empty());
    assert_eq!(query.widget_variables.len(), 1);
    // The part of a query without the widget holds no variable, and tells the variables that
    // the widgets of the script set.
    let other = (script.analysis)
        .planned_statement(
            statement(text, "FROM u"),
            &ScriptTables::default(),
            &ctx,
            &Overrides::new(),
        )
        .await
        .unwrap();
    assert!(other.variables.is_empty());
    assert_eq!(other.widget_variables.len(), 1);
}

#[test]
fn the_part_of_a_cell_holds_the_errors_of_the_statements_of_its_cell() {
    let text = "FROM t;\nCREATE TABLE broken AS (FROM nope);\nFROM u";
    let script = script(text);
    let query = statement(text, "FROM u");
    assert!(script.errors(query, None).is_empty());
    // The cell of the query starts at the statement with the error.
    let start = statement(text, "CREATE").start();
    let cell = TextRange::new(
        start,
        TextRange::up_to(text.len().try_into().unwrap()).end(),
    );
    assert_eq!(script.errors(query, Some(cell)).len(), 1);
    // The cell of the first query ends before it.
    let first = TextRange::new(0.into(), start);
    assert!(script
        .errors(statement(text, "FROM t"), Some(first))
        .is_empty());
}

#[test]
fn a_failed_statement_without_a_name_fails_every_statement_after_it() {
    // The catalog holds `t`, so each query plans without an error of its own. The text before
    // it could define `t` or set `n`, and nothing in it tells.
    for text in [
        "CREATE TABL t AS (FROM nope);\nFROM t |> WHERE x > 1",
        "CREATE TABLE AS (FROM nope);\nFROM t |> WHERE x > 1",
        "CREATE FUNCTION (x INT64) AS (x);\nFROM t |> WHERE x > 1",
        "IMPORT MODULE;\nFROM t |> WHERE x > 1",
        // An import of all of a module's items, whose names its text doesn't tell.
        "IMPORT MODULE nope.*;\nFROM t |> WHERE x > 1",
        "DECLARE n INT64 DEFAULT 1;\nSET = 3;\nFROM t |> LIMIT n",
        // A statement after a query that lacks its `;`.
        "FROM u CREATE TABLE t AS (FROM nope);\nFROM t |> WHERE x > 1",
    ] {
        assert!(!errors(text, "FROM t").is_empty(), "{text}");
    }
    // The statement before such text has no error.
    let text = "FROM u;\nSET = 3;\nFROM t";
    assert!(errors(text, "FROM u").is_empty());
}

#[test]
fn a_failed_import_of_one_item_fails_the_statements_that_read_its_name() {
    let text = "IMPORT MODULE nope.f;\nFROM t |> SELECT f(x) AS y;\nFROM t |> WHERE x > 1";
    assert_eq!(
        errors(text, "FROM t |> SELECT"),
        ["Module not found: nope.f", "Function not found: f"]
    );
    assert!(errors(text, "FROM t |> WHERE").is_empty());
}

/// A part tells what its statements write and read of the names that the parts of a script
/// share, which tells the parts that change each other: the selections that its tools and
/// SET statements write, the selections that its query reads or its marks restyle by, and the
/// variables that its widgets set.
#[tokio::test]
async fn a_part_tells_the_selections_and_the_variables_that_it_writes_and_reads() {
    let text = "DECLARE brush SELECTION;\n\
                DECLARE picks SELECTION; DECLARE mass_range STRUCT<low FLOAT64, high FLOAT64>;\n\
                DECLARE top INT64 DEFAULT 3000;\n\
                IMPORT MODULE avenger.tools.*;\n\
                IMPORT MODULE avenger.native.slider; IMPORT MODULE avenger.controls.range_slider;\n\
                FROM penguins |> AGGREGATE slider(&top, domain => [2000, 6000]) AS controls;\n\
                FROM penguins |> WHERE body_mass_g > top\n\
                |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm,\n\
                     tools => [select(&brush, type => interval(channels => ['x']))]) AS points;\n\
                FROM penguins |> WHERE brush\n\
                |> AGGREGATE mark_bar(x => species, y => COUNT(*)) AS bars;\n\
                FROM penguins\n\
                |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm,\n\
                     opacity => IF(brush, value(0.9), value(0.2))) AS restyled;\n\
                SET picks = IF(mass_range IS NOT NULL, body_mass_g BETWEEN mass_range.low AND mass_range.high, NULL) OPTIONS (id = 'mass_filter');
FROM penguins |> WHERE selected(picks, exclude => 'mass_filter')\n\
                |> AGGREGATE range_slider(&mass_range, body_mass_g, id => 'mass') AS filter;\n\
                FROM penguins |> AGGREGATE COUNT(*) AS n";
    let (ctx, script) = (pass::session(), script(text));
    assert_eq!(script.diagnostics(), Vec::new());
    let names = |names: &std::collections::BTreeSet<String>| -> Vec<String> {
        names.iter().cloned().collect()
    };
    // What each query writes, reads, and sets: its selections written, its selections read,
    // and its variables set.
    type Case = (
        &'static str,
        &'static [&'static str],
        &'static [&'static str],
        &'static [&'static str],
    );
    let cases: [Case; 6] = [
        ("FROM penguins |> AGGREGATE slider", &[], &[], &["top"]),
        ("FROM penguins |> WHERE body_mass_g", &["brush"], &[], &[]),
        ("FROM penguins |> WHERE brush", &[], &["brush"], &[]),
        (
            "FROM penguins\n|> AGGREGATE mark_symbol",
            &[],
            &["brush"],
            &[],
        ),
        (
            "FROM penguins |> WHERE selected",
            &["picks"],
            &["picks"],
            &["mass_range"],
        ),
        ("FROM penguins |> AGGREGATE COUNT", &[], &[], &[]),
    ];
    for (starts, written, read, set) in cases {
        let query = (script.analysis)
            .planned_statement(
                statement(text, starts),
                &ScriptTables::default(),
                &ctx,
                &Overrides::new(),
            )
            .await
            .unwrap();
        assert_eq!(names(&query.written_selections), written, "{starts} writes");
        assert_eq!(names(&query.read_selections), read, "{starts} reads");
        assert_eq!(names(&query.set_variables), set, "{starts} sets");
    }
}

#[tokio::test]
async fn a_table_ignores_assignments_between_its_definition_and_its_reader() {
    let text = "DECLARE n INT64 DEFAULT 1;
CREATE TABLE saved AS (FROM t |> LIMIT n);
SET n = (FROM t |> AGGREGATE MAX(CAST(s AS INT64)));
FROM saved;
FROM u |> LIMIT n";
    assert_eq!(rows(text, "FROM saved").await, Ok(1));
    assert!(rows(text, "FROM u").await.is_err());
}
