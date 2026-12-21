mod pass;

const START: &str = "
DECLARE n INT64 DEFAULT 0;
CREATE EVENT STREAM presses AS (
    FROM avenger.events |> WHERE type = 'key_press' |> SELECT key, seq AS source_seq
);
CREATE EVENT STREAM keys AS (FROM presses |> SELECT key);
";

#[test]
fn resolve_earlier_streams_and_typed_readers() {
    for body in [
        "FROM presses |> SELECT seq",
        "FROM presses |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE)",
        "FROM presses |> SELECT key, 123 AS `$prev0` |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (a) DEFINE a AS key=PREV(key))",
        "FROM presses |> SELECT key, 123 AS `$prev0_2` |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (a) DEFINE a AS key=PREV(key, 2))",
        "FROM presses |> SELECT key |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (a) DEFINE a AS key=PREV(key, 1) AND key=PREV(key, 3))",
        "FROM presses |> SELECT key |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (a) DEFINE a AS key=PREV(key, 16))",
        "FROM presses |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (press (move | wheel)* release?) DEFINE press AS key='a', move AS key='b', wheel AS key='c', release AS key='d')",
        "FROM presses |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN ((press | touch) move* release?) DEFINE press AS key='a', touch AS key='b', move AS key='c', release AS key='d')",
        "FROM presses |> MATCH_RECOGNIZE(MEASURES (key).FIRST() AS phase PATTERN (a) DEFINE a AS TRUE)",
        "FROM keys |> SELECT *",
        "FROM MERGE_EVENTS(keys,presses) |> SELECT source_seq, key",
        "FROM avenger.events |> SELECT type, seq",
    ] {
        let sql = format!(
            "{START} CREATE EVENT STREAM actions AS ({body});
            SET n = (FROM NEW_EVENTS(actions) |> AGGREGATE COUNT(seq));"
        );
        let diagnostics = pass::analysis(&sql).diagnostics;
        assert!(diagnostics.is_empty(), "{body}: {diagnostics:?}");
    }
}

#[test]
fn reject_invalid_sources_and_operations() {
    for (body, expected) in [
        ("FROM actions", "earlier event stream"),
        ("FROM NEW_EVENTS(keys)", "Start a stream"),
        ("FROM MERGE_EVENTS(keys)", "at least two"),
        ("FROM MERGE_EVENTS(keys,keys)", "only once"),
        ("FROM presses |> ORDER BY seq", "supports WHERE"),
        ("FROM presses |> SELECT 5 AS seq", "assigns its own seq"),
        ("FROM presses |> SELECT 5 AS seq |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE)", "assigns its own seq"),
        ("FROM presses |> MATCH_RECOGNIZE(MEASURES FIRST(key) AS seq PATTERN (a) DEFINE a AS TRUE)", "assigns its own seq"),
        ("FROM presses |> MATCH_RECOGNIZE(MEASURES (key).UPPER() AS phase ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE)", "Omit MEASURES"),
        ("FROM presses |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (a) DEFINE a AS key = PREV(key, 0))", "1 to 16"),
        ("FROM presses |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (a) DEFINE a AS key = PREV(key, 17))", "1 to 16"),
        ("FROM presses |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (a) DEFINE a AS key = PREV(key, -1))", "must not be negative"),
        ("FROM presses |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (a) DEFINE a AS key = PREV(key, NULL))", "must be non-NULL"),
        ("FROM presses |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (a) DEFINE a AS key = PREV(key, 1.5))", "INT64"),
        ("FROM presses |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (a) DEFINE a AS key = PREV(key, @p))", "1 to 16"),
        ("FROM presses |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (a) DEFINE a AS key = PREV(key, n))", "literal or query parameter"),
        ("FROM presses |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (a) DEFINE a AS key = PREV(CONCAT(key, '!'), 2))", "single input column"),
        ("FROM presses |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (a) DEFINE a AS key = PREV(PREV(key)))", "cannot be nested"),
        ("FROM presses |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (press move+ release) DEFINE press AS key='a', move AS key='b', release AS key='c')", "cannot end a match after `press`"),
        ("FROM presses |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (tap tap) DEFINE tap AS key='a')", "cannot end a match after `tap`"),
        ("FROM presses |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (press (move release)?) DEFINE press AS key='a', move AS key='b', release AS key='c')", "cannot end a match after `move`"),
        ("FROM presses |> SELECT RAND() AS r", "immutable"),
        ("FROM keys |> SELECT source_seq", "source_seq"),
        (
            "FROM keys |> SELECT (FROM keys |> SELECT key) AS v",
            "Subqueries",
        ),
    ] {
        let sql = format!("{START} CREATE EVENT STREAM actions AS ({body});");
        let diagnostics = pass::analysis(&sql).diagnostics;
        assert!(
            diagnostics.iter().any(|d| d.message.contains(expected)),
            "{body}: {diagnostics:?}"
        );
    }
}

#[test]
fn live_pattern_error_points_at_pattern() {
    let sql = format!(
        "{START} CREATE EVENT STREAM actions AS (
            FROM presses |> MATCH_RECOGNIZE(
                ALL ROWS PER MATCH
                PATTERN (press move+ release)
                DEFINE press AS key='a', move AS key='b', release AS key='c'
            )
        );"
    );
    let diagnostics = pass::analysis(&sql).diagnostics;
    let diag = diagnostics
        .iter()
        .find(|d| d.message.contains("cannot end a match after `press`"))
        .unwrap_or_else(|| panic!("expected prefix-closed error: {diagnostics:?}"));
    let slice = &sql[usize::from(diag.range.start())..usize::from(diag.range.end())];
    assert_eq!(slice, "PATTERN (press move+ release)");
}

#[test]
fn one_source_per_statement() {
    for (body,expected) in [
        ("FROM presses","no batch history"),
        ("SET n = (FROM NEW_EVENTS(presses) |> AGGREGATE COUNT(*)) + (FROM NEW_EVENTS(avenger.events) |> AGGREGATE COUNT(*))","already reads NEW_EVENTS(presses)"),
        ("SET n = (FROM NEW_EVENTS(Avenger.Events) |> AGGREGATE COUNT(*)) + (FROM NEW_EVENTS(keys) |> AGGREGATE COUNT(*))","already reads NEW_EVENTS(avenger.events)"),
        ("FROM NEW_EVENTS(presses)","keeps its place"),
        ("FROM NEW_EVENTS(presses,keys)","exactly one"),
        ("FROM MERGE_EVENTS(presses,keys)","belongs in"),
        ("SET n = (FROM NEW_EVENTS(presses) |> AGGREGATE COUNT(*)) + (FROM NEW_EVENTS(keys) |> AGGREGATE COUNT(*))","already reads"),
    ] {
        let sql=format!("{START} {body};");
        let diagnostics=pass::analysis(&sql).diagnostics;
        assert!(diagnostics.iter().any(|d|d.message.contains(expected)),"{body}: {diagnostics:?}");
    }
}
