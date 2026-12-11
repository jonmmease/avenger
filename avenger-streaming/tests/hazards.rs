//! The hazards of a query over `events` that splits: for each kind, a query that has the hazard
//! and a query near it that has none.

use std::sync::Arc;

use avenger_sql::{
    analysis::{Options, analyze},
    catalog::MemoryCatalog,
    library::Library,
};
use avenger_streaming::{
    Hazard, HazardKind, Param, hazards,
    split::{Split, split},
};
use datafusion::{
    arrow::datatypes::{DataType, Field, Schema},
    datasource::MemTable,
};

/// The split of the last query of `script` over a table `events` with the columns of pointer
/// and key events, and the hazards of the split.
fn hazards_with(script: &str, param: &dyn Fn(&str) -> Param) -> (Split, Vec<Hazard>) {
    let text = |name: &str| Field::new(name, DataType::Utf8, true);
    let schema = Arc::new(Schema::new(vec![
        Field::new("seq", DataType::Int64, false),
        Field::new("type", DataType::Utf8, false),
        text("button"),
        text("key"),
        text("mark_id"),
        text("variable"),
        Field::new("x", DataType::Float64, true),
    ]));
    let events: Arc<dyn datafusion::catalog::TableProvider> =
        Arc::new(MemTable::try_new(schema, vec![vec![]]).unwrap());
    let catalog = MemoryCatalog::new().with_table(&["events"], events.clone());
    let parse = avenger_sql_syntax::parse(script);
    assert!(parse.ok(), "{script}: {:?}", parse.diagnostics());
    let analysis = analyze(
        &parse.syntax(),
        &catalog,
        &Library::new(),
        &Options::default(),
    );
    assert!(
        analysis.diagnostics.is_empty(),
        "{script}: {:?}",
        analysis.diagnostics
    );
    let split = split(&analysis.plan.unwrap(), &events, param)
        .unwrap_or_else(|reasons| panic!("{script} splits: {reasons:?}"));
    let found = hazards(&split, param);
    (split, found)
}

/// The kinds of the hazards of `script`, whose placeholders are values that a run binds.
fn kinds(script: &str) -> Vec<HazardKind> {
    let (_, found) = hazards_with(script, &|_| Param::Value);
    found.iter().map(|hazard| hazard.kind).collect()
}

/// The one hazard of `script`.
fn hazard(script: &str) -> Hazard {
    let (_, mut found) = hazards_with(script, &|_| Param::Value);
    assert_eq!(found.len(), 1, "{script}: {found:?}");
    found.remove(0)
}

/// A `MATCH_RECOGNIZE` of presses over the rows of `stages`, with the pattern and the
/// conditions of `clauses`.
fn matches(stages: &str, clauses: &str) -> String {
    format!(
        "FROM events {stages} |> MATCH_RECOGNIZE(ORDER BY seq MEASURES MIN(seq) AS began, COUNT(*) AS n {clauses})"
    )
}

