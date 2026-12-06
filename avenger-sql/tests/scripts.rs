//! Scripts through the pass: the forms that GoogleSQL's `execute_query` doesn't run in its script
//! mode, such as temporary tables of columns and modules, and the plans of a script's statements.
//! `googlesql_queries.rs` checks the scripts that it runs.

mod pass;

use avenger_sql::{
    analysis::{Definition, StatementPlan},
    catalog::MemoryCatalog,
};

/// The module `util` of the tests.
const UTIL: &str = "MODULE util;
CREATE PUBLIC FUNCTION double(x INT64) AS (x * 2);
CREATE PRIVATE FUNCTION inc(x INT64) AS (x + 1);
CREATE PUBLIC FUNCTION double_inc(x INT64) AS (inc(x) * 2);
CREATE PUBLIC CONSTANT ten = 10;
CREATE PUBLIC TABLE FUNCTION upto(n INT64) AS (FROM UNNEST(GENERATE_ARRAY(1, n)) AS v);
";

fn catalog() -> MemoryCatalog {
    pass::catalog().with_module(&["util"], UTIL).with_module(
        &["broken"],
        "MODULE broken;\nCREATE PUBLIC FUNCTION f(x INT64) AS (nope + 1);\n",
    )
}

/// The rows of the script `text`, as a table.
async fn table(text: &str) -> String {
    let batches = pass::run_in(&pass::session(), &catalog(), text)
        .await
        .unwrap_or_else(|errors| panic!("{text}: {errors:?}"));
    datafusion::arrow::util::pretty::pretty_format_batches(&batches)
        .unwrap()
        .to_string()
}

/// The first error of the script `text`.
fn error(text: &str) -> String {
    let analysis = pass::analysis_in(&catalog(), text);
    analysis
        .diagnostics
        .first()
        .map(|diagnostic| diagnostic.message.clone())
        .unwrap_or_else(|| panic!("{text} has no error"))
}

/// The values of the column of a table of one column, in the order of its rows.
fn values(table: &str) -> Vec<String> {
    (table.lines().skip(3))
        .filter(|line| line.starts_with('|'))
        .map(|line| line.trim_matches(|c| c == '|' || c == ' ').to_string())
        .collect()
}

/// The built-in table `one_row` has one row and no columns, for a query that needs a row and no
/// data, such as a control of a fixed domain. Every other table of its name comes before it.
#[tokio::test]
async fn one_row_is_a_table_of_one_row_that_a_table_of_its_name_replaces() {
    let text = table("FROM one_row |> AGGREGATE COUNT(*) AS n").await;
    assert_eq!(values(&text), ["1"]);
    // The name is the table in any case, and takes an alias.
    let text = table("FROM ONE_ROW AS r |> SELECT 1 + 1 AS two").await;
    assert_eq!(values(&text), ["2"]);
    // A widget with a domain reads no row of it, and builds its chart.
    let control = "DECLARE bins INT64 DEFAULT 10;\n\
                   FROM one_row |> AGGREGATE slider(bins, domain => [2, 40]) AS controls";
    let batches = pass::run_in(&pass::session(), &catalog(), control)
        .await
        .unwrap_or_else(|errors| panic!("{control}: {errors:?}"));
    assert_eq!(
        batches.iter().map(|batch| batch.num_rows()).sum::<usize>(),
        1
    );
    // A temporary table of the name takes its place.
    let text =
        table("CREATE TEMP TABLE one_row AS (FROM t); FROM one_row |> AGGREGATE COUNT(*) AS n")
            .await;
    assert_eq!(values(&text), ["3"]);
    // A path of two names is no built-in table.
    assert_eq!(
        error("FROM public.one_row"),
        "Table not found: public.one_row"
    );
}

