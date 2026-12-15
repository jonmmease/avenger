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
                   IMPORT MODULE avenger.controls.*;\n\
                   FROM one_row |> AGGREGATE slider(&bins, domain => [2, 40]) AS controls";
    let batches = pass::run_in(&pass::session(), &catalog(), control)
        .await
        .unwrap_or_else(|errors| panic!("{control}: {errors:?}"));
    assert_eq!(
        batches.iter().map(|batch| batch.num_rows()).sum::<usize>(),
        1
    );
    // A temporary table of the name takes its place.
    let text =
        table("CREATE TABLE one_row AS (FROM t); FROM one_row |> AGGREGATE COUNT(*) AS n").await;
    assert_eq!(values(&text), ["3"]);
    // A path of two names is no built-in table.
    assert_eq!(
        error("FROM public.one_row"),
        "Table not found: public.one_row"
    );
}

#[tokio::test]
async fn tables_and_views_share_a_namespace() {
    let text = table("CREATE TABLE w (a INT64, b STRING); FROM w |> AGGREGATE COUNT(*) AS n").await;
    assert_eq!(values(&text), ["0"]);
    let text=table("CREATE VIEW w AS (FROM t); CREATE VIEW v AS (FROM w |> SELECT 9 AS y); FROM v |> AGGREGATE SUM(y) AS s").await;
    assert_eq!(values(&text), ["27"]);
    for left in ["TABLE", "VIEW"] {
        for right in ["TABLE", "VIEW"] {
            assert!(error(&format!(
                "CREATE {left} w AS (FROM t); CREATE {right} w AS (FROM t)"
            ))
            .contains("already exists"));
        }
        let replacement = format!("CREATE OR REPLACE {left} w AS (FROM t)");
        if left == "VIEW" {
            assert!(!avenger_sql_syntax::parse(&replacement).ok());
        } else {
            assert!(error(&replacement).contains("OR REPLACE"));
        }
    }
    let text = table("CREATE TABLE w (k INT64) AS (FROM t |> SELECT CAST(x AS FLOAT64) AS f); FROM w |> AGGREGATE SUM(k) AS s").await;
    assert_eq!(values(&text), ["6"]);
    // A temporary table hides a table of the catalog.
    let text =
        table("CREATE TABLE u AS (FROM t |> WHERE x = 1); FROM u |> AGGREGATE COUNT(*) AS n").await;
    assert_eq!(values(&text), ["1"]);
}

#[tokio::test]
async fn temporary_functions_inline_their_bodies() {
    let text = table("CREATE FUNCTION f(x INT64) AS (x + 1); CREATE FUNCTION f2(x INT64) AS (f(x) * 2); FROM t |> SELECT f2(x) AS y |> ORDER BY y").await;
    assert_eq!(values(&text), ["4", "6", "8"]);
    let text = table("CREATE TABLE FUNCTION tf(n INT64) AS (FROM UNNEST(GENERATE_ARRAY(1, n)) AS v); FROM tf(3) |> AGGREGATE SUM(v) AS s").await;
    assert_eq!(values(&text), ["6"]);
    let text = table("CREATE TABLE FUNCTION tf2(src ANY TABLE, k INT64) AS (FROM src |> WHERE x >= k); FROM tf2(TABLE t, 2) |> AGGREGATE COUNT(*) AS n").await;
    assert_eq!(values(&text), ["2"]);
    // A function is visible to the statements after its CREATE.
    assert_eq!(
        error(
            "FROM t |> SELECT f(1); CREATE FUNCTION f(x INT64) AS (x + 1); FROM t |> SELECT f(1)"
        ),
        "Function not found: f"
    );
    // The body of an ANY TYPE parameter is planned at each call, and its errors go to the call.
    assert_eq!(
        error("CREATE FUNCTION g(v ANY TYPE) AS (v + 1); FROM t |> SELECT g(TRUE)"),
        "In g: No matching signature for operator + for argument types: BOOL, INT64"
    );
}