#[test]
fn an_order_with_a_limit_over_every_match_tells_what_keeps_the_matches() {
    let presses = matches(
        "|> WHERE type IN ('mouse_down', 'mouse_up')",
        "PATTERN (press) DEFINE press AS type = 'mouse_down'",
    );
    // The front keeps the latest matches for an order with a limit of literals.
    let (split, found) = hazards_with(
        &format!("{presses} |> ORDER BY began DESC |> LIMIT 1"),
        &|_| Param::Value,
    );
    assert_eq!(split.fronts[0].latest.len(), 1);
    assert!(!split.fronts[0].reads_all);
    assert_eq!(found, []);
    // A limit that a run binds.
    let found = hazard(&format!(
        "DECLARE n INT64 DEFAULT 1;\n{presses} |> ORDER BY began DESC |> LIMIT n"
    ));
    assert_eq!(found.kind, HazardKind::LatestMissed);
    assert!(
        found.message.contains("the LIMIT is not a literal"),
        "{found}"
    );
    // The node of the hazard is the `LIMIT` of the query, over the front's output.
    let (node, rest) = (found.node.unwrap(), found.rest.unwrap());
    assert!(node.display().to_string().starts_with("Limit"), "{node}");
    assert_ne!(node, rest);
    // Another front has no part in it.
    assert_eq!(
        kinds(&format!(
            "{presses} |> ORDER BY began DESC |> LIMIT 1 |> CROSS JOIN (FROM events |> AGGREGATE COUNT(*) AS events)"
        )),
        []
    );
    // Two reads of a table that holds the order and the limit read the rows of one limit.
    assert_eq!(
        kinds(&format!(
            "CREATE TEMP TABLE latest AS {presses} |> ORDER BY began DESC |> LIMIT 1;\nFROM latest |> CROSS JOIN (FROM latest |> SELECT n AS again)"
        )),
        []
    );
    // Two reads of the matches under orders that differ each get their own `Latest`, with no
    // `LatestMissed` hazard.
    assert_eq!(
        kinds(&format!(
            "CREATE TEMP TABLE presses AS {presses};\nFROM presses |> ORDER BY began DESC |> LIMIT 1 |> CROSS JOIN (FROM presses |> ORDER BY began |> LIMIT 1 |> SELECT n AS first)"
        )),
        []
    );
    // One eligible `LIMIT` alongside one non-literal `LIMIT` still reports `LatestMissed` for the
    // non-literal `LIMIT` because the front must retain full history for it.
    let found = hazard(&format!(
        "DECLARE k INT64 DEFAULT 1;\nCREATE TEMP TABLE presses AS {presses};\nFROM presses |> ORDER BY began DESC |> LIMIT 1 |> CROSS JOIN (FROM presses |> ORDER BY began |> LIMIT k |> SELECT n AS first)"
    ));
    assert_eq!(found.kind, HazardKind::LatestMissed);
    assert!(
        found.message.contains("the LIMIT is not a literal"),
        "{found}"
    );
    // A second read that needs every match: the front keeps them for it, so the order misses
    // none.
    assert_eq!(
        kinds(&format!(
            "CREATE TEMP TABLE presses AS {presses};\nFROM presses |> ORDER BY began DESC |> LIMIT 1 |> CROSS JOIN (FROM presses |> AGGREGATE COUNT(*) AS presses)"
        )),
        []
    );
    // An order with a limit over an aggregate of the matches reads every match by its nature.
    assert_eq!(
        kinds(&format!(
            "{presses} |> AGGREGATE COUNT(*) AS presses GROUP BY n |> ORDER BY presses DESC |> LIMIT 1"
        )),
        []
    );
    // Without an order, the front keeps every match, as the query asks.
    assert_eq!(kinds(&presses), []);
}

