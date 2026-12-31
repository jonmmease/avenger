//! The function library against GoogleSQL: each expression of `CASES`, and aggregate and window
//! calls, planned through the pass and run, with GoogleSQL's values, and the binding of
//! arguments.

use crate::pass;

use std::sync::Arc;

use avenger_sql::{
    analysis::{analyze, Options},
    catalog::MemoryCatalog,
    library::Library,
};
use datafusion::{
    arrow::{
        array::{Int64Array, RecordBatch, StringArray},
        datatypes::{DataType, Field, Schema},
    },
    datasource::MemTable,
};

/// GoogleSQL's values of these expressions, from `execute_query --output_mode=json`, in its
/// JSON forms: an integer as a string, a date as its day number, a timestamp as microseconds,
/// and a datetime as GoogleSQL's packed bits.
const CASES: &[(&str, &str)] = &[
    ("GREATEST(1, NULL, 3)", "null"),
    ("SUBSTR('abcdef', 2, 3)", "\"bcd\""),
    ("SUBSTR('abcdef', -2)", "\"ef\""),
    ("SUBSTR('abcdef', 0, 2)", "\"ab\""),
    ("SUBSTR('abcdef', -10, 3)", "\"abc\""),
    ("REGEXP_EXTRACT('abc123', r'([a-z]+)')", "\"abc\""),
    ("REGEXP_EXTRACT('abc', r'z')", "null"),
    ("REGEXP_REPLACE('abc', r'(b)', r'<\\1>')", "\"a<b>c\""),
    ("DATE_TRUNC(DATE '2024-05-17', ISOWEEK)", "19856"),
    ("DATE_DIFF(DATE '2024-01-14', DATE '2024-01-06', WEEK)", "\"2\""),
    ("DATETIME_TRUNC(DATETIME '2024-05-17 13:45:10', DAY)", "\"142450664910356480\""),
    ("DATE(TIMESTAMP '2024-05-17 23:00:00+00')", "19860"),
    ("DATETIME(2024, 5, 17, 1, 2, 3)", "\"142450669342687232\""),
    ("[10, 20, 30][OFFSET(1)]", "\"20\""),
    ("[10, 20, 30][ORDINAL(1)]", "\"10\""),
    ("[10, 20, 30][SAFE_OFFSET(5)]", "null"),
    ("[10, 20, 30][SAFE_ORDINAL(0)]", "null"),
    ("SAFE.LN(0)", "null"),
    ("SAFE.SUBSTR('abc', 1, -1)", "null"),
    ("SAFE.DIV(1, 0)", "null"),
    ("SAFE.LOG(-1)", "null"),
    ("SAFE.POW(-8, 0.5)", "null"),
    ("SAFE.UPPER('a')", "\"A\""),
    // A format reads the type of its value, whatever the function.
    ("FORMAT_DATE('%Y %H %Z', DATETIME '2024-05-07 13:00:00')", "\"2024 13 %Z\""),
    ("FORMAT_DATETIME('%Y %H %Z', TIMESTAMP '2024-05-07 23:00:00+00', 'Asia/Kolkata')", "\"2024 04 UTC+0530\""),
    ("FORMAT_TIMESTAMP('%c', DATETIME '2024-05-07 13:00:00')", "\"Tue May  7 13:00:00 2024\""),
    ("FORMAT_DATE('%P %H', DATE '2024-05-07')", "\"%P %H\""),
    // A time zone is a name in any case or an offset.
    ("FORMAT_TIMESTAMP('%H:%M %Z', TIMESTAMP '2024-01-01 00:00:00+00', '+05:30')", "\"05:30 UTC+0530\""),
    ("FORMAT_TIMESTAMP('%H:%M %Z', TIMESTAMP '2024-01-01 00:00:00+00', 'america/new_york')", "\"19:00 UTC-5\""),
    ("PARSE_TIMESTAMP('%Y-%m-%d %H:%M', '2024-03-10 02:30', 'America/New_York')", "\"1710055800000000\""),
    ("PARSE_DATETIME('%E4Y-%m-%dT%H:%M:%E*S', '2024-05-17T13:45:10.25')", "\"142450723775565968\""),
    ("PARSE_TIME('%H:%M:%E*S', '13:04:05.123456')", "\"56108376640\""),
    ("SAFE.FORMAT_DATE('%J', DATE '2024-05-07')", "null"),
    ("SAFE.PARSE_DATE('%Y', 'x')", "null"),
    ("FORMAT_DATE(NULL, DATE '2024-05-07')", "null"),
    ("DATE_TRUNC(DATE '2024-05-17', WEEK(SATURDAY))", "19854"),
    ("DATE_DIFF(DATE '2024-01-14', DATE '2024-01-06', WEEK(MONDAY))", "\"1\""),
    ("DATE_DIFF(DATE '2024-01-14', DATE '2024-01-06', ISOWEEK)", "\"1\""),
    ("DATE_DIFF(DATE '2024-05-17', DATE '2024-01-01', QUARTER)", "\"1\""),
    // Time zones other than UTC, in standard and in daylight time.
    ("FORMAT_TIMESTAMP('%Y-%m-%d %H:%M:%S', TIMESTAMP '2024-05-17 13:45:10+00', 'America/Los_Angeles')", "\"2024-05-17 06:45:10\""),
    ("TIMESTAMP('2024-05-17 13:45:10', 'America/Los_Angeles')", "\"1715978710000000\""),
    ("DATETIME(TIMESTAMP '2024-05-17 13:45:10+00', 'America/Los_Angeles')", "\"142450693710544896\""),
    ("TIMESTAMP(DATETIME '2024-01-15 12:00:00', 'America/Los_Angeles')", "\"1705348800000000\""),
];