#[test]
fn the_model_keeps_a_body_from_its_create() {
    // The body's forms are those of its `CREATE`, and each call is one form of its own.
    let text = "CREATE FUNCTION f(x INT64) AS (x + 1); FROM t |> SELECT f(x) AS y, f(2) AS z";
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
        error("CREATE FUNCTION double(x INT64) AS (x * 2); FROM t |> SELECT doubel(x)"),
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
const INDEX_TO_FIRST: &str = "CREATE FUNCTION index_to_first(v FLOAT64) OVER w RETURNS FLOAT64
    AS (100 * v / FIRST_VALUE(v) OVER (w ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING));";

/// The change of each value from the value `periods` rows before, as a fraction.
const PCT_CHANGE: &str = "CREATE FUNCTION pct_change(v FLOAT64, periods INT64 NOT AGGREGATE) OVER w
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
        "CREATE FUNCTION moving_sum(v INT64, n INT64 NOT AGGREGATE) OVER w
            AS (SUM(v) OVER (w ROWS BETWEEN n PRECEDING AND CURRENT ROW));
        FROM t |> SELECT x, moving_sum(x, 1) OVER (ORDER BY x) AS v |> ORDER BY x |> SELECT v",
    )
    .await;
    assert_eq!(values(&moving), ["1", "3", "5"]);
    // A NOT AGGREGATE parameter chooses a branch of the body.
    let chosen = table(
        "CREATE FUNCTION top_or_other(c STRING, n INT64 NOT AGGREGATE) OVER w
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
            "CREATE FUNCTION f(v INT64, n INT64 NOT AGGREGATE) OVER w AS ({body})"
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
            "{PCT_CHANGE} CREATE FUNCTION g(v INT64) AS (v + 1); {query}"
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
    // A `NOT AGGREGATE` argument is one value for the call, and a cast of a column is none.
    for argument in ["x", "CAST(x AS INT64)"] {
        assert_eq!(
            call(&format!("FROM t |> SELECT pct_change(x, {argument}) OVER (ORDER BY x)")),
            "The argument periods of pct_change takes one value for the call: a literal, an array of literals, a variable, or a query parameter",
            "{argument}"
        );
    }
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
        error("CREATE FUNCTION g(v INT64) OPTIONS (mark_window = 'position') AS (v + 1)"),
        "mark_window is an option of a window function, whose parameters an OVER and the name of its window follow"
    );
    assert_eq!(
        error("CREATE FUNCTION f(v INT64) OVER w OPTIONS (mark_window = 'rows') AS (v)"),
        "Unknown mark_window 'rows': it is one of panel, position, series"
    );
    assert_eq!(
        error(
            "CREATE FUNCTION running(v INT64) OVER w OPTIONS (mark_window = 'series')
                AS (SUM(v) OVER (w ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW));
            FROM t |> SELECT running(x)"
        ),
        "Window function running takes OVER"
    );
    // Whether the OVER of a call takes an ORDER BY.
    let running = |need: &str, over: &str| {
        error(&format!(
            "CREATE FUNCTION running(v INT64) OVER w
                AS (SUM(v) OVER (w ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW))
                OPTIONS (order_by = '{need}');
            FROM t |> SELECT running(x) OVER ({over})"
        ))
    };
    assert_eq!(
        running("required", "PARTITION BY s"),
        "Window ORDER BY is required for analytic function running"
    );
    assert_eq!(
        running("forbidden", "ORDER BY x"),
        "Window ORDER BY is not allowed for analytic function running"
    );
    assert_eq!(
        error("CREATE FUNCTION g(v INT64) AS (v + 1) OPTIONS (order_by = 'required')"),
        "order_by is an option of a window function, whose parameters an OVER and the name of its window follow"
    );
    assert_eq!(
        error("CREATE FUNCTION f(v INT64) OVER w AS (v) OPTIONS (order_by = 'rows')"),
        "Unknown order_by 'rows': it is one of required, allowed, forbidden"
    );
    assert_eq!(
        error("FROM t |> SELECT stack(x) OVER (PARTITION BY s)"),
        "Window ORDER BY is required for analytic function stack"
    );
    // The parameter whose argument titles a call in a mark's channel.
    assert_eq!(
        error("CREATE FUNCTION g(v INT64) AS (v + 1) OPTIONS (mark_title = 'w')"),
        "mark_title names no parameter of g: w"
    );
    assert_eq!(
        error("CREATE FUNCTION f(v INT64, n INT64 NOT AGGREGATE) OVER w AS (v) OPTIONS (mark_title = 'n')"),
        "mark_title names n, a NOT AGGREGATE parameter, which takes one value for the call"
    );
    assert_eq!(
        error("CREATE TABLE FUNCTION t2(n INT64) OPTIONS (mark_title = 'n') AS (FROM t)"),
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
            CREATE FUNCTION moving_sum(v INT64, n INT64 NOT AGGREGATE) OVER w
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
fn a_module_states_the_path_that_finds_it() {
    let module = |statement: &str| format!("{statement};\nCREATE PUBLIC CONSTANT one = 1;");
    let catalog = pass::catalog()
        .with_module(&["shop", "sales"], &module("MODULE shop.sale"))
        .with_module(&["shop", "orders"], &module("MODULE Shop.`ORDERS`"))
        .with_module(&["wrapper"], "MODULE wrapper;\nIMPORT MODULE shop.sales;");
    let errors = |text: &str| -> Vec<(String, String)> {
        (pass::analysis_in(&catalog, text).diagnostics.iter())
            .map(|error| (text[error.range].to_string(), error.message.clone()))
            .collect()
    };
    // A statement that names another module is an error at the import, which reads nothing of
    // the module.
    assert_eq!(
        errors("IMPORT MODULE shop.sales;\nFROM t |> SELECT sales.one"),
        [
            (
                "shop.sales".to_string(),
                "In module shop.sales: Its MODULE statement names shop.sale".to_string()
            ),
            ("sales".to_string(), "Unrecognized name: sales".to_string()),
        ]
    );
    // The statement names the path without regard to case, as an import does.
    assert!(errors("IMPORT MODULE shop.orders;\nFROM t |> SELECT orders.one").is_empty());
    // A module that imports the module has the error at its import.
    assert_eq!(
        errors("IMPORT MODULE wrapper;\nFROM t"),
        [(
            "wrapper".to_string(),
            "In module wrapper: In module shop.sales: Its MODULE statement names shop.sale"
                .to_string()
        )]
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
            StatementPlan::Clause(_) => "clause",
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

const SCALES: &str = "MODULE lib.scales;
CREATE PUBLIC FUNCTION s(x INT64) AS (x * 3);
";

/// The catalog of the tests of names: `deep`, `mid`, `lib.scales`, and the modules `extra` names
/// by their paths.
fn names_catalog(extra: &[(&str, &str)]) -> MemoryCatalog {
    let mut catalog = pass::catalog()
        .with_module(&["deep"], DEEP)
        .with_module(&["mid"], MID)
        .with_module(&["lib", "scales"], SCALES);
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

/// A case of the names that a script reads: what it tests, its modules beside those of
/// `names_catalog`, its script, and its value or its first error.
type Case = (
    &'static str,
    Modules,
    &'static str,
    Result<&'static str, &'static str>,
);

/// Modules by their paths.
type Modules = &'static [(&'static str, &'static str)];

/// The cases where a body or a script reads an item of another scope, which the scope hides.
const HIDDEN: &[Case] = &[
    (
        "body calls a script function",
        &[
            ("user3", "MODULE user3;\nCREATE PUBLIC FUNCTION u(x INT64) AS (onlyscript(x));\n"),
        ],
        "CREATE FUNCTION onlyscript(x INT64) AS (x * 7); IMPORT MODULE user3; FROM UNNEST([1]) |> SELECT user3.u(1) AS v",
        Err("In module user3: Function not found: onlyscript"),
    ),
    (
        "body calls ABS, script defines abs",
        &[
            ("ab", "MODULE ab;\nCREATE PUBLIC FUNCTION a(x INT64) AS (ABS(x));\n"),
        ],
        "CREATE FUNCTION abs(x INT64) AS (x * 100); IMPORT MODULE ab; FROM UNNEST([1]) |> SELECT ab.a(-2) AS v",
        Ok("2"),
    ),
    (
        "body calls a module that only the script imports, imported first",
        &[
            ("user2", "MODULE user2;\nCREATE PUBLIC FUNCTION u(x INT64) AS (deep.f(x));\n"),
        ],
        "IMPORT MODULE deep; IMPORT MODULE user2; FROM UNNEST([1]) |> SELECT user2.u(1) AS v",
        Err("In module user2: Function not found: deep.f"),
    ),
    (
        "body calls a module that only the script imports, imported after",
        &[
            ("user2", "MODULE user2;\nCREATE PUBLIC FUNCTION u(x INT64) AS (deep.f(x));\n"),
        ],
        "IMPORT MODULE user2; IMPORT MODULE deep; FROM UNNEST([1]) |> SELECT user2.u(1) AS v",
        Err("In module user2: Function not found: deep.f"),
    ),
    (
        "body calls a private function of the module that calls it",
        &[
            ("callee", "MODULE callee;\nCREATE PUBLIC FUNCTION h(x INT64) AS (helper(x));\n"),
            ("caller", "MODULE caller;\nCREATE PRIVATE FUNCTION helper(x INT64) AS (x * 1000);\nIMPORT MODULE callee;\nCREATE PUBLIC FUNCTION g(x INT64) AS (callee.h(x));\n"),
        ],
        "IMPORT MODULE caller; FROM UNNEST([1]) |> SELECT caller.g(2) AS v",
        Err("In module caller: In module callee: Function not found: helper"),
    ),
    (
        "body calls an import's private function",
        &[
            ("top", "MODULE top;\nIMPORT MODULE mid;\nCREATE PUBLIC FUNCTION t(x INT64) AS (mid.priv(x));\n"),
        ],
        "IMPORT MODULE top; FROM UNNEST([1]) |> SELECT top.t(1) AS v",
        Err("In module top: Function not found: mid.priv"),
    ),
    (
        "body reads an import's private constant",
        &[
            ("top", "MODULE top;\nIMPORT MODULE mid;\nCREATE PUBLIC FUNCTION t(x INT64) AS (x + mid.k);\n"),
        ],
        "IMPORT MODULE top; FROM UNNEST([1]) |> SELECT top.t(1) AS v",
        Err("In module top: Unrecognized name: mid"),
    ),
    (
        "body reaches through an import to a function",
        &[
            ("top", "MODULE top;\nIMPORT MODULE mid;\nCREATE PUBLIC FUNCTION t(x INT64) AS (mid.deep.f(x));\n"),
        ],
        "IMPORT MODULE top; FROM UNNEST([1]) |> SELECT top.t(1) AS v",
        Err("In module top: Function not found: mid.deep.f"),
    ),
    (
        "body reaches through an import to a constant",
        &[
            ("top", "MODULE top;\nIMPORT MODULE mid;\nCREATE PUBLIC FUNCTION t(x INT64) AS (x + mid.deep.dk);\n"),
        ],
        "IMPORT MODULE top; FROM UNNEST([1]) |> SELECT top.t(1) AS v",
        Err("In module top: Unrecognized name: mid"),
    ),
    (
        "script reaches through an import to a function",
        &[],
        "IMPORT MODULE mid; FROM UNNEST([1]) |> SELECT mid.deep.f(1) AS v",
        Err("Function not found: mid.deep.f"),
    ),
    (
        "script reaches through an import to a constant",
        &[],
        "IMPORT MODULE mid; FROM UNNEST([1]) |> SELECT mid.deep.dk AS v",
        Err("Unrecognized name: mid"),
    ),
    (
        "body names its own function with its module",
        &[
            ("selfq", "MODULE selfq;\nCREATE PUBLIC FUNCTION a() AS (1);\nCREATE PUBLIC FUNCTION b() AS (selfq.a() + 1);\n"),
        ],
        "IMPORT MODULE selfq; FROM UNNEST([1]) |> SELECT selfq.b() AS v",
        Err("In module selfq: Function not found: selfq.a"),
    ),
    (
        "module function named as a built-in, body calls it qualified",
        &[
            ("qabs", "MODULE qabs;\nCREATE PUBLIC FUNCTION abs(x INT64) AS (x * 100);\nCREATE PUBLIC FUNCTION a(x INT64) AS (qabs.abs(x));\n"),
        ],
        "IMPORT MODULE qabs; FROM UNNEST([1]) |> SELECT qabs.a(-2) AS v",
        Err("In module qabs: Function not found: qabs.abs"),
    ),
    (
        "body names its own constant with its module",
        &[
            ("selfc", "MODULE selfc;\nCREATE PUBLIC CONSTANT c = 2;\nCREATE PUBLIC FUNCTION g() AS (selfc.c);\n"),
        ],
        "IMPORT MODULE selfc; FROM UNNEST([1]) |> SELECT selfc.g() AS v",
        Err("In module selfc: Unrecognized name: selfc"),
    ),
    (
        "table function body reads an import's private table function",
        &[
            ("tm", "MODULE tm;\nCREATE PRIVATE TABLE FUNCTION tp(n INT64) AS (FROM UNNEST([1]) |> SELECT n AS v);\nCREATE PUBLIC TABLE FUNCTION tq(n INT64) AS (FROM UNNEST([1]) |> SELECT n + 1 AS v);\n"),
            ("tt", "MODULE tt;\nIMPORT MODULE tm;\nCREATE PUBLIC TABLE FUNCTION t(n INT64) AS (FROM tm.tp(n) |> SELECT v);\n"),
        ],
        "IMPORT MODULE tt; FROM tt.t(3) |> SELECT v",
        Err("In module tt: Table-valued function not found: tm.tp"),
    ),
    (
        "table function body reaches through an import",
        &[
            ("tm", "MODULE tm;\nCREATE PUBLIC TABLE FUNCTION tq(n INT64) AS (FROM UNNEST([1]) |> SELECT n + 1 AS v);\n"),
            ("tmid", "MODULE tmid;\nIMPORT MODULE tm;\nCREATE PUBLIC FUNCTION x() AS (1);\n"),
            ("tt2", "MODULE tt2;\nIMPORT MODULE tmid;\nCREATE PUBLIC TABLE FUNCTION t(n INT64) AS (FROM tmid.tm.tq(n) |> SELECT v);\n"),
        ],
        "IMPORT MODULE tt2; FROM tt2.t(3) |> SELECT v",
        Err("In module tt2: Table-valued function not found: tmid.tm.tq"),
    ),
    (
        "script reaches through an import to a table function",
        &[
            ("tm", "MODULE tm;\nCREATE PUBLIC TABLE FUNCTION tq(n INT64) AS (FROM UNNEST([1]) |> SELECT n + 1 AS v);\n"),
            ("tmid", "MODULE tmid;\nIMPORT MODULE tm;\nCREATE PUBLIC FUNCTION x() AS (1);\n"),
        ],
        "IMPORT MODULE tmid; FROM tmid.tm.tq(3) |> SELECT v",
        Err("Table-valued function not found: tmid.tm.tq"),
    ),
    (
        "table function body calls a private table function of the module that calls it",
        &[
            ("tcallee", "MODULE tcallee;\nCREATE PUBLIC TABLE FUNCTION h(n INT64) AS (FROM helper(n) |> SELECT v);\n"),
            ("tcaller", "MODULE tcaller;\nCREATE PRIVATE TABLE FUNCTION helper(n INT64) AS (FROM UNNEST([1]) |> SELECT n * 1000 AS v);\nIMPORT MODULE tcallee;\nCREATE PUBLIC TABLE FUNCTION g(n INT64) AS (FROM tcallee.h(n) |> SELECT v);\n"),
        ],
        "IMPORT MODULE tcaller; FROM tcaller.g(2) |> SELECT v",
        Err("In module tcaller: In module tcallee: Table-valued function not found: helper"),
    ),
    (
        "table function body calls a script function",
        &[
            ("ts", "MODULE ts;\nCREATE PUBLIC TABLE FUNCTION t(n INT64) AS (FROM UNNEST([1]) |> SELECT onlyscript(n) AS v);\n"),
        ],
        "CREATE FUNCTION onlyscript(x INT64) AS (x * 7); IMPORT MODULE ts; FROM ts.t(1) |> SELECT v",
        Err("In module ts: Function not found: onlyscript"),
    ),
    (
        "window function body calls an import's private function",
        &[
            ("wm", "MODULE wm;\nIMPORT MODULE mid;\nCREATE PUBLIC FUNCTION w(x INT64) OVER win AS (SUM(mid.priv(x)) OVER (win ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING));\n"),
        ],
        "IMPORT MODULE wm; FROM UNNEST([1, 2]) AS x |> SELECT wm.w(x) OVER () AS v",
        Err("In module wm: Function not found: mid.priv"),
    ),
    (
        "window function body calls a script function",
        &[
            ("wm2", "MODULE wm2;\nCREATE PUBLIC FUNCTION w(x INT64) OVER win AS (SUM(onlyscript(x)) OVER (win ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING));\n"),
        ],
        "CREATE FUNCTION onlyscript(x INT64) AS (x * 7); IMPORT MODULE wm2; FROM UNNEST([1, 2]) AS x |> SELECT wm2.w(x) OVER () AS v",
        Err("In module wm2: Function not found: onlyscript"),
    ),
    (
        "window function body calls a private function of the module that calls it",
        &[
            ("wcallee", "MODULE wcallee;\nCREATE PUBLIC FUNCTION h(x INT64) OVER win AS (SUM(helper(x)) OVER (win ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING));\n"),
            ("wcaller", "MODULE wcaller;\nCREATE PRIVATE FUNCTION helper(x INT64) AS (x * 1000);\nIMPORT MODULE wcallee;\nCREATE PUBLIC FUNCTION g(x INT64) OVER win AS (wcallee.h(x) OVER win);\n"),
        ],
        "IMPORT MODULE wcaller; FROM UNNEST([1, 2]) AS x |> SELECT wcaller.g(x) OVER () AS v",
        Err("In module wcaller: In module wcallee: Function not found: helper"),
    ),
    (
        "aggregate function body calls an import's private function",
        &[
            ("am", "MODULE am;\nIMPORT MODULE mid;\nCREATE PUBLIC AGGREGATE FUNCTION s(x INT64) AS (SUM(mid.priv(x)));\n"),
        ],
        "IMPORT MODULE am; FROM UNNEST([1, 2]) AS x |> AGGREGATE am.s(x) AS v",
        Err("In module am: Function not found: mid.priv"),
    ),
    (
        "aggregate function body calls a script function",
        &[
            ("am2", "MODULE am2;\nCREATE PUBLIC AGGREGATE FUNCTION s(x INT64) AS (SUM(onlyscript(x)));\n"),
        ],
        "CREATE FUNCTION onlyscript(x INT64) AS (x * 7); IMPORT MODULE am2; FROM UNNEST([1, 2]) AS x |> AGGREGATE am2.s(x) AS v",
        Err("In module am2: Function not found: onlyscript"),
    ),
    (
        "aggregate function body reaches through its import",
        &[
            ("am3", "MODULE am3;\nIMPORT MODULE mid;\nCREATE PUBLIC AGGREGATE FUNCTION s(x INT64) AS (SUM(mid.deep.f(x)));\n"),
        ],
        "IMPORT MODULE am3; FROM UNNEST([1, 2]) AS x |> AGGREGATE am3.s(x) AS v",
        Err("In module am3: Function not found: mid.deep.f"),
    ),
];

/// The forms whose results the scope of a body keeps.
const KEPT: &[Case] = &[
    (
        "dotted path, default alias",
        &[],
        "IMPORT MODULE lib.scales; FROM UNNEST([1]) |> SELECT scales.s(1) AS v",
        Ok("3"),
    ),
    (
        "dotted path with an alias",
        &[],
        "IMPORT MODULE lib.scales AS sc; FROM UNNEST([1]) |> SELECT sc.s(1) AS v",
        Ok("3"),
    ),
    (
        "one module under two aliases",
        &[],
        "IMPORT MODULE lib.scales AS a1; IMPORT MODULE lib.scales AS a2; FROM UNNEST([1]) |> SELECT a1.s(1) + a2.s(2) AS v",
        Ok("9"),
    ),
    (
        "names ignore case",
        &[],
        "IMPORT MODULE MID; FROM UNNEST([1]) |> SELECT Mid.PUB(1) AS v",
        Ok("11"),
    ),
    (
        "quoted alias with a dot",
        &[],
        "IMPORT MODULE lib.scales AS `a.b`; FROM UNNEST([1]) |> SELECT `a.b`.s(1) AS v",
        Ok("3"),
    ),
    // Each import has its own key, so the alias `x.y` and the alias `y` of the import `x` reach
    // different modules.
    (
        "quoted alias with a dot beside an alias of an import's import",
        &[
            ("wrap", "MODULE wrap;\nIMPORT MODULE lib.scales AS y;\nCREATE PUBLIC FUNCTION h() AS (y.s(1));\n"),
            ("qa", "MODULE qa;\nIMPORT MODULE deep AS `x.y`;\nIMPORT MODULE wrap AS x;\nCREATE PUBLIC FUNCTION g() AS (`x.y`.f(1) + x.h());\n"),
        ],
        "IMPORT MODULE qa; FROM UNNEST([1]) |> SELECT qa.g() AS v",
        Ok("5"),
    ),
    (
        "range variable named as a module, field named as its constant",
        &[],
        "IMPORT MODULE mid; FROM UNNEST([STRUCT(1 AS pk)]) AS mid |> SELECT mid.pk AS v",
        Ok("1"),
    ),
    (
        "column named as a module alias",
        &[],
        "IMPORT MODULE mid; FROM UNNEST([1]) |> SELECT STRUCT(1 AS pk) AS mid |> SELECT mid.pk AS v",
        Ok("1"),
    ),
    (
        "module function named as a built-in, unqualified call",
        &[
            ("myabs", "MODULE myabs;\nCREATE PUBLIC FUNCTION abs(x INT64) AS (x * 100);\n"),
        ],
        "IMPORT MODULE myabs; FROM UNNEST([1]) |> SELECT abs(-2) AS v",
        Ok("2"),
    ),
    (
        "module function named as a built-in, qualified call",
        &[
            ("myabs", "MODULE myabs;\nCREATE PUBLIC FUNCTION abs(x INT64) AS (x * 100);\n"),
        ],
        "IMPORT MODULE myabs; FROM UNNEST([1]) |> SELECT myabs.abs(-2) AS v",
        Ok("-200"),
    ),
    (
        "script function named as a built-in",
        &[],
        "CREATE FUNCTION abs(x INT64) AS (x * 100); FROM UNNEST([1]) |> SELECT abs(-2) AS v",
        Ok("-200"),
    ),
    (
        "body calls abs, its module defines abs",
        &[
            ("ownabs", "MODULE ownabs;\nCREATE PRIVATE FUNCTION abs(x INT64) AS (x * 100);\nCREATE PUBLIC FUNCTION a(x INT64) AS (abs(x));\n"),
        ],
        "IMPORT MODULE ownabs; FROM UNNEST([1]) |> SELECT ownabs.a(-2) AS v",
        Ok("-200"),
    ),
    (
        "parameter named as its module's constant",
        &[
            ("pc", "MODULE pc;\nCREATE PRIVATE CONSTANT c = 2;\nCREATE PUBLIC FUNCTION g(c INT64) AS (c);\n"),
        ],
        "IMPORT MODULE pc; FROM UNNEST([1]) |> SELECT pc.g(5) AS v",
        Ok("5"),
    ),
    (
        "two imports of one module",
        &[
            ("da", "MODULE da;\nIMPORT MODULE deep;\nCREATE PUBLIC FUNCTION a() AS (deep.f(1));\n"),
            ("db", "MODULE db;\nIMPORT MODULE deep;\nCREATE PUBLIC FUNCTION b() AS (deep.f(2));\n"),
            ("dtop", "MODULE dtop;\nIMPORT MODULE da;\nIMPORT MODULE db;\nCREATE PUBLIC FUNCTION t() AS (da.a() + db.b());\n"),
        ],
        "IMPORT MODULE dtop; FROM UNNEST([1]) |> SELECT dtop.t() AS v",
        Ok("5"),
    ),
    (
        "import alias equal to a function of the module",
        &[
            ("clash", "MODULE clash;\nIMPORT MODULE deep AS f;\nCREATE PUBLIC FUNCTION f() AS (1);\nCREATE PUBLIC FUNCTION g() AS (f() + f.f(1));\n"),
        ],
        "IMPORT MODULE clash; FROM UNNEST([1]) |> SELECT clash.g() AS v",
        Ok("3"),
    ),
    (
        "script imports a module and the module that imports it",
        &[],
        "IMPORT MODULE mid; IMPORT MODULE deep; FROM UNNEST([1]) |> SELECT mid.pub(1) + deep.f(1) AS v",
        Ok("13"),
    ),
    (
        "column named as the module's constant in a table function",
        &[
            ("colc", "MODULE colc;\nCREATE PRIVATE CONSTANT c = 99;\nCREATE PUBLIC TABLE FUNCTION tv() AS (FROM UNNEST([1]) AS c |> SELECT c AS v);\n"),
        ],
        "IMPORT MODULE colc; FROM colc.tv() |> SELECT v",
        Ok("1"),
    ),
    (
        "nested module imports a sibling by its bare name",
        &[
            ("lib.other", "MODULE lib.other;\nIMPORT MODULE scales;\nCREATE PUBLIC FUNCTION o() AS (scales.s(1));\n"),
        ],
        "IMPORT MODULE lib.other; FROM UNNEST([1]) |> SELECT other.o() AS v",
        Err("In module lib.other: Module not found: scales"),
    ),
    (
        "nested module imports a sibling by its full path",
        &[
            ("lib.other", "MODULE lib.other;\nIMPORT MODULE lib.scales;\nCREATE PUBLIC FUNCTION o() AS (scales.s(1));\n"),
        ],
        "IMPORT MODULE lib.other; FROM UNNEST([1]) |> SELECT other.o() AS v",
        Ok("3"),
    ),
    (
        "module function named as its module alias",
        &[
            ("same", "MODULE same;\nCREATE PUBLIC FUNCTION same() AS (5);\n"),
        ],
        "IMPORT MODULE same; FROM UNNEST([1]) |> SELECT same.same() AS v",
        Ok("5"),
    ),
    (
        "alias shadows a built-in function name",
        &[],
        "IMPORT MODULE deep AS abs; FROM UNNEST([1]) |> SELECT abs(-2) + abs.f(1) AS v",
        Ok("4"),
    ),
    (
        "function and constant of one name",
        &[
            ("fc", "MODULE fc;\nCREATE PUBLIC CONSTANT f = 1;\nCREATE PUBLIC FUNCTION f() AS (2);\n"),
        ],
        "IMPORT MODULE fc; FROM UNNEST([1]) |> SELECT fc.f + fc.f() AS v",
        Ok("3"),
    ),
    (
        "full path after an alias",
        &[],
        "IMPORT MODULE lib.scales AS sc; FROM UNNEST([1]) |> SELECT lib.scales.s(1) AS v",
        Err("Function not found: lib.scales.s"),
    ),
    (
        "full path without an alias",
        &[],
        "IMPORT MODULE lib.scales; FROM UNNEST([1]) |> SELECT lib.scales.s(1) AS v",
        Err("Function not found: lib.scales.s"),
    ),
    (
        "script calls a private function",
        &[],
        "IMPORT MODULE mid; FROM UNNEST([1]) |> SELECT mid.priv(1) AS v",
        Err("Function not found: mid.priv"),
    ),
    (
        "script reads a private constant",
        &[],
        "IMPORT MODULE mid; FROM UNNEST([1]) |> SELECT mid.k AS v",
        Err("Unrecognized name: mid"),
    ),
    (
        "script calls a private table function",
        &[
            ("tvf2", "MODULE tvf2;\nCREATE PRIVATE TABLE FUNCTION tv(n INT64) AS (FROM UNNEST([1]) |> SELECT n AS v);\n"),
        ],
        "IMPORT MODULE tvf2; FROM tvf2.tv(3) |> SELECT v",
        Err("Table-valued function not found: tvf2.tv"),
    ),
    (
        "body calls an import by its path, not its alias",
        &[
            ("al2", "MODULE al2;\nIMPORT MODULE deep AS d;\nCREATE PUBLIC FUNCTION g() AS (deep.f(1));\n"),
        ],
        "IMPORT MODULE al2; FROM UNNEST([1]) |> SELECT al2.g() AS v",
        Err("In module al2: Function not found: deep.f"),
    ),
    (
        "body reads a script variable",
        &[
            ("var1", "MODULE var1;\nCREATE PUBLIC FUNCTION g() AS (sv);\n"),
        ],
        "DECLARE sv INT64 DEFAULT 4; IMPORT MODULE var1; FROM UNNEST([1]) |> SELECT var1.g() AS v",
        Err("In module var1: Unrecognized name: sv"),
    ),
    (
        "body reads a script table",
        &[
            ("tab1", "MODULE tab1;\nCREATE PUBLIC FUNCTION g() AS ((FROM st |> AGGREGATE COUNT(*) AS c));\n"),
        ],
        "CREATE TABLE st AS (FROM UNNEST([1]) AS a |> SELECT a); IMPORT MODULE tab1; FROM UNNEST([1]) |> SELECT tab1.g() AS v",
        Err("In module tab1: Table not found: st"),
    ),
    (
        "script function calls a module's private function",
        &[],
        "IMPORT MODULE mid; CREATE FUNCTION t(x INT64) AS (mid.priv(x)); FROM UNNEST([1]) |> SELECT t(1) AS v",
        Err("Function not found: mid.priv"),
    ),
    (
        "body reads a column of the calling query",
        &[
            ("col1", "MODULE col1;\nCREATE PUBLIC FUNCTION g() AS (x);\n"),
        ],
        "IMPORT MODULE col1; FROM UNNEST([3]) AS x |> SELECT col1.g() AS v",
        Err("In module col1: Unrecognized name: x"),
    ),
];

async fn check_cases(cases: &[Case]) {
    for (name, modules, script, expected) in cases {
        match expected {
            Ok(value) => assert_eq!(names_value(modules, script).await, *value, "{name}"),
            Err(message) => assert_eq!(names_error(modules, script).0, *message, "{name}"),
        }
    }
}

#[tokio::test]
async fn a_body_reads_its_own_scope_and_the_public_items_of_its_direct_imports() {
    check_cases(HIDDEN).await;
}

#[tokio::test]
async fn the_scope_of_a_body_keeps_the_forms_of_imports() {
    check_cases(KEPT).await;
}

#[test]
fn a_hidden_name_has_a_help_of_why() {
    const TOP: &str =
        "MODULE top;\nIMPORT MODULE mid;\nCREATE PUBLIC FUNCTION t(x INT64) AS (mid.priv(x));\n";
    const REACH: &str = "MODULE reach;\nIMPORT MODULE mid;\nCREATE PUBLIC FUNCTION t(x INT64) AS (mid.deep.f(x));\n";
    const SELFQ: &str = "MODULE selfq;\nCREATE PUBLIC FUNCTION a() AS (1);\nCREATE PUBLIC FUNCTION b() AS (selfq.a());\n";
    const USER3: &str = "MODULE user3;\nCREATE PUBLIC FUNCTION u(x INT64) AS (onlyscript(x));\n";
    let cases: [(Modules, &str, &str); 5] = [
        (&[("top", TOP)], "IMPORT MODULE top; FROM UNNEST([1]) |> SELECT top.t(1) AS v", "`priv` is private to the module `mid`"),
        (&[("reach", REACH)], "IMPORT MODULE reach; FROM UNNEST([1]) |> SELECT reach.t(1) AS v", "the imports of `mid` are its own: import `deep` to call `deep.f`"),
        (&[], "IMPORT MODULE mid; FROM UNNEST([1]) |> SELECT mid.deep.dk AS v", "the imports of `mid` are its own: import `deep` to read `deep.dk`"),
        (&[("selfq", SELFQ)], "IMPORT MODULE selfq; FROM UNNEST([1]) |> SELECT selfq.b() AS v", "a module's function calls its module's functions by their names alone, as `a`"),
        (&[("user3", USER3)], "CREATE FUNCTION onlyscript(x INT64) AS (x * 7); IMPORT MODULE user3; FROM UNNEST([1]) |> SELECT user3.u(1) AS v", "a module's function reads only its module, the public items of its imports, and the library"),
    ];
    for (modules, script, help) in cases {
        assert_eq!(
            names_error(modules, script).1.as_deref(),
            Some(help),
            "{script}"
        );
    }
}

/// The cases where a body reads an item that its module defines later, or that reads it back.
const ORDER_FREE: &[Case] = &[
    (
        "body calls a function defined after it",
        &[
            ("fwd", "MODULE fwd;\nCREATE PUBLIC FUNCTION b() AS (a() + 1);\nCREATE PUBLIC FUNCTION a() AS (1);\n"),
        ],
        "IMPORT MODULE fwd; FROM UNNEST([1]) |> SELECT fwd.b() AS v",
        Ok("2"),
    ),
    (
        "body reads a constant defined after it",
        &[
            ("consf", "MODULE consf;\nCREATE PUBLIC FUNCTION g(x INT64) AS (x + c);\nCREATE PRIVATE CONSTANT c = 2;\n"),
        ],
        "IMPORT MODULE consf; FROM UNNEST([1]) |> SELECT consf.g(1) AS v",
        Ok("3"),
    ),
    (
        "constant reads a later constant",
        &[
            ("ccf", "MODULE ccf;\nCREATE PUBLIC CONSTANT b = a + 1;\nCREATE PRIVATE CONSTANT a = 2;\n"),
        ],
        "IMPORT MODULE ccf; FROM UNNEST([1]) |> SELECT ccf.b AS v",
        Ok("3"),
    ),
    (
        "body calls a module that its module imports later",
        &[
            ("late", "MODULE late;\nCREATE PUBLIC FUNCTION g() AS (deep.f(1));\nIMPORT MODULE deep;\n"),
        ],
        "IMPORT MODULE late; FROM UNNEST([1]) |> SELECT late.g() AS v",
        Ok("2"),
    ),
    (
        "body calls a built-in name that a later function of its module defines",
        &[
            ("lateabs", "MODULE lateabs;\nCREATE PUBLIC FUNCTION g(x INT64) AS (ABS(x));\nCREATE PRIVATE FUNCTION abs(x INT64) AS (x * 100);\n"),
        ],
        "IMPORT MODULE lateabs; FROM UNNEST([1]) |> SELECT lateabs.g(-2) AS v",
        Ok("-200"),
    ),
    (
        "later constant reads a constant named as the caller's parameter",
        &[
            ("cp", "MODULE cp;\nCREATE PUBLIC FUNCTION g(a INT64) AS (a + b);\nCREATE PRIVATE CONSTANT b = a + 1;\nCREATE PRIVATE CONSTANT a = 100;\n"),
        ],
        "IMPORT MODULE cp; FROM UNNEST([1]) |> SELECT cp.g(1) AS v",
        Ok("102"),
    ),
    ("table function calls a later table function", &[("tfwd", "MODULE tfwd;\nCREATE PUBLIC TABLE FUNCTION t(n INT64) AS (FROM u(n) |> SELECT v + 1 AS v);\nCREATE PRIVATE TABLE FUNCTION u(n INT64) AS (FROM UNNEST([1]) |> SELECT n AS v);\n")], "IMPORT MODULE tfwd; FROM tfwd.t(3) |> SELECT v", Ok("4")),
    (
        "recursion in a module",
        &[
            ("rec", "MODULE rec;\nCREATE PUBLIC FUNCTION a(x INT64) AS (IF(x <= 0, 0, a(x - 1)));\n"),
        ],
        "IMPORT MODULE rec; FROM UNNEST([1]) |> SELECT rec.a(2) AS v",
        Err("In module rec: The function rec.a is recursive"),
    ),
    (
        "mutual recursion through two functions of a module",
        &[
            ("mut", "MODULE mut;\nCREATE PUBLIC FUNCTION a(x INT64) AS (IF(x <= 0, 0, b(x - 1)));\nCREATE PRIVATE FUNCTION b(x INT64) AS (a(x));\n"),
        ],
        "IMPORT MODULE mut; FROM UNNEST([1]) |> SELECT mut.a(2) AS v",
        Err("In module mut: Recursive dependencies detected when resolving function mut.a, which include objects (mut.a, mut.b, mut.a)"),
    ),
    (
        "constants that read each other",
        &[
            ("ccyc", "MODULE ccyc;\nCREATE PUBLIC CONSTANT a = b + 1;\nCREATE PRIVATE CONSTANT b = a + 1;\n"),
        ],
        "IMPORT MODULE ccyc; FROM UNNEST([1]) |> SELECT ccyc.a AS v",
        Err("In module ccyc: Recursive dependencies detected when resolving constant ccyc.a, which include objects (ccyc.a, ccyc.b, ccyc.a)"),
    ),
    (
        "function and constant in a cycle",
        &[
            ("fcyc", "MODULE fcyc;\nCREATE PUBLIC CONSTANT a = f();\nCREATE PRIVATE FUNCTION f() AS (a + 1);\n"),
        ],
        "IMPORT MODULE fcyc; FROM UNNEST([1]) |> SELECT fcyc.a AS v",
        Err("In module fcyc: Recursive dependencies detected when resolving constant fcyc.a, which include objects (fcyc.a, fcyc.f, fcyc.a)"),
    ),
    (
        "earlier function calls a later function with an error",
        &[
            ("lb", "MODULE lb;\nCREATE PUBLIC FUNCTION g() AS (bad() + 1);\nCREATE PRIVATE FUNCTION bad() AS (nosuchfn());\n"),
        ],
        "IMPORT MODULE lb; FROM UNNEST([1]) |> SELECT lb.g() AS v",
        Err("In module lb: Function not found: nosuchfn"),
    ),
    ("constant and function of any type in a cycle", &[("tcyc", "MODULE tcyc;\nCREATE PUBLIC CONSTANT a = f(1);\nCREATE PRIVATE FUNCTION f(x ANY TYPE) AS (x + a);\n")], "IMPORT MODULE tcyc; FROM UNNEST([1]) |> SELECT tcyc.a AS v", Err("In module tcyc: In f: Recursive dependencies detected when resolving constant tcyc.a, which include objects (tcyc.a, tcyc.f, tcyc.a)")),
    ("function of any type calls itself", &[("trec", "MODULE trec;\nCREATE PUBLIC FUNCTION a(x ANY TYPE) AS (IF(x <= 0, 0, a(x - 1)));\n")], "IMPORT MODULE trec; FROM UNNEST([1]) |> SELECT trec.a(2) AS v", Err("In a: The function trec.a is recursive")),
];

#[tokio::test]
async fn a_module_reads_its_items_in_any_order() {
    check_cases(ORDER_FREE).await;
}

#[test]
fn an_invalid_item_has_one_error() {
    for (name, modules, script, expected) in ORDER_FREE {
        if expected.is_ok() {
            continue;
        }
        let analysis = pass::analysis_in(&names_catalog(modules), script);
        let messages: Vec<&str> = (analysis.diagnostics.iter())
            .map(|diagnostic| diagnostic.message.as_str())
            .collect();
        assert_eq!(messages.len(), 1, "{name}: {messages:?}");
    }
}

#[test]
fn a_module_has_the_types_of_functions_that_call_later_items() {
    use avenger_sql::{
        analysis::{MemberKind, Options},
        analyze_module,
        library::Library,
    };
    use datafusion::arrow::datatypes::DataType;
    let text = "MODULE fwd;
CREATE PUBLIC FUNCTION b() AS (a() + c);
CREATE PUBLIC FUNCTION a() AS (1.5);
CREATE PRIVATE CONSTANT c = d + 1;
CREATE PRIVATE CONSTANT d = 2;
";
    let parse = avenger_sql_syntax::parse_module(text);
    let analysis = analyze_module(
        &parse.syntax(),
        &catalog(),
        &Library::new(),
        &Options::default(),
    );
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let members: Vec<(&str, MemberKind, Option<DataType>)> = (analysis.members.iter())
        .map(|member| (member.name.as_str(), member.kind, member.ty.clone()))
        .collect();
    use MemberKind::{Constant, Function};
    assert_eq!(
        members,
        [
            ("b", Function, Some(DataType::Float64)),
            ("a", Function, Some(DataType::Float64)),
            ("c", Constant, Some(DataType::Int64)),
            ("d", Constant, Some(DataType::Int64)),
        ]
    );
}

/// The analysis of the module `text`.
fn module_analysis(text: &str) -> avenger_sql::analysis::ModuleAnalysis {
    use avenger_sql::{analysis::Options, analyze_module, library::Library};
    let parse = avenger_sql_syntax::parse_module(text);
    analyze_module(
        &parse.syntax(),
        &catalog(),
        &Library::new(),
        &Options::default(),
    )
}

#[test]
fn an_item_that_a_call_reads_first_has_its_errors_and_names_at_its_text() {
    // `t` plans its body at its call in `top`, where it reads `g` first.
    let text = "MODULE p;
CREATE PUBLIC FUNCTION top() AS (t(1));
CREATE PRIVATE FUNCTION t(x ANY TYPE) AS (x + g());
CREATE PRIVATE FUNCTION g() AS (nope);
";
    let analysis = module_analysis(text);
    let [error] = analysis.diagnostics.as_slice() else {
        panic!("{:?}", analysis.diagnostics);
    };
    assert_eq!(error.message, "Unrecognized name: nope");
    assert_eq!(&text[error.range], "nope");
    let text = text.replace("(nope)", "(abs(-2))");
    let analysis = module_analysis(&text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let abs = (text.find("abs").unwrap() as u32).into();
    assert!(
        (analysis.model.names.iter()).any(|name| name.range.start() == abs),
        "the model keeps the names of the body of g"
    );
}

#[tokio::test]
async fn a_module_takes_allowed_references_builtin_only() {
    const BUILTIN: &str = "MODULE gl5;\nCREATE PUBLIC FUNCTION a(x INT64) OPTIONS (allowed_references = 'builtin') AS (ABS(x));\n";
    let script = "IMPORT MODULE gl5; FROM UNNEST([1]) |> SELECT gl5.a(-2) AS v";
    assert_eq!(
        names_value(&[("gl5", BUILTIN)], script).await,
        "2",
        "allowed_references builtin, written"
    );
    const MODULE: &str = "MODULE gl6 OPTIONS (allowed_references = 'BUILTIN');\nCREATE PUBLIC FUNCTION a() AS (1);\n";
    let script = "IMPORT MODULE gl6; FROM UNNEST([1]) |> SELECT gl6.a() AS v";
    assert_eq!(names_value(&[("gl6", MODULE)], script).await, "1");
    let rejected = "avenger-sql doesn't support BigQuery's option allowed_references: a module's function reads only its module, the public items of its imports, and the library";
    let global = [
        "MODULE gl1;\nCREATE PUBLIC FUNCTION u(x INT64) OPTIONS (allowed_references = 'global') AS (x);\n",
        "MODULE gl1 OPTIONS (allowed_references = 'global');\nCREATE PUBLIC FUNCTION u(x INT64) AS (x);\n",
    ];
    for module in global {
        let script = "IMPORT MODULE gl1; FROM UNNEST([1]) |> SELECT gl1.u(1) AS v";
        assert_eq!(
            names_error(&[("gl1", module)], script).0,
            format!("In module gl1: {rejected}"),
            "{module}"
        );
    }
    // A table's options have no such option.
    let (message, _) = names_error(
        &[],
        "CREATE EXTERNAL TABLE t OPTIONS (format = 'CSV', uris = ['t.csv'], allowed_references = 'builtin'); FROM t |> SELECT 1 AS a",
    );
    assert!(
        message.starts_with("Unknown option allowed_references"),
        "{message}"
    );
}

/// The functions of the tests of the values of parameters.
const VALUED: &str = "
CREATE FUNCTION shift(x INT64, step STRING DEFAULT 'none' OPTIONS (values = ['none', 'up'], description = 'How x moves')) AS (IF(step = 'up', x + 1, x));
CREATE FUNCTION lagged(v INT64, k INT64 NOT AGGREGATE OPTIONS (values = [1, 2])) OVER w AS (LAG(v, k) OVER w);
CREATE TABLE FUNCTION upto(n INT64 OPTIONS (values = [1, 2])) AS (FROM UNNEST([1, 2, 3]) AS x |> WHERE x <= n);
CREATE AGGREGATE FUNCTION scaled(x INT64 OPTIONS (values = [1, 2]), scale INT64 NOT AGGREGATE OPTIONS (values = [1, 10])) AS (SUM(x) * scale);
";

#[test]
fn the_options_of_a_parameter_are_checked_at_its_create() {
    let cases = [
        (
            "CREATE FUNCTION f(x ANY TYPE OPTIONS (values = [1])) AS (x)",
            "Option values belongs to a parameter of a type, not of ANY TYPE",
        ),
        (
            "CREATE FUNCTION f(x STRING OPTIONS (values = [])) AS (x)",
            "Option values takes one value or more",
        ),
        (
            "CREATE FUNCTION f(x STRING OPTIONS (values = ['a', NULL])) AS (x)",
            "The option values takes no NULL",
        ),
        (
            "CREATE FUNCTION f(x STRING OPTIONS (values = ['a', 'b', 'a'])) AS (x)",
            "The option values takes 'a' twice",
        ),
        (
            "CREATE FUNCTION f(x STRING OPTIONS (values = ['a', 1])) AS (x)",
            "A value of the option values is of type INT64, not STRING",
        ),
        (
            "CREATE FUNCTION f(x STRING OPTIONS (values = [UPPER('a')])) AS (x)",
            "A value of the option values is a literal",
        ),
        (
            "CREATE FUNCTION f(x STRING OPTIONS (values = 'a')) AS (x)",
            "Option values takes ARRAY of the parameter's type; found STRING",
        ),
        (
            "CREATE FUNCTION f(x STRING DEFAULT 'c' OPTIONS (values = ['a', 'b'])) AS (x)",
            "`x` takes one of 'a', 'b'",
        ),
        (
            "CREATE FUNCTION f(x STRING OPTIONS (colour = 'red')) AS (x)",
            "Unknown option colour",
        ),
        (
            "CREATE FUNCTION f(x STRING OPTIONS (examples = [('1', '1')])) AS (x)",
            "examples is an option of a function, which goes in the OPTIONS (...) of its CREATE FUNCTION",
        ),
        (
            "CREATE FUNCTION f(x STRING) OPTIONS (values = ['a']) AS (x)",
            "values is an option of a parameter, which goes in the OPTIONS (...) after the parameter's type",
        ),
        (
            "CREATE FUNCTION f(x STRING) OPTIONS (examples = ['f(1)']) AS (x)",
            "Option examples takes a literal of ARRAY<STRUCT<STRING, STRING>>",
        ),
    ];
    for (text, message) in cases {
        assert!(error(text).starts_with(message), "{text}: {}", error(text));
    }
    // A function's examples are pairs of strings, as tuples or structs.
    let text = "CREATE FUNCTION twice(x INT64) OPTIONS (examples = [('twice(2)', '4'), STRUCT('twice(3)' AS query, '6' AS result)]) AS (x * 2); FROM one_row |> SELECT twice(1) AS y";
    assert!(pass::analysis_in(&catalog(), text).diagnostics.is_empty());
}

#[tokio::test]
async fn an_argument_outside_its_parameters_values_is_an_error() {
    // A literal is an error of the call, which compares strings with their case.
    for call in ["shift(1, 'down')", "shift(1, 'UP')", "shift(1, NULL)"] {
        assert_eq!(
            error(&format!("{VALUED} FROM one_row |> SELECT {call} AS y")),
            "`step` takes one of 'none', 'up'",
            "{call}"
        );
    }
    assert_eq!(
        error(&format!("{VALUED} FROM upto(3)")),
        "`n` takes one of 1, 2"
    );
    // The values and the default of the parameters give rows.
    let text = format!("{VALUED} FROM UNNEST([1, 2]) AS x |> SELECT shift(x) AS a, shift(x, 'up') AS b, lagged(x, 1) OVER (ORDER BY x) AS c");
    assert_eq!(
        table(&text).await,
        "+---+---+---+\n| a | b | c |\n+---+---+---+\n| 1 | 2 |   |\n| 2 | 3 | 1 |\n+---+---+---+"
    );
    assert_eq!(
        values(&table(&format!("{VALUED} FROM upto(2)")).await),
        ["1", "2"]
    );
    let text = format!("{VALUED} FROM UNNEST([1, 2]) AS x |> AGGREGATE scaled(x, 10) AS t");
    assert_eq!(values(&table(&text).await), ["30"]);
    assert_eq!(
        error(&format!(
            "{VALUED} FROM UNNEST([1, 2]) AS x |> AGGREGATE scaled(x, 3) AS t"
        )),
        "`scale` takes one of 1, 10"
    );
    // Any other argument fails the query when it runs: a column, a NULL of a column, and a
    // variable of a one-value parameter, of a window function or of a table function, whose rows
    // are none.
    let failing = [
        (
            "FROM UNNEST(['up', 'down']) AS d |> SELECT shift(1, d) AS y",
            "`step` takes one of 'none', 'up'",
        ),
        (
            "FROM UNNEST(['up', NULL]) AS d |> SELECT shift(1, d) AS y",
            "`step` takes one of 'none', 'up'",
        ),
        (
            "FROM UNNEST([1, 2]) AS x |> SELECT lagged(x, k) OVER (ORDER BY x) AS y",
            "`k` takes one of 1, 2",
        ),
        ("FROM upto(k)", "`n` takes one of 1, 2"),
        ("FROM upto(k) |> WHERE x > 5", "`n` takes one of 1, 2"),
        // The value of each row of an aggregate's argument, and a variable of its one value.
        (
            "FROM UNNEST([1, 3]) AS x |> AGGREGATE scaled(x, 1) AS t",
            "`x` takes one of 1, 2",
        ),
        (
            "FROM UNNEST([1, 2]) AS x |> AGGREGATE scaled(x, k) AS t",
            "`scale` takes one of 1, 10",
        ),
    ];
    for (query, message) in failing {
        let text = format!("DECLARE k INT64 DEFAULT 3; {VALUED} {query}");
        let errors = pass::run_in(&pass::session(), &catalog(), &text)
            .await
            .expect_err(query);
        assert!(
            errors.iter().any(|error| error.contains(message)),
            "{query}: {errors:?}"
        );
    }
    // A variable inside the values gives rows.
    let text = format!("DECLARE k INT64 DEFAULT 2; {VALUED} FROM UNNEST([1, 2, 3]) AS x |> SELECT lagged(x, k) OVER (ORDER BY x) AS y");
    assert_eq!(values(&table(&text).await), ["", "", "1"]);
    let text = format!("DECLARE k INT64 DEFAULT 1; {VALUED} FROM upto(k)");
    assert_eq!(values(&table(&text).await), ["1"]);
    let text = format!(
        "DECLARE k INT64 DEFAULT 10; {VALUED} FROM UNNEST([1, 2, 2]) AS x |> AGGREGATE scaled(x, k) AS t GROUP BY x |> ORDER BY t"
    );
    assert_eq!(values(&table(&text).await), ["1 | 10", "2 | 40"]);
}

/// A module of a function and a constant whose names `deep` has too.
const OTHER: &str = "MODULE other;
CREATE PUBLIC FUNCTION f(x INT64) AS (x * 7);
CREATE PUBLIC FUNCTION g(x INT64) AS (x * 8);
";

/// A module that gives its importers the items of `deep`, and one item of it under another name.
const RE: &str = "MODULE re;
IMPORT PUBLIC MODULE deep.*;
IMPORT PUBLIC MODULE other.g AS times8;
";

/// The cases of the imports of one item and of all of a module's items, which bind bare names,
/// and of public imports, which give a module's importers what they bind.
const BY_NAME: &[Case] = &[
    (
        "an import of one function binds its name",
        &[],
        "IMPORT MODULE deep.f; FROM UNNEST([1]) |> SELECT f(1) AS v",
        Ok("2"),
    ),
    (
        "an import of one function binds its alias",
        &[],
        "IMPORT MODULE deep.f AS inc; FROM UNNEST([1]) |> SELECT inc(1) AS v",
        Ok("2"),
    ),
    (
        "an import of one constant binds its name",
        &[],
        "IMPORT MODULE deep.dk; FROM UNNEST([1]) |> SELECT dk AS v",
        Ok("100"),
    ),
    (
        "an import of all items binds each public name",
        &[],
        "IMPORT MODULE deep.*; FROM UNNEST([1]) |> SELECT f(dk) AS v",
        Ok("101"),
    ),
    (
        "an import of all items binds no private name",
        &[],
        "IMPORT MODULE mid.*; FROM UNNEST([1]) |> SELECT priv(1) AS v",
        Err("Function not found: priv. Did you mean prev?"),
    ),
    (
        "an import of all items reads one module, not the modules under its path",
        &[],
        "IMPORT MODULE lib.*; FROM UNNEST([1]) |> SELECT s(1) AS v",
        Err("Module not found: lib"),
    ),
    (
        "a script's own function hides a name of an import of all items",
        &[],
        "IMPORT MODULE deep.*; CREATE FUNCTION f(x INT64) AS (x * 100); FROM UNNEST([1]) |> SELECT f(1) AS v",
        Ok("100"),
    ),
    (
        "an import of one item hides a name of an import of all items",
        &[("other", OTHER)],
        "IMPORT MODULE deep.*; IMPORT MODULE other.f; FROM UNNEST([1]) |> SELECT f(1) AS v",
        Ok("7"),
    ),
    (
        "a name of an import of all items hides a function of the library",
        &[("absm", "MODULE absm;\nCREATE PUBLIC FUNCTION abs(x INT64) AS (x + 1000);\n")],
        "IMPORT MODULE absm.*; FROM UNNEST([1]) |> SELECT abs(1) AS v",
        Ok("1001"),
    ),
    (
        "a range variable hides a constant of an import of all items",
        &[],
        "IMPORT MODULE deep.*; FROM UNNEST([7]) AS dk |> SELECT dk AS v",
        Ok("7"),
    ),
    (
        "a name that two imports of all items bind and that the script doesn't read",
        &[("other", OTHER)],
        "IMPORT MODULE deep.*; IMPORT MODULE other.*; FROM UNNEST([1]) |> SELECT g(dk) AS v",
        Ok("800"),
    ),
    (
        "a name that two imports of all items bind is ambiguous where it is read",
        &[("other", OTHER)],
        "IMPORT MODULE deep.*; IMPORT MODULE other.*; FROM UNNEST([1]) |> SELECT f(1) AS v",
        Err("Function name f is ambiguous: the imports of all of the items of `deep` and `other` bind it"),
    ),
    (
        "one item through two imports of all items is not ambiguous",
        &[("other", OTHER), ("re", RE)],
        "IMPORT MODULE deep.*; IMPORT MODULE re.*; FROM UNNEST([1]) |> SELECT f(1) AS v",
        Ok("2"),
    ),
    (
        "a module's body reads the names of its imports of all items",
        &[("user", "MODULE user;\nIMPORT MODULE deep.*;\nCREATE PUBLIC FUNCTION u() AS (f(dk));\n")],
        "IMPORT MODULE user; FROM UNNEST([1]) |> SELECT user.u() AS v",
        Ok("101"),
    ),
    (
        "a public import of all items gives a module's importers its names",
        &[("other", OTHER), ("re", RE)],
        "IMPORT MODULE re; FROM UNNEST([1]) |> SELECT re.f(re.dk) AS v",
        Ok("101"),
    ),
    (
        "a public import of one item gives a module's importers its name",
        &[("other", OTHER), ("re", RE)],
        "IMPORT MODULE re; FROM UNNEST([1]) |> SELECT re.times8(1) AS v",
        Ok("8"),
    ),
    (
        "a further import of all items reads the names of a module's public imports",
        &[("other", OTHER), ("re", RE)],
        "IMPORT MODULE re.*; FROM UNNEST([1]) |> SELECT f(1) + times8(1) AS v",
        Ok("10"),
    ),
    (
        "an import of one item reads a name of a module's public import",
        &[("other", OTHER), ("re", RE)],
        "IMPORT MODULE re.times8; FROM UNNEST([1]) |> SELECT times8(2) AS v",
        Ok("16"),
    ),
    (
        "an import that is not public gives a module's importers nothing",
        &[("user", "MODULE user;\nIMPORT MODULE deep.*;\nCREATE PUBLIC FUNCTION u() AS (1);\n")],
        "IMPORT MODULE user; FROM UNNEST([1]) |> SELECT user.f(1) AS v",
        Err("Function not found: user.f. Did you mean user.u?"),
    ),
    (
        "a module that gives the items of the modules under its path",
        &[
            ("charts", "MODULE charts;\nIMPORT PUBLIC MODULE charts.scales.*;\n"),
            ("charts.scales", "MODULE charts.scales;\nIMPORT MODULE charts.units;\nCREATE PUBLIC FUNCTION s(x INT64) AS (units.u(x) * 3);\n"),
            ("charts.units", "MODULE charts.units;\nCREATE PUBLIC FUNCTION u(x INT64) AS (x + 1);\n"),
        ],
        "IMPORT MODULE charts.*; IMPORT MODULE charts.scales; FROM UNNEST([1]) |> SELECT s(1) + scales.s(0) AS v",
        Ok("9"),
    ),
    (
        "a module under the path of a broken module",
        &[
            ("a", "MODULE a;\nCREATE PUBLIC FUNCTION f(x INT64) AS (nope + 1);\n"),
            ("a.b", "MODULE a.b;\nCREATE PUBLIC FUNCTION g(x INT64) AS (x + 1);\n"),
        ],
        "IMPORT MODULE a.b; FROM UNNEST([1]) |> SELECT b.g(1) AS v",
        Ok("2"),
    ),
    (
        "two imports of one item bind one name",
        &[("other", OTHER)],
        "IMPORT MODULE deep.f; IMPORT MODULE other.f; FROM UNNEST([1]) |> SELECT f(1) AS v",
        Err("IMPORT MODULE statements must have unique aliases, but found duplicate alias f"),
    ),
    (
        "an import of one item and a function of the script after it",
        &[],
        "IMPORT MODULE deep.f; CREATE FUNCTION f(x INT64) AS (x); FROM UNNEST([1]) |> SELECT f(1) AS v",
        Err("Imported name 'f' conflicts with a function of the same scope with the same name"),
    ),
    (
        "an import of one item and a function of the script before it",
        &[],
        "CREATE FUNCTION f(x INT64) AS (x); IMPORT MODULE deep.f; FROM UNNEST([1]) |> SELECT f(1) AS v",
        Err("Imported name 'f' conflicts with a function of the same scope with the same name"),
    ),
    (
        "an import of one item and a function of a module",
        &[("own", "MODULE own;\nIMPORT MODULE deep.f;\nCREATE PUBLIC FUNCTION f(x INT64) AS (x);\n")],
        "IMPORT MODULE own; FROM UNNEST([1]) |> SELECT own.f(1) AS v",
        Err("In module own: Imported name 'f' conflicts with a function of the same scope with the same name"),
    ),
    (
        "an import of one item and a constant of a module",
        &[("own", "MODULE own;\nIMPORT MODULE deep.dk;\nCREATE PUBLIC CONSTANT dk = 1;\n")],
        "IMPORT MODULE own; FROM UNNEST([1]) |> SELECT own.dk AS v",
        Err("In module own: Imported name 'dk' conflicts with a named constant of the same scope with the same name"),
    ),
    (
        "a public import of a module",
        &[("pm", "MODULE pm;\nIMPORT PUBLIC MODULE deep;\n")],
        "IMPORT MODULE pm; FROM UNNEST([1]) |> SELECT 1 AS v",
        Err("In module pm: A PUBLIC import binds one item or all of a module's items, and deep is a module"),
    ),
    (
        "a path that names a module and an item",
        &[("deep.f", "MODULE deep.f;\nCREATE PUBLIC FUNCTION g() AS (1);\n")],
        "IMPORT MODULE deep.f; FROM UNNEST([1]) |> SELECT 1 AS v",
        Err("IMPORT MODULE deep.f names both the module deep.f and the item f of the module deep"),
    ),
    (
        "an import of one item that the module doesn't have",
        &[],
        "IMPORT MODULE mid.nope; FROM UNNEST([1]) |> SELECT 1 AS v",
        Err("Module not found: mid.nope"),
    ),
];

#[tokio::test]
async fn imports_bind_items_by_their_names_and_public_imports_give_them_to_importers() {
    check_cases(BY_NAME).await;
}

#[test]
fn an_import_by_name_has_a_help_of_why() {
    let cases: [(Modules, &str, &str); 4] = [
        (
            &[],
            "IMPORT MODULE mid.priv; FROM UNNEST([1]) |> SELECT 1 AS v",
            "`priv` is private to the module `mid`",
        ),
        (
            &[],
            "IMPORT MODULE mid.nope; FROM UNNEST([1]) |> SELECT 1 AS v",
            "the module `mid` exports no item named `nope`",
        ),
        (
            &[],
            "IMPORT MODULE mid.*; FROM UNNEST([1]) |> SELECT priv(1) AS v",
            "`priv` is private to the module `mid`",
        ),
        (
            &[("other", OTHER)],
            "IMPORT MODULE deep.*; IMPORT MODULE other.*; FROM UNNEST([1]) |> SELECT f(1) AS v",
            "import the one to read by its name, as `IMPORT MODULE deep.f`",
        ),
    ];
    for (modules, script, help) in cases {
        assert_eq!(
            names_error(modules, script).1.as_deref(),
            Some(help),
            "{script}"
        );
    }
    // An unknown name suggests a name of an import of all items.
    let (message, _) = names_error(
        &[],
        "IMPORT MODULE mid.*; FROM UNNEST([1]) |> SELECT pubb(1) AS v",
    );
    assert_eq!(message, "Function not found: pubb. Did you mean pub?");
}

#[test]
fn the_model_names_the_module_of_an_item_that_an_import_binds() {
    use avenger_sql::analysis::ModuleItem;
    let catalog = names_catalog(&[("other", OTHER), ("re", RE)]);
    let text = "IMPORT MODULE re.times8 AS t8; IMPORT MODULE re.*; FROM UNNEST([1]) |> SELECT t8(f(dk)) AS v";
    let analysis = pass::analysis_in(&catalog, text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let uses: Vec<(&str, &Definition)> = (analysis.model.names.iter())
        .map(|name| (&text[name.range], &name.definition))
        .collect();
    let find = |name: &str| {
        (uses.iter())
            .find(|(at, _)| *at == name)
            .map(|(_, definition)| *definition)
            .unwrap_or_else(|| panic!("no use of {name}: {uses:?}"))
    };
    let item = |module: &str, name: &str| {
        Some(ModuleItem {
            module: vec![module.to_string()],
            name: name.to_string(),
        })
    };
    // The prefix of the path of an import of one item is a module, and its last name the item.
    assert!(matches!(find("re"), Definition::Module { names, .. } if names == &["re"]));
    match find("times8") {
        Definition::Function { item: found, .. } => assert_eq!(*found, item("other", "g")),
        other => panic!("{other:?}"),
    }
    for (name, module, item_name) in [("t8", "other", "g"), ("f", "deep", "f")] {
        match find(name) {
            Definition::Function { item: found, .. } => {
                assert_eq!(*found, item(module, item_name), "{name}")
            }
            other => panic!("{name}: {other:?}"),
        }
    }
    match find("dk") {
        Definition::Constant { item: found, .. } => assert_eq!(*found, item("deep", "dk")),
        other => panic!("{other:?}"),
    }
}

#[test]
fn an_ambiguous_name_has_one_error_wherever_it_is_read() {
    const TABLES_A: &str = "MODULE ta;
CREATE PUBLIC TABLE FUNCTION firsts(input ANY TABLE) AS (FROM input |> LIMIT 1);
CREATE PUBLIC AGGREGATE FUNCTION total(x INT64) AS (SUM(x));
CREATE PUBLIC FUNCTION abs(x INT64) AS (x + 1000);
";
    const TABLES_B: &str = "MODULE tb;
CREATE PUBLIC TABLE FUNCTION firsts(input ANY TABLE) AS (FROM input |> LIMIT 2);
CREATE PUBLIC AGGREGATE FUNCTION total(x INT64) AS (SUM(x) * 2);
CREATE PUBLIC FUNCTION abs(x INT64) AS (x + 2000);
";
    let imports = "IMPORT MODULE ta.*; IMPORT MODULE tb.*;";
    for (read, name) in [
        ("FROM UNNEST([1, 2]) AS x |> CALL firsts()", "firsts"),
        ("FROM firsts(TABLE one_row)", "firsts"),
        (
            "FROM UNNEST([1, 2]) AS x |> AGGREGATE total(x) AS t",
            "total",
        ),
        ("FROM UNNEST([1, 2]) AS x |> SELECT abs(x) AS v", "abs"),
        (
            "FROM UNNEST([1, 2]) AS x |> AGGREGATE mark_bar(x => x, y => total(x)) AS chart",
            "total",
        ),
    ] {
        let text = format!("{imports} {read}");
        let catalog = names_catalog(&[("ta", TABLES_A), ("tb", TABLES_B)]);
        let analysis = pass::analysis_in(&catalog, &text);
        let messages: Vec<&str> = (analysis.diagnostics.iter())
            .map(|diagnostic| diagnostic.message.as_str())
            .collect();
        let expected = format!(
            "Function name {name} is ambiguous: the imports of all of the items of `ta` and `tb` bind it"
        );
        assert_eq!(messages, [expected.as_str()], "{read}");
    }
}

#[test]
fn the_conflict_of_an_import_of_one_item_is_one_error_at_the_import() {
    let text = "IMPORT MODULE deep.f; CREATE FUNCTION f(x INT64) AS (x); FROM UNNEST([1]) |> SELECT f(1) AS v";
    let analysis = pass::analysis_in(&names_catalog(&[]), text);
    let found: Vec<&str> = (analysis.diagnostics.iter())
        .map(|diagnostic| &text[diagnostic.range])
        .collect();
    assert_eq!(found, ["deep.f"]);
}
#[tokio::test]
async fn a_default_reads_the_values_of_the_variables_above_it_without_the_overrides() {
    let text = "DECLARE a INT64 DEFAULT 1;
DECLARE b INT64 DEFAULT a * 2;
DECLARE c INT64;
SET c = a * 3;
FROM one_row |> SELECT a, b, c";
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let overrides = avenger_sql::analysis::Overrides::from([(
        "a".to_string(),
        datafusion::scalar::ScalarValue::from(5_i64),
    )]);
    let batches = (analysis.dataframe_with(&pass::session(), &overrides).await)
        .unwrap()
        .collect()
        .await
        .unwrap();
    let rows = datafusion::arrow::util::pretty::pretty_format_batches(&batches)
        .unwrap()
        .to_string();
    // A `DEFAULT` is computed once, from the values of the script, and a `SET` follows `a`.
    assert!(rows.contains("| 5 | 2 | 15 |"), "{rows}");
}

#[tokio::test]
async fn held_tables_capture_statement_inputs_and_share_volatile_rows() {
    let text=table("DECLARE n INT64 DEFAULT 1; SET n = 3; CREATE TABLE a AS (FROM one_row |> SELECT n AS x, RAND() AS r); SET n = 8; CREATE TABLE b AS (FROM a |> SELECT x, r); FROM a JOIN b ON a.r = b.r |> SELECT a.x+n AS answer").await;
    assert_eq!(values(&text), ["11"]);
}

#[tokio::test]
async fn a_held_value_table_preserves_struct_fields() {
    let text=table("CREATE TABLE words AS (FROM UNNEST([STRUCT(7 AS level, TRUE AS shown)]) |> WHERE shown); FROM words |> SELECT level").await;
    assert_eq!(values(&text), ["7"]);
}

#[tokio::test]
async fn table_parameters_bind_a_schema_by_name() {
    let f = "CREATE TABLE FUNCTION f(k INT64, q TABLE<x FLOAT64, y STRING>, n INT64 DEFAULT 1) AS (FROM q);";
    for call in [
        "FROM t |> SELECT s AS y, x AS z, x AS X, s AS z |> CALL f(3)",
        "FROM f(3, (FROM t |> SELECT s AS y, x AS X), n => 2)",
        "FROM f(q => (FROM t |> SELECT s AS y, x AS X), k => 1)",
    ] {
        let sql = format!("{f} {call}");
        let batches = pass::run(&sql).await.unwrap();
        let schema = batches[0].schema();
        assert_eq!(schema.fields().len(), 2);
        assert_eq!(schema.field(0).name(), "x");
        assert_eq!(
            schema.field(0).data_type(),
            &datafusion::arrow::datatypes::DataType::Float64
        );
        assert_eq!(schema.field(1).name(), "y");
    }
    for (query, reason) in [
        ("x", "Required column y"),
        ("x, s AS y, x AS X", "duplicate"),
        ("s AS x, s AS y", "requires FLOAT64"),
    ] {
        let err = error(&format!("{f} FROM t |> SELECT {query} |> CALL f(3)"));
        assert!(err.contains(reason), "{err}");
    }
    assert!(error(&format!(
        "{} FROM t |> SELECT s AS y, x, s AS z |> CALL f(3)",
        f.replace("FROM q", "FROM q |> SELECT z")
    ))
    .contains("z"));
}

#[test]
fn an_empty_array_preserves_its_declared_type_after_inlining() {
    for (ty, other) in [("INT64", "['a']"), ("STRING", "[1]")] {
        for signature in [
            format!("f() RETURNS ARRAY<{ty}> AS ([])"),
            format!("f(a ARRAY<{ty}> DEFAULT []) AS (a)"),
        ] {
            let err = error(&format!(
                "CREATE FUNCTION {signature}; FROM one_row |> SELECT IFNULL(f(), {other})"
            ));
            assert!(err.contains("IFNULL"), "{err}");
        }
    }
}

#[tokio::test]
async fn membership_can_compare_columns_of_two_tables_without_filtering() {
    let query = "FROM t |> ORDER BY x |> SELECT x NOT IN (FROM u |> SELECT x) AS missing";
    assert_eq!(values(&table(query).await), ["true", "false", "false"]);
}

#[test]
fn unsupported_subqueries_point_to_their_use() {
    for (sql, frag) in [
        ("FROM t |> WHERE EXISTS(FROM u |> WHERE u.x = t.x |> LIMIT 1 OFFSET 1 |> SELECT x)", "EXISTS("),
        ("FROM t |> ORDER BY EXISTS(FROM u |> WHERE u.x=t.x)", "EXISTS("),
        ("FROM t |> JOIN u ON EXISTS(FROM one_row |> WHERE t.x=1)", "EXISTS("),
        ("FROM t |> AGGREGATE COUNT(*) IN (FROM u |> SELECT x) AS hit", "COUNT(*) IN"),
        ("FROM t |> AGGREGATE COUNT(*) AS n GROUP BY x IN (FROM u |> SELECT x) AS hit", "x IN"),
        ("FROM UNNEST([1 IN (FROM u |> SELECT x)]) AS hit", "1 IN"),
        ("DECLARE flag BOOL DEFAULT 1 IN (FROM u |> SELECT x); FROM t |> SELECT flag", "1 IN"),
        ("FROM t |> AGGREGATE SUM(x WHERE x IN (FROM u |> SELECT x)) AS v", "x IN"),
        ("CREATE FUNCTION f(e INT64) AS (EXISTS(FROM u |> WHERE x=e)); CREATE FUNCTION g(k INT64) AS (f(k)); FROM t |> AGGREGATE g(MAX(x)) AS v", "MAX(x)"),
        ("FROM t |> EXTEND EXISTS(FROM u |> WHERE u.x < t.x) AS hit", "EXISTS("),
        ("FROM t |> AGGREGATE SUM((FROM u |> WHERE u.x=t.x |> AGGREGATE COUNT(*))) AS v", "(FROM"),
        ("CREATE FUNCTION hurt(e INT64) AS (EXISTS(FROM u |> WHERE x=e)); FROM t |> AGGREGATE hurt(MAX(x)) AS v", "MAX(x)"),
    ] {
        let analysis = pass::analysis(sql);
        let d = analysis.diagnostics.first().unwrap_or_else(|| panic!("{sql}"));
        assert!(sql[usize::from(d.range.start())..usize::from(d.range.end())].starts_with(frag), "{sql} {d:?}");
        assert!(d.help.is_some(), "{sql} {d:?}");
    }
}

#[tokio::test]
async fn replace_fields_preserves_structs_and_checks_paths() {
    let q = "FROM t |> SELECT REPLACE_FIELDS(STRUCT(x AS A,STRUCT(s AS b, x AS c) AS nested), x+1 AS a, 'ok' AS nested.b, 7 AS nested.c) AS r |> SELECT r.A, r.nested.b, r.nested.c |> ORDER BY A";
    let result = table(q).await;
    assert!(result.contains("| 2 | ok | 7 |"), "{result}");
    assert!(result.contains("| 4 | ok | 7 |"), "{result}");
    for (input, expected) in [
        ("REPLACE_FIELDS(STRUCT(1, 2 AS b), 3 AS b).b", "3"),
        ("REPLACE_FIELDS(STRUCT(1 AS a),NULL AS a).a IS NULL", "true"),
        (
            "REPLACE_FIELDS(CAST(NULL AS STRUCT<b STRUCT<c INT64>>),1 AS b.c) IS NULL",
            "true",
        ),
        (
            "ARRAY_LENGTH(REPLACE_FIELDS(STRUCT(['a'] AS a),[] AS a).a)",
            "0",
        ),
        (
            "REPLACE_FIELDS(STRUCT(STRUCT('x' AS c) AS b),STRUCT('y' AS c) AS b).b.c",
            "y",
        ),
        (
            "REPLACE_FIELDS((FROM one_row |> SELECT STRUCT(1 AS a)), 2 AS a).a",
            "2",
        ),
    ] {
        let q = format!("FROM one_row |> SELECT {input} AS result");
        assert_eq!(values(&table(&q).await), [expected], "{input}");
    }
    let guarded = "FROM one_row |> EXTEND STRUCT(CAST(NULL AS STRUCT<c INT64>) AS b) AS s
        |> SELECT IF(s.b IS NULL, s, REPLACE_FIELDS(s, 1 AS b.c)).b IS NULL AS untouched";
    assert_eq!(values(&table(guarded).await), ["true"]);
    let sql = "FROM one_row |> SELECT REPLACE_FIELDS(STRUCT(CAST(NULL AS STRUCT<c INT64>) AS b),1 AS b.c)";
    let err = pass::run(sql).await.unwrap_err();
    assert!(err.join(" ").contains("traverse null field b"), "{err:?}");
}

#[test]
fn replace_fields_reports_the_bad_path_or_value() {
    for (expr, want) in [
        ("REPLACE_FIELDS(1, 1 AS a)", "STRUCT"),
        ("REPLACE_FIELDS(NULL, 1 AS a)", "STRUCT"),
        (
            "REPLACE_FIELDS(STRUCT(1 AS a, 2 AS a), 3 AS a)",
            "ambiguous",
        ),
        ("REPLACE_FIELDS(STRUCT(1 AS a), 1)", "AS field"),
        ("REPLACE_FIELDS(STRUCT(1 AS a), 1 AS a, 1 AS A)", "overlap"),
        (
            "REPLACE_FIELDS(STRUCT(STRUCT(1 AS a) AS b), STRUCT(2 AS a) AS b, 3 AS b.a)",
            "overlap",
        ),
        ("REPLACE_FIELDS(STRUCT(1 AS a), 1 AS b)", "no field"),
        ("REPLACE_FIELDS(STRUCT(1 AS a), 1.5 AS a)", "INT64"),
        ("SAFE.REPLACE_FIELDS(STRUCT(1 AS a), 1 AS a)", "SAFE."),
    ] {
        let err = error(&format!("FROM one_row |> SELECT {expr}"));
        assert!(err.contains(want), "{expr}: {err}");
    }
}

#[tokio::test]
async fn table_queries_bind_independently_of_a_pipe_input() {
    let function = "CREATE TABLE FUNCTION add_rows(a TABLE<x INT64>, b TABLE<y INT64>)
        AS (FROM a CROSS JOIN b |> SELECT x + y AS total);";
    for call in [
        "FROM add_rows((FROM one_row |> SELECT 1 AS x), (FROM one_row |> SELECT 2 AS y))",
        "FROM one_row |> SELECT 1 AS x |> CALL add_rows(b => (FROM one_row |> SELECT 2 AS y))",
    ] {
        let sql = format!("{function} {call}");
        assert_eq!(values(&table(&sql).await), ["3"]);
    }
}

#[tokio::test]
async fn projected_membership_checks_bound_limits_and_offsets() {
    for bound in ["-1", "NULL"] {
        for clause in ["LIMIT k", "LIMIT 1 OFFSET k"] {
            let sql = format!(
                "DECLARE k INT64 DEFAULT {bound}; FROM t |> SELECT x IN (FROM u |> SELECT x |> {clause}) AS hit"
            );
            let errors = pass::run(&sql).await.unwrap_err().join(" ");
            assert!(errors.contains("non-negative integer"), "{sql}: {errors}");
        }
    }
}

#[tokio::test]
async fn rewritten_limits_validate_bound_values() {
    for bound in ["-1", "NULL"] {
        for condition in [
            "EXISTS(FROM u |> WHERE u.x=t.x |> LIMIT 1 OFFSET k)",
            "x NOT IN (FROM u |> WHERE u.x=t.x |> SELECT x |> LIMIT k)",
            "(FROM u |> WHERE u.x=t.x |> AGGREGATE COUNT(*) AS n |> LIMIT k) = 0",
        ] {
            let sql = format!("DECLARE k INT64 DEFAULT {bound}; FROM t |> WHERE {condition}");
            let errors = pass::run(&sql).await.unwrap_err().join(" ");
            assert!(errors.contains("non-negative integer"), "{sql}: {errors}");
        }
    }
}

#[tokio::test]
async fn a_window_parameter_can_cross_a_subquery_outside_its_window_call() {
    let sql = "CREATE FUNCTION h(e INT64) OVER w AS (
          SUM(e) OVER (w ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING)
          + (FROM UNNEST([1,2]) AS id |> WHERE id=e |> AGGREGATE COUNT(*) AS c));
          FROM UNNEST([1,3]) AS n |> SELECT h(n) OVER () AS v |> ORDER BY v";
    assert_eq!(values(&table(sql).await), ["4", "5"]);
}

#[tokio::test]
async fn scalar_cardinality_checks_keep_the_chart_extension() {
    for limit in ["", " |> LIMIT 1"] {
        let sql = format!("CREATE TABLE plots AS (
            FROM UNNEST([1,2]) AS x |> AGGREGATE mark_text(text => CAST(x AS STRING)) AS chart GROUP BY x);
            FROM UNNEST([1,2]) AS n |> SELECT (FROM plots |> WHERE x=n |> SELECT chart{limit}) AS c");
        let batches = pass::run(&sql).await.unwrap();
        assert_eq!(
            batches[0]
                .schema()
                .field(0)
                .metadata()
                .get("ARROW:extension:name")
                .map(String::as_str),
            Some(avenger_chart::EXTENSION_NAME)
        );
    }
}

#[tokio::test]
async fn a_replacement_respects_null_children_and_empty_inputs() {
    let sql = "FROM one_row |> SELECT REPLACE_FIELDS(STRUCT(STRUCT(1 AS x) AS b),
          STRUCT(CAST(NULL AS INT64) AS x) AS b).b.x IS NULL AS missing";
    assert_eq!(values(&table(sql).await), ["true"]);
    let sql = "FROM one_row |> WHERE FALSE |> SELECT REPLACE_FIELDS(
        STRUCT(CAST(NULL AS STRUCT<c INT64>) AS b), 1 AS b.c)";
    let rows = pass::run(sql).await.unwrap();
    assert!(rows.iter().all(|batch| batch.num_rows() == 0));
    let sql = "CREATE FUNCTION replace_fields(x INT64, y INT64) AS (x+y);
        FROM one_row |> SELECT replace_fields(1,2 AS a)";
    assert!(error(sql).contains("built-in REPLACE_FIELDS"));
}

#[tokio::test]
async fn membership_compares_contents_including_nested_nulls() {
    for (probe, candidate) in [
        ("[1,NULL]", "[1,NULL]"),
        ("STRUCT(1 AS k,NULL AS v)", "STRUCT(1 AS k, NULL AS v)"),
        ("0.0", "-0.0"),
        ("'hello'", "'hello'"),
    ] {
        let sql = format!(
            "FROM UNNEST([1,1,3]) AS n |> WHERE {probe} NOT IN
            (FROM UNNEST([1,2]) AS id |> WHERE id=n |> SELECT {candidate})"
        );
        assert_eq!(values(&table(&sql).await), ["3"], "{sql}");
    }
    let sql = "FROM UNNEST([1,3]) AS n |> SELECT n AS x
        |> SET x = IF(EXISTS(FROM UNNEST([1,2]) AS id |> WHERE id=x),5,6) |> ORDER BY x";
    assert_eq!(values(&table(sql).await), ["5", "6"]);
}

#[test]
fn inlining_does_not_repeat_the_field_ranges_of_a_replacement() {
    let f = "CREATE FUNCTION update_x(v INT64) AS (REPLACE_FIELDS(STRUCT(0 AS x), v AS x));";
    let fields = |query: &str| {
        let analysis = pass::analysis(&format!("{f} FROM one_row |> SELECT {query}"));
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}",
            analysis.diagnostics
        );
        analysis
            .model
            .field_bases
            .iter()
            .map(|f| f.range)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        fields("1 AS n"),
        fields("update_x(1) AS n, update_x(2) AS m")
    );
}

#[tokio::test]
async fn with_evaluates_each_binding_once_when_its_branch_runs() {
    for body in ["n", "IF(n = 1, 2, x)"] {
        let sql =
            format!("FROM UNNEST([1]) AS n |> SELECT WITH(x AS ERROR('unused'), {body}) AS v");
        assert!(pass::run_in(&pass::session(), &catalog(), &sql)
            .await
            .unwrap_err()
            .iter()
            .any(|err| err.contains("unused")));
    }
    let text = table(
        "FROM UNNEST([1,2]) AS n
        |> SELECT IF(n = 1, TRUE, WITH(x AS IF(n = 1, ERROR('skipped'), RAND()), x - x = 0)) AS v",
    )
    .await;
    assert_eq!(text.matches("true").count(), 2, "{text}");
}

#[tokio::test]
async fn membership_retains_avenger_numeric_widening_and_null_arrays() {
    use datafusion::arrow::array::AsArray;
    let result = pass::run(
        "FROM UNNEST([1]) AS n
        |> SELECT 1.0 IN UNNEST([n,NULL]) AS widened,
          CAST(0.1234567891 AS FLOAT64) IN UNNEST(ARRAY<NUMERIC>[NUMERIC '0.123456789']) AS fixed,
          DATE '2025-01-01' IN UNNEST(NULL) AS absent",
    )
    .await
    .unwrap();
    for (i, expected) in [true, false, false].into_iter().enumerate() {
        assert_eq!(
            result[0].column(i).as_boolean().iter().next(),
            Some(Some(expected))
        );
    }
}

#[tokio::test]
async fn discrete_percentile_orders_fixed_durations() {
    let values = table(
        "FROM UNNEST([INTERVAL 31 DAY, INTERVAL 720 HOUR]) AS d
        |> SELECT PERCENTILE_DISC(d, 0.5) OVER () = INTERVAL 30 DAY AS v",
    )
    .await;
    assert_eq!(values.matches("true").count(), 2, "{values}");
}