#[tokio::test]
async fn temporary_tables_are_views_of_their_queries() {
    let text =
        table("CREATE TEMP TABLE w (a INT64, b STRING); FROM w |> AGGREGATE COUNT(*) AS n").await;
    assert_eq!(values(&text), ["0"]);
    let text = table("CREATE TEMP TABLE w AS (FROM t); CREATE OR REPLACE TEMP TABLE w AS (FROM t |> SELECT 9 AS y); FROM w |> AGGREGATE SUM(y) AS s").await;
    assert_eq!(values(&text), ["27"]);
    let text = table("CREATE TEMP TABLE w AS (FROM t |> SELECT 1 AS y); CREATE TEMP TABLE IF NOT EXISTS w AS (FROM t |> SELECT 9 AS y); FROM w |> AGGREGATE SUM(y) AS s").await;
    assert_eq!(values(&text), ["3"]);
    let text = table("CREATE TEMP TABLE w (k INT64) AS (FROM t |> SELECT CAST(x AS FLOAT64) AS f); FROM w |> AGGREGATE SUM(k) AS s").await;
    assert_eq!(values(&text), ["6"]);
    // A temporary table hides a table of the catalog.
    let text =
        table("CREATE TEMP TABLE u AS (FROM t |> WHERE x = 1); FROM u |> AGGREGATE COUNT(*) AS n")
            .await;
    assert_eq!(values(&text), ["1"]);
}

#[tokio::test]
async fn temporary_functions_inline_their_bodies() {
    let text = table("CREATE TEMP FUNCTION f(x INT64) AS (x + 1); CREATE TEMP FUNCTION f2(x INT64) AS (f(x) * 2); FROM t |> SELECT f2(x) AS y |> ORDER BY y").await;
    assert_eq!(values(&text), ["4", "6", "8"]);
    let text = table("CREATE TEMP TABLE FUNCTION tf(n INT64) AS (FROM UNNEST(GENERATE_ARRAY(1, n)) AS v); FROM tf(3) |> AGGREGATE SUM(v) AS s").await;
    assert_eq!(values(&text), ["6"]);
    let text = table("CREATE TEMP TABLE FUNCTION tf2(src ANY TABLE, k INT64) AS (FROM src |> WHERE x >= k); FROM tf2(TABLE t, 2) |> AGGREGATE COUNT(*) AS n").await;
    assert_eq!(values(&text), ["2"]);
    // A function is visible to the statements after its CREATE.
    assert_eq!(
        error("FROM t |> SELECT f(1); CREATE TEMP FUNCTION f(x INT64) AS (x + 1); FROM t |> SELECT f(1)"),
        "Function not found: f"
    );
    // The body of an ANY TYPE parameter is planned at each call, and its errors go to the call.
    assert_eq!(
        error("CREATE TEMP FUNCTION g(v ANY TYPE) AS (v + 1); FROM t |> SELECT g(TRUE)"),
        "In g: No matching signature for operator + for argument types: BOOL, INT64"
    );
}

#[test]
fn the_model_keeps_a_body_from_its_create() {
    // The body's forms are those of its `CREATE`, and each call is one form of its own.
    let text = "CREATE TEMP FUNCTION f(x INT64) AS (x + 1); FROM t |> SELECT f(x) AS y, f(2) AS z";
    let analysis = pass::analysis_in(&catalog(), text);
    let forms: Vec<&str> = (analysis.model.calls.iter())
        .map(|call| call.form.as_str())
        .collect();
    assert_eq!(
        forms,
        [
            "$add(INT64, INT64) -> INT64",
            "f(INT64) -> INT64",
            "f(INT64) -> INT64"
        ]
    );
}

