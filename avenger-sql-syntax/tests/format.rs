//! The formatter: snapshots of the style's rules, and its properties over the corpora of the
//! tests. Each formatted text parses as its input does, holds the same tokens apart from case and
//! the commas after the last items of lists, holds the same comments, and formats to itself.
//!
//! A snapshot that differs goes to `tests/output/`, and copying it to `tests/baselines/`
//! accepts it.

mod common;

use std::path::PathBuf;

use avenger_sql_syntax::{format::format, Role, SyntaxElement, SyntaxKind};

/// The tokens of `text`, a text of `role`, that are not whitespace or comments, in lower case,
/// without the commas after the last item of a list, and the texts of its comments.
fn tokens(text: &str, role: Role) -> (Vec<String>, Vec<String>) {
    let root = common::parse_as(text, role).syntax();
    let all: Vec<_> = (root.descendants_with_tokens())
        .filter_map(SyntaxElement::into_token)
        .collect();
    let solid: Vec<_> = all.iter().filter(|t| !t.kind().is_trivia()).collect();
    let mut kept = Vec::new();
    for (index, token) in solid.iter().enumerate() {
        let next = solid.get(index + 1).map(|t| t.kind());
        let last_item = matches!(
            next,
            None | Some(
                SyntaxKind::R_PAREN
                    | SyntaxKind::R_BRACK
                    | SyntaxKind::PIPE
                    | SyntaxKind::SEMICOLON
                    | SyntaxKind::GROUP_KW
                    | SyntaxKind::WINDOW_KW
                    | SyntaxKind::ORDER_KW
                    | SyntaxKind::HAVING_KW
                    | SyntaxKind::LIMIT_KW
                    | SyntaxKind::IGNORE_KW
                    | SyntaxKind::RESPECT_KW
                    | SyntaxKind::MEASURES_KW
                    | SyntaxKind::AFTER_KW
                    | SyntaxKind::PATTERN_KW
                    | SyntaxKind::DEFINE_KW
                    | SyntaxKind::OPTIONS_KW
            )
        );
        if token.kind() == SyntaxKind::COMMA && last_item {
            continue;
        }
        kept.push(token.text().to_ascii_lowercase());
    }
    let comments = (all.iter())
        .filter(|t| t.kind() == SyntaxKind::COMMENT)
        .map(|t| t.text().trim_end().to_string())
        .collect();
    (kept, comments)
}

/// Checks the properties of the formatter on `text`, a text of `role`.
fn check(text: &str, role: Role) {
    let formatted = format(text, role);
    assert_eq!(
        format(&formatted, role),
        formatted,
        "formatting again changes the text of\n{text}\nformatted as\n{formatted}"
    );
    assert_eq!(
        tokens(&formatted, role),
        tokens(text, role),
        "the tokens differ in\n{text}\nformatted as\n{formatted}"
    );
    let before = common::parse_as(text, role).diagnostics().len();
    let after = common::parse_as(&formatted, role).diagnostics().len();
    assert_eq!(
        after, before,
        "the formatted text has {after} errors and its input {before}:\n{text}\nformatted as\n{formatted}"
    );
    // A statement with an error keeps its text, spaces at the ends of its lines included.
    assert!(
        before > 0 || !formatted.lines().any(|line| line.ends_with(' ')),
        "a line ends with a space:\n{formatted}"
    );
}

#[test]
fn the_corpora_keep_their_tokens_and_comments_and_format_to_themselves() {
    let mut texts: Vec<&str> = vec![common::OPERATORS, common::STATEMENTS, common::SOURCES];
    texts.extend(common::EXPRESSIONS.iter().copied());
    texts.extend(common::QUERIES.iter().copied());
    texts.extend(common::TRAILING_COMMAS.iter().copied());
    for text in texts {
        check(text, Role::Script);
    }
    check(common::MODULE, Role::Module);
    check(common::DATA, Role::Script);
    for (_, role, text) in SNAPSHOTS {
        check(text, *role);
    }
}

#[test]
fn a_script_formats_file_statements() {
    for text in [
        "create  external table t options (format = 'CSV', uris = ['t.csv'])",
        "load data  overwrite t from files (format = 'CSV', uris = ['t.csv'])",
    ] {
        assert_ne!(format(text, Role::Script), text, "{text}");
    }
}

