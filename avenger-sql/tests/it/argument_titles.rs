//! The errors of the channel functions in the arguments of the calls of SQL functions, each at
//! its place.

use crate::pass;

/// The one error of `text`: its message, and the text at it.
fn error(text: &str) -> (String, String) {
    let errors = pass::errors(text);
    assert_eq!(errors.len(), 1, "{text}: {errors:?}");
    errors.into_iter().next().unwrap()
}

/// A script of the function `f(k, v)`, whose body is `body`, and the query `query`.
fn script(body: &str, query: &str) -> String {
    format!("CREATE AGGREGATE FUNCTION f(k ANY TYPE, v FLOAT64) AS (({body}));\n{query}")
}

const DOTS: &str = "FROM GROUP ROWS |> AGGREGATE mark_symbol(x => k, y => v)";

#[test]
fn argument_title_rejects_row_dependent_titles_at_the_option() {
    for (state, label) in [
        ("", "ARGUMENT_TITLE(v)"),
        (
            "DECLARE caption STRING; SET caption = ARGUMENT_TITLE(v);",
            "caption",
        ),
        (
            "DECLARE caption STRING DEFAULT ARGUMENT_TITLE(v);",
            "caption",
        ),
    ] {
        let sql = format!(
            "CREATE COMPONENT badge(v INT64) BEGIN
            {state}
            FROM one_row |> SELECT text_box({label}) AS chart;
            END;
            FROM t |> AGGREGATE badge(x(x, title => UPPER(s))) AS chart"
        );
        let (message, found) = error(&sql);
        assert!(
            message.contains("title") && message.contains("row"),
            "{message}"
        );
        assert_eq!(found, "title => UPPER(s)");
    }
}

#[test]
fn an_argument_takes_no_datum_or_value() {
    for (marker, at) in [("datum", "datum(1.0)"), ("value", "y(value(1.0))")] {
        let text = script(DOTS, &format!("FROM t |> AGGREGATE f(s, {at}) AS chart"));
        let (message, found) = error(&text);
        assert!(message.contains(&format!("`{marker}(...)`")), "{message}");
        assert_eq!(found, at);
    }
}

#[test]
fn an_argument_takes_no_option_that_places_a_value_in_a_band() {
    for option in [
        "band_position => 0.5",
        "band_level => 1",
        "selection_field => 'v'",
    ] {
        let text = script(
            DOTS,
            &format!("FROM t |> AGGREGATE f(s, y(CAST(x AS FLOAT64), {option})) AS chart"),
        );
        let (message, found) = error(&text);
        assert!(message.contains("only a mark's channel takes"), "{message}");
        assert_eq!(found, option);
    }
}

#[test]
fn an_option_that_a_channel_does_not_take_is_an_error_at_the_argument() {
    // The body shows the value on `color` and on `y`: `color` takes no axis.
    let body = "FROM GROUP ROWS |> AGGREGATE mark_symbol(x => k, y => v, color => v)";
    let argument = "y(CAST(x AS FLOAT64), axis => axis(grid => TRUE))";
    let text = script(
        body,
        &format!("FROM t |> AGGREGATE f(s, {argument}) AS chart"),
    );
    let (message, found) = error(&text);
    assert!(
        message.contains("`axis`") && message.contains("`color`"),
        "{message}"
    );
    assert_eq!(found, argument);
    // The partner of a channel takes nothing and gives no error.
    let body = "FROM GROUP ROWS |> AGGREGATE mark_rule(x => k, y => MIN(v), y2 => MAX(v))";
    let text = script(
        body,
        "FROM t |> AGGREGATE f(s, y(CAST(x AS FLOAT64), scale => scale(zero => FALSE))) AS chart",
    );
    assert_eq!(pass::errors(&text), Vec::new());
}

