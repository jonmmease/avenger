use crate::pass;

const START: &str = "
DECLARE n INT64 DEFAULT 0;
CREATE STREAM presses AS (
    FROM avenger.events |> WHERE event.type = 'key_press' |> SELECT event.key AS key, seq AS source_seq
);
CREATE STREAM keys AS (FROM presses |> SELECT key);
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
        "FROM STREAM_MERGE(keys,presses) |> SELECT source_seq, key",
        "FROM STREAM_MERGE(keys,keys) |> SELECT key",
        "FROM avenger.events |> SELECT event.type AS type, seq",
    ] {
        let sql = format!(
            "{START} CREATE STREAM actions AS ({body});
            SET n = (FROM STREAM_NEW(actions) |> AGGREGATE COUNT(seq));"
        );
        let diagnostics = pass::analysis(&sql).diagnostics;
        assert!(diagnostics.is_empty(), "{body}: {diagnostics:?}");
    }
}

#[test]
fn reject_invalid_sources_and_operations() {
    for (body, expected) in [
        ("FROM actions", "stream"),
        ("FROM STREAM_NEW(keys)", "Do not use STREAM_NEW inside a stream query"),
        ("FROM STREAM_MERGE(keys)", "at least two"),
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
        let sql = format!("{START} CREATE STREAM actions AS ({body});");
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
        "{START} CREATE STREAM actions AS (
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
            "{START}{helpers} CREATE STREAM actions AS (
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
        CREATE STREAM actions AS (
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
        SET n = (FROM STREAM_NEW(actions) |> AGGREGATE COUNT(seq));"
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
            ("key", &DataType::Utf8View, true),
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
        ("FROM presses","cannot be scanned directly"),
        ("SET n = (FROM STREAM_NEW(presses) |> AGGREGATE COUNT(*)) + (FROM STREAM_NEW(avenger.events) |> AGGREGATE COUNT(*))","already reads stream `presses`"),
        ("SET n = (FROM STREAM_NEW(Avenger.Events) |> AGGREGATE COUNT(*)) + (FROM STREAM_NEW(keys) |> AGGREGATE COUNT(*))","already reads stream `avenger.events`"),
        ("FROM STREAM_NEW(presses)","only allowed in SET"),
        ("FROM STREAM_NEW(presses,keys)","exactly one"),
        ("FROM STREAM_MERGE(presses,keys)","belongs in"),
        ("SET n = (FROM STREAM_NEW(presses) |> AGGREGATE COUNT(*)) + (FROM STREAM_NEW(keys) |> AGGREGATE COUNT(*))","already reads"),
    ] {
        let sql=format!("{START} {body};");
        let diagnostics=pass::analysis(&sql).diagnostics;
        assert!(diagnostics.iter().any(|d|d.message.contains(expected)),"{body}: {diagnostics:?}");
    }
}

#[test]
fn partition_by_in_event_streams_accepted_and_rejected() {
    for body in [
        // Live without MEASURES
        "FROM presses |> MATCH_RECOGNIZE(PARTITION BY key ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE)",
        // Live with MEASURES, expression key, multi-column key, and PREV
        "FROM presses |> MATCH_RECOGNIZE(PARTITION BY LOWER(key), MOD(source_seq, 2) MEASURES CLASSIFIER() AS phase, MATCH_NUMBER() AS m, MATCH_ROW_NUMBER() AS r, FIRST(source_seq) AS f ALL ROWS PER MATCH PATTERN (a b*) DEFINE a AS key = PREV(key, 2) OR PREV(key, 1) IS NULL, b AS key = PREV(key, 1))",
        // Completed with bare partition key, unaggregated key use in MEASURES, and internal name collision resilience
        "FROM presses |> SELECT key, source_seq, 1 AS `$part0`, 2 AS `$settlement` |> MATCH_RECOGNIZE(PARTITION BY key MEASURES UPPER(key) AS up_key, MATCH_NUMBER() AS m, COUNT(*) AS cnt PATTERN (a b?) DEFINE a AS TRUE, b AS TRUE)",
        // Completed with multi-column keys and struct field key
        "FROM presses |> EXTEND STRUCT(key AS k) AS s |> MATCH_RECOGNIZE(PARTITION BY s.k, MOD(source_seq, 2) MEASURES COUNT(*) AS cnt PATTERN (a) DEFINE a AS TRUE) |> SELECT k, cnt",
        // Completed with unnamed PARTITION BY expression dropped by trailing SELECT
        "FROM presses |> MATCH_RECOGNIZE(PARTITION BY LOWER(key) MEASURES COUNT(*) AS cnt PATTERN (a) DEFINE a AS TRUE) |> SELECT cnt",
        // Completed with PARTITION BY seq dropped by trailing SELECT
        "FROM presses |> MATCH_RECOGNIZE(PARTITION BY seq MEASURES COUNT(*) AS cnt PATTERN (a) DEFINE a AS TRUE) |> SELECT cnt",
    ] {
        let sql = format!(
            "{START} CREATE STREAM actions AS ({body});
            SET n = (FROM STREAM_NEW(actions) |> AGGREGATE COUNT(seq));"
        );
        let diagnostics = pass::analysis(&sql).diagnostics;
        assert!(diagnostics.is_empty(), "{body}: {diagnostics:?}");
    }

    let helpers = "
        CREATE FUNCTION volatile_key() AS (RAND());
        CREATE FUNCTION subq_key() AS ((FROM UNNEST([1]) |> SELECT 1));
    ";
    for (body, expected) in [
        // Integer ordinal
        ("FROM presses |> MATCH_RECOGNIZE(PARTITION BY 1 ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE)", "Ordinals are not allowed"),
        // Mixed/general INTERVAL (top-level and nested in STRUCT / ARRAY)
        ("FROM presses |> EXTEND IF(source_seq = 1, INTERVAL 1 MONTH, INTERVAL 1 DAY) AS span |> MATCH_RECOGNIZE(PARTITION BY span ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE)", "INTERVAL"),
        ("FROM presses |> EXTEND STRUCT(IF(source_seq = 1, INTERVAL 1 MONTH, INTERVAL 1 DAY) AS span) AS s |> MATCH_RECOGNIZE(PARTITION BY s ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE)", "INTERVAL"),
        ("FROM presses |> EXTEND [IF(source_seq = 1, INTERVAL 1 MONTH, INTERVAL 1 DAY)] AS arr |> MATCH_RECOGNIZE(PARTITION BY arr ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE)", "INTERVAL"),
        // CHART keys (top-level and nested in STRUCT / ARRAY)
        ("FROM presses |> MATCH_RECOGNIZE(PARTITION BY CAST(NULL AS CHART) ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE)", "CHART"),
        ("FROM presses |> MATCH_RECOGNIZE(PARTITION BY STRUCT(CAST(NULL AS CHART) AS c) ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE)", "CHART"),
        ("FROM presses |> MATCH_RECOGNIZE(PARTITION BY [CAST(NULL AS CHART)] ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE)", "CHART"),
        // Runtime DECLARE variable in PARTITION BY
        ("FROM presses |> MATCH_RECOGNIZE(PARTITION BY n ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE)", "input fields and immutable values"),
        // Volatile function (direct and via CREATE FUNCTION)
        ("FROM presses |> MATCH_RECOGNIZE(PARTITION BY RAND() ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE)", "input fields and immutable values"),
        ("FROM presses |> MATCH_RECOGNIZE(PARTITION BY volatile_key() ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE)", "input fields and immutable values"),
        // Subquery (direct and via CREATE FUNCTION) and window
        ("FROM presses |> MATCH_RECOGNIZE(PARTITION BY (FROM UNNEST([1]) |> SELECT 1) ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE)", "subqueries or windows"),
        ("FROM presses |> MATCH_RECOGNIZE(PARTITION BY subq_key() ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE)", "input fields and immutable values"),
        ("FROM presses |> MATCH_RECOGNIZE(PARTITION BY COUNT(*) OVER () ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE)", "subqueries or windows"),
        // Still-rejected clauses with updated diagnostics
        ("FROM presses |> MATCH_RECOGNIZE(PARTITION BY key ORDER BY seq ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE)", "Remove ORDER BY"),
        ("FROM presses |> MATCH_RECOGNIZE(PARTITION BY key MEASURES COUNT(*) AS c AFTER MATCH SKIP TO NEXT ROW PATTERN (a) DEFINE a AS TRUE)", "fixed match priority"),
        ("FROM presses |> MATCH_RECOGNIZE(PARTITION BY key MEASURES COUNT(*) AS c PATTERN (a) DEFINE a AS TRUE OPTIONS (use_longest_match = TRUE))", "fixed match priority"),
        // Unaggregated partition key remains disallowed in Live MEASURES
        ("FROM presses |> MATCH_RECOGNIZE(PARTITION BY key MEASURES UPPER(key) AS u ALL ROWS PER MATCH PATTERN (a) DEFINE a AS TRUE)", "neither grouped nor aggregated"),
        // Unnamed Completed PARTITION BY expression reaching stream end gets targeted message
        ("FROM presses |> MATCH_RECOGNIZE(PARTITION BY LOWER(key) MEASURES COUNT(*) AS cnt PATTERN (a) DEFINE a AS TRUE)", "Unnamed PARTITION BY expression"),
        // Unrelated unnamed trailing SELECT expression keeps generic message (not the PARTITION BY message)
        ("FROM presses |> MATCH_RECOGNIZE(PARTITION BY LOWER(key) MEASURES COUNT(*) AS cnt PATTERN (a) DEFINE a AS TRUE) |> SELECT cnt + 1", "Use AS to name the field"),
        // Measure colliding with named partition column or struct-field partition column
        ("FROM presses |> MATCH_RECOGNIZE(PARTITION BY key MEASURES COUNT(*) AS key PATTERN (a) DEFINE a AS TRUE)", "same name as a PARTITION BY column"),
        ("FROM presses |> EXTEND STRUCT(key AS k) AS s |> MATCH_RECOGNIZE(PARTITION BY s.k MEASURES COUNT(*) AS K PATTERN (a) DEFINE a AS TRUE)", "same name as a PARTITION BY column"),
        // Duplicate measure names in partitioned Completed mode
        ("FROM presses |> MATCH_RECOGNIZE(PARTITION BY key MEASURES COUNT(*) AS c, SUM(source_seq) AS C PATTERN (a) DEFINE a AS TRUE)", "Duplicate measure name"),
        // Repeated partition column reaching stream end
        ("FROM presses |> MATCH_RECOGNIZE(PARTITION BY key, key MEASURES COUNT(*) AS cnt PATTERN (a) DEFINE a AS TRUE)", "distinct name"),
        // PARTITION BY seq reaching stream end in Completed mode
        ("FROM presses |> MATCH_RECOGNIZE(PARTITION BY seq MEASURES COUNT(*) AS cnt PATTERN (a) DEFINE a AS TRUE)", "assigns its own seq"),
    ] {
        let sql = format!("{START}{helpers} CREATE STREAM actions AS ({body});");
        let diagnostics = pass::analysis(&sql).diagnostics;
        assert!(
            diagnostics.iter().any(|d| d.message.contains(expected)),
            "{body}: {diagnostics:?}"
        );
    }
}
