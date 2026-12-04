//! The pipe `IF`: the forms that the syntax reads, which the analysis does not run yet.

mod pass;

#[test]
fn a_pipe_if_is_not_run_yet() {
    for text in [
        "FROM t |> IF @n > 1 THEN (|> WHERE x > 1) ELSE ()",
        "FROM t |> IF TRUE THEN () ELSEIF FALSE THEN (|> LIMIT 1) ELSE () |> SELECT x",
        "FROM t |> IF x > 1 THEN () ELSE (|> IF TRUE THEN () ELSE ())",
    ] {
        let errors = pass::errors(text);
        assert_eq!(
            errors,
            [(
                "avenger-sql runs no pipe IF yet".to_string(),
                "IF".to_string()
            )],
            "{text}"
        );
    }
}
