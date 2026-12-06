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

/// A module of window functions: a public one, which calls a private one.
const WINDOWS: &str = "MODULE windows;
CREATE PRIVATE FUNCTION running(v INT64) OVER w AS (SUM(v) OVER (w ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW));
CREATE PUBLIC FUNCTION share_so_far(v INT64) OVER w AS (running(v) OVER w / SUM(v) OVER (w ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING));
";

fn catalog() -> MemoryCatalog {
    pass::catalog()
        .with_module(&["util"], UTIL)
        .with_module(&["windows"], WINDOWS)
        .with_module(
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

/// The window function of the proposal's example: each value as a percent of the first value of
/// its series.
const INDEX_TO_FIRST: &str = "CREATE TEMP FUNCTION index_to_first(v FLOAT64) OVER w RETURNS FLOAT64
    AS (100 * v / FIRST_VALUE(v) OVER (w ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING));";

/// The change of each value from the value `periods` rows before, as a fraction.
const PCT_CHANGE: &str =
    "CREATE TEMP FUNCTION pct_change(v FLOAT64, periods INT64 NOT AGGREGATE) OVER w
    AS ((v - LAG(v, periods) OVER w) / LAG(v, periods) OVER w);";

/// A window function's body reads the window of its call by the name of its `OVER`, and gives the
/// rows of the same query written out.
#[tokio::test]
async fn window_functions_read_the_window_of_their_call() {
    let indexed = table(&format!(
        "{INDEX_TO_FIRST}
        FROM sales |> SELECT sp, isl, index_to_first(m) OVER (PARTITION BY sp ORDER BY isl) AS v
        |> ORDER BY sp, isl |> SELECT v"
    ))
    .await;
    let written = table(
        "FROM sales |> SELECT sp, isl, 100 * m / FIRST_VALUE(m) OVER (PARTITION BY sp ORDER BY isl
            ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) AS v
        |> ORDER BY sp, isl |> SELECT v",
    )
    .await;
    assert_eq!(values(&indexed), ["100.0", "200.0", "100.0", "60.0"]);
    assert_eq!(values(&indexed), values(&written));
    // A call names a window of its query, and a NOT AGGREGATE parameter takes a literal or a
    // variable, as the offset of LAG does.
    let literal = table(&format!(
        "{PCT_CHANGE}
        FROM t |> SELECT x, pct_change(x, 1) OVER ordered AS v WINDOW ordered AS (ORDER BY x)
        |> ORDER BY x |> SELECT v"
    ))
    .await;
    assert_eq!(values(&literal), ["", "1.0", "0.5"]);
    let variable = table(&format!(
        "DECLARE k INT64 DEFAULT 2;
        {PCT_CHANGE}
        FROM t |> SELECT x, pct_change(x, k) OVER (ORDER BY x) AS v |> ORDER BY x |> SELECT v"
    ))
    .await;
    assert_eq!(values(&variable), ["", "", "2.0"]);
    // A NOT AGGREGATE parameter is a frame bound, whose argument is an integer literal.
    let moving = table(
        "CREATE TEMP FUNCTION moving_sum(v INT64, n INT64 NOT AGGREGATE) OVER w
            AS (SUM(v) OVER (w ROWS BETWEEN n PRECEDING AND CURRENT ROW));
        FROM t |> SELECT x, moving_sum(x, 1) OVER (ORDER BY x) AS v |> ORDER BY x |> SELECT v",
    )
    .await;
    assert_eq!(values(&moving), ["1", "3", "5"]);
    // A NOT AGGREGATE parameter chooses a branch of the body.
    let chosen = table(
        "CREATE TEMP FUNCTION top_or_other(c STRING, n INT64 NOT AGGREGATE) OVER w
            AS (IF(RANK() OVER w <= n, c, 'Other'));
        FROM sales |> AGGREGATE SUM(m) AS total GROUP BY sp
        |> SELECT top_or_other(sp, 1) OVER (ORDER BY total DESC) AS c |> ORDER BY c",
    )
    .await;
    assert_eq!(values(&chosen), ["B", "Other"]);
    // A module's public window function calls its private one with the same window.
    let shared = table(
        "IMPORT MODULE windows;
        FROM t |> SELECT x, windows.share_so_far(x) OVER (ORDER BY x) AS v |> ORDER BY x |> SELECT v",
    )
    .await;
    assert_eq!(values(&shared), ["0.16666666666666666", "0.5", "1.0"]);
    // An array or a struct literal is one value for the default of LAG.
    let arrays = table(
        "FROM t |> SELECT x, LAG([x], 1, [0]) OVER (ORDER BY x) AS a,
            (LAG(STRUCT(x AS k), 1, STRUCT(0 AS k)) OVER (ORDER BY x)).k AS k
        |> ORDER BY x |> SELECT a",
    )
    .await;
    assert_eq!(values(&arrays), ["[0]", "[1]", "[2]"]);
}

/// The errors of a window function: of its body at its `CREATE`, and of a call at the call.
#[test]
fn window_functions_check_their_bodies_and_their_calls() {
    let create = |body: &str| {
        error(&format!(
            "CREATE TEMP FUNCTION f(v INT64, n INT64 NOT AGGREGATE) OVER w AS ({body})"
        ))
    };
    assert_eq!(
        create("SUM(v) OVER ()"),
        "A window call in the body of a window function reads the window of its call, w"
    );
    assert_eq!(
        create("LAG(v) OVER (w ORDER BY v)"),
        "A window in the body of a window function adds only a frame to w"
    );
    assert_eq!(
        create("v - AVG(v) OVER w"),
        "AVG over the window of a window function's call takes a frame"
    );
    assert_eq!(
        create("LAST_VALUE(v) OVER w"),
        "LAST_VALUE over the window of a window function's call takes a frame"
    );
    assert_eq!(
        create("LAG(v, v) OVER w"),
        "Argument 2 to LAG takes one value for the call: a literal, a variable, a query parameter, or a NOT AGGREGATE parameter of a window function"
    );
    assert_eq!(
        create("SUM(v)"),
        "Aggregate function SUM not allowed in the function's body"
    );
    // The calls.
    let call = |query: &str| {
        error(&format!(
            "{PCT_CHANGE} CREATE TEMP FUNCTION g(v INT64) AS (v + 1); {query}"
        ))
    };
    assert_eq!(
        call("FROM t |> SELECT pct_change(x, 1)"),
        "Window function pct_change takes OVER"
    );
    assert_eq!(
        call("FROM t |> SELECT pct_change(x, 1) OVER (ORDER BY x ROWS BETWEEN 1 PRECEDING AND CURRENT ROW)"),
        "Window function pct_change takes no frame"
    );
    assert_eq!(
        call("FROM t |> SELECT g(x) OVER (ORDER BY x)"),
        "Function g is not a window function, so it takes no OVER"
    );
    assert_eq!(
        call("FROM t |> SELECT pct_change(x, x) OVER (ORDER BY x)"),
        "The argument periods of pct_change is a constant"
    );
    assert_eq!(
        call("FROM t |> SELECT pct_change(x, 1) OVER ()"),
        "In pct_change: Window ORDER BY is required for analytic function LAG"
    );
    assert_eq!(
        call("FROM t |> SELECT pct_change(LAG(x) OVER (ORDER BY x), 1) OVER (ORDER BY x)"),
        "Analytic function LAG not allowed in an aggregate's argument"
    );
    // The window of a mark call that a call without OVER takes in a mark's channel.
    assert_eq!(
        error("CREATE TEMP FUNCTION g(v INT64) OPTIONS (mark_window = 'position') AS (v + 1)"),
        "mark_window is an option of a window function, whose parameters an OVER and the name of its window follow"
    );
    assert_eq!(
        error("CREATE TEMP FUNCTION f(v INT64) OVER w OPTIONS (mark_window = 'rows') AS (v)"),
        "Unknown mark_window 'rows': it is one of panel, position, series"
    );
    assert_eq!(
        error(
            "CREATE TEMP FUNCTION running(v INT64) OVER w OPTIONS (mark_window = 'series')
                AS (SUM(v) OVER (w ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW));
            FROM t |> SELECT running(x)"
        ),
        "Window function running takes OVER"
    );
    // The parameter whose argument titles a call in a mark's channel.
    assert_eq!(
        error("CREATE TEMP FUNCTION g(v INT64) AS (v + 1) OPTIONS (mark_title = 'w')"),
        "mark_title names no parameter of g: w"
    );
    assert_eq!(
        error("CREATE TEMP FUNCTION f(v INT64, n INT64 NOT AGGREGATE) OVER w AS (v) OPTIONS (mark_title = 'n')"),
        "mark_title names n, a NOT AGGREGATE parameter, which takes one value for the call"
    );
    assert_eq!(
        error("CREATE TEMP TABLE FUNCTION t2(n INT64) OPTIONS (mark_title = 'n') AS (FROM t)"),
        "Table function t2 goes in FROM, so mark_title titles none of its calls"
    );
    // A module's private window function is not a function of the module's importer.
    assert_eq!(
        error("IMPORT MODULE windows; FROM t |> SELECT windows.running(x) OVER (ORDER BY x)"),
        "Function not found: windows.running"
    );
    assert_eq!(
        error(
            "DECLARE k INT64 DEFAULT 1;
            CREATE TEMP FUNCTION moving_sum(v INT64, n INT64 NOT AGGREGATE) OVER w
                AS (SUM(v) OVER (w ROWS BETWEEN n PRECEDING AND CURRENT ROW));
            FROM t |> SELECT moving_sum(x, k) OVER (ORDER BY x)"
        ),
        "In moving_sum: avenger-sql takes the bounds of a window frame as integer literals"
    );
    // A window call of the library takes one value for the offset of LAG, as in GoogleSQL, and
    // an array or a struct literal is one value.
    assert_eq!(
        error("FROM t |> SELECT LAG(x, x) OVER (ORDER BY x)"),
        "Argument 2 to LAG takes one value for the call: a literal, a variable, a query parameter, or a NOT AGGREGATE parameter of a window function"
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

/// The modules of the tests of the names that scripts and module bodies read.
const DEEP: &str = "MODULE deep;
CREATE PUBLIC FUNCTION f(x INT64) AS (x + 1);
CREATE PUBLIC CONSTANT dk = 100;
";

const MID: &str = "MODULE mid;
IMPORT MODULE deep;
CREATE PRIVATE FUNCTION priv(x INT64) AS (x * 10);
CREATE PUBLIC FUNCTION pub(x INT64) AS (priv(x) + deep.f(0));
CREATE PRIVATE CONSTANT k = 5;
CREATE PUBLIC CONSTANT pk = 6;
";

/// The catalog of the tests of names: `deep`, `mid`, and the modules `extra` names by their
/// paths.
fn names_catalog(extra: &[(&str, &str)]) -> MemoryCatalog {
    let mut catalog = pass::catalog()
        .with_module(&["deep"], DEEP)
        .with_module(&["mid"], MID);
    for (path, text) in extra {
        let names: Vec<&str> = path.split('.').collect();
        catalog = catalog.with_module(&names, text);
    }
    catalog
}

/// The value of the one row and column of `text`, a script that reads the modules `extra`.
async fn names_value(extra: &[(&str, &str)], text: &str) -> String {
    let catalog = names_catalog(extra);
    let batches = pass::run_in(&pass::session(), &catalog, text)
        .await
        .unwrap_or_else(|errors| panic!("{text}: {errors:?}"));
    let table = datafusion::arrow::util::pretty::pretty_format_batches(&batches)
        .unwrap()
        .to_string();
    let values = values(&table);
    assert_eq!(values.len(), 1, "{text}: {table}");
    values[0].clone()
}

/// The message and the help of the first error of `text`, a script that reads the modules
/// `extra`.
fn names_error(extra: &[(&str, &str)], text: &str) -> (String, Option<String>) {
    let analysis = pass::analysis_in(&names_catalog(extra), text);
    let diagnostic =
        (analysis.diagnostics.first()).unwrap_or_else(|| panic!("{text} has no error"));
    (diagnostic.message.clone(), diagnostic.help.clone())
}

#[test]
fn the_aliases_of_a_scope_are_unique() {
    let (message, help) = names_error(
        &[],
        "IMPORT MODULE mid AS x; IMPORT MODULE deep AS x; FROM UNNEST([1]) AS y |> SELECT x.f(1) AS v",
    );
    assert_eq!(
        message,
        "IMPORT MODULE statements must have unique aliases, but found duplicate alias x"
    );
    assert_eq!(
        help.as_deref(),
        Some("`x` already names the import of the module mid")
    );
    // One module twice under one alias, in a script and in a module.
    let (message, _) = names_error(
        &[],
        "IMPORT MODULE mid; IMPORT MODULE mid; FROM UNNEST([1]) AS y |> SELECT mid.pub(1) AS v",
    );
    assert_eq!(
        message,
        "IMPORT MODULE statements must have unique aliases, but found duplicate alias mid"
    );
    let al3 = "MODULE al3;\nIMPORT MODULE deep AS d;\nIMPORT MODULE mid AS d;\nCREATE PUBLIC FUNCTION g() AS (1);\n";
    let (message, _) = names_error(
        &[("al3", al3)],
        "IMPORT MODULE al3; FROM UNNEST([1]) AS y |> SELECT al3.g() AS v",
    );
    assert_eq!(
        message,
        "In module al3: IMPORT MODULE statements must have unique aliases, but found duplicate alias d"
    );
}

#[tokio::test]
async fn a_module_imported_directly_and_through_another_is_one_module() {
    let value = names_value(
        &[],
        "IMPORT MODULE mid; IMPORT MODULE deep; FROM UNNEST([1]) AS y |> SELECT mid.pub(1) + deep.f(1) AS v",
    )
    .await;
    assert_eq!(value, "13");
}

#[test]
fn the_constants_and_functions_of_a_module_are_unique() {
    let cases = [
        (
            "MODULE m;\nCREATE PUBLIC CONSTANT c = 1;\nCREATE PUBLIC CONSTANT c = 2;\n",
            "m.c",
            "In module m: Constants must have unique names, but found duplicate name c",
        ),
        (
            "MODULE m;\nCREATE PUBLIC CONSTANT c = 1;\nCREATE PUBLIC CONSTANT C = 2;\n",
            "m.c",
            "In module m: Constants must have unique names, but found duplicate name C",
        ),
        (
            "MODULE m;\nIMPORT MODULE deep AS c;\nCREATE PUBLIC CONSTANT c = 1;\n",
            "m.c",
            "In module m: Named constant 'c' conflicts with an imported module with the same alias",
        ),
        (
            "MODULE m;\nCREATE PUBLIC CONSTANT c = 1;\nIMPORT MODULE deep AS c;\n",
            "m.c",
            "In module m: Module name 'c' conflicts with a named constant with the same name",
        ),
        (
            "MODULE m;\nCREATE PUBLIC FUNCTION f() AS (1);\nCREATE PRIVATE FUNCTION f() AS (2);\n",
            "m.f()",
            "In module m: Modules do not support function overloads yet but found multiple CREATE FUNCTION statements for function f",
        ),
        (
            "MODULE m;\nCREATE PUBLIC FUNCTION f() AS (1);\nCREATE PUBLIC FUNCTION F() AS (2);\n",
            "m.f()",
            "In module m: Modules do not support function overloads yet but found multiple CREATE FUNCTION statements for function F",
        ),
    ];
    for (module, read, expected) in cases {
        let script = format!("IMPORT MODULE m; FROM UNNEST([1]) AS y |> SELECT {read} AS v");
        let (message, _) = names_error(&[("m", module)], &script);
        assert_eq!(message, expected, "{module}");
    }
}