#[test]
fn a_frequent_event_that_can_start_a_match_is_a_hazard() {
    // A pointer move over the mark meets the condition.
    let found = hazard(&matches(
        "",
        "PATTERN (a b) DEFINE a AS mark_id = 'track', b AS type = 'mouse_up'",
    ));
    assert_eq!(found.kind, HazardKind::MatchPerFrequentEvent);
    assert!(
        found.message.contains("`cursor_moved` or `mouse_wheel`")
            && found.message.contains("the pattern variable `a`"),
        "{found}"
    );
    assert!(found.node.is_some() && found.rest.is_none());
    // A variable after an optional first variable can match the first row too.
    let found = hazard(&matches(
        "",
        "PATTERN (press? other up) DEFINE press AS type = 'mouse_down', other AS x > 0, up AS type = 'mouse_up'",
    ));
    assert!(
        found.message.contains("the pattern variable `other`"),
        "{found}"
    );
    // A pattern that matches without a row gives a match at each row.
    let found = hazard(&matches(
        "",
        "PATTERN (press*) DEFINE press AS type = 'mouse_down'",
    ));
    assert_eq!(found.kind, HazardKind::MatchPerFrequentEvent);
    assert!(found.message.contains("matches without a row"), "{found}");
    for near in [
        // The condition is false for a frequent event.
        matches(
            "",
            "PATTERN (press up) DEFINE press AS type = 'mouse_down', up AS type = 'mouse_up'",
        ),
        // The log writes no button for a frequent event, and `NULL` starts no match.
        matches(
            "",
            "PATTERN (press up) DEFINE press AS button = 'left', up AS type = 'mouse_up'",
        ),
        matches(
            "",
            "PATTERN (press up) DEFINE press AS key IN ('a', 'b') AND x > 0, up AS TRUE",
        ),
        matches(
            "",
            "PATTERN (press up) DEFINE press AS NOT (type = 'cursor_moved' OR type = 'mouse_wheel'), up AS TRUE",
        ),
        // No frequent event passes the stages.
        matches(
            "|> WHERE type IN ('mouse_down', 'mouse_up')",
            "PATTERN (a b) DEFINE a AS mark_id = 'track', b AS TRUE",
        ),
        // Only the row of a variable holds a variable.
        matches(
            "|> WHERE type = 'click' OR (variable = 'crashed' AND x > 0)",
            "PATTERN (a b) DEFINE a AS type != 'set', b AS TRUE",
        ),
        matches(
            "|> WHERE button IS NOT NULL |> SELECT seq, type, mark_id",
            "PATTERN (a b) DEFINE a AS mark_id = 'track', b AS TRUE",
        ),
        matches(
            "|> EXTEND type = 'mouse_down' AS down |> WHERE down",
            "PATTERN (a*) DEFINE a AS mark_id = 'track'",
        ),
        // `^`-anchored patterns can only start at row 0 of a partition, not on every pointer move.
        matches("", "PATTERN (^ a*) DEFINE a AS type = 'mouse_down'"),
        matches("", "PATTERN (^ a) DEFINE a AS mark_id = 'track'"),
        // Boolean equality in three-valued logic: `(type = 'mouse_down') = TRUE` is false for a move.
        matches(
            "",
            "PATTERN (press up) DEFINE press AS (type = 'mouse_down') = TRUE, up AS type = 'mouse_up'",
        ),
    ] {
        assert_eq!(kinds(&near), [], "{near}");
    }
    // `CAST` to a non-string type does not falsely preserve `Value::Text`.
    assert_eq!(
        kinds(&matches(
            "",
            "PATTERN (a b) DEFINE a AS SAFE_CAST(type AS INT64) IS NULL, b AS type = 'mouse_up'",
        )),
        [HazardKind::MatchPerFrequentEvent]
    );
    // One of the frequent types passes the stages.
    let found = hazard(&matches(
        "|> WHERE type != 'mouse_wheel'",
        "PATTERN (a b) DEFINE a AS x > 0, b AS type = 'mouse_up'",
    ));
    assert!(
        found
            .message
            .starts_with("A `cursor_moved` event can start"),
        "{found}"
    );
}

#[test]
fn a_match_that_no_row_closes_is_a_hazard() {
    // The moves of a drag without the release: every row after the press continues the match.
    let found = hazard(&matches(
        "",
        "PATTERN (press move+) DEFINE press AS type = 'mouse_down', move AS TRUE",
    ));
    assert_eq!(found.kind, HazardKind::MatchNeverSettles);
    assert!(found.message.contains("a repetition of `move`"), "{found}");
    // The match can end in the repetition where the pattern after it matches without a row.
    assert_eq!(
        kinds(&matches(
            "",
            "PATTERN (press move* up?) DEFINE press AS type = 'mouse_down', move AS TRUE, up AS type = 'mouse_up'",
        )),
        [HazardKind::MatchNeverSettles]
    );
    // An alternation with an `AS TRUE` branch inside a greedy repetition never settles either.
    assert_eq!(
        kinds(&matches(
            "",
            "PATTERN (press (move | other)*) DEFINE press AS type = 'mouse_down', move AS type = 'cursor_moved', other AS TRUE",
        )),
        [HazardKind::MatchNeverSettles]
    );
    // A greedy unbounded `AS TRUE` repetition before a following variable still keeps a live
    // attempt past that variable to the end of the partition, so it never settles.
    assert_eq!(
        kinds(&matches(
            "",
            "PATTERN (press move+ up) DEFINE press AS type = 'mouse_down', move AS TRUE, up AS type = 'mouse_up'",
        )),
        [HazardKind::MatchNeverSettles]
    );
    for near in [
        // The taps of a session: no frequent event reaches the pattern.
        matches(
            "|> WHERE type = 'click'",
            "PATTERN (tap+) DEFINE tap AS TRUE",
        ),
        // A row that is no move closes the match.
        matches(
            "",
            "PATTERN (press move+) DEFINE press AS type = 'mouse_down', move AS type = 'cursor_moved'",
        ),
        // A repetition with a most, a reluctant one, and one whose condition rejects the closing row.
        matches(
            "",
            "PATTERN (press move{1,20}) DEFINE press AS type = 'mouse_down', move AS TRUE",
        ),
        matches(
            "",
            "PATTERN (press move+?) DEFINE press AS type = 'mouse_down', move AS TRUE",
        ),
        matches(
            "",
            "PATTERN (press move+ up) DEFINE press AS type = 'mouse_down', move AS type != 'mouse_up', up AS type = 'mouse_up'",
        ),
    ] {
        assert_eq!(kinds(&near), [], "{near}");
    }
}

