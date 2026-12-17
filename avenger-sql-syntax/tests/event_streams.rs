use avenger_sql_syntax::{format::format, parse, parse_module, Role, SyntaxKind as K};

#[test]
fn stream_forms_are_lossless_and_format_stably() {
    for sql in [
        "create event /* private */ stream `key presses` as (from avenger.events |> where type='key_press');",
        "CREATE EVENT STREAM x AS (FROM MERGE_EVENTS(a, b) |> MATCH_RECOGNIZE (MEASURES FIRST(a.x) AS x PATTERN (a b) DEFINE a AS down, b AS up));",
        "CREATE EVENT STREAM scrub AS (FROM pointer |> MATCH_RECOGNIZE (MEASURES CLASSIFIER() AS phase, ALL ROWS PER MATCH PATTERN (a b*) DEFINE a AS down, b AS moving));",
        "CREATE EVENT STREAM hover AS (FROM pointer |> MATCH_RECOGNIZE (ALL ROWS PER MATCH PATTERN (a) DEFINE a AS x IS DISTINCT FROM PREV(x)));",
        "CREATE TOOL foo() BEGIN CREATE EVENT STREAM x AS (FROM avenger.events); FROM t; END;",
        "CREATE COMPONENT foo() BEGIN CREATE EVENT STREAM x AS (FROM avenger.events); FROM t; END;",
        "FROM event.stream |> SELECT event, stream, per, match, classifier;",
        "SET n = (FROM NEW_EVENTS(s) |> AGGREGATE COUNT(*));",
        "FROM t |> MATCH_RECOGNIZE (PARTITION BY k, ORDER BY seq, MEASURES MAX(x) AS n, AFTER MATCH SKIP TO NEXT ROW PATTERN (a) DEFINE a AS TRUE OPTIONS (use_longest_match=TRUE));"
    ] {
        let parsed = parse(sql);
        assert!(parsed.diagnostics().is_empty(), "{sql}: {:?}",parsed.diagnostics());
        assert_eq!(parsed.syntax().text().to_string(),sql);
        let formatted=format(sql, Role::Script);
        assert!(parse(&formatted).diagnostics().is_empty(),"{formatted}");
        assert_eq!(format(&formatted,Role::Script),formatted);
    }
}

#[test]
fn invalid_clauses_retain_separate_ranges() {
    let input="CREATE EVENT STREAM x AS (FROM t |> MATCH_RECOGNIZE (PARTITION BY k, ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE))";
    for clause in ["PARTITION BY k,", "ORDER BY seq,"] {
        let tree = parse(&input.replace("PARTITION BY k,", clause));
        assert!(tree.diagnostics().is_empty(), "{:?}", tree.diagnostics());
        assert!(tree
            .syntax()
            .descendants()
            .any(|n| n.kind() == K::ALL_ROWS_PER_MATCH && n.text() == "ALL ROWS PER MATCH"));
    }
    assert!(!parse(&input.replace("ALL ROWS PER MATCH", ""))
        .diagnostics()
        .is_empty());
    assert!(
        !parse_module("MODULE foo; CREATE EVENT STREAM x AS (FROM t);")
            .diagnostics()
            .is_empty()
    );
    for before in [
        "CREATE EVENT STREAM",
        "CREATE EVENT STREAM x AS FROM t",
        "CREATE PUBLIC EVENT STREAM x AS (FROM t)",
        "CREATE EVENT STREAM x AS (FROM t",
        "CREATE EVENT STREAM x.y AS (FROM t)",
    ] {
        let parsed = parse(&format!("{before}; FROM next_table"));
        assert!(!parsed.diagnostics().is_empty(), "{before}");
        assert!(
            parsed
                .syntax()
                .descendants()
                .any(|n| n.kind() == K::QUERY && n.text() == "FROM next_table"),
            "{before}"
        );
    }
}