#[test]
fn call_group_by_formats_and_round_trips() {
    for text in [
        "FROM t |> AGGREGATE COUNT(* GROUP BY ()) AS n",
        "FROM t |> AGGREGATE AVG(x WHERE brush GROUP BY a, b) AS m GROUP BY a, b",
        "FROM t |> AGGREGATE AVG(x GROUP BY ALL) AS m GROUP BY a",
        "FROM t |> AGGREGATE AVG(x GROUP BY ALL EXCEPT (a, b,)) AS m GROUP BY a, b",
        "FROM t |> AGGREGATE AVG(`group` GROUP BY ()) AS m",
        "FROM t |> AGGREGATE ARRAY_AGG(x WHERE flag GROUP BY a ORDER BY x DESC LIMIT 1) AS xs GROUP BY a, b",
    ] {
        check(text, Role::Script);
    }
}

/// The inputs of GoogleSQL's parser tests in the subset, when `tests/conformance/extract.py` has
/// written them: an ignored test, since the corpus lives outside the repository.
#[test]
#[ignore]
fn the_googlesql_corpus_keeps_its_tokens_and_formats_to_itself() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../scratch/tools/googlesql/parser-corpus.txt");
    let Ok(corpus) = std::fs::read_to_string(&path) else {
        eprintln!("no corpus at {}", path.display());
        return;
    };
    let mut input = String::new();
    for line in corpus.lines().skip(1).chain(["## end"]) {
        match line.starts_with("## ") {
            true => {
                if !input.trim().is_empty() {
                    check(&input, Role::Script);
                }
                input.clear();
            }
            false => {
                input.push_str(line);
                input.push('\n');
            }
        }
    }
}

