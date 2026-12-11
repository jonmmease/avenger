//! The split of a query over `events` for a streaming runtime: the fronts that it accepts, and why
//! it rejects the rest, whose caller runs the batch plan.

use std::sync::Arc;

use avenger_sql::{
    analysis::{Options, analyze},
    catalog::MemoryCatalog,
    library::Library,
};
use avenger_streaming::split::{Front, Kind, Param, Reason, Split, split};
use datafusion::{
    arrow::datatypes::{DataType, Field, Schema, TimeUnit},
    common::tree_node::TreeNodeRecursion,
    datasource::MemTable,
    logical_expr::LogicalPlan,
};

fn catalog() -> (MemoryCatalog, Arc<dyn datafusion::catalog::TableProvider>) {
    let events = Arc::new(Schema::new(vec![
        Field::new("seq", DataType::Int64, false),
        Field::new(
            "ts",
            DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into())),
            false,
        ),
        Field::new("type", DataType::Utf8, false),
        Field::new("x", DataType::Float64, true),
        Field::new("target", DataType::Utf8, true),
    ]));
    let other = Arc::new(Schema::new(vec![Field::new(
        "target",
        DataType::Utf8,
        true,
    )]));
    let events: Arc<dyn datafusion::catalog::TableProvider> =
        Arc::new(MemTable::try_new(events, vec![vec![]]).unwrap());
    let catalog = MemoryCatalog::new()
        .with_table(&["events"], events.clone())
        .with_table(
            &["targets"],
            Arc::new(MemTable::try_new(other, vec![vec![]]).unwrap()),
        );
    (catalog, events)
}

/// The split of `query`, whose placeholders are values that a run binds, or the kinds of the
/// reasons for which it doesn't split.
fn split_of(query: &str) -> Result<Split, Vec<Kind>> {
    split_with(query, &|_| Param::Value)
}

fn plan_of(query: &str) -> (LogicalPlan, Arc<dyn datafusion::catalog::TableProvider>) {
    let parse = avenger_sql_syntax::parse(query);
    assert!(parse.ok(), "{query}: {:?}", parse.diagnostics());
    let (catalog, events) = catalog();
    let analysis = analyze(
        &parse.syntax(),
        &catalog,
        &Library::new(),
        &Options::default(),
    );
    assert!(
        analysis.diagnostics.is_empty(),
        "{query}: {:?}",
        analysis.diagnostics
    );
    (analysis.plan.expect("the query's plan"), events)
}

fn reasons_of(query: &str) -> Vec<Reason> {
    let (plan, events) = plan_of(query);
    split(&plan, &events, &|_| Param::Value).unwrap_err()
}

fn split_with(query: &str, param: &dyn Fn(&str) -> Param) -> Result<Split, Vec<Kind>> {
    let (plan, events) = plan_of(query);
    split(&plan, &events, param)
        .map_err(|reasons| reasons.iter().map(|reason| reason.kind).collect())
}

