use avenger_sql_syntax::{format::format, parse, parse_module, Role, SyntaxKind as K};

#[test]
fn stream_forms_are_lossless_and_format_stably() {
    for sql in [
        "create /* private */ stream `key presses` as (from avenger.events |> where type='key_press');",
        "CREATE STREAM key_presses AS FROM avenger.events |> WHERE type = 'key_press';",
        "CREATE STREAM actions (delta INT64, reset BOOL OPTIONS (description = 'reset counter'));",
        "CREATE STREAM x AS (FROM STREAM_MERGE(a, b) |> MATCH_RECOGNIZE (MEASURES FIRST(a.x) AS x PATTERN (a b) DEFINE a AS down, b AS up));",
        "CREATE STREAM scrub AS (FROM pointer |> MATCH_RECOGNIZE (MEASURES CLASSIFIER() AS phase, ALL ROWS PER MATCH PATTERN (a b*) DEFINE a AS down, b AS moving));",
        "CREATE STREAM hover AS (FROM pointer |> MATCH_RECOGNIZE (ALL ROWS PER MATCH PATTERN (a) DEFINE a AS x IS DISTINCT FROM PREV(x)));",
        "CREATE TOOL foo(OUT clicks STREAM (delta INT64) DEFAULT NULL) BEGIN CREATE STREAM x AS (FROM avenger.events); INSERT INTO clicks FROM STREAM_NEW(x) |> SELECT 1 AS delta; FROM t; END;",
        "CREATE COMPONENT foo(OUT out_s STREAM (v INT64), IN samples STREAM (value FLOAT64) DEFAULT NULL) BEGIN CREATE STREAM x (v INT64); INSERT INTO out_s (v) OPTIONS (every = 100) VALUES (1), (2); INSERT x (FROM STREAM_NEW(samples) |> SELECT 1); FROM t; END;",
        "DECLARE bins INT64 DEFAULT 20 WITH STREAM;",
        "DECLARE bins INT64 WITH STREAM;",
        "DECLARE title STRING OPTIONS (description = 'Chart title') DEFAULT 'Orders' WITH STREAM REDUCE (cur, next) -> IF(TRIM(next) != '', TRIM(next), cur);",
        "FROM event.stream |> SELECT event, stream, per, match, classifier, insert, reduce, values;",
        "SET n = (FROM STREAM_NEW(s) |> AGGREGATE COUNT(*));",
        "SET total = STREAM_REDUCE(actions, avenger.previous.total, (n, a) -> n + a.delta);",
        "FROM t |> MATCH_RECOGNIZE (PARTITION BY k, ORDER BY seq, MEASURES MAX(x) AS n, AFTER MATCH SKIP TO NEXT ROW PATTERN (a) DEFINE a AS TRUE OPTIONS (use_longest_match=TRUE));"
    ] {
        let parsed = parse(sql);
        assert!(parsed.diagnostics().is_empty(), "{sql}: {:?}", parsed.diagnostics());
        assert_eq!(parsed.syntax().text().to_string(), sql);
        let formatted = format(sql, Role::Script);
        assert!(parse(&formatted).diagnostics().is_empty(), "{formatted}: {:?}", parse(&formatted).diagnostics());
        assert_eq!(format(&formatted, Role::Script), formatted);
    }
}

#[test]
fn insert_column_list_vs_parenthesized_query_lookahead() {
    let col_list = parse("INSERT INTO s (a, b) VALUES (1, 2);");
    assert!(col_list.ok(), "{:?}", col_list.diagnostics());
    assert!(col_list
        .syntax()
        .descendants()
        .any(|n| n.kind() == K::NAME_LIST));
    assert!(col_list
        .syntax()
        .descendants()
        .any(|n| n.kind() == K::VALUES_CLAUSE));

    let col_list_query = parse("INSERT INTO s (a) FROM STREAM_NEW(src) |> SELECT 1;");
    assert!(col_list_query.ok(), "{:?}", col_list_query.diagnostics());
    assert!(col_list_query
        .syntax()
        .descendants()
        .any(|n| n.kind() == K::NAME_LIST));
    assert!(col_list_query
        .syntax()
        .descendants()
        .any(|n| n.kind() == K::QUERY));

    let paren_query = parse("INSERT INTO s (FROM STREAM_NEW(src) |> SELECT 1);");
    assert!(paren_query.ok(), "{:?}", paren_query.diagnostics());
    assert!(!paren_query
        .syntax()
        .descendants()
        .any(|n| n.kind() == K::NAME_LIST));
    assert!(paren_query
        .syntax()
        .descendants()
        .any(|n| n.kind() == K::PAREN_QUERY));

    let col_list_opts = parse("INSERT INTO s (a) OPTIONS (every = 100) VALUES (1);");
    assert!(col_list_opts.ok(), "{:?}", col_list_opts.diagnostics());
    assert!(col_list_opts
        .syntax()
        .descendants()
        .any(|n| n.kind() == K::NAME_LIST));
    assert!(col_list_opts
        .syntax()
        .descendants()
        .any(|n| n.kind() == K::OPTIONS));
}

#[test]
fn invalid_stream_and_insert_forms_are_rejected() {
    let input = "CREATE STREAM x AS (FROM t |> MATCH_RECOGNIZE (PARTITION BY k, ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE))";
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
    assert!(!parse_module("MODULE foo; CREATE STREAM x AS (FROM t);")
        .diagnostics()
        .is_empty());
    assert!(!parse_module("MODULE foo; CREATE STREAM x (a INT64);")
        .diagnostics()
        .is_empty());
    assert!(!parse_module("MODULE foo; INSERT INTO x VALUES (1);")
        .diagnostics()
        .is_empty());
    for before in [
        "CREATE STREAM",
        "CREATE STREAM x",
        "CREATE STREAM x ()",
        "CREATE STREAM x (a INT64 NOT NULL)",
        "CREATE STREAM x (a INT64) AS (FROM t)",
        "CREATE OR REPLACE STREAM x (a INT64)",
        "CREATE STREAM IF NOT EXISTS x (a INT64)",
        "CREATE PUBLIC STREAM x AS (FROM t)",
        "CREATE TEMP STREAM x (a INT64)",
        "CREATE STREAM x AS (FROM t",
        "CREATE STREAM x.y AS (FROM t)",
        "DECLARE a, b INT64 DEFAULT 0 WITH STREAM",
        "DECLARE sel SELECTION WITH STREAM",
        "CREATE COMPONENT c(INOUT s STREAM (a INT64)) BEGIN FROM t; END",
        "CREATE COMPONENT c(IN s STREAM (a INT64) NOT AGGREGATE) BEGIN FROM t; END",
        "CREATE COMPONENT c(OUT s STREAM (a INT64 NOT NULL)) BEGIN FROM t; END",
        "CREATE FUNCTION f(s STREAM (a INT64)) AS (1)",
        "INSERT INTO a.b VALUES (1)",
        "INSERT INTO s VALUES ()",
    ] {
        let parsed = parse(&format!("{before}; FROM next_table"));
        assert!(
            !parsed.diagnostics().is_empty(),
            "expected error for: {before}"
        );
        assert!(
            parsed
                .syntax()
                .descendants()
                .any(|n| n.kind() == K::QUERY && n.text() == "FROM next_table"),
            "failed recovery for: {before}"
        );
    }
}
