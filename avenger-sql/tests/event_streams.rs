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
        "FROM presses |> MATCH_RECOGNIZE(MEASURES CLASSIFIER() AS c, UPPER(CLASSIFIER()) AS uc, FIRST(CLASSIFIER()) AS fc, MATCH_NUMBER() AS m, MATCH_ROW_NUMBER() AS r, MATCH_ROW_NUMBER() - FIRST(MATCH_ROW_NUMBER()) AS off, FIRST(source_seq) AS f, LAST(source_seq) AS l, COUNT(*) AS n, COUNT(b.source_seq) AS nb, COUNTIF(CLASSIFIER() = 'b') AS cnb, MIN(source_seq) AS lo, MAX(b.source_seq) AS hi, SUM(source_seq) AS s, AVG(source_seq) AS a, LAST(source_seq) - FIRST(source_seq) AS diff ALL ROWS PER MATCH PATTERN (a b*) DEFINE a AS key='a', b AS key='b')",
        "FROM presses |> MATCH_RECOGNIZE(MEASURES CLASSIFIER() AS phase, FIRST(source_seq) AS start_seq ALL ROWS PER MATCH PATTERN (a b*) DEFINE a AS key='a', b AS key='b') |> EXTEND source_seq - start_seq AS delta |> SELECT seq, key, phase, delta",
        "FROM presses |> MATCH_RECOGNIZE(MEASURES (key).FIRST() AS phase PATTERN (a) DEFINE a AS TRUE)",
        "FROM presses |> MATCH_RECOGNIZE(MEASURES SUM(source_seq) AS s, AVG(source_seq) AS a, COUNTIF(CLASSIFIER() = 'a') AS c, MATCH_NUMBER() AS m, FIRST(CLASSIFIER()) AS fc, LAST(CLASSIFIER()) AS lc, MIN(MATCH_ROW_NUMBER()) AS r0, SUM(MATCH_ROW_NUMBER()) AS rsum PATTERN (a b?) DEFINE a AS TRUE, b AS TRUE)",
        "FROM presses |> MATCH_RECOGNIZE(MEASURES COUNTIF(b.source_seq > 0) AS cb, ARRAY_SORT([2, -1, 3] AS v ORDER BY ABS(v)) AS ranked PATTERN (a b?) DEFINE a AS TRUE, b AS TRUE)",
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
        ("FROM presses |> MATCH_RECOGNIZE(MEASURES (key).UPPER() AS phase ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE)", "neither grouped nor aggregated"),
        ("FROM presses |> MATCH_RECOGNIZE(MEASURES key AS k2 ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE)", "neither grouped nor aggregated"),
        ("FROM presses |> MATCH_RECOGNIZE(MEASURES source_seq - FIRST(source_seq) AS d ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE)", "neither grouped nor aggregated"),
        ("FROM presses |> MATCH_RECOGNIZE(MEASURES a.source_seq AS ax ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE)", "Cannot access columns through pattern variables"),
        ("FROM presses |> MATCH_RECOGNIZE(MEASURES ARRAY_AGG(key) AS ks ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE)", "SUM or AVG"),
        ("FROM presses |> MATCH_RECOGNIZE(MEASURES SUM(DISTINCT source_seq) AS s ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE)", "without modifiers"),
        ("FROM presses |> MATCH_RECOGNIZE(MEASURES CLASSIFIER() AS key ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE)", "same name as an input column"),
        ("FROM presses |> MATCH_RECOGNIZE(MEASURES CLASSIFIER() AS seq ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE)", "assigns its own seq"),
        ("FROM presses |> MATCH_RECOGNIZE(MEASURES CLASSIFIER() AS phase, MATCH_NUMBER() AS PHASE ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE)", "Duplicate measure name"),
        ("FROM presses |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (a) DEFINE a AS key = PREV(key, 0))", "1 to 16"),
        ("FROM presses |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (a) DEFINE a AS key = PREV(key, 17))", "1 to 16"),
        ("FROM presses |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (a) DEFINE a AS key = PREV(key, -1))", "must not be negative"),
        ("FROM presses |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (a) DEFINE a AS key = PREV(key, NULL))", "must be non-NULL"),
        ("FROM presses |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (a) DEFINE a AS key = PREV(key, 1.5))", "INT64"),
        ("FROM presses |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (a) DEFINE a AS key = PREV(key, @p))", "1 to 16"),
        ("FROM presses |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (a) DEFINE a AS key = PREV(key, n))", "literal or query parameter"),
        ("FROM presses |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (a) DEFINE a AS key = PREV(CONCAT(key, '!'), 2))", "single input column"),
        ("FROM presses |> MATCH_RECOGNIZE(ALL ROWS PER MATCH PATTERN (a) DEFINE a AS key = PREV(PREV(key)))", "cannot be nested"),
        ("FROM presses |> MATCH_RECOGNIZE(MEASURES CLASSIFIER() AS c PATTERN (a) DEFINE a AS TRUE)", "Function CLASSIFIER must be aggregated"),
        ("FROM presses |> MATCH_RECOGNIZE(MEASURES MATCH_ROW_NUMBER() AS r PATTERN (a) DEFINE a AS TRUE)", "Function MATCH_ROW_NUMBER must be aggregated"),
        ("FROM presses |> MATCH_RECOGNIZE(MEASURES ARRAY_AGG(CLASSIFIER()) AS cs PATTERN (a) DEFINE a AS TRUE)", "SUM or AVG"),
        ("FROM presses |> MATCH_RECOGNIZE(MEASURES STRING_AGG(key, ',') AS ks PATTERN (a) DEFINE a AS TRUE)", "SUM or AVG"),
        ("FROM presses |> MATCH_RECOGNIZE(MEASURES SUM(DISTINCT source_seq) AS s PATTERN (a) DEFINE a AS TRUE)", "without modifiers"),
        ("FROM presses |> MATCH_RECOGNIZE(MEASURES (source_seq).SUM(DISTINCT) AS s PATTERN (a) DEFINE a AS TRUE)", "without modifiers"),
        ("FROM presses |> MATCH_RECOGNIZE(MEASURES COUNTIF(DISTINCT key = 'a') AS c PATTERN (a) DEFINE a AS TRUE)", "without modifiers"),
        ("FROM presses |> MATCH_RECOGNIZE(MEASURES SUM(source_seq HAVING MAX source_seq) AS s PATTERN (a) DEFINE a AS TRUE)", "without modifiers"),
        ("FROM presses |> MATCH_RECOGNIZE(MEASURES COUNTIF(a.source_seq > b.source_seq) AS c PATTERN (a b) DEFINE a AS TRUE, b AS TRUE)", "already ranges over"),
        ("FROM presses |> MATCH_RECOGNIZE(MEASURES COUNT(key WHERE key = 'a') AS c PATTERN (a) DEFINE a AS TRUE)", "without modifiers"),
        ("FROM presses |> MATCH_RECOGNIZE(MEASURES FIRST(key IGNORE NULLS) AS f PATTERN (a) DEFINE a AS TRUE)", "without modifiers"),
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
fn reject_disallowed_stream_measures_via_sql_functions() {
    let helpers = "
        CREATE AGGREGATE FUNCTION dsum(x INT64) AS (SUM(DISTINCT x));
        CREATE AGGREGATE FUNCTION wsum(x INT64) AS (SUM(x WHERE x > 0));
        CREATE AGGREGATE FUNCTION hsum(x INT64, k INT64) AS (SUM(x HAVING MAX k));
        CREATE FUNCTION has_any() AS (EXISTS(FROM UNNEST([1]) |> SELECT 1));
    ";
    for (measure, expected) in [
        ("dsum(source_seq) AS ds", "without modifiers"),
        ("wsum(source_seq) AS ws", "without modifiers"),
        ("hsum(source_seq, source_seq) AS hs", "without modifiers"),
        ("has_any() AS b", "subqueries"),
    ] {
        let sql = format!(
            "{START}{helpers} CREATE EVENT STREAM actions AS (
                FROM presses |> MATCH_RECOGNIZE(MEASURES {measure} PATTERN (a) DEFINE a AS TRUE)
            );"
        );
        let diagnostics = pass::analysis(&sql).diagnostics;
        assert!(
            diagnostics.iter().any(|d| d.message.contains(expected)),
            "{measure}: {diagnostics:?}"
        );
    }
}