#[test]
fn the_fronts_split() {
    let cases = [
        (
            "FROM events |> AGGREGATE COUNT(*) AS n",
            "aggregate of 0 groups and 1 aggregates",
        ),
        (
            "FROM events |> WHERE type = 'click' |> AGGREGATE COUNT(*) AS n, MAX(x) AS hi GROUP BY target |> WHERE n >= 3 |> AGGREGATE COUNT(*) AS hot",
            "aggregate of 1 groups and 2 aggregates",
        ),
        (
            "FROM events |> EXTEND x * 2 AS double |> AGGREGATE ARRAY_AGG(double ORDER BY seq LIMIT 3) AS last GROUP BY type",
            "aggregate of 1 groups and 1 aggregates",
        ),
        (
            "FROM events |> ORDER BY seq DESC |> LIMIT 1",
            "limit of 1 after 0, by 1 keys",
        ),
        (
            "FROM events |> WHERE x IS NOT NULL |> ORDER BY x DESC, seq |> LIMIT 3 OFFSET 2 |> SELECT seq, x",
            "limit of 3 after 2, by 2 keys",
        ),
        (
            "FROM events |> AS e |> SELECT e.seq AS id, e.x |> ORDER BY x, id |> LIMIT 1",
            "limit of 1 after 0, by 2 keys",
        ),
        (
            "FROM events AS e |> WHERE e.type = 'click' |> AGGREGATE COUNT(*) AS n",
            "aggregate of 0 groups and 1 aggregates",
        ),
        // MATCH_RECOGNIZE, with the reach of PREV and NEXT.
        (
            "FROM events |> WHERE type = 'move' |> MATCH_RECOGNIZE(PARTITION BY target ORDER BY seq MEASURES COUNT(*) AS n PATTERN (a b+) DEFINE a AS TRUE, b AS x > PREV(x, 2) AND x < NEXT(x)) |> AGGREGATE MAX(n) AS longest",
            "match of 2 variables in 1 partitions, 2 rows back and 1 ahead",
        ),
        // A table function downstream of the front.
        (
            "FROM events |> AGGREGATE COUNT(*) AS n GROUP BY type, target |> CALL impute(type, [target], n, value => 0)",
            "aggregate of 2 groups and 1 aggregates",
        ),
        // `DISTINCT`, an aggregate grouped by every column.
        (
            "FROM events |> SELECT type, target |> DISTINCT",
            "aggregate of 2 groups and 0 aggregates",
        ),
        // Several reads of events, each with a front, which the downstream joins or unions.
        (
            "FROM events |> WHERE type = 'click' |> AGGREGATE COUNT(*) AS clicks GROUP BY target |> JOIN (FROM events |> WHERE type = 'move' |> AGGREGATE COUNT(*) AS moves GROUP BY target) AS m USING (target)",
            "aggregate of 1 groups and 1 aggregates; aggregate of 1 groups and 1 aggregates",
        ),
        (
            "FROM events |> ORDER BY seq DESC |> LIMIT 1 |> SELECT seq |> UNION ALL (FROM events |> AGGREGATE MAX(seq) AS seq)",
            "limit of 1 after 0, by 1 keys; aggregate of 0 groups and 1 aggregates",
        ),
        (
            "FROM events |> MATCH_RECOGNIZE(ORDER BY seq MEASURES COUNT(*) AS n PATTERN (a b+) DEFINE a AS type = 'down', b AS type = 'move') |> UNION ALL (FROM events |> MATCH_RECOGNIZE(ORDER BY seq MEASURES COUNT(*) AS n PATTERN (e) DEFINE e AS type = 'escape'))",
            "match of 2 variables in 0 partitions, 0 rows back and 0 ahead; match of 1 variables in 0 partitions, 0 rows back and 0 ahead",
        ),
        // A read in a subquery of an expression that reads no row around it, as the value of a
        // variable does: the subquery's plan has the front.
        (
            "FROM one_row |> SELECT IFNULL((FROM events |> ORDER BY seq DESC |> LIMIT 1 |> SELECT target), 'none') AS latest",
            "limit of 1 after 0, by 1 keys",
        ),
        (
            "FROM events |> WHERE type = 'click' |> AGGREGATE COUNT(*) AS n |> SELECT n, (FROM events |> AGGREGATE COUNT(*) AS c) AS total",
            "aggregate of 0 groups and 1 aggregates; aggregate of 0 groups and 1 aggregates",
        ),
        // Equal reads that the query writes at two places, each with a front of its own.
        (
            "FROM events |> AGGREGATE COUNT(*) AS n |> CROSS JOIN (FROM events |> AGGREGATE COUNT(*) AS n) AS again",
            "aggregate of 0 groups and 1 aggregates; aggregate of 0 groups and 1 aggregates",
        ),
        // The reads of one common table expression, whose outputs are equal, have one front.
        (
            "FROM one_row |> WITH counts AS (FROM events |> AGGREGATE COUNT(*) AS n) |> CROSS JOIN counts |> CROSS JOIN counts AS again",
            "aggregate of 0 groups and 1 aggregates",
        ),
        (
            "FROM one_row |> WITH counts AS (FROM events |> AGGREGATE COUNT(*) AS n) |> CROSS JOIN counts |> CROSS JOIN counts AS again |> CROSS JOIN (FROM events |> AGGREGATE MAX(x) AS hi)",
            "aggregate of 0 groups and 1 aggregates; aggregate of 0 groups and 1 aggregates",
        ),
    ];
    for (query, want) in cases {
        let found = match split_of(query) {
            Ok(split) => (split.fronts.iter())
                .map(|front| match &front.front {
                    Front::Aggregate { groups, aggregates } => format!(
                        "aggregate of {} groups and {} aggregates",
                        groups.len(),
                        aggregates.len()
                    ),
                    Front::Limit { order, skip, fetch } => {
                        format!("limit of {fetch} after {skip}, by {} keys", order.len())
                    }
                    Front::MatchRecognize(front) => format!(
                        "match of {} variables in {} partitions, {} rows back and {} ahead",
                        front.call.variables.len(),
                        front.partition.len(),
                        front.back,
                        front.ahead
                    ),
                })
                .collect::<Vec<_>>()
                .join("; "),
            Err(kinds) => format!("{kinds:?}"),
        };
        assert_eq!(found, want, "{query}");
    }
}

/// The names of the tables that `plan` scans, in its subqueries too, in the order of the plan.
fn scans(plan: &LogicalPlan) -> Vec<String> {
    let mut names = Vec::new();
    plan.apply_with_subqueries(|node| {
        if let LogicalPlan::TableScan(scan) = node {
            names.push(scan.table_name.to_string());
        }
        Ok(TreeNodeRecursion::Continue)
    })
    .unwrap();
    names
}

#[test]
fn the_downstream_reads_the_slot_of_one_front_at_each_of_its_equal_reads() {
    let split = split_of(
        "FROM one_row |> WITH counts AS (FROM events |> AGGREGATE COUNT(*) AS n) |> CROSS JOIN counts |> CROSS JOIN counts AS again |> CROSS JOIN (FROM events |> AGGREGATE MAX(x) AS hi)",
    )
    .unwrap();
    assert_eq!(split.fronts.len(), 2);
    // The slots have the names of the fronts that remain, without a gap.
    assert_eq!(scans(&split.downstream), ["front", "front", "front_1"]);
}

