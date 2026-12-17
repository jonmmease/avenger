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