#[test]
fn options_that_no_channel_takes_are_an_error_at_the_options() {
    let body = "FROM GROUP ROWS |> AGGREGATE mark_bar(x => k, y => SUM(v))";
    let text = script(
        body,
        "FROM t |> AGGREGATE f(s, y(CAST(x AS FLOAT64), scale => scale(zero => FALSE))) AS chart",
    );
    let (message, found) = error(&text);
    assert!(message.contains("`scale`"), "{message}");
    assert_eq!(found, "scale => scale(zero => FALSE)");
    // A call that a mark titles by its argument takes the title and not the options.
    let text = script(
        "FROM GROUP ROWS |> AGGREGATE mark_bar(x => bin(v), y => COUNT(*))",
        "FROM t |> AGGREGATE f(s, x(CAST(x AS FLOAT64), scale => scale(zero => FALSE))) AS chart",
    );
    let (message, found) = error(&text);
    assert!(message.contains("`scale`"), "{message}");
    assert_eq!(found, "scale => scale(zero => FALSE)");
    // The options of an argument of a call in an argument are the inner call's, which reports
    // them once.
    let text = format!(
        "CREATE FUNCTION g(v FLOAT64) AS (v * 2);\n{}",
        script(
            "FROM GROUP ROWS |> AGGREGATE mark_symbol(x => k, y => v)",
            "FROM t |> AGGREGATE f(s, g(y(CAST(x AS FLOAT64), scale => scale(zero => FALSE)))) AS chart",
        )
    );
    let (message, found) = error(&text);
    assert!(message.contains("body of g"), "{message}");
    assert_eq!(found, "scale => scale(zero => FALSE)");
    // A title alone has no destination to miss.
    let text = script(
        body,
        "FROM t |> AGGREGATE f(s, y(CAST(x AS FLOAT64), title => 'X')) AS chart",
    );
    assert_eq!(pass::errors(&text), Vec::new());
}

#[test]
fn a_null_argument_takes_no_options() {
    let text = script(
        DOTS,
        "FROM t |> AGGREGATE f(s, y(NULL, title => 'X', scale => scale(zero => FALSE))) AS chart",
    );
    let (message, found) = error(&text);
    assert!(message.contains("`NULL` argument"), "{message}");
    assert_eq!(found, "title => 'X', scale => scale(zero => FALSE)");
}

#[test]
fn a_channel_function_in_an_argument_of_a_function_of_the_library_is_an_error() {
    let (message, found) = error("FROM t |> SELECT ABS(y(x)) AS a");
    assert!(
        message.contains("sets the channel `y` of a mark"),
        "{message}"
    );
    assert_eq!(found, "y");
}

#[test]
fn a_function_of_the_script_hides_a_channel_function_in_an_argument() {
    let text = "CREATE FUNCTION size(x INT64) AS (x * 2);
CREATE FUNCTION twice(x INT64) AS (x * 2);
FROM t |> SELECT twice(size(x)) AS a";
    assert_eq!(pass::errors(text), Vec::new());
}

/// A table of `t` whose column `v` takes the options `options`.
fn table(options: &str) -> String {
    format!(
        "CREATE TABLE p (s STRING, v FLOAT64 OPTIONS ({options})) AS (FROM t |> SELECT s, CAST(x AS FLOAT64));"
    )
}

#[test]
fn an_option_of_a_column_that_no_channel_takes_is_no_error() {
    // The argument's value carries the column's legend, which `y` does not take.
    let text = format!(
        "{}\n{}",
        table("legend = legend(orient => 'bottom')"),
        script(DOTS, "FROM p |> AGGREGATE f(s, v) AS chart")
    );
    assert_eq!(pass::errors(&text), Vec::new());
    // The argument's own option that `color` does not take is an error, and the column's is not.
    let body = "FROM GROUP ROWS |> AGGREGATE mark_symbol(x => k, y => v, color => v)";
    let argument = "y(v, axis => axis(grid => TRUE))";
    let text = format!(
        "{}\n{}",
        table("legend = legend(orient => 'bottom')"),
        script(
            body,
            &format!("FROM p |> AGGREGATE f(s, {argument}) AS chart")
        )
    );
    let (message, found) = error(&text);
    assert!(
        message.contains("`axis`") && !message.contains("`legend`"),
        "{message}"
    );
    assert_eq!(found, argument);
}

#[test]
fn an_option_of_a_column_is_a_constant() {
    let text = format!(
        "DECLARE kind STRING DEFAULT 'log';\n{}",
        table("scale = scale(type => kind)")
    );
    let (message, found) = error(&text);
    assert!(
        message.contains("`scale`") && message.contains("constant"),
        "{message}"
    );
    assert_eq!(found, "scale(type => kind)");
}