#[tokio::test]
async fn each_function_returns_googlesqls_value() {
    let mut failures = Vec::new();
    for (text, expected) in CASES {
        let found = match pass::value(text).await {
            Ok(array) => pass::values::json(&array, 0),
            Err(errors) => format!("{errors:?}"),
        };
        if &found != expected {
            failures.push(format!("{text}: GoogleSQL {expected}, avenger-sql {found}"));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

/// The catalog of the pass's tests with the table `cases` of the column `x` of integers and the
/// column `s` of strings.
fn table(x: &[Option<i64>], s: &[&str]) -> MemoryCatalog {
    let rows = x.len().max(s.len());
    let x: Int64Array = (0..rows).map(|i| x.get(i).copied().flatten()).collect();
    let s: StringArray = (0..rows).map(|i| s.get(i).copied()).collect();
    let batch = RecordBatch::try_new(
        Arc::new(Schema::new(vec![
            Field::new("x", DataType::Int64, true),
            Field::new("s", DataType::Utf8, true),
        ])),
        vec![Arc::new(x), Arc::new(s)],
    )
    .expect("a table");
    let table = MemTable::try_new(batch.schema(), vec![vec![batch]]).unwrap();
    pass::catalog().with_table(&["cases"], Arc::new(table))
}

/// The values of the first column of `query` over `catalog`, in their order, in GoogleSQL's
/// JSON form.
async fn values(catalog: &MemoryCatalog, query: &str) -> Vec<String> {
    let batches = (pass::run_in(&pass::session(), catalog, query).await)
        .unwrap_or_else(|errors| panic!("{query}: {errors:?}"));
    (batches.iter())
        .flat_map(|batch| (0..batch.num_rows()).map(|i| pass::values::json(batch.column(0), i)))
        .collect()
}

#[tokio::test]
async fn aggregates_return_googlesqls_values() {
    let numbers = [Some(1), Some(2), Some(2), Some(3), None];
    // GoogleSQL's values over UNNEST([1, 2, 2, 3, NULL]) and UNNEST(['a', 'b', 'c']).
    let cases = [
        ("SUM(x)", &numbers[..], &[][..], "\"8\""),
        ("COUNT(x)", &numbers, &[], "\"4\""),
        ("COUNT(*)", &numbers, &[], "\"5\""),
        ("COUNTIF(x > 1)", &numbers, &[], "\"3\""),
        ("STRING_AGG(s)", &[], &["a", "b", "c"][..], "\"a,b,c\""),
        ("STRING_AGG(s, '-')", &[], &["a", "b", "c"], "\"a-b-c\""),
    ];
    let mut failures = Vec::new();
    for (text, x, s, expected) in cases {
        let catalog = table(x, s);
        let found = values(&catalog, &format!("FROM cases |> AGGREGATE {text} AS v")).await;
        if found != [expected] {
            failures.push(format!(
                "{text}: GoogleSQL {expected}, avenger-sql {found:?}"
            ));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[tokio::test]
async fn window_functions_return_googlesqls_values() {
    let ties = [Some(1), Some(2), Some(2), Some(3)];
    let distinct = [Some(1), Some(2), Some(3), Some(4)];
    // GoogleSQL's values over each row in the order of `x`.
    let cases = [
        ("ROW_NUMBER()", &ties, "[\"1\", \"2\", \"3\", \"4\"]"),
        ("NTILE(2)", &ties, "[\"1\", \"1\", \"2\", \"2\"]"),
        ("LAG(x)", &distinct, "[null, \"1\", \"2\", \"3\"]"),
        ("LAG(x, 2, 0)", &distinct, "[\"0\", \"0\", \"1\", \"2\"]"),
        (
            "LAG(x, default_value => 0)",
            &distinct,
            "[\"0\", \"1\", \"2\", \"3\"]",
        ),
    ];
    let mut failures = Vec::new();
    for (text, x, expected) in cases {
        let catalog = table(x, &[]);
        // The rows of two equal `x` are in the order of the window's values.
        let query = format!(
            "FROM cases |> EXTEND {text} OVER (ORDER BY x) AS v |> ORDER BY x, v |> SELECT v"
        );
        let found = format!("[{}]", values(&catalog, &query).await.join(", "));
        if found != expected {
            failures.push(format!("{text}: GoogleSQL {expected}, avenger-sql {found}"));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[test]
fn calls_bind_their_arguments_as_googlesql_does() {
    // Each call, as `FROM t |> SELECT <call>`, the text of its error, at an argument or at the
    // function's name, and its message.
    let cases = [
        ("SUBSTR('abc', 1, 2, 3)", "3", "takes 3 positional arguments"),
        ("SUBSTR('abc')", "SUBSTR", "the argument position is missing"),
        ("SUBSTR('abc', size => 1)", "size => 1", "has no parameter named `size`"),
        ("SUBSTR(value => 'abc', 1)", "1", "cannot follow a named argument"),
        ("SUBSTR('abc', 1, position => 2)", "position => 2", "Argument position of SUBSTR was supplied twice"),
        ("SAFE.SUM(x)", "SUM", "SAFE. doesn't apply to SUM"),
        ("SUM(*)", "SUM", "SUM takes no `*`"),
        ("REGEXP_EXTRACT('a', r'(a)(b)')", "r'(a)(b)'", "at most one capturing group"),
        ("REGEXP_CONTAINS('a', r'(')", "r'('", "the pattern doesn't compile"),
        ("DATE_TRUNC(DATE '2024-01-01', HOUR)", "HOUR", "not HOUR"),
        ("TIMESTAMP_DIFF(TIMESTAMP '2024-01-01 00:00:00+00', TIMESTAMP '2024-01-01 00:00:00+00', MONTH)", "MONTH", "not MONTH"),
        ("DIV(1.5, 2)", "DIV", "no form of DIV takes (FLOAT64, INT64)"),
        ("bin(x, 30) OVER ()", "30", "takes 1 positional argument"),
    ];
    for (text, at, message) in cases {
        let errors = pass::errors(&format!("FROM t |> SELECT {text}"));
        let (found, found_at) = errors.first().unwrap_or_else(|| panic!("{text} planned"));
        assert_eq!(found_at, at, "{text}: {found}");
        assert!(found.contains(message), "{text}: {found}");
    }
}

#[tokio::test]
async fn an_order_a_limit_or_a_having_in_the_arguments_of_a_window_is_an_error() {
    // GoogleSQL's errors of these calls, from `execute_query`.
    let cases = [
        (
            "ARRAY_AGG(1 ORDER BY 1) OVER ()",
            "ORDER BY in arguments is not supported on analytic functions",
        ),
        (
            "STRING_AGG('a' ORDER BY 'a') OVER ()",
            "ORDER BY in arguments is not supported on analytic functions",
        ),
        (
            "ARRAY_CONCAT_AGG([1] ORDER BY [1]) OVER ()",
            "ORDER BY in arguments is not supported on analytic functions",
        ),
        (
            "ARRAY_AGG(1 LIMIT 1) OVER ()",
            "LIMIT in arguments is not supported on analytic functions",
        ),
        (
            "ARRAY_AGG(1 HAVING MAX 1) OVER ()",
            "HAVING modifier is not supported on analytic functions",
        ),
    ];
    for (text, message) in cases {
        let errors = pass::value(text).await.expect_err(text);
        assert!(
            errors.iter().any(|error| error.contains(message)),
            "{text}: {errors:?}"
        );
    }
    // A function that takes none of them in its arguments has the one error of the window.
    for text in [
        "SUM(1 ORDER BY 1) OVER ()",
        "SUM(1 LIMIT 1) OVER ()",
        "SUM(1 HAVING MAX 1) OVER ()",
    ] {
        let errors = pass::value(text).await.expect_err(text);
        assert_eq!(errors.len(), 1, "{text}: {errors:?}");
        assert!(
            errors[0].contains("analytic functions"),
            "{text}: {errors:?}"
        );
    }
}

#[tokio::test]
async fn formats_and_parses_fail_with_googlesqls_errors() {
    // GoogleSQL's errors of these calls, from `execute_query`.
    let cases = [
        (
            "FORMAT_DATE('%J', DATE '2024-05-07')",
            "Format element %J not supported yet",
        ),
        (
            "PARSE_DATE('%Y', 'x')",
            "Failed to parse input string \"x\"",
        ),
        (
            "PARSE_TIME('%H:%M:%E3S', '13:04:05.123456')",
            "Failed to parse input string \"13:04:05.123456\"",
        ),
        (
            "FORMAT_TIMESTAMP('%H', TIMESTAMP '2024-01-01 00:00:00+00', 'xyz')",
            "Invalid time zone: xyz",
        ),
    ];
    for (text, message) in cases {
        let errors = pass::value(text).await.expect_err(text);
        assert!(
            errors.iter().any(|error| error.contains(message)),
            "{text}: {errors:?}"
        );
    }
}

#[tokio::test]
async fn a_locale_gives_its_names_and_composites() {
    // The names of avenger-format-locales-d3's locales, which GoogleSQL doesn't have.
    let cases = [
        (
            "FORMAT_DATE('%A %e %B %Y', DATE '2024-03-05', locale => 'fr-FR')",
            "\"mardi  5 mars 2024\"",
        ),
        (
            "FORMAT_DATE('%x', DATE '2024-03-05', locale => 'en_US')",
            "\"3/5/2024\"",
        ),
        (
            "FORMAT_TIMESTAMP('%c', TIMESTAMP '2024-03-05 14:08:09+00', 'UTC', locale => 'de-DE')",
            "\"Dienstag, der  5. März 2024, 14:08:09\"",
        ),
        (
            "FORMAT_TIMESTAMP('%H %p', TIMESTAMP '2024-03-05 14:08:09+00', locale => 'zh-CN')",
            "\"14 下午\"",
        ),
        (
            "PARSE_DATE('%d %B %Y', '05 MARS 2024', locale => 'fr-FR')",
            "19787",
        ),
        (
            "PARSE_TIME('%I:%M %p', '2:08 下午', locale => 'zh-CN')",
            "\"60666413056\"",
        ),
        (
            "PARSE_TIMESTAMP('%d %b %Y', '05 janv 2024', 'UTC', locale => 'fr-FR')",
            "\"1704412800000000\"",
        ),
    ];
    let mut failures = Vec::new();
    for (text, expected) in cases {
        let found = match pass::value(text).await {
            Ok(array) => pass::values::json(&array, 0),
            Err(errors) => format!("{errors:?}"),
        };
        if found != expected {
            failures.push(format!("{text}: expected {expected}, found {found}"));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[tokio::test]
async fn a_locale_is_the_full_name_of_a_bundled_locale_in_a_literal() {
    let errors = pass::value("FORMAT_DATE('%B', DATE '2024-03-05', locale => 'fr')")
        .await
        .expect_err("a language without a region");
    assert!(
        errors[0].starts_with("Locale 'fr' is not available. The locales are ar-EG, "),
        "{errors:?}"
    );
    let errors = pass::value("FORMAT_DATE('%B', DATE '2024-03-05', locale => UPPER('fr-FR'))")
        .await
        .expect_err("a locale of an expression");
    assert_eq!(errors, ["`locale` takes a literal"]);
}

#[tokio::test]
async fn the_sessions_locale_is_the_default_of_a_call() {
    let text = "FROM one |> SELECT FORMAT_DATE('%B', DATE '2024-03-05') AS a, \
                FORMAT_DATE('%B', DATE '2024-03-05', locale => 'de-DE') AS b";
    let parse = avenger_sql_syntax::parse(text);
    let options = Options {
        locale: Some("fr-FR".into()),
        ..Options::default()
    };
    let analysis = analyze(&parse.syntax(), &pass::catalog(), &Library::new(), &options);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let batches = analysis.run(&pass::session()).await.expect("rows");
    let texts = [0, 1].map(|column| pass::values::json(batches[0].column(column), 0));
    assert_eq!(texts, ["\"mars\"", "\"März\""]);
}

#[tokio::test]
async fn a_format_from_a_column_prepares_each_row() {
    let catalog = table(&[], &["%Y", "%m", "%Q"]);
    let query = "FROM cases |> SELECT FORMAT_DATE(s, DATE '2024-05-07') AS v";
    assert_eq!(
        values(&catalog, query).await,
        ["\"2024\"", "\"05\"", "\"2\""]
    );
}

#[test]
fn a_cast_with_a_format_is_unsupported() {
    let found = pass::errors("FROM t |> SELECT CAST(x AS STRING FORMAT '999') AS v");
    let message =
        "avenger-sql doesn't take CAST ... FORMAT: format and parse dates and times with \
                   FORMAT_DATE, FORMAT_TIME, FORMAT_DATETIME, FORMAT_TIMESTAMP, PARSE_DATE, \
                   PARSE_TIME, PARSE_DATETIME and PARSE_TIMESTAMP, and format the numbers and dates of a chart in its guides";
    assert_eq!(found, [(message.to_string(), "FORMAT '999'".to_string())]);
}

#[test]
fn the_library_names_functions_without_regard_to_case() {
    let library = Library::new();
    assert_eq!(library.get("sum").expect("SUM").name, "SUM");
    assert_eq!(library.get("MARK_BAR").expect("mark_bar").name, "mark_bar");
    assert!(library.get("OFFSET").is_none());
}

#[test]
fn a_call_can_name_each_function_and_parameter() {
    // A function, a parameter, or a constructor keeps its name when it is a reserved word, such
    // as the constructor `select` or the parameter `range`, which the parser reads as names.
    let library = Library::new();
    let mut reserved = Vec::new();
    for function in library.functions().chain(library.constructors()) {
        let constructor = function.family == avenger_sql::library::Family::Constructor;
        if !constructor
            && !avenger_sql_syntax::parse(&format!("FROM t |> WHERE {}(1)", function.name)).ok()
        {
            reserved.push(function.name.clone());
        }
        for param in &function.params {
            let text = format!("FROM t |> WHERE f({} => 1)", param.name);
            if !avenger_sql_syntax::parse(&text).ok() {
                reserved.push(format!("{}({})", function.name, param.name));
            }
            // A constructor's name in a parameter.
            for builds in &param.takes.constructors {
                let text = format!("FROM t |> WHERE f({} => {}(1))", param.name, builds.name);
                if !avenger_sql_syntax::parse(&text).ok() {
                    reserved.push(builds.name.clone());
                }
            }
        }
    }
    assert!(reserved.is_empty(), "reserved names: {reserved:?}");
    // A constructor is not a function of the library, which `select(...)` names only in an
    // argument of a chart function.
    assert!(library.get("select").is_none());
    assert!(library.constructor("select").is_some());
    assert!(library.get("select_").is_none());
}

#[test]
fn the_label_of_each_form_marks_each_argument() {
    let library = Library::new();
    for function in library.functions() {
        for (form, label) in function.forms.iter().zip(function.signatures()) {
            assert_eq!(
                label.args.len(),
                form.signature.args.len(),
                "{}",
                label.text
            );
            for (arg, range) in form.signature.args.iter().zip(&label.args) {
                // A target that a call writes starts with its marker.
                let text = &label.text[range.clone()];
                let text = if arg.writes {
                    text.strip_prefix('&').unwrap()
                } else {
                    text
                };
                assert!(
                    text.starts_with(&arg.param) && !text.ends_with(' '),
                    "{}: {text:?} for {}",
                    label.text,
                    arg.param
                );
            }
        }
    }
    let substr = library.get("SUBSTR").unwrap().signatures().remove(0);
    let args: Vec<&str> = (substr.args.iter())
        .map(|range| &substr.text[range.clone()])
        .collect();
    assert_eq!(args, ["value: STRING", "position: INT64", "length: INT64"]);
    // A repeated argument, then options by name.
    let layer = library.get("layer").unwrap().signatures().remove(0);
    assert!(
        (layer.text).starts_with("layer(chart: ANY, ...[, id => STRING]"),
        "{}",
        layer.text
    );
}

#[test]
fn only_named_arguments_follow_a_repeated_one() {
    use avenger_sql::library::Signature;
    let signature = Signature::parse("(charts: ANY..., tools => ANY) -> BYTES").unwrap();
    assert_eq!(signature.repeated(), Some(0));
    assert_eq!(signature.positional().count(), 0);
    let error = Signature::parse("(charts: ANY..., tools: ANY) -> BYTES").unwrap_err();
    assert_eq!(error, "only named arguments follow a repeated one");
}

#[test]
fn the_syntax_completes_the_date_parts_of_the_library() {
    use avenger_sql::library::DatePart;
    for name in avenger_sql_syntax::DATE_PARTS {
        assert!(DatePart::parse(name, None).is_some(), "{name}");
    }
    for name in [
        "MICROSECOND",
        "MILLISECOND",
        "SECOND",
        "MINUTE",
        "HOUR",
        "DAYOFWEEK",
        "DAY",
        "DAYOFYEAR",
        "WEEK",
        "ISOWEEK",
        "MONTH",
        "QUARTER",
        "YEAR",
        "ISOYEAR",
        "DATE",
        "TIME",
        "DATETIME",
    ] {
        let part = DatePart::parse(name, None).unwrap();
        assert!(
            avenger_sql_syntax::DATE_PARTS.contains(&part.name().as_str()),
            "{name}"
        );
    }
}

#[test]
fn each_part_that_the_syntax_completes_after_an_interval_analyzes() {
    let catalog = avenger_sql::catalog::MemoryCatalog::new();
    for part in avenger_sql_syntax::INTERVAL_PARTS {
        let text = format!("FROM UNNEST([1]) AS n |> SELECT INTERVAL 1 {part} AS v");
        let parse = avenger_sql_syntax::parse(&text);
        let analysis = avenger_sql::analyze(
            &parse.syntax(),
            &catalog,
            &Library::new(),
            &avenger_sql::analysis::Options::default(),
        );
        assert!(
            analysis.diagnostics.is_empty(),
            "{text}: {:?}",
            analysis.diagnostics
        );
    }
}

/// The forms of the parameter `param` of `function`, as Markdown, with at most three strings.
fn forms(library: &Library, function: &str, param: &str) -> Option<String> {
    let function = (library.get(function))
        .or_else(|| library.constructor(function))
        .expect("the function");
    let param = function.param_named(param).expect("the parameter");
    param.forms(Some(3)).map(|forms| forms.markdown())
}

#[test]
fn a_parameter_that_takes_constructors_writes_its_forms() {
    let library = Library::new();
    // The constructor named after the parameter writes its full form under that name, with its
    // shorthand by position and its other parameters by name.
    assert_eq!(
        forms(&library, "scale", "pin").unwrap(),
        "```googlesql\npin => pin(value: ANY, position => 'high' | 'low' | 'mid')\n```"
    );
    // The elements of an array whose element holds only a choice take the choice's members.
    let tools = forms(&library, "mark_bar", "tools").unwrap();
    assert!(
        tools.contains("tools => [navigate(...), ...]\ntools => [tooltip(...), ...]"),
        "{tools}"
    );
    // Three strings of a set and `…`, the parameter's own constructor, then the constructors one
    // level down, named after the parameters of `scale`.
    let scale = forms(&library, "x_channel", "scale").unwrap();
    assert!(
        scale.starts_with(
            "```googlesql\nscale => 'linear' | 'log' | 'pow' | …\nscale => scale(...)\n```\n\n"
        ),
        "{scale}"
    );
    assert!(
        scale.contains("- One level down: `type(...)`, `domain(...)`, `nice(...)`, `pin(...)`"),
        "{scale}"
    );
    // The axis and the legend are options of the encoding, beside its scale.
    let axis = forms(&library, "x_channel", "axis").unwrap();
    assert!(axis.contains("axis => axis("), "{axis}");
    // A channel with a scale takes any value, and its channel function under its name.
    let x = forms(&library, "mark_symbol", "x").unwrap();
    assert!(x.starts_with("```googlesql\nx => ANY\nx => x("), "{x}");
    assert_eq!(forms(&library, "mark_text", "text"), None);
    // The members of the type of a scale are one level down from its type.
    let kind = forms(&library, "scale", "type").unwrap();
    assert!(
        kind.contains("- One level down: `linear(...)`, `log(...)`, `pow(...)`"),
        "{kind}"
    );
    // The strings of the parameter are the values of its set, each of them.
    let x = library.constructor("x_channel").unwrap();
    let values = x.values_of("scale");
    assert!(
        values.len() > 3 && values.contains(&"linear") && values.contains(&"time"),
        "{values:?}"
    );
    // Other values, as the text of a title, and no forms without constructors.
    let title = forms(&library, "axis", "title").unwrap();
    assert!(
        title.contains("title => BOOL | STRING\ntitle => title("),
        "{title}"
    );
    assert_eq!(forms(&library, "scale", "zero"), None);
    assert_eq!(forms(&library, "SUBSTR", "value"), None);
}

#[test]
fn the_reference_writes_the_forms_of_a_parameter_with_its_every_string() {
    let library = Library::new();
    let entry = avenger_sql::library::entry(library.constructor("x_channel").unwrap());
    assert!(
        entry.contains("scale => 'linear' | 'log' | 'pow' | 'symlog'"),
        "{entry}"
    );
    assert!(!entry.contains('…'), "{entry}");
    assert!(entry.contains("  - One level down: `type(...)`"), "{entry}");
}

#[test]
fn the_parameters_whose_strings_fill_markup_fields_take_markup() {
    let library = Library::new();
    let mut markup = std::collections::BTreeSet::new();
    for function in library.functions().chain(library.constructors()) {
        for param in function.params.iter().filter(|param| param.takes.markup) {
            markup.insert(format!("{}({})", function.name, param.name));
        }
    }
    // A field that the option marks, by itself and as the shorthand of its message.
    for taken in [
        "title(value)",
        "title(subtitle)",
        "subtitle(text)",
        "mark_bar(title)",
        "attribution(credits)",
        "attribution(separator)",
        "labels(markup)",
        "tooltip_field(markup)",
    ] {
        assert!(markup.contains(taken), "{taken} in {markup:#?}");
    }
    // Other strings: a set, a format pattern, a column, and the title of an encoding, which an
    // axis reads as plain text.
    for other in [
        "title(syntax)",
        "labels(format)",
        "tooltip_field(column)",
        "x_channel(title)",
    ] {
        let (function, _) = other.split_once('(').unwrap();
        assert!(library.constructor(function).is_some(), "{function}");
        assert!(!markup.contains(other), "{other} in {markup:#?}");
    }
}

#[test]
fn the_parameters_whose_strings_fill_format_fields_take_format_patterns() {
    let library = Library::new();
    let mut formats = std::collections::BTreeSet::new();
    for function in library.functions().chain(library.constructors()) {
        for param in function
            .params
            .iter()
            .filter(|param| param.takes.format_pattern)
        {
            formats.insert(format!("{}({})", function.name, param.name));
        }
    }
    // The fields that the option marks, and the formats of GoogleSQL's functions.
    for taken in [
        "labels(format)",
        "mark_text(format)",
        "mark_polar_text(format)",
        "mark_geo_text(format)",
        "tooltip_title(format)",
        "tooltip_field(format)",
        "FORMAT_DATE(format)",
        "PARSE_TIMESTAMP(format)",
    ] {
        assert!(formats.contains(taken), "{taken} in {formats:#?}");
    }
    // Other strings: a set, markup, and a column.
    for other in [
        "scale.type(value)",
        "labels(markup)",
        "tooltip_field(column)",
    ] {
        assert!(!formats.contains(other), "{other} in {formats:#?}");
    }
}

/// `RAND` is a number of chance of at least 0 and less than 1, which GoogleSQL's value does not
/// fix: each row has its own, and each run has others.
#[tokio::test]
async fn rand_is_a_new_number_of_chance_for_each_row_and_each_run() {
    let query = "FROM UNNEST(GENERATE_ARRAY(1, 8)) AS x |> SELECT RAND() AS r";
    let numbers = || async {
        let batches = pass::run(query).await.unwrap();
        let column = datafusion::arrow::compute::concat(
            &(batches.iter().map(|b| b.column(0).as_ref())).collect::<Vec<_>>(),
        )
        .unwrap();
        let column = (column.as_any())
            .downcast_ref::<datafusion::arrow::array::Float64Array>()
            .expect("FLOAT64")
            .clone();
        column.values().to_vec()
    };
    let first = numbers().await;
    assert_eq!(first.len(), 8);
    assert!(first.iter().all(|r| (0.0..1.0).contains(r)), "{first:?}");
    assert!(first.windows(2).any(|pair| pair[0] != pair[1]), "{first:?}");
    assert_ne!(first, numbers().await);
}

#[tokio::test]
async fn error_fails_only_for_the_rows_that_reach_it() {
    // Every row passes the condition, so no row reaches `ERROR`, and it takes the type INT64.
    assert_eq!(
        pass::rows("FROM UNNEST([1, 2]) AS x |> SELECT IF(x > -1, x, ERROR('no')) AS v").await,
        ["+---+", "+---+", "+---+", "| 1 |", "| 2 |", "| v |"],
    );
    // The same in a `CASE` of several branches, and with `ERROR` in the first branch of `IF`.
    for text in [
        "FROM UNNEST([0, 1]) AS x |> SELECT CASE WHEN x > 0 THEN x WHEN x = 0 THEN 0 ELSE ERROR('no') END AS v",
        "FROM UNNEST([0, 1]) AS x |> SELECT IF(x < 0, ERROR('no'), x) AS v",
    ] {
        assert_eq!(
            pass::rows(text).await,
            ["+---+", "+---+", "+---+", "| 0 |", "| 1 |", "| v |"],
            "{text}"
        );
    }
    // In a STRING branch, `ERROR` takes the type STRING.
    assert_eq!(
        pass::rows("FROM UNNEST([1]) AS x |> SELECT IF(x > 0, 'ok', ERROR('no')) AS v").await,
        ["+----+", "+----+", "+----+", "| ok |", "| v  |"],
    );
    // A query over zero rows doesn't fail.
    let text = "FROM UNNEST(ARRAY<INT64>[]) AS x |> SELECT ERROR('no') AS v";
    let batches = pass::run(text).await.expect(text);
    assert_eq!(
        batches.iter().map(|batch| batch.num_rows()).sum::<usize>(),
        0
    );
    // GoogleSQL's errors of these queries, from `execute_query`.
    let cases = [
        (
            "FROM UNNEST([1, -2]) AS x |> SELECT IF(x > -1, x, ERROR('no')) AS v",
            "no",
        ),
        (
            "FROM UNNEST([1]) AS x |> SELECT ERROR(CONCAT('bad ', CAST(x AS STRING))) AS v",
            "bad 1",
        ),
        (
            "FROM UNNEST([1]) AS x |> SELECT ERROR(CAST(NULL AS STRING)) AS v",
            "ERROR function called with NULL value",
        ),
    ];
    for (text, message) in cases {
        let errors = pass::run(text).await.expect_err(text);
        assert!(
            errors.iter().any(|error| error.contains(message)),
            "{text}: {errors:?}"
        );
    }
}

#[tokio::test]
async fn is_nan_takes_integers_and_nulls() {
    assert_eq!(
        pass::rows("FROM UNNEST([1]) AS x |> SELECT IS_NAN(x) AS a, IS_NAN(NULL) AS b").await,
        [
            "+-------+---+",
            "+-------+---+",
            "+-------+---+",
            "| a     | b |",
            "| false |   |"
        ],
    );
}

#[test]
fn standard_component_reference_lists_named_call_options() {
    let library = Library::shared();
    for (module, name, tool) in [
        ("avenger.controls", "fps", false),
        ("avenger.tools", "crosshair", true),
    ] {
        let entry = library
            .module(module)
            .unwrap()
            .functions
            .iter()
            .find(|f| f.name == format!("{module}.{name}"))
            .unwrap();
        for option in ["id", "classes", "orient"] {
            let present = !(tool && option == "orient");
            assert_eq!(
                entry.param_named(option).is_some(),
                present,
                "{name}.{option}"
            );
            assert_eq!(
                entry.forms[0]
                    .signature
                    .args
                    .iter()
                    .any(|arg| arg.param == option && arg.named_only),
                present
            );
        }
    }
}

#[test]
fn each_standard_module_analyzes_without_errors() {
    use avenger_sql::{analysis::MemberKind, library::standard::MODULES};
    for module in MODULES {
        let path = module.path.join(".");
        let parse = avenger_sql_syntax::parse_module(module.text);
        assert!(parse.ok(), "{path}: {:?}", parse.diagnostics());
        let analysis = module.analysis();
        assert!(
            analysis.diagnostics.is_empty(),
            "{path}: {:?}",
            analysis.diagnostics
        );
        // Standard modules hold functions, components (including tools), or types, and no constants.
        assert!(
            (analysis.members.iter()).all(|member| matches!(
                member.kind,
                MemberKind::Function | MemberKind::Component | MemberKind::Type
            )),
            "{path}"
        );
    }
}

#[test]
fn a_module_that_names_itself_under_avenger_reads_the_prelude() {
    // Only the standard library's own analysis of a standard module skips the prelude, and not
    // the text of a module whose `MODULE` statement writes a standard path.
    let text = "MODULE avenger.mine;\nCREATE PUBLIC FUNCTION top(v FLOAT64) OVER w AS (stack(v) OVER w);\n";
    let parse = avenger_sql_syntax::parse_module(text);
    let analysis = avenger_sql::analyze_module(
        &parse.syntax(),
        &pass::catalog(),
        &Library::new(),
        &Options::default(),
    );
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
}

#[test]
fn the_prelude_binds_each_name_once() {
    use avenger_sql::{
        catalog::module_exports,
        library::standard::{text, PRELUDE},
    };
    let prelude: Vec<String> = PRELUDE.iter().map(|name| name.to_string()).collect();
    let mut names: Vec<String> = (module_exports(&prelude, &text).into_iter())
        .map(|export| export.name.to_lowercase())
        .collect();
    assert!(names.contains(&"stack".to_string()), "{names:?}");
    let count = names.len();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), count, "{names:?}");
}

#[test]
fn each_public_prelude_function_has_its_entry_in_the_library() {
    // The library takes one function of each name, so its entries of the prelude's functions
    // share no name with its other functions.
    let library = Library::new();
    let stack = library.get("stack").expect("the entry of stack");
    assert_eq!(
        stack.summary,
        "Stacks numbers, and returns the bounds of the layer of each row, as for the segments of a stacked bar."
    );
    let params: Vec<&str> = stack.params.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(params, ["value", "offset"]);
    assert!(stack.params[1].doc.ends_with("When omitted, `'zero'`."));
    assert_eq!(stack.examples.len(), 1);
    let form = stack.forms[0].signature.render("stack");
    assert!(
        form.contains("offset: 'center' | 'normalize' | 'zero']"),
        "{form}"
    );
}

#[test]
fn a_prelude_modules_private_functions_stay_its_own() {
    // From a script.
    let errors = pass::errors("FROM UNNEST([1.0]) AS x |> SELECT running_sum(x) OVER () AS r");
    assert_eq!(
        errors,
        [(
            "Function not found: running_sum".to_string(),
            "running_sum".to_string()
        )]
    );
    let analysis = pass::analysis("FROM UNNEST([1.0]) AS x |> SELECT running_sum(x) OVER () AS r");
    assert_eq!(analysis.diagnostics[0].help, None);
    // From a module's function, whose module lists no function of the prelude.
    let text = "MODULE m;\nCREATE PUBLIC FUNCTION f(v FLOAT64) AS (v);\nCREATE PUBLIC FUNCTION g(v FLOAT64) AS (magnitude(v));\n";
    let parse = avenger_sql_syntax::parse_module(text);
    let analysis = avenger_sql::analyze_module(
        &parse.syntax(),
        &pass::catalog(),
        &Library::new(),
        &Options::default(),
    );
    let messages: Vec<(&str, Option<&str>)> = (analysis.diagnostics.iter())
        .map(|d| (d.message.as_str(), d.help.as_deref()))
        .collect();
    assert_eq!(messages, [("Function not found: magnitude", None)]);
    let members: Vec<&str> = analysis.members.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(members, ["f"]);
}

#[tokio::test]
async fn a_function_of_a_script_or_a_module_hides_a_prelude_function_of_its_name() {
    let script = "CREATE FUNCTION stack(v FLOAT64) OVER w AS (STRUCT(v AS start, v AS `end`));
FROM UNNEST([2.0]) AS x |> EXTEND stack(x) OVER () AS s |> SELECT s.start";
    assert!(
        pass::errors(script).is_empty(),
        "{:?}",
        pass::errors(script)
    );
    assert!(pass::rows(script).await.contains(&"| 2.0   |".to_string()));
    let catalog = pass::catalog().with_module(
        &["layers"],
        "MODULE layers;\nCREATE PUBLIC FUNCTION stack(v FLOAT64) AS (v * 10);\nCREATE PUBLIC FUNCTION f(v FLOAT64) AS (stack(v));\n",
    );
    let script = "IMPORT MODULE layers; FROM one |> SELECT layers.f(2) AS v";
    let rows = pass::run_in(&pass::session(), &catalog, script).await;
    let batches = rows.unwrap_or_else(|errors| panic!("{errors:?}"));
    let text = datafusion::arrow::util::pretty::pretty_format_batches(&batches)
        .unwrap()
        .to_string();
    assert!(text.contains("20.0"), "{text}");
}

#[tokio::test]
async fn a_prelude_body_reads_its_own_functions_and_not_a_scripts() {
    let query = "FROM UNNEST([STRUCT(1 AS s, 1.0 AS v), STRUCT(2, -2.0), STRUCT(3, 3.0)]) |> SELECT * \
                 |> EXTEND stack(v, offset => 'center') OVER (ORDER BY s) AS a, stack(v) OVER (ORDER BY s) AS b \
                 |> SELECT s, a.start, a.end, b.start, b.end";
    let script = format!(
        "CREATE FUNCTION magnitude(v FLOAT64) AS (100.0);
CREATE FUNCTION running_sum(x FLOAT64) OVER w AS (SUM(x) OVER (w ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) * 0);
CREATE FUNCTION zero_end(v FLOAT64) OVER w AS (SUM(v) OVER (w ROWS BETWEEN UNBOUNDED PRECEDING AND UNBOUNDED FOLLOWING) * 0);
CREATE FUNCTION abs(v FLOAT64) AS (v * 100);
{query}"
    );
    assert!(
        pass::errors(&script).is_empty(),
        "{:?}",
        pass::errors(&script)
    );
    assert_eq!(pass::rows(&script).await, pass::rows(query).await);
}

/// The rows of `text`, sorted as [`pass::rows`] sorts them, with the modules of `catalog`.
async fn rows_in(catalog: &avenger_sql::catalog::MemoryCatalog, text: &str) -> Vec<String> {
    let batches = pass::run_in(&pass::session(), catalog, text)
        .await
        .unwrap_or_else(|errors| panic!("{text}: {errors:?}"));
    let table = datafusion::arrow::util::pretty::pretty_format_batches(&batches)
        .unwrap()
        .to_string();
    let mut lines: Vec<String> = table.lines().map(String::from).collect();
    lines.sort();
    lines
}

#[tokio::test]
async fn a_standard_module_is_imported_by_its_path_as_a_project_module_is() {
    let query = "FROM UNNEST([STRUCT(1 AS s, 1.0 AS v), STRUCT(2, 2.0)]) |> SELECT * |> EXTEND";
    let expected = pass::rows(&format!(
        "{query} stack(v) OVER (ORDER BY s) AS a |> SELECT s, a.end"
    ))
    .await;
    let catalog = pass::catalog();
    for script in [
        format!("IMPORT MODULE avenger.stack; {query} stack.stack(v) OVER (ORDER BY s) AS a |> SELECT s, a.end"),
        format!("IMPORT MODULE avenger.stack AS layers; {query} layers.stack(v) OVER (ORDER BY s) AS a |> SELECT s, a.end"),
        format!("IMPORT MODULE avenger.stack.stack AS piles; {query} piles(v) OVER (ORDER BY s) AS a |> SELECT s, a.end"),
        format!("IMPORT MODULE avenger.stack.*; {query} stack(v) OVER (ORDER BY s) AS a |> SELECT s, a.end"),
    ] {
        assert_eq!(rows_in(&catalog, &script).await, expected, "{script}");
    }
}

#[test]
fn the_box_plot_is_reached_by_an_import_of_its_module() {
    let query = "FROM penguins |> AGGREGATE";
    for script in [
        format!("IMPORT MODULE avenger.distribution.*; {query} mark_boxplot(species, body_mass_g) AS chart"),
        format!("IMPORT MODULE avenger.distribution; {query} distribution.mark_boxplot(species, body_mass_g) AS chart"),
    ] {
        assert_eq!(pass::errors(&script), Vec::new(), "{script}");
    }
    // The prelude does not bind it.
    let errors = pass::errors(&format!(
        "{query} mark_boxplot(species, body_mass_g) AS chart"
    ));
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].0.contains("mark_boxplot"), "{errors:?}");
    assert_eq!(errors[0].1, "mark_boxplot");
}

#[tokio::test]
async fn an_import_of_all_of_a_modules_items_hides_a_name_of_the_prelude() {
    let catalog = pass::catalog().with_module(
        &["layers"],
        "MODULE layers;\nCREATE PUBLIC FUNCTION stack(v FLOAT64) AS (v * 10);\n",
    );
    let rows = rows_in(
        &catalog,
        "IMPORT MODULE layers.*; FROM one |> SELECT stack(2) AS v",
    )
    .await;
    assert!(rows.contains(&"| 20.0 |".to_string()), "{rows:?}");
}

#[tokio::test]
async fn a_project_module_reads_the_prelude() {
    let catalog = pass::catalog().with_module(
        &["bars"],
        "MODULE bars;\nCREATE PUBLIC FUNCTION top(v FLOAT64) OVER w AS (stack(v) OVER w);\n",
    );
    let script =
        "IMPORT MODULE bars; FROM UNNEST([STRUCT(1 AS s, 1.0 AS v), STRUCT(2, 2.0)]) |> SELECT * \
                  |> EXTEND bars.top(v) OVER (ORDER BY s) AS a |> SELECT s, a.end";
    let rows = rows_in(&catalog, script).await;
    assert!(rows.contains(&"| 2 | 3.0 |".to_string()), "{rows:?}");
}

#[test]
fn a_path_that_starts_with_avenger_reads_only_the_standard_library() {
    let catalog = pass::catalog().with_module(
        &["avenger", "mine"],
        "MODULE avenger.mine;\nCREATE PUBLIC FUNCTION f() AS (1);\n",
    );
    let analysis = pass::analysis_in(
        &catalog,
        "IMPORT MODULE avenger.mine; FROM one |> SELECT mine.f() AS v",
    );
    assert_eq!(
        analysis.diagnostics[0].message,
        "Module not found: avenger.mine"
    );
    // The standard modules' own names stay out of a script's model.
    let text = "FROM UNNEST([1.0]) AS v |> EXTEND stack(v) OVER (ORDER BY v) AS a";
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    for name in &analysis.model.names {
        assert!(usize::from(name.range.end()) <= text.len(), "{name:?}");
    }
}

#[tokio::test]
async fn trig_domains_and_ieee_limits() {
    use datafusion::arrow::array::Array;
    for op in [
        "ASIN(2)",
        "ACOS(-2)",
        "ACOSH(0)",
        "ATANH(1)",
        "CSC(0)",
        "COT(0)",
        "CSCH(0)",
        "COTH(0)",
        "COSH(1000)",
        "SINH(1000)",
    ] {
        assert!(pass::value(op).await.is_err(), "{op}");
        assert!(
            pass::value(&format!("SAFE.{op}")).await.unwrap().is_null(0),
            "{op}"
        );
    }
    for x in [-1.0_f64, -0., 0., 1.] {
        for y in [-1.0_f64, -0., 0., 1.] {
            let array = pass::value(&format!("ATAN2({y:?}, {x:?})")).await.unwrap();
            let found = array
                .as_any()
                .downcast_ref::<datafusion::arrow::array::Float64Array>()
                .unwrap()
                .value(0);
            assert_eq!(found.to_bits(), y.atan2(x).to_bits(), "{x} {y}");
        }
    }
    for op in [
        "SAFE.ASIN(CAST('+inf' AS FLOAT64))",
        "ASIN(CAST('+inf' AS FLOAT64))",
        "ACOSH(CAST('-inf' AS FLOAT64))",
        "COT(CAST('NaN' AS FLOAT64))",
        "SIN(CAST('-inf' AS FLOAT64))",
        "ATANH(CAST('NaN' AS FLOAT64))",
    ] {
        let a = pass::value(op).await.unwrap();
        assert!(
            a.as_any()
                .downcast_ref::<datafusion::arrow::array::Float64Array>()
                .unwrap()
                .value(0)
                .is_nan(),
            "{op}"
        );
    }
}

#[tokio::test]
async fn uuids_are_v4_and_fresh_until_materialized() {
    let q = "FROM t |> SELECT GENERATE_UUID() AS a, SAFE.GENERATE_UUID() AS b";
    let valid =
        regex::Regex::new("^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$")
            .unwrap();
    let mut seen = std::collections::HashSet::new();
    for _ in 0..2 {
        for batch in pass::run(q).await.unwrap() {
            for col in batch.columns() {
                for row in 0..batch.num_rows() {
                    let s = pass::values::cell(col, row);
                    assert!(valid.is_match(&s), "{s}");
                    assert!(seen.insert(s));
                }
            }
        }
    }
    assert_eq!(seen.len(), 12);
    let text=pass::table_text("CREATE TABLE ids AS (FROM t |> SELECT x, GENERATE_UUID() AS id); FROM ids AS a JOIN ids AS b ON a.id=b.id |> AGGREGATE COUNT(*) AS n").await;
    assert!(text.contains("| 3 |"), "{text}");
}

#[tokio::test]
async fn guarded_trig_uses_one_draw_for_both_the_check_and_the_value() {
    // Each input is either valid or out of range. A guard evaluated on a
    // different draw would let NaN through on about a quarter of the rows.
    let sql = "FROM UNNEST(GENERATE_ARRAY(1, 200)) AS n
        |> SELECT SAFE.ASIN(RAND() * 2) AS angle
        |> WHERE IS_NAN(angle)";
    let rows = pass::run(sql).await.unwrap();
    assert!(rows.iter().all(|batch| batch.num_rows() == 0));
}

#[tokio::test]
async fn standard_module_public_types_reference_and_imports() {
    use avenger_sql::library::standard;

    let src = r#"
        MODULE avenger.sample;
        CREATE PRIVATE TYPE Hidden AS INT64;
        CREATE PUBLIC TYPE Mode AS 'fast' | 'slow'
          OPTIONS (description = 'Execution mode.');
        CREATE PUBLIC TYPE Box<T> AS STRUCT<value T>
          OPTIONS (description = 'Wrapped value.');
        CREATE PUBLIC TYPE Action AS STRUCT<kind 'inc', n INT64> | STRUCT<kind 'reset'>;
    "#;
    let types = standard::module_types("avenger.sample", src);
    assert_eq!(types.len(), 3, "{types:?}");
    assert_eq!(types[0].short_name, "Mode");
    assert_eq!(types[0].name, "avenger.sample.Mode");
    assert_eq!(types[0].description, "Execution mode.");
    assert!(types[0]
        .field
        .as_ref()
        .is_some_and(avenger_sql::types::is_enum));
    assert_eq!(types[1].short_name, "Box");
    assert_eq!(types[1].parameters, "<T>");
    assert!(types[1].field.is_none());
    assert_eq!(types[2].short_name, "Action");
    assert!(types[2]
        .field
        .as_ref()
        .is_some_and(avenger_sql::types::is_union));

    // End-to-end PUBLIC TYPE re-export via IMPORT PUBLIC MODULE works across DECLARE, CAST, IS, NEW.
    let catalog = pass::catalog()
        .with_module(
            &["types_mod"],
            r#"
                MODULE types_mod;
                CREATE PUBLIC TYPE Mode AS 'fast' | 'slow';
                CREATE PUBLIC TYPE Action AS STRUCT<kind 'inc', n INT64> | STRUCT<kind 'reset'>;
            "#,
        )
        .with_module(
            &["reexport"],
            r#"
                MODULE reexport;
                IMPORT PUBLIC MODULE types_mod.Mode;
                IMPORT PUBLIC MODULE types_mod.Action;
            "#,
        );
    let rows = rows_in(
        &catalog,
        r#"
            IMPORT MODULE reexport.*;
            DECLARE m Mode DEFAULT CAST('fast' AS Mode);
            DECLARE a Action DEFAULT NEW Action { kind: 'inc', n: 3 };
            FROM one |> SELECT m AS mode, a IS STRUCT<kind 'inc', n INT64> AS is_inc, IF(a IS STRUCT<kind 'inc', n INT64>, a.n, NULL) AS n
        "#,
    )
    .await;
    assert!(
        rows.iter()
            .any(|r| r.contains("fast") && r.contains("true") && r.contains("3")),
        "{rows:?}"
    );
}