#[test]
fn an_unknown_name_suggests_the_closest_function_or_column() {
    assert_eq!(
        error("FROM t |> SELECT date_trunk(CURRENT_DATE(), MONTH)"),
        "Function not found: date_trunk. Did you mean date_trunc?"
    );
    assert_eq!(
        error("FROM t |> SELECT strftime('%Y', CURRENT_TIMESTAMP())"),
        "Function not found: strftime. Did you mean format_timestamp?"
    );
    // A temporary function, and a module's function by its path.
    assert_eq!(
        error("CREATE TEMP FUNCTION double(x INT64) AS (x * 2); FROM t |> SELECT doubel(x)"),
        "Function not found: doubel. Did you mean double?"
    );
    assert_eq!(
        error("IMPORT MODULE util; FROM t |> SELECT util.doubel(x)"),
        "Function not found: util.doubel. Did you mean util.double?"
    );
    assert_eq!(error("FROM t |> SELECT foo(x)"), "Function not found: foo");
    // A column of the scope.
    assert_eq!(
        error("FROM t |> EXTEND x AS species |> SELECT specie"),
        "Unrecognized name: specie. Did you mean species?"
    );
    assert_eq!(error("FROM t |> SELECT zzz"), "Unrecognized name: zzz");
    // A range variable, for the first name of a longer path only, and a column of a pipe
    // operator that reshapes the rows.
    assert_eq!(
        error("FROM t AS orders |> SELECT ordrs.x"),
        "Unrecognized name: ordrs. Did you mean orders?"
    );
    assert_eq!(
        error("FROM t AS orders |> SELECT ordrs"),
        "Unrecognized name: ordrs"
    );
    assert_eq!(
        error("FROM t |> EXTEND x AS species |> UNPIVOT (v FOR k IN (specie))"),
        "Unrecognized name: specie. Did you mean species?"
    );
}

#[tokio::test]
async fn modules_give_their_public_functions_and_constants() {
    let text = table("IMPORT MODULE util; FROM t |> SELECT util.double(x) + util.double_inc(x) + util.ten AS v |> ORDER BY v").await;
    assert_eq!(values(&text), ["16", "20", "24"]);
    let text = table("IMPORT MODULE util AS m; FROM m.upto(4) |> AGGREGATE SUM(v) AS s").await;
    assert_eq!(values(&text), ["10"]);
    assert_eq!(
        error("IMPORT MODULE util; FROM t |> SELECT util.inc(1)"),
        "Function not found: util.inc"
    );
    assert_eq!(error("IMPORT MODULE nowhere"), "Module not found: nowhere");
    assert_eq!(
        error("IMPORT MODULE broken"),
        "In module broken: Unrecognized name: nope"
    );
}