#[test]
fn a_front_that_reads_a_value_of_the_frames_is_a_hazard() {
    let script =
        "DECLARE edge FLOAT64 DEFAULT 0;\nFROM events |> WHERE x > edge |> AGGREGATE COUNT(*) AS n";
    let frame = |name: &str| match name {
        "__var_edge" => Param::Frame,
        _ => Param::Value,
    };
    let (_, found) = hazards_with(script, &frame);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].kind, HazardKind::FrontReadsVariable);
    assert!(found[0].message.contains("`$__var_edge`"), "{}", found[0]);
    assert!(found[0].node.is_none());
    // A value that a run binds, as a widget's, changes when the reader changes it.
    assert_eq!(kinds(script), []);
    // The rest reads the value over the front's result.
    let rest =
        "DECLARE edge INT64 DEFAULT 0;\nFROM events |> AGGREGATE COUNT(*) AS n |> WHERE n > edge";
    let (_, found) = hazards_with(rest, &frame);
    assert_eq!(found, []);
}

#[test]
fn a_front_that_reads_a_changing_value_as_a_lower_bound_builds_from_the_latest_events() {
    use HazardKind::{FrontBuildsEachFrame, FrontReadsVariable};
    // The hazards of the query for a value that the events or a period set, and for a value
    // that each frame sets.
    let found = |query: &str, kind: Param| -> Vec<HazardKind> {
        let script = format!("DECLARE edge INT64 DEFAULT 0;\n{query}");
        let param = |name: &str| match name {
            "__var_edge" => kind,
            _ => Param::Value,
        };
        let (_, found) = hazards_with(&script, &param);
        found.iter().map(|hazard| hazard.kind).collect()
    };
    let count = "AGGREGATE COUNT(*) AS n";
    for (stages, frame, each_frame) in [
        // A lower bound and an equality: a new value reads the batches of the log at and
        // after it, which costs a frame little unless each frame has a new value.
        ("WHERE seq > edge", vec![], vec![FrontBuildsEachFrame]),
        (
            "WHERE type = 'mouse_down' AND seq >= edge - 10",
            vec![],
            vec![FrontBuildsEachFrame],
        ),
        ("WHERE seq = edge", vec![], vec![FrontBuildsEachFrame]),
        // An upper bound: a new value reads the log from its first event.
        (
            "WHERE seq < edge",
            vec![FrontReadsVariable],
            vec![FrontReadsVariable],
        ),
        // A value in a bound and at another place, and a value in no bound.
        (
            "WHERE seq > edge AND x > edge",
            vec![FrontReadsVariable],
            vec![FrontReadsVariable],
        ),
        (
            "WHERE seq > edge |> EXTEND x + edge AS moved",
            vec![FrontReadsVariable],
            vec![FrontReadsVariable],
        ),
        (
            "WHERE seq + 1 > edge",
            vec![FrontReadsVariable],
            vec![FrontReadsVariable],
        ),
    ] {
        let query = format!("FROM events |> {stages} |> {count}");
        assert_eq!(found(&query, Param::Frame), frame, "{query}");
        assert_eq!(found(&query, Param::EachFrame), each_frame, "{query}");
        assert_eq!(found(&query, Param::Value), [], "{query}");
    }
    // A front that reads the value itself.
    let front = "FROM events |> WHERE seq > edge |> AGGREGATE SUM(x + edge) AS n";
    assert_eq!(found(front, Param::Frame), [FrontReadsVariable]);
    // The message names the value and the cost of each frame.
    let script =
        format!("DECLARE edge INT64 DEFAULT 0;\nFROM events |> WHERE seq > edge |> {count}");
    let each_frame = |name: &str| match name {
        "__var_edge" => Param::EachFrame,
        _ => Param::Value,
    };
    let (_, found) = hazards_with(&script, &each_frame);
    assert!(found[0].message.contains("`$__var_edge`"), "{}", found[0]);
    assert!(
        found[0]
            .message
            .contains("each frame builds the front again"),
        "{}",
        found[0]
    );
    assert!(found[0].node.is_none());
}