const SNAPSHOTS: &[(&str, Role, &str)] = &[
    (
        "format-comments",
        Role::Script,
        "-- the penguins
FROM samples.penguins -- every row
|> AGGREGATE mark_bar(
     -- the x column
     x => species,

     -- the aggregation
     y => count(*), -- a count
     -- after the last argument
   ) AS chart
   GROUP BY island;


-- a second statement
FROM t /* inline */ |> WHERE a > 0
-- at the end
",
    ),
    (
        "format-lists",
        Role::Script,
        "from samples.penguins |> aggregate MARK_BAR(x => species, y => COUNT(*), );
FROM samples.penguins |> AGGREGATE mark_symbol(x => x(flipper_length_mm, scale => scale(zero => FALSE)), y => body_mass_g, color => species);
FROM t |> AGGREGATE avg(body_mass_g) AS mu, stddev(body_mass_g) AS sigma, count(*) AS n, min(body_mass_g) AS low GROUP BY species, island;
FROM t |> AGGREGATE count(*) AS n, avg(body_mass_g) AS mean_body_mass_in_grams GROUP BY species, island, sex;
FROM t |> SELECT a, b, |> EXTEND [1, 2, 3] AS xs, STRUCT(1 AS a, 'x' AS b) AS s;
FROM t |> AGGREGATE count(DISTINCT x) AS n, array_agg(x IGNORE NULLS ORDER BY y LIMIT 3) AS xs;
FROM t |> SELECT - -x, -(-x), + -x, a - -b, -1 AS n",
    ),
    (
        "format-expressions",
        Role::Script,
        "FROM t |> WHERE species = 'Gentoo' AND body_mass_g IS NOT NULL AND flipper_length_mm > 200 AND bill_length_mm < 50
|> EXTEND '$mu = ' || CAST(CAST(ROUND(ANY_VALUE(mu)) AS INT64) AS STRING) || ', quad sigma = ' || CAST(sigma AS STRING) || '$' AS label
|> EXTEND CASE WHEN x > 0 THEN 'positive' WHEN x < 0 THEN 'negative' ELSE 'zero' END AS sign, -x AS negated, NOT flag AS unflagged
|> EXTEND CASE WHEN body_mass_g > 5000 THEN 'heavy' WHEN body_mass_g > 4000 THEN 'medium' ELSE 'light' END AS weight_class
|> EXTEND row_number() OVER (PARTITION BY species ORDER BY body_mass_g DESC ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) AS place
|> WHERE x IN (1, 2, 3) AND y BETWEEN 1 AND 2 AND z LIKE 'a%' AND d > DATE '2020-01-01' AND arr[OFFSET(0)] > 1 AND a >> 2 > 0
|> EXTEND first_measurement_in_millimeters * scale_factor_of_the_chart || ' millimeters across' || suffix AS mixed
|> WHERE first_column_with_a_long_name << 2 <> second_column_with_a_long_name_and_more_text_after_it_to_break",
    ),
    (
        "format-statements",
        Role::Script,
        "DECLARE lo, hi INT64 DEFAULT 3;
DECLARE xs ARRAY<STRUCT<a INT64, b STRING>>;
declare brush selection options(resolution='union');
import module charts.colors.*;
SET lo = (FROM t |> AGGREGATE MIN(x));
set hi = hi + 1 options(every=1000);
SET (lo, hi) = (hi, (FROM t |> AGGREGATE MIN(x))) OPTIONS (every = 'frame');
set falls = falls + 1 options(every=1000, enabled=falling and not paused);
SET falls = falls + 1 OPTIONS (every = GREATEST(50, 1000 - 50 * level), enabled = falling AND NOT paused AND level < 20, immediate = TRUE, events = TRUE);
CREATE TABLE steps (n INT64, at_time_ms INT64) OPTIONS (every = GREATEST(50, 1000 - 50 * level), enabled = falling AND NOT paused, immediate = TRUE) AS (FROM avenger.previous.steps |> SELECT n + 1 AS n, at_time_ms);
CREATE FUNCTION twice(v INT64) RETURNS INT64 AS (v * 2);
create function change(v float64, n int64 not aggregate) over w as (v - lag(v, n) over w);
CREATE FUNCTION index_to_first(v FLOAT64) OVER w RETURNS FLOAT64 OPTIONS (description = 'Each value as a percent of the first value of its series') AS (100 * v / FIRST_VALUE(v) OVER (w ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING));
CREATE TABLE FUNCTION evens(k INT64) AS (FROM t |> WHERE MOD(x, k) = 0);
create function shifted(x float64, amount float64 default 0 options(description='The shift')) as (x + amount);
CREATE AGGREGATE FUNCTION spread(x FLOAT64, start STRING DEFAULT 'zero' NOT AGGREGATE OPTIONS (values = ['zero', 'center', 'normalize'], description = 'How the stacks start')) AS (SUM(x));
FROM evens(2) AS e |> JOIN (FROM u |> WHERE b > 0) AS u ON e.x = u.x |> CALL impute(x, [g], y, value => 0)
|> UNION ALL (FROM v), (FROM w |> WHERE c);
FROM numbers |> RECURSIVE UNION ALL WITH DEPTH AS level MAX 10 (|> WHERE n < 100 |> SELECT n * 2 AS n) |> ORDER BY level;
from t |> if @detail then (|> where x > 0) else () |> limit 5;
FROM flights |> IF @by_name THEN (|> AGGREGATE AVG(delay) AS delay GROUP BY name AS label) ELSEIF @by_month THEN (|> AGGREGATE AVG(delay) AS delay GROUP BY month AS label |> ORDER BY label) ELSE (|> AGGREGATE AVG(delay) AS delay GROUP BY carrier AS label);
FROM t |> IF a THEN (|> IF b THEN (|> SELECT 1 AS n) ELSE (|> SELECT 2 AS n)) ELSE (|> SELECT 3 AS n);
from t |> recursive union distinct (|> select mod(n + 1, 5) as n) |> recursive union distinct ();
FROM employees |> WHERE manager_id IS NULL |> RECURSIVE UNION ALL BY NAME WITH DEPTH BETWEEN 1 AND @levels (FROM employees AS e |> JOIN boss ON e.manager_id = boss.id |> SELECT e.*) AS boss;
FROM t |> WITH RECURSIVE reach AS (FROM edges |> UNION DISTINCT (FROM reach |> JOIN edges USING (id))) WITH DEPTH AS hops |> JOIN reach USING (id);
from t |> aggregate layer(mark_symbol(x => a, tools => [select(selection => & brush)]), slider( & least, a)) as chart;
create component counter(out clicks stream (value int64), in color string default 'red') options(description='counts clicks') begin declare step int64 default 1; insert into clicks select step as value; from t |> aggregate mark_text(text => cast(count(*) as string), color => color); end;
CREATE COMPONENT empty() BEGIN END;
FROM t |> WHERE (;
FROM t   |>   LIMIT 3",
    ),
    (
        "format-data",
        Role::Script,
        "create external table cars options (format = 'JSON', uris = ['vega_datasets/cars.json']);
CREATE EXTERNAL TABLE trips OPTIONS (format = 'PARQUET', uris = ['trips/*.parquet']);
CREATE EXTERNAL TABLE IF NOT EXISTS raw_events (id INT64 NOT NULL, kind STRING, observed_at TIMESTAMP, payload STRING)
    WITH PARTITION COLUMNS (year INT64, month STRING)
    OPTIONS (format = 'PARQUET', uris = ['partitions/events/2024/', 'partitions/events/2025/', 'partitions/events/2026/', 'partitions/events/2027/']);
CREATE EXTERNAL TABLE logs -- every log
WITH PARTITION COLUMNS OPTIONS (format = 'JSON', uris = ['logs/*.json'],);

-- Rates, loaded once.
LOAD DATA INTO rates (day DATE, rate FLOAT64)
    -- the table's own options
    OPTIONS (description = 'daily rates')
    FROM FILES (format = 'CSV', uris = ['rates.csv'], skip_leading_rows = 1)
    WITH PARTITION COLUMNS (region STRING);
load data overwrite sales from files (format = 'CSV', uris = ['sales.csv']);
CREATE VIEW recent AS (FROM finance.orders |> WHERE day > DATE '2025-01-01');
CREATE VIEW kinds AS FROM raw_events |> AGGREGATE COUNT(*) GROUP BY kind;
create view reach as from edges |> join more using (id);
CREATE TABLE events
-- Only the events with a kind.
AS (FROM raw_events |> WHERE kind IS NOT NULL);
CREATE TABLE totals (n INT64) AS (FROM events |> AGGREGATE COUNT(*) AS n);
CREATE EXTERNAL TABLE broken OPTIONS (format = 'CSV', uris = ['a.csv']) WITH PARTITION   COLUMNS;
CREATE TABLE carriers (code STRING options (description = 'The two-letter IATA code'), name STRING) OPTIONS (description = 'The names of the carriers') AS (FROM raw_carriers);
CREATE TABLE codes (code STRING OPTIONS (description = 'A code'), n INT64) AS (FROM raw_codes);
CREATE FUNCTION cleaned(s STRING) AS (TRIM(s))",
    ),
];

#[test]
fn snapshots_of_the_style() {
    for (name, role, text) in SNAPSHOTS {
        common::assert_text_baseline(name, &format(text, *role));
    }
}

#[test]
fn replacement_paths_format_like_fields() {
    let sql = "from t |> select REPLACE_FIELDS(s,1 as parent.child, 2 as a)";
    check(sql, Role::Script);
    assert!(format(sql, Role::Script).contains("1 AS parent.child"));
}

#[test]
fn scalar_with_formats_like_a_call() {
    let text = format(
        "from t |> select with (dx as x-2, dx*dx) as v",
        Role::Script,
    );
    assert!(text.contains("WITH(dx AS x - 2, dx * dx)"), "{text}");
}

#[test]
fn lambda_formatting() {
    for sql in [
        "from t |> select ARRAY_REDUCE(a, 0,\n(s,x,i)->s+x*i, s->s>0, ignore_nulls=>true)",
        "from t |> select ARRAY_ZIP(a,b,transformation=>(x,y)->x+y,mode=>'PAD')",
        "from t |> select ARRAY_FILTER(a,(x,i)->x>i)",
        "from t |> select ARRAY_TRANSFORM(players, (player, /*position*/ i) -> IF(i = selected_index, REPLACE_FIELDS(player, player.x + dx AS x), player))",
        "from t |> select ARRAY_FILTER(a, x -> -- keep\n x is not null)"
    ] {check(sql, Role::Script);}
    assert!(
        format("from t |> select ARRAY_FILTER(a,(x,i)->x>i)", Role::Script)
            .contains("(x, i) -> x > i")
    );
}

#[test]
fn chained_calls() {
    for sql in [
        "FROM t |> SELECT (n).(SAFE.SQRT)(), (s).f.g(2), a[OFFSET(0)].ABS()",
        "FROM t |> AGGREGATE (n).COUNT(DISTINCT), (n).ARRAY_AGG(ORDER BY n LIMIT 3)",
        "FROM t |> SELECT (n) /*here*/ .ABS().APPLY(x -> x*x), (n).SUM() OVER ().ABS()",
        "FROM t |> SELECT (numbers).ARRAY_FILTER(x -> x > 0).ARRAY_TRANSFORM(x -> x * x).ARRAY_SUM().APPLY(x -> x + 1) AS result",
    ] { check(sql, Role::Script); }
}

#[test]
fn searched_pipe_case_owns_its_end() {
    let text = "from t |> case when case when a then b else c end then (|> where x) -- keep\n when z then (|> case when d then () end) else () end |> limit 1";
    let output = format(text, Role::Script);
    assert!(avenger_sql_syntax::parse(&output).ok(), "{output}");
    assert_eq!(tokens(text, Role::Script), tokens(&output, Role::Script));
    assert_eq!(output, format(&output, Role::Script));
    for bad in [
        "CASE END",
        "CASE x WHEN y THEN () END",
        "CASE WHEN a THEN ()",
        "CASE WHEN a = 1 (|> WHERE x) END",
        "CASE WHEN a THEN () ELSE () ELSE () END",
    ] {
        let parsed = avenger_sql_syntax::parse(&format!("FROM t |> {bad} |> LIMIT 1"));
        assert!(!parsed.ok(), "{bad}");
        assert!(
            parsed
                .syntax()
                .descendants()
                .any(|node| node.kind() == SyntaxKind::PIPE_LIMIT),
            "{bad}"
        );
    }
}

#[test]
fn generic_bounds_format_as_part_of_the_signature() {
    let sql = "CREATE FUNCTION echo < T : INT64|FLOAT64 > (x T) RETURNS T AS (x);";
    let text = format(sql, Role::Script);
    assert!(text.contains("echo<T: INT64 | FLOAT64>(x T)"), "{text}");
    assert_eq!(format(&text, Role::Script), text);
}

#[test]
fn aliases_and_braces_preserve_paths_and_named_fields() {
    for sql in [
        "create type Point as struct<x float64,y float64>; from one_row |> select new Point{y:1,x:2};",
        "create function f(out g.Point) returns g.Point as (new g.Point {x:out.x,y:0});",
        "create type P as struct<g.Point, key array<g.Point>>;",
        "from one_row |> select struct {a:1, b: struct<x string> {x:'abc'}};",
    ] {
        let formatted = format(sql, Role::Script);
        assert!(avenger_sql_syntax::parse(&formatted).ok(), "{formatted}");
        assert_eq!(format(&formatted, Role::Script), formatted);
        assert!(!formatted.contains(" :"), "{formatted}");
    }
}

#[test]
fn alias_arguments_are_angles_only_in_type_positions() {
    let sql = "CREATE TYPE Pair < X, Y = g.Vec < DATE > > AS STRUCT<V<X>, x g.Vec<Y>>;
    CREATE FUNCTION f<T,U>(x T) AS (IF(T IS g.Extent<U>, NEW g.Vec<DATE>{x:NULL}, NULL));
    FROM one_row |> SELECT 2 <> 1, 8 >> 2, 3 >= 2, CAST(NULL AS A<B<C<D>>>);";
    let text = format(sql, Role::Script);
    assert!(text.contains("Pair<X, Y = g.Vec<DATE>>"), "{text}");
    assert!(
        avenger_sql_syntax::parse(&text).ok(),
        "{text} {:?}",
        avenger_sql_syntax::parse(&text).diagnostics()
    );
    assert_eq!(format(&text, Role::Script), text);
    assert_eq!(tokens(sql, Role::Script), tokens(&text, Role::Script));
}

#[test]
fn alias_errors_recover_at_the_next_statement() {
    let deep = format!("{}DATE{}", "A<".repeat(500), ">".repeat(500));
    for bad in ["A<>", "A<,B>", "A<B,>", "A<B", &deep] {
        let sql = format!("CREATE TYPE X AS {bad}; CREATE TYPE Y AS DATE;");
        let parsed = avenger_sql_syntax::parse(&sql);
        assert!(!parsed.ok(), "{bad}");
        assert_eq!(
            parsed
                .syntax()
                .descendants()
                .filter(|n| n.kind() == SyntaxKind::CREATE_TYPE_STMT)
                .count(),
            2
        );
    }
}

#[test]
fn malformed_alias_arguments_leave_the_surrounding_declaration_intact() {
    for (sql, kind) in [
        (
            "CREATE FUNCTION f<T: g.Extent<(x T) AS (x);",
            SyntaxKind::PARAM_LIST,
        ),
        (
            "CREATE TYPE Pair<T: INT64, U> AS STRUCT<x T, y U>;",
            SyntaxKind::STRUCT_TYPE,
        ),
        (
            "CREATE TYPE X AS Pair<1, ARRAY<DATE>>;",
            SyntaxKind::ARRAY_TYPE,
        ),
    ] {
        let parsed = avenger_sql_syntax::parse(sql);
        assert!(!parsed.ok());
        assert!(
            parsed.syntax().descendants().any(|n| n.kind() == kind),
            "{sql}"
        );
    }
}

#[test]
fn pipe_column_selectors_format_unchanged() {
    let sql = "\
FROM src
|> SET COLUMN(vy) = vy + 1
|> DROP COLUMN(k), COLUMNS(ks)
|> RENAME COLUMN(k) AS total, COLUMN(a) AS COLUMN(out)
|> SELECT * REPLACE(v + 1 AS COLUMN(v))
|> UNPIVOT (amount FOR measure IN (COLUMN(a), COLUMN(b) AS 'second', COLUMNS(ks)))
|> SET column = column + 1
|> DROP column
|> RENAME column AS other
";
    let parsed = avenger_sql_syntax::parse(sql);
    assert!(parsed.ok(), "{:?}", parsed.diagnostics());
    assert_eq!(format(sql, Role::Script), sql);
}

#[test]
fn dotted_pipe_set_and_open_struct_bounds_format_unchanged() {
    let sql = "\
CREATE TABLE FUNCTION integrate_pos(
    src ANY TABLE,
    step FLOAT64,
    pos COLUMN<STRUCT<x FLOAT64, y FLOAT64, ...>> OF src DEFAULT pos,
    vel COLUMN<STRUCT<...>> OF src DEFAULT vel,
    keys COLUMNS OF src DEFAULT [a, b],
) AS (
    FROM src
    |> SET
        COLUMN(pos).x = pos.x + vel.x * step,
        COLUMN(pos).y = pos.y + vel.y * step,
        ship.pos.x = ship.pos.x + 1,
);
";
    let parsed = avenger_sql_syntax::parse(sql);
    assert!(parsed.ok(), "{:?}", parsed.diagnostics());
    assert_eq!(format(sql, Role::Script), sql);
}