#[test]
fn the_other_shapes_are_rejected() {
    let cases: [(&str, &[Kind]); 20] = [
        // The review's cases: a descending order, subqueries, and the clock.
        (
            "FROM events |> MATCH_RECOGNIZE(ORDER BY seq DESC MEASURES COUNT(*) AS n PATTERN (a) DEFINE a AS TRUE)",
            &[Kind::MatchOrder],
        ),
        (
            "FROM targets AS t |> SELECT (FROM events |> WHERE target = t.target |> AGGREGATE COUNT(*) AS c) AS clicks",
            &[Kind::CorrelatedRead],
        ),
        (
            "FROM targets |> SELECT (FROM events |> SELECT x) AS x",
            &[Kind::NoFront],
        ),
        (
            "FROM events |> MATCH_RECOGNIZE(ORDER BY seq MEASURES COUNT(*) AS n PATTERN (a) DEFINE a AS x > (FROM targets |> AGGREGATE COUNT(*) AS c))",
            &[Kind::FrontSubquery],
        ),
        (
            "FROM events |> AGGREGATE COUNTIF(target IN (FROM targets |> SELECT target)) AS known",
            &[Kind::FrontSubquery],
        ),
        (
            "FROM events |> AGGREGATE COUNTIF(ts <= CURRENT_TIMESTAMP()) AS past",
            &[Kind::ChangingFunction],
        ),
        (
            "FROM events |> AGGREGATE MAX(ts) AS last |> SELECT TIMESTAMP_DIFF(CURRENT_TIMESTAMP(), last, SECOND) AS idle",
            &[Kind::ChangingFunction],
        ),
        (
            "FROM events |> JOIN events AS other USING (seq) |> AGGREGATE COUNT(*) AS n",
            &[Kind::Join],
        ),
        // One read of several without a front of its own.
        (
            "FROM events |> AGGREGATE COUNT(*) AS n |> CROSS JOIN (FROM events |> WHERE type = 'click' |> SELECT seq)",
            &[Kind::Join],
        ),
        (
            "FROM events |> JOIN targets USING (target) |> AGGREGATE COUNT(*) AS n",
            &[Kind::Join],
        ),
        ("FROM events |> WHERE type = 'click'", &[Kind::NoFront]),
        (
            "FROM events |> ORDER BY seq DESC",
            &[Kind::OrderWithoutLimit],
        ),
        (
            "FROM events |> ORDER BY x DESC |> LIMIT 1",
            &[Kind::OrderKey],
        ),
        (
            "FROM events |> ORDER BY seq DESC |> LIMIT @n",
            &[Kind::LimitNotLiteral],
        ),
        (
            "FROM events |> AGGREGATE COUNT(*) AS n GROUP BY ROLLUP (type, target)",
            &[Kind::GroupingSets],
        ),
        (
            "FROM events |> EXTEND ROW_NUMBER() OVER (ORDER BY seq) AS n |> AGGREGATE MAX(n) AS m",
            &[Kind::Window],
        ),
        (
            "FROM events |> AGGREGATE ANY_VALUE(target HAVING MAX x) AS rightmost",
            &[Kind::Window],
        ),
        (
            "FROM events |> WHERE ts > TIMESTAMP_SUB(CURRENT_TIMESTAMP(), INTERVAL 1 MINUTE) |> AGGREGATE COUNT(*) AS n",
            &[Kind::ChangingFunction],
        ),
        (
            "FROM events |> WHERE target IN (FROM targets |> SELECT target) |> AGGREGATE COUNT(*) AS n",
            &[Kind::StageSubquery],
        ),
        (
            "FROM events |> MATCH_RECOGNIZE(ORDER BY ts MEASURES COUNT(*) AS n PATTERN (a+) DEFINE a AS TRUE)",
            &[Kind::MatchOrder],
        ),
    ];
    for (query, want) in cases {
        let found = split_of(query).map(|_| ()).unwrap_err();
        assert_eq!(found, want, "{query}");
    }
}

#[test]
fn a_query_that_reads_no_events_is_its_own_downstream() {
    let split = split_of("FROM targets |> AGGREGATE COUNT(*) AS n").unwrap();
    assert!(split.fronts.is_empty());
    assert_eq!(scans(&split.downstream), ["targets"]);
    // A query that reads no events is never rejected for a time or volatile function.
    for query in [
        "FROM targets |> SELECT CURRENT_TIMESTAMP() AS now",
        "FROM targets |> SELECT RAND() AS r",
    ] {
        let split = split_of(query).unwrap();
        assert!(split.fronts.is_empty(), "{query}");
    }
}

#[test]
fn a_query_gives_the_reason_of_each_read_without_a_front() {
    let query = "FROM events |> EXTEND ROW_NUMBER() OVER (ORDER BY seq) AS n |> CROSS JOIN (FROM events |> WHERE type = 'click' |> SELECT seq AS other)";
    let found = split_of(query).map(|_| ()).unwrap_err();
    assert_eq!(found, [Kind::Window, Kind::Join]);
    // The reads under one node that ends their stages share its reason.
    let query = "FROM events |> CROSS JOIN (FROM events |> SELECT seq AS other)";
    let found = split_of(query).map(|_| ()).unwrap_err();
    assert_eq!(found, [Kind::Join]);
}