#[test]
fn a_front_of_a_group_for_each_event_is_a_hazard() {
    let found = hazard("FROM events |> AGGREGATE MAX(x) AS x GROUP BY seq AS event, type");
    assert_eq!(found.kind, HazardKind::GroupPerEvent);
    assert!(
        found
            .message
            .starts_with("This AGGREGATE groups the events by seq"),
        "{found}"
    );
    let found = hazard("FROM events |> SELECT type, seq AS event |> DISTINCT");
    assert_eq!(found.kind, HazardKind::GroupPerEvent);
    assert!(
        found.message.starts_with("This DISTINCT keeps seq"),
        "{found}"
    );
    for near in [
        "FROM events |> AGGREGATE MAX(seq) AS last GROUP BY type",
        "FROM events |> SELECT type, button |> DISTINCT",
        "FROM events |> ORDER BY seq DESC |> LIMIT 5",
    ] {
        assert_eq!(kinds(near), [], "{near}");
    }
}

#[test]
fn an_operator_of_the_rest_that_plans_at_each_frame_is_a_hazard() {
    let counts =
        "DECLARE detail BOOL DEFAULT TRUE;\nFROM events |> AGGREGATE COUNT(*) AS n GROUP BY type";
    let found = hazard(&format!(
        "{counts} |> IF detail THEN (|> WHERE n > 1) ELSE ()"
    ));
    assert_eq!(found.kind, HazardKind::RestPlansEachFrame);
    assert!(found.message.starts_with("This pipe IF reads"), "{found}");
    // The node of the hazard holds the front's output, and the rest's node holds its table.
    let (node, rest) = (found.node.unwrap(), found.rest.unwrap());
    let text = |plan: &datafusion::logical_expr::LogicalPlan| plan.display_indent().to_string();
    assert!(text(&node).contains("TableScan: events"), "{}", text(&node));
    assert!(text(&rest).contains("TableScan: front"), "{}", text(&rest));
    // A condition as an expression plans once.
    assert_eq!(
        kinds(&format!("{counts} |> WHERE IF(detail, n > 1, TRUE)")),
        []
    );
    // Over a `latest` front, the hazard inspects `split.rest` (holding `TableScan: limited`),
    // and `node` restores back to `TableScan: events`.
    let latest_if = "DECLARE detail BOOL DEFAULT TRUE;\n\
        FROM events |> WHERE type IN ('mouse_down', 'mouse_up') \
        |> MATCH_RECOGNIZE(ORDER BY seq MEASURES MAX(seq) AS last PATTERN (a b) DEFINE a AS type = 'mouse_down', b AS type = 'mouse_up') \
        |> ORDER BY last DESC |> LIMIT 1 \
        |> IF detail THEN (|> WHERE last > 0) ELSE ()";
    let found = hazard(latest_if);
    assert_eq!(found.kind, HazardKind::RestPlansEachFrame);
    assert!(
        text(&found.rest.unwrap()).contains("TableScan: limited"),
        "expected rest over limited"
    );
    assert!(
        text(&found.node.unwrap()).contains("TableScan: events"),
        "expected restored node over events"
    );
    // A single-use operator reading two fronts attributes the hazard to both fronts.
    let two_fronts = "DECLARE detail BOOL DEFAULT TRUE;\n\
        FROM events |> AGGREGATE COUNT(*) AS n \
        |> CROSS JOIN (FROM events |> AGGREGATE MAX(seq) AS m) \
        |> IF detail THEN (|> WHERE n > 0) ELSE ()";
    let (_, found) = hazards_with(two_fronts, &|_| Param::Value);
    let rest_hazards: Vec<_> = found
        .iter()
        .filter(|h| h.kind == HazardKind::RestPlansEachFrame)
        .collect();
    assert_eq!(rest_hazards.len(), 2, "{rest_hazards:?}");
    assert_ne!(rest_hazards[0].read, rest_hazards[1].read);
    // A selection state in stages before `LIMIT` declines `latest` as `LatestMissed`.
    let brush_latest = "FROM events |> WHERE type IN ('mouse_down', 'mouse_up') \
        |> MATCH_RECOGNIZE(ORDER BY seq MEASURES MAX(seq) AS last PATTERN (a b) DEFINE a AS type = 'mouse_down', b AS type = 'mouse_up') \
        |> WHERE @brush |> ORDER BY last DESC |> LIMIT 1";
    let (_, found) = hazards_with(brush_latest, &|name| match name {
        "brush" => Param::State,
        _ => Param::Value,
    });
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].kind, HazardKind::LatestMissed);
    assert!(
        found[0]
            .message
            .contains("the stages before the LIMIT read a selection"),
        "{}",
        found[0]
    );
}

