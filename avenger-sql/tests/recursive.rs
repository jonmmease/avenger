//! Recursive queries: the forms that the syntax reads, which the analysis does not run yet.

mod pass;

use avenger_sql::{analysis::Options, analyze_data, library::Library};
use avenger_sql_syntax::parse_data;

#[test]
fn the_recursive_forms_of_a_script_are_not_run_yet() {
    for (text, at) in [
        (
            "FROM t |> RECURSIVE UNION ALL (|> WHERE x < 3 |> SELECT x + 1 AS x)",
            "RECURSIVE",
        ),
        (
            "FROM t |> RECURSIVE UNION DISTINCT WITH DEPTH MAX 2 (FROM r |> WHERE x < 3) AS r",
            "RECURSIVE",
        ),
        (
            "FROM t |> WITH RECURSIVE r AS (FROM u |> UNION ALL (FROM r)) |> JOIN r ON TRUE",
            "RECURSIVE",
        ),
        (
            "FROM t |> WITH r AS (FROM u) WITH DEPTH |> JOIN r ON TRUE",
            "WITH DEPTH",
        ),
    ] {
        let errors = pass::errors(text);
        assert_eq!(
            errors,
            [(
                "avenger-sql runs no recursive queries yet".to_string(),
                at.to_string()
            )],
            "{text}"
        );
    }
}

#[test]
fn a_recursive_view_is_not_run_yet() {
    let text = "CREATE RECURSIVE VIEW r AS FROM t |> UNION ALL (FROM r)";
    let parse = parse_data(text);
    assert!(parse.ok(), "{:?}", parse.diagnostics());
    let analysis = analyze_data(
        &parse.syntax(),
        &pass::catalog(),
        &Library::new(),
        &Options::default(),
    );
    let errors: Vec<(&str, &str)> = (analysis.diagnostics.iter())
        .map(|diagnostic| (&text[diagnostic.range], diagnostic.message.as_str()))
        .collect();
    assert_eq!(
        errors,
        [("RECURSIVE", "avenger-sql runs no recursive queries yet")]
    );
}