#[test]
fn rows_that_a_query_reads_at_several_places_have_no_front_over_the_events() {
    // The marks of a layer read the rows of the events at two places.
    let marks = "|> AGGREGATE layer(mark_symbol(x => MAX(x), y => MAX(x)), mark_text(x => value(0.5), y => value(0.5), text => ANY_VALUE(type))) AS chart";
    let found = split_of(&format!("FROM events |> WHERE type = 'click' {marks}"));
    assert_eq!(found.map(|_| ()).unwrap_err(), [Kind::SharedInput]);
    // An operator under such rows that is no front is the nearer cause.
    let query = format!("FROM events |> EXTEND LAG(x) OVER (ORDER BY seq) AS last {marks}");
    assert_eq!(split_of(&query).map(|_| ()).unwrap_err(), [Kind::Window]);
    // Over a front, the rows are part of the rest — including over `DISTINCT`.
    let query = format!("FROM events |> AGGREGATE MAX(x) AS x, ANY_VALUE(type) AS type {marks}");
    assert_eq!(split_of(&query).unwrap().fronts.len(), 1);
    let query = format!("FROM events |> SELECT type, x |> DISTINCT {marks}");
    assert_eq!(split_of(&query).unwrap().fronts.len(), 1);
    let query = "DECLARE detail BOOL DEFAULT TRUE;\nFROM events |> SELECT type, x |> DISTINCT |> IF detail THEN (|> WHERE x > 0) ELSE ()";
    assert_eq!(split_of(query).unwrap().fronts.len(), 1);
    let query = "FROM events |> SELECT type, target, seq |> DISTINCT |> CALL impute(type, [target], seq, value => 0)";
    assert_eq!(split_of(query).unwrap().fronts.len(), 1);
    // Non-table-function extension nodes (such as pipe `IF`) before a front report `Operator`,
    // not `TableFunction`.
    let query = "DECLARE detail BOOL DEFAULT TRUE;\nFROM events |> IF detail THEN (|> WHERE x > 0) ELSE () |> AGGREGATE COUNT(*) AS n";
    let reasons = reasons_of(query);
    assert_eq!(reasons.len(), 1);
    assert_eq!(reasons[0].kind, Kind::Operator);
    assert!(
        reasons[0].message.contains("The operator If reads"),
        "{}",
        reasons[0]
    );
}

#[test]
fn a_limit_of_a_constant_bounds_a_front() {
    let query = "DECLARE n INT64 DEFAULT 2;\nFROM events |> ORDER BY seq DESC |> LIMIT n OFFSET n";
    // A value that a run binds can change between frames, so it bounds no front.
    let found = split_of(query).map(|_| ()).unwrap_err();
    assert_eq!(found, [Kind::LimitNotLiteral]);
    // The plan that runs holds a constant as a literal, including constant arithmetic.
    let constant = |name: &str| match name {
        "__var_n" => Param::Constant,
        _ => Param::Value,
    };
    let constant_split = split_with(query, &constant).unwrap();
    assert!(matches!(
        constant_split.fronts[0].front,
        Front::Limit { .. }
    ));

    // Constant arithmetic in a `LogicalPlan::Limit` (such as `2 + 3` or `n + 1`) folds to a
    // literal bound or is accepted as a constant parameter expression, while negative literal
    // expressions are rejected.
    let (sample, events) = plan_of("FROM events |> ORDER BY seq DESC |> LIMIT 1");
    let limit_plan = |fetch: datafusion::logical_expr::Expr| {
        use datafusion::common::tree_node::{Transformed, TreeNode};
        sample
            .clone()
            .transform_down(|node| match node {
                LogicalPlan::Limit(mut limit) => {
                    limit.fetch = Some(Box::new(fetch.clone()));
                    Ok(Transformed::yes(LogicalPlan::Limit(limit)))
                }
                other => Ok(Transformed::no(other)),
            })
            .unwrap()
            .data
    };
    let expr_plan = limit_plan(
        datafusion::logical_expr::Expr::Placeholder(datafusion::logical_expr::expr::Placeholder {
            id: "$__var_n".into(),
            field: None,
        }) + datafusion::logical_expr::lit(1i64),
    );
    let result = split(&expr_plan, &events, &constant).unwrap();
    assert!(matches!(result.fronts[0].front, Front::Limit { .. }));

    let lit_plan =
        limit_plan(datafusion::logical_expr::lit(2i64) + datafusion::logical_expr::lit(3i64));
    let result = split(&lit_plan, &events, &|_| Param::Value).unwrap();
    assert!(matches!(
        result.fronts[0].front,
        Front::Limit { fetch: 5, .. }
    ));

    let neg_plan =
        limit_plan(datafusion::logical_expr::lit(2i64) - datafusion::logical_expr::lit(5i64));
    let err: Vec<_> = split(&neg_plan, &events, &|_| Param::Value)
        .unwrap_err()
        .into_iter()
        .map(|r| r.kind)
        .collect();
    assert_eq!(err, [Kind::LimitNotLiteral]);
}

#[test]
fn volatile_and_time_functions_name_why_they_change() {
    let rand_reasons =
        reasons_of("FROM events |> AGGREGATE COUNT(*) AS n |> SELECT RAND() AS r, n");
    assert_eq!(rand_reasons[0].kind, Kind::ChangingFunction);
    assert!(
        rand_reasons[0].message.contains("changes on each call"),
        "{}",
        rand_reasons[0]
    );
    let now_reasons = reasons_of(
        "FROM events |> AGGREGATE COUNT(*) AS n |> SELECT CURRENT_TIMESTAMP() AS now, n",
    );
    assert_eq!(now_reasons[0].kind, Kind::ChangingFunction);
    assert!(
        now_reasons[0].message.contains("changes as time passes"),
        "{}",
        now_reasons[0]
    );
}