#[test]
fn latest_hazards_cover_changing_params_subqueries_overflow_and_aliases() {
    let base = "FROM events |> WHERE type IN ('mouse_down', 'mouse_up') \
        |> MATCH_RECOGNIZE(ORDER BY seq MEASURES MIN(seq) AS first, MAX(seq) AS last \
             PATTERN (a b) DEFINE a AS type = 'mouse_down', b AS type = 'mouse_up')";

    // Changing parameter in `Latest` stages emits `FrontReadsVariable`.
    let latest_var = format!(
        "DECLARE edge INT64 DEFAULT 0;\n{base} |> WHERE last > edge |> ORDER BY last DESC |> LIMIT 1"
    );
    let frame = |name: &str| match name {
        "__var_edge" => Param::Frame,
        _ => Param::Value,
    };
    let (_, found) = hazards_with(&latest_var, &frame);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].kind, HazardKind::FrontReadsVariable);
    assert!(found[0].message.contains("`$__var_edge`"), "{}", found[0]);
    assert!(
        found[0].message.contains("scans every match again"),
        "{}",
        found[0]
    );
    assert!(found[0].node.is_some());

    // `Param::EachFrame` in `Latest` stages also emits `FrontReadsVariable`.
    let each_frame = |name: &str| match name {
        "__var_edge" => Param::EachFrame,
        _ => Param::Value,
    };
    let (_, found) = hazards_with(&latest_var, &each_frame);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].kind, HazardKind::FrontReadsVariable);
    assert!(found[0].message.contains("`$__var_edge`"), "{}", found[0]);

    // If the front itself also reads the same changing parameter, only one hazard is emitted.
    let both_var = "DECLARE edge INT64 DEFAULT 0;\n\
         FROM events |> WHERE type IN ('mouse_down', 'mouse_up') AND seq > edge \
         |> MATCH_RECOGNIZE(ORDER BY seq MEASURES MAX(seq) AS last PATTERN (a b) DEFINE a AS type = 'mouse_down', b AS type = 'mouse_up') \
         |> WHERE last > edge |> ORDER BY last DESC |> LIMIT 1";
    let (_, found) = hazards_with(both_var, &frame);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].kind, HazardKind::FrontReadsVariable);

    // Subquery in `ORDER BY` or pre-`LIMIT` stage emits `LatestMissed` with subquery cause.
    let sort_subq = format!(
        "{base} |> ORDER BY (FROM events |> AGGREGATE COUNT(*)) DESC, last DESC |> LIMIT 1"
    );
    let (_, found) = hazards_with(&sort_subq, &|_| Param::Value);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].kind, HazardKind::LatestMissed);
    assert!(
        found[0]
            .message
            .contains("the stages or order before the LIMIT read a subquery"),
        "{}",
        found[0]
    );

    let stage_subq = format!(
        "{base} |> WHERE last > (FROM events |> AGGREGATE COUNT(*)) |> ORDER BY last DESC |> LIMIT 1"
    );
    let (_, found) = hazards_with(&stage_subq, &|_| Param::Value);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].kind, HazardKind::LatestMissed);
    assert!(
        found[0]
            .message
            .contains("the stages or order before the LIMIT read a subquery"),
        "{}",
        found[0]
    );

    // Structurally identical aliased reads share one `Latest`, and different column predicates
    // under different aliases each get their own `Latest` with no `LatestMissed` hazard.
    let aliased_same = format!(
        "CREATE TEMP TABLE drags AS ({base});\n\
         FROM drags AS a |> WHERE a.first > 0 |> ORDER BY a.last DESC |> LIMIT 1 |> SELECT a.last AS al\n\
         |> CROSS JOIN (FROM drags AS b |> WHERE b.first > 0 |> ORDER BY b.last DESC |> LIMIT 1 |> SELECT b.last AS bl)"
    );
    assert_eq!(kinds(&aliased_same), []);

    let aliased_diff = format!(
        "CREATE TEMP TABLE drags AS ({base});\n\
         FROM drags AS a |> WHERE a.first > 0 |> ORDER BY a.last DESC |> LIMIT 1 |> SELECT a.last AS al\n\
         |> CROSS JOIN (FROM drags AS b |> WHERE b.last > 0 |> ORDER BY b.last DESC |> LIMIT 1 |> SELECT b.last AS bl)"
    );
    assert_eq!(kinds(&aliased_diff), []);

    // `RestPlansEachFrame` over a `Front::Limit` with an intervening `Projection` between `Sort`
    // and `Limit` restores `node` cleanly back to the original plan node over `TableScan: events`.
    let text = |name: &str| Field::new(name, DataType::Utf8, true);
    let schema = Arc::new(Schema::new(vec![
        Field::new("seq", DataType::Int64, false),
        Field::new("type", DataType::Utf8, false),
        text("button"),
        text("key"),
        text("mark_id"),
        text("variable"),
        Field::new("x", DataType::Float64, true),
    ]));
    let events: Arc<dyn datafusion::catalog::TableProvider> =
        Arc::new(MemTable::try_new(schema, vec![vec![]]).unwrap());
    let catalog = MemoryCatalog::new().with_table(&["events"], events.clone());
    let script = "DECLARE detail BOOL DEFAULT TRUE;\n\
        FROM events |> ORDER BY seq DESC |> LIMIT 1 |> IF detail THEN (|> WHERE x > 0) ELSE ()";
    let parse = avenger_sql_syntax::parse(script);
    let analysis = analyze(
        &parse.syntax(),
        &catalog,
        &Library::new(),
        &Options::default(),
    );
    let original = analysis.plan.unwrap();
    // Insert a `Projection` between `Sort` and `Limit` inside the analyzed plan.
    use datafusion::common::tree_node::{Transformed, TreeNode};
    use datafusion::logical_expr::{LogicalPlan, LogicalPlanBuilder};
    let with_intervening = original
        .transform_down(|node| match node {
            LogicalPlan::Limit(mut limit) => {
                if let LogicalPlan::Sort(_) = limit.input.as_ref() {
                    let cols: Vec<_> = limit
                        .input
                        .schema()
                        .columns()
                        .into_iter()
                        .map(datafusion::logical_expr::Expr::Column)
                        .collect();
                    let projected = LogicalPlanBuilder::from((*limit.input).clone())
                        .project(cols)
                        .unwrap()
                        .build()
                        .unwrap();
                    limit.input = Arc::new(projected);
                    return Ok(Transformed::yes(LogicalPlan::Limit(limit)));
                }
                Ok(Transformed::no(LogicalPlan::Limit(limit)))
            }
            other => Ok(Transformed::no(other)),
        })
        .unwrap()
        .data;
    let s = split(&with_intervening, &events, &|_| Param::Value).unwrap();
    let h = hazards(&s, &|_| Param::Value);
    assert_eq!(h.len(), 1, "{h:?}");
    assert_eq!(h[0].kind, HazardKind::RestPlansEachFrame);
    let restored = h[0].node.as_ref().unwrap().display_indent().to_string();
    assert!(restored.contains("TableScan: events"), "{restored}");
    assert!(restored.contains("Limit:"), "{restored}");

    // Overflowing `LIMIT + OFFSET` over `MATCH_RECOGNIZE` reports `LatestMissed`.
    let overflow = format!("{base} |> ORDER BY last DESC |> LIMIT 9223372036854775807 OFFSET 1");
    let found = hazard(&overflow);
    assert_eq!(found.kind, HazardKind::LatestMissed);
    assert!(
        found.message.contains("the LIMIT is not a literal"),
        "{found}"
    );
}

#[test]
fn a_shared_temp_table_in_the_rest_over_a_front_does_not_emit_rest_plans_each_frame() {
    // A temp table with an aggregate (not cheap-inlined) read twice in the rest over a front
    // keeps a `Shared` node in the rest, which now resets cleanly across frames.
    let script = "\
        CREATE TEMP TABLE per_type AS (
            FROM events |> AGGREGATE COUNT(*) AS n GROUP BY type
        );
        CREATE TEMP TABLE ranked AS (
            FROM per_type |> AGGREGATE SUM(n) AS total, MAX(n) AS peak
        );
        FROM ranked AS a |> CROSS JOIN (FROM ranked AS b |> SELECT b.total AS total2)
    ";
    assert_eq!(kinds(script), []);
}