#[test]
fn struct_expand_except_and_field_projection_format_unchanged() {
    let sql = "\
CREATE TYPE RockBody AS STRUCT<Body.*, angle FLOAT64>;
CREATE TYPE Point3D AS STRUCT<Body.* EXCEPT (r), z FLOAT64>;
CREATE TYPE JustPos AS STRUCT<Body.x, Body.y, z FLOAT64>;
CREATE TYPE Circle<T> AS STRUCT<Vec2<T>.*, r T>;
CREATE TYPE Renamed<T> AS STRUCT<px Vec2<T>.x, py Vec2<T>.y>;
CREATE TABLE FUNCTION step(
    src ANY TABLE,
    pos COLUMN<STRUCT<Body.* EXCEPT (r), ...>> OF src DEFAULT pos,
) AS (
    FROM src
    |> SET COLUMN(pos).x = pos.x + 1
);
";
    let parsed = avenger_sql_syntax::parse(sql);
    assert!(parsed.ok(), "{:?}", parsed.diagnostics());
    assert_eq!(format(sql, Role::Script), sql);
}

#[test]
fn bare_select_formats_without_leading_pipe() {
    for (input, expected) in [
        ("SELECT 1", "SELECT 1"),
        ("SELECT 1 AS a, 2 AS b", "SELECT 1 AS a, 2 AS b"),
        (
            "SELECT 1 AS a |> EXTEND a + 1 AS b |> WHERE b > 1",
            "SELECT 1 AS a\n|> EXTEND a + 1 AS b\n|> WHERE b > 1",
        ),
    ] {
        check(input, Role::Script);
        assert_eq!(format(input, Role::Script), expected, "{input}");
    }
}