#[test]
fn correlated_read_pinpoints_only_the_correlated_scan() {
    let query = "FROM events |> AGGREGATE COUNT(*) AS total |> CROSS JOIN (FROM targets |> SELECT (FROM events |> WHERE events.target = targets.target |> AGGREGATE COUNT(*)) AS n)";
    let reasons = reasons_of(query);
    assert_eq!(reasons.len(), 1);
    assert_eq!(reasons[0].kind, Kind::CorrelatedRead);
    assert!(reasons[0].read.is_some());
}

#[test]
fn a_downstream_of_the_latest_matches_keeps_the_first_final_rows() {
    let brush = "FROM events |> WHERE type IN ('down', 'move', 'up') |> MATCH_RECOGNIZE(ORDER BY seq MEASURES FIRST(dn.x) AS x0, LAST(mv.x) AS x1, COUNT(mv.x) AS moves, MAX(seq) AS last_seq PATTERN (dn mv* up?) DEFINE dn AS type = 'down', mv AS type = 'move', up AS type = 'up')";
    let cases = [
        // Row-wise stages, then the latest match, then more of the query.
        (
            format!(
                "{brush} |> WHERE moves > 0 |> ORDER BY last_seq DESC |> LIMIT 1 |> SELECT LEAST(x0, x1) AS lo"
            ),
            vec![(vec![0], false)],
        ),
        (
            format!("{brush} |> ORDER BY last_seq DESC |> LIMIT 2 OFFSET 1"),
            vec![(vec![1], false)],
        ),
        // The latest match in a subquery of an expression.
        (
            format!(
                "FROM one_row |> SELECT ({brush} |> ORDER BY last_seq DESC |> LIMIT 1 |> SELECT STRUCT(x0, x1)) AS span"
            ),
            vec![(vec![0], false)],
        ),
        // An aggregate of every match, and a front whose output changes its rows.
        (
            format!("{brush} |> AGGREGATE COUNT(*) AS drags"),
            vec![(vec![], true)],
        ),
        (
            "FROM events |> AGGREGATE COUNT(*) AS n GROUP BY type |> ORDER BY n DESC |> LIMIT 1"
                .to_string(),
            vec![(vec![], true)],
        ),
        // Each front of a query of several keeps its latest matches by its own reads, beside a
        // front of another kind too.
        (
            format!(
                "{brush} |> ORDER BY last_seq DESC |> LIMIT 1 |> UNION ALL ({brush} |> WHERE moves = 0 |> ORDER BY last_seq DESC |> LIMIT 2 OFFSET 1)"
            ),
            vec![(vec![0], false), (vec![1], false)],
        ),
        (
            format!(
                "{brush} |> ORDER BY last_seq DESC |> LIMIT 1 |> CROSS JOIN (FROM events |> AGGREGATE COUNT(*) AS n)"
            ),
            vec![(vec![0], false), (vec![], true)],
        ),
        // The matches of one common table expression that holds the order and the limit, at
        // two places: one front, whose latest rows are the rows of each read.
        (
            format!(
                "FROM one_row |> WITH latest AS ({brush} |> ORDER BY last_seq DESC |> LIMIT 1) |> SELECT (FROM latest |> SELECT x0) AS x0, (FROM latest |> SELECT x1) AS x1 |> CROSS JOIN (FROM events |> AGGREGATE COUNT(*) AS n)"
            ),
            vec![(vec![0], false), (vec![], true)],
        ),
        // Reads of the matches under limits that differ each get their own `Latest`, while a
        // mixed query with a full-history read keeps `Latest` for the ordered read and still reads
        // `front` for the aggregate.
        (
            format!(
                "FROM one_row |> WITH drags AS ({brush}) |> SELECT (FROM drags |> ORDER BY last_seq DESC |> LIMIT 1 |> SELECT x0) AS latest, (FROM drags |> ORDER BY last_seq DESC |> LIMIT 5 |> AGGREGATE MIN(x0)) AS least"
            ),
            vec![(vec![0, 0], false)],
        ),
        (
            format!(
                "FROM one_row |> WITH drags AS ({brush}) |> SELECT (FROM drags |> ORDER BY last_seq DESC |> LIMIT 1 |> SELECT x0) AS latest, (FROM drags |> AGGREGATE COUNT(*) AS n) AS count"
            ),
            vec![(vec![0], true)],
        ),
        // An ORDER BY with a subquery is not pulled into `Latest`.
        (
            format!(
                "{brush} |> ORDER BY (FROM targets |> AGGREGATE COUNT(*)) DESC, last_seq DESC |> LIMIT 1"
            ),
            vec![(vec![], true)],
        ),
    ];
    for (query, want) in cases {
        let split = split_of(&query).unwrap();
        let got: Vec<(Vec<usize>, bool)> = (split.fronts.iter())
            .map(|front| {
                (
                    front.latest.iter().map(|latest| latest.skip).collect(),
                    front.reads_all,
                )
            })
            .collect();
        assert_eq!(got, want, "{query}");
        // The rest reads the limited rows of each `Latest` consumer under collision-free names,
        // and the front's slot table whenever `reads_all` is true.
        let mut expected_tables: Vec<String> = Vec::new();
        for (index, front) in split.fronts.iter().enumerate() {
            let front_name = match index {
                0 => "front".to_string(),
                n => format!("front_{n}"),
            };
            if front.reads_all || front.latest.is_empty() {
                expected_tables.push(front_name);
            }
            for li in 0..front.latest.len() {
                let limited_name = match (index, li) {
                    (0, 0) => "limited".to_string(),
                    (n, 0) => format!("limited_{n}"),
                    (n, m) => format!("limited_{n}_{m}"),
                };
                expected_tables.push(limited_name);
            }
        }
        expected_tables.sort();
        let mut read = scans(&split.rest);
        read.retain(|name| name != "one_row" && name != "targets");
        read.sort();
        read.dedup();
        assert_eq!(read, expected_tables, "{query}");
    }
    // A selection state read after a front declines `latest` for that front instead of rejecting
    // the split.
    let filtered = format!("{brush} |> WHERE @brush |> ORDER BY last_seq DESC |> LIMIT 1");
    let state = |name: &str| match name {
        "brush" => Param::State,
        _ => Param::Value,
    };
    let split = split_with(&filtered, &state).unwrap();
    assert_eq!(split.fronts.len(), 1);
    assert!(split.fronts[0].latest.is_empty());
    assert!(split.fronts[0].reads_all);

    // A subquery inside `ORDER BY` (e.g. reading a second front) is not absorbed into `Latest`.
    let subq_sort =
        format!("{brush} |> ORDER BY (FROM events |> AGGREGATE COUNT(*)) DESC |> LIMIT 1");
    let split = split_of(&subq_sort).unwrap();
    assert_eq!(split.fronts.len(), 2);
    assert!(split.fronts[0].latest.is_empty());
    assert!(split.fronts[0].reads_all);

    // Structurally identical `ORDER BY ... LIMIT` reads of a raw matches temp table under
    // different `SubqueryAlias` names share one `Latest`, while semantically different reads each
    // get their own `Latest` without retaining full history.
    let aliased_same = format!(
        "CREATE TEMP TABLE drags AS ({brush});\n\
         FROM drags AS a |> WHERE a.x0 > 0 |> ORDER BY a.last_seq DESC |> LIMIT 1 |> SELECT a.x0 AS ax\n\
         |> CROSS JOIN (FROM drags AS b |> WHERE b.x0 > 0 |> ORDER BY b.last_seq DESC |> LIMIT 1 |> SELECT b.x0 AS bx)"
    );
    let split = split_of(&aliased_same).unwrap();
    assert_eq!(split.fronts.len(), 1);
    assert_eq!(split.fronts[0].latest.len(), 1);
    assert!(!split.fronts[0].reads_all);

    let aliased_diff = format!(
        "CREATE TEMP TABLE drags AS ({brush});\n\
         FROM drags AS a |> WHERE a.x0 > 0 |> ORDER BY a.last_seq DESC |> LIMIT 1 |> SELECT a.x0 AS ax\n\
         |> CROSS JOIN (FROM drags AS b |> WHERE b.x1 > 0 |> ORDER BY b.last_seq DESC |> LIMIT 1 |> SELECT b.x0 AS bx)"
    );
    let split = split_of(&aliased_diff).unwrap();
    assert_eq!(split.fronts.len(), 1);
    assert_eq!(split.fronts[0].latest.len(), 2);
    assert!(!split.fronts[0].reads_all);

    // Multi-front multi-latest slot names stay collision-free (`limited`, `limited_0_1`, `limited_1`, `limited_1_1`).
    let multi_front = format!(
        "CREATE TEMP TABLE d0 AS ({brush});\n\
         CREATE TEMP TABLE d1 AS ({brush} |> WHERE x0 IS NOT NULL);\n\
         FROM d0 AS a0 |> ORDER BY a0.last_seq DESC |> LIMIT 1 |> SELECT a0.x0 AS a0x\n\
         |> CROSS JOIN (FROM d0 AS b0 |> ORDER BY b0.last_seq ASC |> LIMIT 1 |> SELECT b0.x0 AS b0x)\n\
         |> CROSS JOIN (FROM d1 AS a1 |> ORDER BY a1.last_seq DESC |> LIMIT 1 |> SELECT a1.x0 AS a1x)\n\
         |> CROSS JOIN (FROM d1 AS b1 |> ORDER BY b1.last_seq ASC |> LIMIT 1 |> SELECT b1.x0 AS b1x)"
    );
    let split = split_of(&multi_front).unwrap();
    assert_eq!(split.fronts.len(), 2);
    assert_eq!(split.fronts[0].latest.len(), 2);
    assert_eq!(split.fronts[1].latest.len(), 2);
    assert!(!split.fronts[0].reads_all);
    assert!(!split.fronts[1].reads_all);
    let mut names = scans(&split.rest);
    names.sort();
    assert_eq!(
        names,
        ["limited", "limited_0_1", "limited_1", "limited_1_1"]
    );

    // `LIMIT 0` over `MATCH_RECOGNIZE` keeps `Latest`.
    let limit_zero = format!("{brush} |> ORDER BY last_seq DESC |> LIMIT 0");
    let split = split_of(&limit_zero).unwrap();
    assert_eq!(split.fronts.len(), 1);
    assert_eq!(split.fronts[0].latest.len(), 1);
    assert_eq!(split.fronts[0].latest[0].skip, 0);
    assert!(!split.fronts[0].reads_all);

    // Overflowing `skip + fetch` (> i64::MAX) is rejected cleanly without panicking.
    let overflow_limit = "FROM events |> ORDER BY seq DESC |> LIMIT 9223372036854775807 OFFSET 1";
    let reasons = split_of(overflow_limit).unwrap_err();
    assert_eq!(reasons[0], Kind::LimitNotLiteral);

    let overflow_latest =
        format!("{brush} |> ORDER BY last_seq DESC |> LIMIT 9223372036854775807 OFFSET 1");
    let split = split_of(&overflow_latest).unwrap();
    assert_eq!(split.fronts.len(), 1);
    assert!(split.fronts[0].latest.is_empty());
    assert!(split.fronts[0].reads_all);
}