#[test]
fn live_measure_types_and_nullability() {
    use datafusion::arrow::datatypes::DataType;
    let sql = format!(
        "{START}
        CREATE EVENT STREAM actions AS (
            FROM presses
            |> MATCH_RECOGNIZE(
                MEASURES
                    CLASSIFIER() AS c,
                    MATCH_NUMBER() AS m,
                    MATCH_ROW_NUMBER() AS r,
                    COUNT(*) AS n,
                    COUNTIF(CLASSIFIER() = 'b') AS nb,
                    FIRST(source_seq) AS f,
                    LAST(source_seq) AS l,
                    MIN(source_seq) AS lo,
                    MAX(source_seq) AS hi,
                    SUM(source_seq) AS s,
                    AVG(source_seq) AS a
                ALL ROWS PER MATCH
                PATTERN (a b*)
                DEFINE a AS key='a', b AS key='b'
            )
        );
        SET n = (FROM NEW_EVENTS(actions) |> AGGREGATE COUNT(seq));"
    );
    let analysis = pass::analysis(&sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let stream = analysis
        .statements
        .iter()
        .find_map(|s| match &s.plan {
            avenger_sql::analysis::StatementPlan::Variable { plan, .. } => {
                avenger_sql::analysis::stream_of(plan)
            }
            _ => None,
        })
        .expect("expected actions stream");
    let fields: Vec<(&str, &DataType, bool)> = stream
        .schema
        .fields()
        .iter()
        .map(|f| (f.name().as_str(), f.data_type(), f.is_nullable()))
        .collect();
    assert_eq!(
        fields,
        vec![
            ("seq", &DataType::Int64, false),
            ("key", &DataType::Utf8, true),
            ("source_seq", &DataType::Int64, false),
            ("c", &DataType::Utf8, false),
            ("m", &DataType::Int64, false),
            ("r", &DataType::Int64, false),
            ("n", &DataType::Int64, false),
            ("nb", &DataType::Int64, false),
            ("f", &DataType::Int64, true),
            ("l", &DataType::Int64, true),
            ("lo", &DataType::Int64, true),
            ("hi", &DataType::Int64, true),
            ("s", &DataType::Int64, true),
            ("a", &DataType::Float64, true),
        ]
    );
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