#[test]
fn a_variable_is_a_plan_of_its_own_and_a_placeholder() {
    let text = "DECLARE k INT64 DEFAULT 2; SET k = k + 1; FROM t |> WHERE x >= k";
    let analysis = pass::analysis_in(&catalog(), text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let kinds: Vec<&str> = (analysis.statements.iter())
        .map(|statement| match &statement.plan {
            StatementPlan::Query(_) => "query",
            StatementPlan::Variable { .. } => "variable",
            StatementPlan::Table { .. } => "table",
            StatementPlan::Definition => "definition",
        })
        .collect();
    assert_eq!(kinds, ["variable", "variable", "query"]);
    let ids: Vec<&str> = (analysis.statements.iter())
        .filter_map(|statement| match &statement.plan {
            StatementPlan::Variable { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(ids[0], ids[1], "a SET writes its variable's placeholder");
    let plan = analysis.plan.expect("a plan").display_indent().to_string();
    assert!(plan.contains(ids[0]), "{plan}");
    let variables = (analysis.model.names.iter())
        .filter(|name| matches!(name.definition, Definition::Variable { .. }))
        .count();
    assert_eq!(variables, 3);
}

#[test]
fn a_variable_reads_no_option_of_files() {
    assert_eq!(
        error("DECLARE k INT64 OPTIONS (uris = ['a.csv']) DEFAULT 2; FROM t"),
        "uris is an option of files, which a variable doesn't read"
    );
}

#[test]
fn a_module_has_the_types_of_its_functions_and_constants() {
    use avenger_sql::{
        analysis::{MemberKind, Options},
        analyze_module,
        library::Library,
    };
    use datafusion::arrow::datatypes::DataType;
    let text = "MODULE wrapper;
IMPORT MODULE util;
CREATE PUBLIC FUNCTION four() AS (util.double(2));
CREATE PUBLIC FUNCTION ratio(a INT64, b INT64) RETURNS FLOAT64 AS (a / b);
CREATE PUBLIC AGGREGATE FUNCTION total(x FLOAT64) AS (SUM(x));
CREATE PUBLIC FUNCTION any_sum(x ANY TYPE, y ANY TYPE) AS (x + y);
CREATE PUBLIC TABLE FUNCTION below(n INT64) AS (FROM util.upto(n));
CREATE PRIVATE FUNCTION label(s STRING) AS (CONCAT(s, '!'));
CREATE PUBLIC FUNCTION bad(x INT64) AS (x + nope);
CREATE PUBLIC CONSTANT twenty = util.ten * 2;
CREATE PUBLIC CONSTANT name = 'wrapper';
";
    let analyze = |text: &str, catalog: &MemoryCatalog| {
        let parse = avenger_sql_syntax::parse_module(text);
        assert!(parse.ok(), "{text}: {:?}", parse.diagnostics());
        analyze_module(
            &parse.syntax(),
            catalog,
            &Library::new(),
            &Options::default(),
        )
    };
    let analysis = analyze(text, &catalog());
    let members: Vec<(&str, MemberKind, bool, Option<DataType>)> = (analysis.members.iter())
        .map(|member| {
            (
                member.name.as_str(),
                member.kind,
                member.public,
                member.ty.clone(),
            )
        })
        .collect();
    use MemberKind::{Constant, Function};
    assert_eq!(
        members,
        [
            ("four", Function, true, Some(DataType::Int64)),
            ("ratio", Function, true, Some(DataType::Float64)),
            ("total", Function, true, Some(DataType::Float64)),
            ("any_sum", Function, true, None),
            ("below", Function, true, None),
            ("label", Function, false, Some(DataType::Utf8View)),
            ("twenty", Constant, true, Some(DataType::Int64)),
            ("name", Constant, true, Some(DataType::Utf8View)),
        ]
    );
    // A body with an error has its error at its place in the module's text, and no member.
    let [error] = analysis.diagnostics.as_slice() else {
        panic!("{:?}", analysis.diagnostics);
    };
    assert_eq!(&text[error.range], "nope");

    // The errors of a module that it imports are at the path of the import.
    let text = "MODULE wrapper;\nIMPORT MODULE broken;\nCREATE PUBLIC CONSTANT one = 1;";
    let analysis = analyze(text, &catalog());
    let [error] = analysis.diagnostics.as_slice() else {
        panic!("{:?}", analysis.diagnostics);
    };
    assert_eq!(&text[error.range], "broken");
    assert!(
        error.message.starts_with("In module broken: "),
        "{}",
        error.message
    );

    // A module that imports itself, or a cycle of modules, is an error at the import.
    let catalog = catalog()
        .with_module(&["selfish"], "MODULE selfish;\nIMPORT MODULE selfish;")
        .with_module(&["ping"], "MODULE ping;\nIMPORT MODULE pong;")
        .with_module(&["pong"], "MODULE pong;\nIMPORT MODULE ping;");
    let text = "MODULE selfish;\nIMPORT MODULE selfish;";
    let analysis = analyze(text, &catalog);
    let [error] = analysis.diagnostics.as_slice() else {
        panic!("{:?}", analysis.diagnostics);
    };
    assert_eq!(
        error.message,
        "Module selfish imports itself: selfish imports selfish"
    );
    assert_eq!(&text[error.range], "selfish");
    let analysis = pass::analysis_in(&catalog, "IMPORT MODULE ping; FROM one |> SELECT 1 AS v");
    let messages: Vec<&str> = (analysis.diagnostics.iter())
        .map(|diagnostic| diagnostic.message.as_str())
        .collect();
    assert_eq!(
        messages,
        ["In module ping: In module pong: Module ping imports itself: ping imports pong imports ping"]
    );
}