#[test]
fn projection_and_subquery_alias_between_sort_and_limit_are_accepted_but_filter_is_rejected() {
    use datafusion::{
        datasource::provider_as_source,
        logical_expr::{LogicalPlanBuilder, col, lit},
    };

    let (_, events) = catalog();
    let scan = LogicalPlanBuilder::scan("events", provider_as_source(events.clone()), None)
        .unwrap()
        .build()
        .unwrap();

    // 1. `Front::Limit` with `Projection` + `SubqueryAlias` between `Sort` and `Limit`:
    //    Limit -> Projection(s.x) -> SubqueryAlias("s") -> Sort(seq DESC) -> TableScan(events)
    let front_plan = LogicalPlanBuilder::from(scan.clone())
        .sort(vec![col("events.seq").sort(false, false)])
        .unwrap()
        .alias("s")
        .unwrap()
        .project(vec![col("s.x")])
        .unwrap()
        .limit(1, Some(3))
        .unwrap()
        .build()
        .unwrap();
    let s = split(&front_plan, &events, &|_| Param::Value).unwrap();
    assert_eq!(s.fronts.len(), 1);
    assert!(matches!(
        s.fronts[0].front,
        Front::Limit {
            skip: 1,
            fetch: 3,
            ..
        }
    ));
    let downstream_text = s.downstream.display_indent().to_string();
    assert!(
        downstream_text.contains("Projection: s.x")
            && downstream_text.contains("SubqueryAlias: s")
            && downstream_text.contains("TableScan: front"),
        "{downstream_text}"
    );

    // 2. `Filter` between `Sort` and `Limit` MUST NOT commute past `Limit` -> `OrderWithoutLimit`.
    let filter_plan = LogicalPlanBuilder::from(scan)
        .sort(vec![col("events.seq").sort(false, false)])
        .unwrap()
        .filter(col("events.x").gt(lit(0.0)))
        .unwrap()
        .limit(0, Some(1))
        .unwrap()
        .build()
        .unwrap();
    let err: Vec<_> = split(&filter_plan, &events, &|_| Param::Value)
        .unwrap_err()
        .into_iter()
        .map(|r| r.kind)
        .collect();
    assert_eq!(err, [Kind::OrderWithoutLimit]);

    // 3. `Latest` with `Projection` + `SubqueryAlias` between `Sort` and `Limit`: two reads
    //    differing only in their post-`Sort` projections share ONE `Latest`.
    let brush = "FROM events |> WHERE type IN ('down', 'move', 'up') |> MATCH_RECOGNIZE(ORDER BY seq MEASURES FIRST(dn.x) AS x0, LAST(mv.x) AS x1, COUNT(mv.x) AS moves, MAX(seq) AS last_seq PATTERN (dn mv* up?) DEFINE dn AS type = 'down', mv AS type = 'move', up AS type = 'up')";
    let (mr_plan, mr_events) = plan_of(brush);
    let left = LogicalPlanBuilder::from(mr_plan.clone())
        .sort(vec![col("last_seq").sort(false, false)])
        .unwrap()
        .alias("a")
        .unwrap()
        .project(vec![col("a.x0").alias("ax0")])
        .unwrap()
        .limit(0, Some(1))
        .unwrap()
        .build()
        .unwrap();
    let right = LogicalPlanBuilder::from(mr_plan)
        .sort(vec![col("last_seq").sort(false, false)])
        .unwrap()
        .alias("b")
        .unwrap()
        .project(vec![col("b.x1").alias("bx1")])
        .unwrap()
        .limit(0, Some(1))
        .unwrap()
        .build()
        .unwrap();
    let joined = LogicalPlanBuilder::from(left)
        .cross_join(right)
        .unwrap()
        .build()
        .unwrap();
    let s = split(&joined, &mr_events, &|_| Param::Value).unwrap();
    assert_eq!(s.fronts.len(), 1);
    assert_eq!(s.fronts[0].latest.len(), 1);
    assert!(!s.fronts[0].reads_all);
    let mut read = scans(&s.rest);
    read.sort();
    read.dedup();
    assert_eq!(read, ["limited"]);
}

#[test]
fn the_stages_give_the_bounds_of_their_conditions() {
    // The column, the comparison with the column on its left, and the value of each bound.
    let bounds = |query: &str| -> Vec<String> {
        let split = split_of(query).unwrap_or_else(|kinds| panic!("{query}: {kinds:?}"));
        (split.fronts[0].bounds().iter())
            .map(|bound| format!("{} {} {}", bound.column, bound.op, bound.value))
            .collect()
    };
    let count = "AGGREGATE COUNT(*) AS n";
    for (condition, want) in [
        // Each comparison, of `seq` and of a timestamp.
        ("seq >= @a", vec!["seq >= CAST($a AS Int64)"]),
        ("seq > 10", vec!["seq > Int64(10)"]),
        ("ts = @t", vec!["ts = CAST($t AS Timestamp(µs, \"UTC\"))"]),
        ("ts <= @t", vec!["ts <= CAST($t AS Timestamp(µs, \"UTC\"))"]),
        ("seq < @a", vec!["seq < CAST($a AS Int64)"]),
        // The value on the left.
        ("@a <= seq", vec!["seq >= CAST($a AS Int64)"]),
        ("@t > ts", vec!["ts < CAST($t AS Timestamp(µs, \"UTC\"))"]),
        // A value of literals, parameters, and arithmetic.
        ("seq > @a - 10", vec!["seq > CAST($a AS Int64) - Int64(10)"]),
        (
            "ts >= CAST(@t AS TIMESTAMP) - INTERVAL 1 SECOND",
            vec![
                "ts >= CAST($t AS Timestamp(µs, \"UTC\")) - $interval(Int64(1), Int64(2), Int64(1000000000))",
            ],
        ),
        (
            "ts >= TIMESTAMP '2026-01-01 00:00:00+00'",
            vec!["ts >= TimestampMicrosecond(1767225600000000, Some(\"UTC\"))"],
        ),
        // Each condition of an `AND`, beside the conditions that bound no column.
        (
            "type = 'click' AND seq >= @a AND ts < @t",
            vec![
                "seq >= CAST($a AS Int64)",
                "ts < CAST($t AS Timestamp(µs, \"UTC\"))",
            ],
        ),
        // A condition under an `OR` or a `NOT` passes rows outside the bound.
        ("seq >= @a OR type = 'click'", vec![]),
        ("NOT seq >= @a", vec![]),
        // An expression of the column is no bound of the column.
        ("seq + 1 >= @a", vec![]),
        ("CAST(seq AS FLOAT64) >= 1.5", vec![]),
        // The other comparisons, the other columns, and a value that reads a row.
        ("seq != @a", vec![]),
        ("x >= @x", vec![]),
        ("seq >= CAST(x AS INT64)", vec![]),
        // `BETWEEN` gives both lower and upper bounds; `NOT BETWEEN` gives none.
        (
            "seq BETWEEN @a AND @b",
            vec!["seq >= CAST($a AS Int64)", "seq <= CAST($b AS Int64)"],
        ),
        (
            "ts BETWEEN @t1 AND @t2",
            vec![
                "ts >= CAST($t1 AS Timestamp(µs, \"UTC\"))",
                "ts <= CAST($t2 AS Timestamp(µs, \"UTC\"))",
            ],
        ),
        ("seq NOT BETWEEN @a AND @b", vec![]),
    ] {
        let query = format!("FROM events |> WHERE {condition} |> {count}");
        assert_eq!(bounds(&query), want, "{condition}");
    }
    // The column reaches the condition through a projection that renames it, or that computes
    // other columns beside it, and each `WHERE` of the stages gives its bounds.
    for (stages, want) in [
        (
            "SELECT seq, ts AS t, upper(type) AS type |> WHERE t >= @t",
            vec!["ts >= CAST($t AS Timestamp(µs, \"UTC\"))"],
        ),
        (
            "AS e |> WHERE e.seq > @a |> SELECT seq, x |> WHERE seq <= @b",
            vec!["seq <= CAST($b AS Int64)", "seq > CAST($a AS Int64)"],
        ),
        // A column that a projection computes is no column of the events.
        ("SELECT seq + 1 AS seq |> WHERE seq >= @a", vec![]),
        (
            "SELECT seq AS ts |> WHERE ts >= @a",
            vec!["seq >= CAST($a AS Int64)"],
        ),
    ] {
        let query = format!("FROM events |> {stages} |> {count}");
        assert_eq!(bounds(&query), want, "{stages}");
    }
    // A column named `seq` whose type is not `Int64` is not treated as the log's `seq` bound.
    let schema = Arc::new(Schema::new(vec![Field::new("seq", DataType::Utf8, false)]));
    let table: Arc<dyn datafusion::catalog::TableProvider> =
        Arc::new(MemTable::try_new(schema, vec![vec![]]).unwrap());
    let catalog = MemoryCatalog::new().with_table(&["events"], table.clone());
    let parse =
        avenger_sql_syntax::parse("FROM events |> WHERE seq >= 'a' |> AGGREGATE COUNT(*) AS n");
    let analysis = analyze(
        &parse.syntax(),
        &catalog,
        &Library::new(),
        &Options::default(),
    );
    let plan = analysis.plan.expect("non-int64 seq plan");
    let split = split(&plan, &table, &|_| Param::Value).unwrap();
    assert!(split.fronts[0].bounds().is_empty());
}
