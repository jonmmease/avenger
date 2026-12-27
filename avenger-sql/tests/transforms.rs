//! The transforms of avenger-datafusion-transforms through the pass: a chart of `bin`'s bins,
//! `lump` with its scopes, `|> CALL impute(...)` and `FROM impute(...)`, and the errors of each
//! at their text.

mod pass;

use pass::{errors, rows};

/// The rows of `text` and the line of its column names, sorted, as cells separated by ` | `,
/// with `NULL` for an empty cell.
async fn lines(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = (rows(text).await.into_iter())
        .filter(|line| line.starts_with('|'))
        .map(|line| {
            let cells: Vec<&str> = (line.trim_matches('|').split('|'))
                .map(|cell| match cell.trim() {
                    "" => "NULL",
                    cell => cell,
                })
                .collect();
            cells.join(" | ")
        })
        .collect();
    lines.sort();
    lines
}

#[tokio::test]
async fn a_chart_reads_the_bins_of_a_transform() {
    let query = "FROM penguins
|> WHERE body_mass_g IS NOT NULL
|> EXTEND bin(body_mass_g) OVER () AS b
|> AGGREGATE COUNT(*) AS n GROUP BY b
|> AGGREGATE mark_bar(x => b, y => n) AS chart";
    let charts = pass::charts(query).await;
    assert_eq!(charts.len(), 1);
    let chart = &charts[0];
    let Some(avenger_chart::proto::node::Node::Plot(plot)) = &chart.root().node else {
        panic!("a plot")
    };
    let layer = avenger_chart::LayerRef::of(plot).remove(0);
    let table = chart.table(layer.table().unwrap());
    assert!(table.num_rows() > 5, "the bins of the body masses");
    let bins = table
        .schema()
        .field_with_name("b")
        .unwrap()
        .data_type()
        .clone();
    assert!(
        matches!(bins, arrow::datatypes::DataType::Struct(_)),
        "{bins}"
    );
}

#[tokio::test]
async fn lump_keeps_the_heaviest_categories_of_each_partition() {
    // Adelie lives on three islands, the most of them on Dream; the others on one each.
    let found = lines(
        "FROM penguins
|> EXTEND lump(island, n => 1) OVER (PARTITION BY species) AS l
|> EXTEND
     MATCH l WHEN { kind: 'kept', value, ... } THEN value ELSE NULL END AS kept,
     MATCH l WHEN { kind: 'other', label, ... } THEN label ELSE NULL END AS other,
     MATCH l WHEN { kind: 'kept', ... } THEN 1 WHEN { kind: 'other', category_count, ... } THEN category_count END AS cat_count
|> AGGREGATE COUNT(*) AS c, MAX(cat_count) AS k GROUP BY species, kept, other",
    )
    .await;
    assert_eq!(
        found,
        [
            "Adelie | Dream | NULL | 56 | 1",
            "Adelie | NULL | Other | 96 | 2",
            "Chinstrap | Dream | NULL | 68 | 1",
            "Gentoo | Biscoe | NULL | 124 | 1",
            "species | kept | other | c | k",
        ]
    );
}

#[tokio::test]
async fn the_keep_of_lump_reads_aggregates_and_windows_of_the_categories() {
    // Gentoo and Adelie weigh the most; Chinstrap is a fifth of the penguins.
    let want = [
        "Adelie | NULL | 152",
        "Gentoo | NULL | 124",
        "NULL | Rest | 68",
        "kept | other | c",
    ];
    for keep in [
        "weight => SUM(body_mass_g), keep => ROW_NUMBER() OVER ranked <= 2",
        "keep => COUNT(*) >= 0.3 * SUM(COUNT(*)) OVER ()",
        "keep => SUM(COUNT(*)) OVER (ranked ROWS UNBOUNDED PRECEDING) - COUNT(*) < 0.6 * SUM(COUNT(*)) OVER ()",
        "keep => species != 'Chinstrap' AND COUNT(*) > 100",
    ] {
        let text = format!(
            "FROM penguins
|> EXTEND lump(species, {keep}, other => 'Rest') OVER () AS l
|> EXTEND
     MATCH l WHEN {{ kind: 'kept', value, ... }} THEN value ELSE NULL END AS kept,
     MATCH l WHEN {{ kind: 'other', label, ... }} THEN label ELSE NULL END AS other
|> AGGREGATE COUNT(*) AS c GROUP BY kept, other"
        );
        assert_eq!(lines(&text).await, want, "{keep}");
    }
}

#[tokio::test]
async fn a_lump_filters_the_rows_in_a_pipe_where() {
    // A pipe WHERE computes its windows over the rows before it, as GoogleSQL's does.
    let found = lines(
        "FROM penguins |> WHERE lump(island, n => 1) OVER ().kind = 'kept' |> AGGREGATE COUNT(*) AS n",
    )
    .await;
    assert_eq!(found, ["168", "n"]);
}

#[tokio::test]
async fn lumps_beside_other_windows_have_columns_of_their_own() {
    let found = lines(
        "FROM penguins
|> EXTEND lump(island, n => 1) OVER () AS a, lump(island, n => 2) OVER () AS b, COUNT(*) OVER () AS total
|> EXTEND
     MATCH a WHEN { kind: 'kept', value, ... } THEN value ELSE NULL END AS ak,
     MATCH b WHEN { kind: 'kept', value, ... } THEN value ELSE NULL END AS bk
|> AGGREGATE COUNT(*) AS c GROUP BY ak AS a, bk AS b, total",
    )
    .await;
    assert_eq!(
        found,
        [
            "Biscoe | Biscoe | 344 | 168",
            "NULL | Dream | 344 | 124",
            "NULL | NULL | 344 | 52",
            "a | b | total | c",
        ]
    );
}

#[tokio::test]
async fn the_null_category_of_lump() {
    // `keep` keeps the NULL category as a category of its own, and `drop` gives its rows no lump.
    for (mode, want) in [
        (
            "keep",
            [
                "MALE | NULL | 168",
                "NULL | NULL | 11",
                "NULL | Other | 165",
                "kept | other | c",
            ],
        ),
        (
            "other",
            [
                "MALE | NULL | 168",
                "NULL | Other | 176",
                "kept | other | c",
                "",
            ],
        ),
        (
            "drop",
            [
                "MALE | NULL | 168",
                "NULL | NULL | 11",
                "NULL | Other | 165",
                "kept | other | c",
            ],
        ),
    ] {
        let text = format!(
            "FROM penguins
|> EXTEND lump(sex, n => 1, null_category => '{mode}') OVER () AS l
|> EXTEND
     MATCH l WHEN {{ kind: 'kept', value, ... }} THEN value ELSE NULL END AS kept,
     MATCH l WHEN {{ kind: 'other', label, ... }} THEN label ELSE NULL END AS other
|> AGGREGATE COUNT(*) AS c GROUP BY kept, other"
        );
        let want: Vec<&str> = want.into_iter().filter(|line| !line.is_empty()).collect();
        assert_eq!(lines(&text).await, want, "{mode}");
    }
    // Dropped, the NULL category's rows have no lump.
    let found = lines(
        "FROM penguins
|> EXTEND lump(sex, n => 1, null_category => 'drop') OVER () AS l
|> WHERE l IS NULL
|> AGGREGATE COUNT(*) AS c",
    )
    .await;
    assert_eq!(found, ["11", "c"]);
    // Inline non-simple lump() over a Utf8 column works inside MATCH, IS, and CAST.
    let inline = lines(
        "FROM penguins
|> EXTEND
     MATCH lump(island, n => 1) OVER ()
         WHEN { kind: 'kept', value, ... } THEN value
         WHEN { kind: 'other', label, ... } THEN label
     END AS lbl,
     lump(island, n => 1) OVER () IS STRUCT<kind 'kept', value STRING, weight FLOAT64> AS is_kept,
     SAFE_CAST(lump(island, n => 1) OVER () AS STRUCT<kind 'kept', value STRING, weight FLOAT64>).value AS kept_val
|> AGGREGATE COUNT(*) AS c GROUP BY lbl, is_kept, kept_val IS NOT NULL
|> ORDER BY c DESC",
    )
    .await;
    assert!(
        inline.iter().any(|l| l.starts_with("Biscoe | true | true |")),
        "{inline:?}"
    );
    assert!(
        inline.iter().any(|l| l.starts_with("Other | false | false |")),
        "{inline:?}"
    );
}

#[test]
fn the_errors_of_lump_are_at_their_text() {
    let cases = [
        ("lump(island) OVER ()", "lump takes exactly one of n and keep", "lump(island) OVER ()"),
        ("lump(island, n => 1, keep => TRUE) OVER ()", "lump takes exactly one of n and keep", "lump(island, n => 1, keep => TRUE) OVER ()"),
        ("lump(island, n => 0) OVER ()", "The n of lump is a positive INT64 literal or an INT64 variable", "0"),
        ("lump(island, top => 1) OVER ()", "lump has no parameter named `top`", "top => 1"),
        ("lump(island, n => 1, n => 2) OVER ()", "The argument n of lump is given twice", "n => 2"),
        ("lump(island, n => 1, null_category => 'rank') OVER ()", "The null_category of lump is 'keep', 'other' or 'drop'; found 'rank'", "null_category => 'rank'"),
        ("lump(island, n => 1, other => 1) OVER ()", "The argument other of lump must be a STRING literal or variable", "1"),
        ("lump(island, n => 1, weight => body_mass_g) OVER ()", "The weight of lump is an aggregate of the rows of each category, such as SUM(tons)", "body_mass_g"),
        ("lump(island, n => 1, weight => SUM(body_mass_g) + body_mass_g) OVER ()", "The weight of lump reads the rows of each category through aggregates, and body_mass_g is not in one", "SUM(body_mass_g) + body_mass_g"),
        ("lump(island, n => 1, weight => MAX(species)) OVER ()", "The weight of lump is a number; found STRING", "MAX(species)"),
        ("lump(island, n => 1, weight => COUNT(*) OVER ()) OVER ()", "Analytic function COUNT not allowed in the weight of lump", "COUNT(*) OVER ()"),
        ("lump(island, keep => COUNT(*)) OVER ()", "The keep of lump is a condition, a BOOL; found INT64", "COUNT(*)"),
        ("lump(island, keep => body_mass_g > 5000) OVER ()", "The keep of lump reads the rows of each category through aggregates, such as SUM(tons) > 10, and body_mass_g is not in one", "body_mass_g > 5000"),
        ("lump(island, keep => MAX(SUM(body_mass_g)) > 1) OVER ()", "Aggregations of aggregations are not allowed", "SUM(body_mass_g)"),
        ("lump(island, keep => COUNT(*) >= 0.2 * SUM(COUNT(*)) OVER (PARTITION BY species)) OVER ()", "A window in the keep of lump runs over the categories of the lump's partition, so it takes no PARTITION BY", "OVER (PARTITION BY species)"),
        ("lump(island, keep => RANK() OVER (ranked ORDER BY island) <= 2) OVER ()", "ORDER BY cannot be specified when the named window ranked has one", "(ranked ORDER BY island)"),
        ("lump(island, keep => RANK() OVER w <= 2) OVER ()", "Unrecognized window alias w; the keep of lump has the window ranked", "w"),
        ("lump(DISTINCT island, n => 1) OVER ()", "lump takes its category and named arguments, and no other clause", "lump(DISTINCT island, n => 1) OVER ()"),
        ("lump(island, n => 1) OVER (ORDER BY island)", "Window ORDER BY is not allowed for analytic function lump", "OVER (ORDER BY island)"),
        ("lump(island, n => 1)", "Analytic function lump cannot be called without an OVER clause", "lump(island, n => 1)"),
    ];
    let mut failures = Vec::new();
    for (call, message, at) in cases {
        let text = format!("FROM penguins |> EXTEND {call} AS l");
        let found = errors(&text);
        let want = vec![(message.to_string(), at.to_string())];
        if found != want {
            failures.push(format!("{call}:\n  found {found:?}\n  want  {want:?}"));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[tokio::test]
async fn bins_of_one_value_with_other_options_have_columns_of_their_own() {
    // Two calls of one value differ in their options, and a partition can be an expression: the
    // mass of 4000 is in the last bin of the lighter partition.
    let found = lines(
        "FROM penguins
|> WHERE body_mass_g IS NOT NULL
|> EXTEND bin(body_mass_g, maxbins => 2) OVER () AS a, bin(body_mass_g, step => 1000) OVER (PARTITION BY body_mass_g > 4000) AS b
|> AGGREGATE COUNT(*) AS c GROUP BY a.start AS a, b.start AS b",
    )
    .await;
    assert_eq!(
        found,
        [
            "2000.0 | 2000.0 | 9",
            "2000.0 | 3000.0 | 156",
            "4000.0 | 3000.0 | 5",
            "4000.0 | 4000.0 | 105",
            "4000.0 | 5000.0 | 63",
            "6000.0 | 6000.0 | 4",
            "a | b | c",
        ]
    );
}

#[tokio::test]
async fn a_unit_of_weeks_names_the_first_day_of_its_weeks() {
    // Wednesday, March 13, 2024 is in the Sunday week from March 10 and the Monday week from
    // March 11, which a unit names or `week_start` gives.
    let day = "FROM UNNEST([DATE '2024-03-13']) AS d |> EXTEND";
    for (call, start, unit) in [
        (
            "timeunit(d, unit => 'week') OVER ()",
            "2024-03-10",
            "week(1)",
        ),
        (
            "timeunit(d, unit => 'week(2)') OVER ()",
            "2024-03-11",
            "week(2)",
        ),
        (
            "timeunit(d, unit => 'week', week_start => 2) OVER ()",
            "2024-03-11",
            "week(2)",
        ),
    ] {
        let found = lines(&format!("{day} {call} AS u |> SELECT u.start, u.unit")).await;
        assert_eq!(
            found,
            [format!("{start} | {unit}"), "start | unit".to_string()],
            "{call}"
        );
    }
}

#[test]
fn the_errors_of_the_options_of_window_transforms_are_at_their_text() {
    let cases = [
        (
            "bin(body_mass_g, maxbins => 0) OVER ()",
            "The maxbins of bin must be a positive number, not 0",
            "maxbins => 0",
        ),
        (
            "bin(body_mass_g, maxbins => body_mass_g) OVER ()",
            "`maxbins` takes a constant",
            "maxbins => body_mass_g",
        ),
        (
            "bin(body_mass_g, extent => [1, 2, 3]) OVER ()",
            "`extent` takes two numbers, as `[low, high]`",
            "extent => [1, 2, 3]",
        ),
        (
            "timeunit(DATE '2024-01-01', unit => '0 months') OVER ()",
            "The count of the unit '0 months' must be a positive integer",
            "unit => '0 months'",
        ),
        (
            "timeunit(DATE '2024-01-01', unit => 'hour') OVER ()",
            "The unit 'hour' is shorter than one day, so it does not apply to a DATE",
            "unit => 'hour'",
        ),
        (
            "timeunit(DATE '2024-01-01', unit => 'month', maxbins => 10) OVER ()",
            "timeunit takes unit or maxbins, not both: an explicit unit has no automatic choice",
            "maxbins => 10",
        ),
        (
            "timeunit(DATE '2024-01-01', unit => 'week(2)', week_start => 1) OVER ()",
            "The unit of timeunit starts its weeks on day 2, but the weeks of the call start on day 1",
            "unit => 'week(2)'",
        ),
        (
            "timeunit(DATE '2024-01-01', unit => 'week', week_start => 9) OVER ()",
            "The week_start of timeunit is a day from 1 for Sunday to 7 for Saturday, not 9",
            "week_start => 9",
        ),
        (
            "stack(body_mass_g, offset => 'up') OVER (ORDER BY species)",
            "No matching signature for function stack: unable to coerce type STRING to expected type 'center' | 'normalize' | 'zero'",
            "offset => 'up'",
        ),
    ];
    let mut failures = Vec::new();
    for (call, message, at) in cases {
        let text = format!("FROM penguins |> EXTEND {call} AS t");
        let found = errors(&text);
        let want = vec![(message.to_string(), at.to_string())];
        if found != want {
            failures.push(format!("{call}:\n  found {found:?}\n  want  {want:?}"));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

/// The counts of the penguins of each species and island.
const COUNTS: &str = "FROM penguins |> AGGREGATE COUNT(*) AS n GROUP BY species, island";

#[tokio::test]
async fn a_pipe_call_of_impute_adds_the_missing_rows() {
    // The penguins have 5 of the 9 pairs of a species and an island, and `impute` adds the rest.
    let found = lines(&format!(
        "{COUNTS} |> CALL impute(island, [species], n, value => 0, flag => 'imputed') |> AGGREGATE COUNT(*) AS c, SUM(n) AS s GROUP BY imputed"
    ))
    .await;
    assert_eq!(
        found,
        ["false | 5 | 344", "imputed | c | s", "true | 4 | 0"]
    );
    // Each partition has its own keys and groups.
    let found = lines(
        "FROM penguins |> WHERE sex IS NOT NULL
|> AGGREGATE COUNT(*) AS n GROUP BY sex, species, island
|> CALL impute(island, [species], n, value => 0, partition_by => [sex]) AS i
|> AGGREGATE COUNT(*) AS c GROUP BY i.sex",
    )
    .await;
    assert_eq!(found, ["FEMALE | 9", "MALE | 9", "sex | c"]);
}

#[tokio::test]
async fn impute_in_from_takes_a_table_or_a_query() {
    let script = format!(
        "CREATE TABLE counts AS ({COUNTS});
FROM impute(TABLE counts, island, [species], n, method => 'max') AS i
|> WHERE i.species = 'Chinstrap'
|> SELECT i.island, i.n
|> ORDER BY island"
    );
    let found = pass::table_text(&script).await;
    let found: Vec<&str> = found.lines().filter(|line| line.starts_with('|')).collect();
    assert_eq!(
        found,
        [
            "| island    | n  |",
            "| Biscoe    | 68 |",
            "| Dream     | 68 |",
            "| Torgersen | 68 |",
        ]
    );
    let found = lines(&format!(
        "FROM impute(({COUNTS}), island, [species], n, value => 0) |> AGGREGATE COUNT(*) AS c"
    ))
    .await;
    assert_eq!(found, ["9", "c"]);
}

#[test]
fn the_errors_of_impute_are_at_their_text() {
    let cases = [
        ("FROM penguins |> CALL impute(island, [species], n, value => 0)", "Unrecognized name: n", "n"),
        ("FROM t |> CALL impute(x + 1, [], s, value => 'z')", "The key of impute is a column of its input", "x + 1"),
        ("FROM t |> CALL impute(x, s, s, value => 'z')", "The group columns of impute are an array of columns, such as [region]", "s"),
        ("FROM t |> CALL impute(x, [], s)", "Impute needs exactly one of `value` and `method`; found neither", "|> CALL impute(x, [], s)"),
        ("FROM t |> CALL impute(s, [], x, value => 'z')", "`value` 'z' does not coerce to the type of x, Int64", "value => 'z'"),
        ("FROM t |> CALL impute(x, [x], s, value => 'z')", "The key x of impute is also a group column", "x"),
        ("FROM t |> CALL impute(x, [], s, value => 'z', nope => 1)", "Unknown argument `nope` of impute: the named arguments are value, method, frame, keys, extra_keys, fill_gaps, flag, partition_by", "nope => 1"),
        ("FROM t |> CALL impute(x, [], s, value => 'z', flag => 1)", "The argument flag of impute must be a STRING literal", "1"),
        ("FROM t |> CALL impute(x, [], s, value => 'z', flag => 'x')", "The flag column `x` is already a column of the input", "flag => 'x'"),
        ("FROM t |> CALL impute(s, [], x, method => 'avg', frame => [1.5, 2])", "A bound of `frame` must be an integer or NULL", "1.5"),
        ("FROM t |> CALL impute(x, [])", "impute takes 3 positional arguments, the key, the group columns and the column to impute; found 2", "|> CALL impute(x, [])"),
        ("FROM t |> CALL nope(1)", "Table-valued function not found: nope", "nope"),
        ("FROM impute(1, x, [], s, value => 'z')", "The first argument of impute in FROM is its input, as TABLE name or a query in parentheses", "1"),
        ("FROM impute(TABLE nowhere, x, [], s, value => 'z')", "Table not found: nowhere", "TABLE nowhere"),
    ];
    let mut failures = Vec::new();
    for (text, message, at) in cases {
        let found = errors(text);
        let want = vec![(message.to_string(), at.to_string())];
        if found != want {
            failures.push(format!("{text}:\n  found {found:?}\n  want  {want:?}"));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

/// Two analyses of one script plan equally, so a cache of results keyed by their plans, such as
/// avenger-query-graph's, finds the results of the first: a mark whose channels read an aggregate
/// shares its input among the items, and a lump shares its rows, and their shared inputs take one
/// id in both plans.
#[tokio::test]
async fn two_analyses_of_one_script_plan_equally() {
    for text in [
        "FROM penguins |> WHERE body_mass_g > 3000 |> AGGREGATE mark_bar(x => species, y => AVG(body_mass_g), color => species) AS chart",
        "FROM penguins |> AGGREGATE mark_bar(x => bin(body_mass_g, maxbins => 20), y => COUNT(*)) AS chart",
        "FROM penguins |> EXTEND lump(island, n => 1) OVER (PARTITION BY species) AS l |> AGGREGATE COUNT(*) AS n GROUP BY species, l",
    ] {
        let plan = || async {
            let frame = pass::analysis(text).dataframe(&pass::session()).await.unwrap();
            format!("{}", frame.into_unoptimized_plan().display_indent())
        };
        let (first, second) = (plan().await, plan().await);
        assert!(first.contains("Shared"), "{text} shares no input:\n{first}");
        assert_eq!(first, second, "{text}");
    }
}

/// A pipe AGGREGATE grouped by a lump, and by the lump's partition, merges the states of the
/// categories without joining the lump to its rows, and returns the rows of the same aggregate
/// that a `WHERE` keeps from the fusion.
#[tokio::test]
async fn an_aggregate_grouped_by_a_lump_merges_its_categories() {
    let lumped = "FROM penguins
|> EXTEND lump(island, n => 1, weight => SUM(body_mass_g)) OVER (PARTITION BY species) AS l";
    let aggregate = "|> AGGREGATE COUNT(*) AS n, AVG(body_mass_g) AS m, MAX(flipper_length_mm) AS f, MIN(bill_depth_mm) AS s GROUP BY species, l
|> SELECT species,
     MATCH l WHEN { kind: 'kept', value, ... } THEN value ELSE NULL END AS kept,
     MATCH l WHEN { kind: 'other', label, ... } THEN label ELSE NULL END AS other,
     MATCH l WHEN { kind: 'kept', ... } THEN 1 WHEN { kind: 'other', category_count, ... } THEN category_count END AS category_count,
     l.weight,
     n, ROUND(m, 6) AS m, f, ROUND(s, 6) AS s";
    let fused = format!("{lumped}\n{aggregate}");
    let unfused = format!("{lumped}\n|> WHERE TRUE\n{aggregate}");
    assert_eq!(lines(&fused).await, lines(&unfused).await);
    let joins = |plan: &datafusion::logical_expr::LogicalPlan| {
        use datafusion::common::tree_node::{TreeNode, TreeNodeRecursion};
        let mut n = 0;
        plan.apply(|node| {
            n += usize::from(matches!(
                node,
                datafusion::logical_expr::LogicalPlan::Join(_)
            ));
            Ok(TreeNodeRecursion::Continue)
        })
        .unwrap();
        n
    };
    let plan = |text: String| async move {
        let analysis = pass::analysis(&text);
        let frame = analysis.dataframe(&pass::session()).await.unwrap();
        frame.into_optimized_plan().unwrap()
    };
    assert_eq!(joins(&plan(fused).await), 0);
    assert!(joins(&plan(unfused).await) > 0);
}

#[tokio::test]
async fn a_script_variable_stands_in_the_options_of_the_transforms() {
    // Each call with its options from variables, also one from a query, against the literals.
    let cases = [
        (
            "DECLARE width FLOAT64 DEFAULT 500;",
            "FROM penguins |> EXTEND bin(body_mass_g, step => width) OVER () AS b |> SELECT b.start, b.end",
            "FROM penguins |> EXTEND bin(body_mass_g, step => 500) OVER () AS b |> SELECT b.start, b.end",
        ),
        // An `INT64` variable coerces to a `FLOAT64` option, as an `INT64` literal does.
        (
            "DECLARE most INT64 DEFAULT 5;",
            "FROM penguins |> EXTEND bin(body_mass_g, maxbins => most) OVER () AS b |> SELECT b.start, b.end",
            "FROM penguins |> EXTEND bin(body_mass_g, maxbins => 5) OVER () AS b |> SELECT b.start, b.end",
        ),
        (
            "DECLARE n INT64 DEFAULT (FROM penguins |> AGGREGATE COUNT(DISTINCT species) - 2);",
            "FROM penguins |> EXTEND lump(island, n => n, other => o) OVER () AS l |> SELECT MATCH l WHEN { kind: 'kept', value, ... } THEN value ELSE NULL END AS v, MATCH l WHEN { kind: 'other', label, ... } THEN label ELSE NULL END AS o",
            "FROM penguins |> EXTEND lump(island, n => 1, other => 'Rest') OVER () AS l |> SELECT MATCH l WHEN { kind: 'kept', value, ... } THEN value ELSE NULL END AS v, MATCH l WHEN { kind: 'other', label, ... } THEN label ELSE NULL END AS o",
        ),
        (
            "DECLARE u STRING DEFAULT 'week(2)';",
            "FROM UNNEST([DATE '2024-03-13']) AS d |> EXTEND timeunit(d, unit => u) OVER () AS t |> SELECT t.start, t.unit",
            "FROM UNNEST([DATE '2024-03-13']) AS d |> EXTEND timeunit(d, unit => 'week(2)') OVER () AS t |> SELECT t.start, t.unit",
        ),
        (
            "DECLARE offset 'zero' | 'normalize' | 'center' DEFAULT 'normalize';",
            "FROM penguins |> EXTEND stack(body_mass_g, offset => offset) OVER (PARTITION BY species ORDER BY island) AS s |> SELECT s.start, s.end",
            "FROM penguins |> EXTEND stack(body_mass_g, offset => 'normalize') OVER (PARTITION BY species ORDER BY island) AS s |> SELECT s.start, s.end",
        ),
        (
            "DECLARE fill INT64 DEFAULT 0;",
            &format!("{COUNTS} |> CALL impute(island, [species], n, value => fill)"),
            &format!("{COUNTS} |> CALL impute(island, [species], n, value => 0)"),
        ),
    ];
    for (declare, variable, literal) in cases {
        let declare = format!("{declare} DECLARE o STRING DEFAULT 'Rest';");
        let found = rows(&format!("{declare}\n{variable}")).await;
        assert_eq!(found, rows(literal).await, "{variable}");
    }
}

#[test]
fn a_variable_of_another_type_is_an_error_of_the_analysis() {
    // As a literal of the type is: no form of the call takes it.
    let found = errors(
        "DECLARE width STRING DEFAULT 'wide'; FROM penguins |> EXTEND bin(body_mass_g, step => width) OVER () AS b",
    );
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0]
            .0
            .starts_with("no form of bin takes (FLOAT64, STRING)"),
        "{found:?}"
    );
}

#[tokio::test]
async fn a_variable_that_fails_a_check_is_an_error_of_its_option_when_the_query_runs() {
    let text = "DECLARE width FLOAT64 DEFAULT -1; FROM penguins |> EXTEND bin(body_mass_g, step => width) OVER () AS b";
    let error = pass::run(text).await.unwrap_err();
    assert!(
        error
            .iter()
            .any(|e| e.contains("The step of bin must be a positive number, not -1")),
        "{error:?}"
    );
}

#[tokio::test]
async fn an_aggregate_grouped_by_a_lump_reads_its_variables() {
    // A variable below the lump, in its weight, and in its n, against the literals.
    let grouped = "|> AGGREGATE COUNT(*) AS c GROUP BY l";
    let cases = [
        (
            "DECLARE heavy INT64 DEFAULT 4000; FROM penguins |> WHERE body_mass_g > heavy |> EXTEND lump(island, n => 1) OVER () AS l",
            "FROM penguins |> WHERE body_mass_g > 4000 |> EXTEND lump(island, n => 1) OVER () AS l",
        ),
        (
            "DECLARE k FLOAT64 DEFAULT 2; FROM penguins |> EXTEND lump(island, n => 1, weight => SUM(body_mass_g) * k) OVER () AS l",
            "FROM penguins |> EXTEND lump(island, n => 1, weight => SUM(body_mass_g) * 2) OVER () AS l",
        ),
        (
            "DECLARE top INT64 DEFAULT 2; FROM penguins |> EXTEND lump(island, n => top) OVER () AS l",
            "FROM penguins |> EXTEND lump(island, n => 2) OVER () AS l",
        ),
    ];
    for (variable, literal) in cases {
        let found = rows(&format!("{variable} {grouped}")).await;
        assert_eq!(
            found,
            rows(&format!("{literal} {grouped}")).await,
            "{variable}"
        );
    }
}

#[tokio::test]
async fn each_layer_of_a_stack_starts_where_the_layer_below_ends() {
    // Sums of these values round, so an end minus its value would miss the end below in its last
    // bits.
    for offset in ["zero", "normalize", "center"] {
        let text = format!(
            "FROM UNNEST([0.1, 0.2, 0.3, 0.7, 1.1, 0.1, 0.6]) AS v WITH OFFSET AS s \
             |> EXTEND stack(v, offset => '{offset}') OVER (ORDER BY s) AS y \
             |> EXTEND LAG(y.end) OVER (ORDER BY s) AS below \
             |> AGGREGATE COUNTIF(y.start != below) AS gaps"
        );
        assert_eq!(lines(&text).await, ["0", "gaps"], "{offset}");
    }
}

/// The rows of three stacks of `v` with `offset`, as `i | start | end`: layers in the order of
/// `s`, negative values stacked down from zero, and no layer for `NULL` or NaN, of either sign.
async fn stacked(offset: &str) -> Vec<String> {
    let text = format!(
        "FROM UNNEST([STRUCT(0 AS i, 1 AS x, 1 AS s, 1.0 AS v), STRUCT(1, 1, 2, 2.0), \
         STRUCT(2, 1, 3, -3.0), STRUCT(3, 2, 1, 4.0), STRUCT(4, 2, 2, CAST(NULL AS FLOAT64)), \
         STRUCT(5, 2, 3, 6.0), STRUCT(6, 2, 4, CAST('NaN' AS FLOAT64)), STRUCT(7, 3, 1, 0.0), \
         STRUCT(8, 3, 2, 0.0), STRUCT(9, 1, 0, -CAST('NaN' AS FLOAT64))]) |> SELECT * \
         |> EXTEND stack(v, offset => '{offset}') OVER (PARTITION BY x ORDER BY s) AS y \
         |> SELECT i, y.start, y.end"
    );
    lines(&text).await
}

#[tokio::test]
async fn stack_gives_the_layers_of_each_offset() {
    // The fields of a row without a layer are `NULL`, as the fields of a `NULL` struct.
    assert_eq!(
        stacked("zero").await,
        [
            "0 | 0.0 | 1.0",
            "1 | 1.0 | 3.0",
            "2 | 0.0 | -3.0",
            "3 | 0.0 | 4.0",
            "4 | NULL | NULL",
            "5 | 4.0 | 10.0",
            "6 | NULL | NULL",
            "7 | 0.0 | 0.0",
            "8 | 0.0 | 0.0",
            "9 | NULL | NULL",
            "i | start | end",
        ]
    );
    // A stack whose total is 0 gives each layer the bounds 0 and 0.
    assert_eq!(
        stacked("normalize").await,
        [
            "0 | 0.0 | 0.16666666666666666",
            "1 | 0.16666666666666666 | 0.5",
            "2 | 0.5 | 1.0",
            "3 | 0.0 | 0.4",
            "4 | NULL | NULL",
            "5 | 0.4 | 1.0",
            "6 | NULL | NULL",
            "7 | 0.0 | 0.0",
            "8 | 0.0 | 0.0",
            "9 | NULL | NULL",
            "i | start | end",
        ]
    );
    assert_eq!(
        stacked("center").await,
        [
            "0 | -3.0 | -2.0",
            "1 | -2.0 | 0.0",
            "2 | 0.0 | 3.0",
            "3 | -5.0 | -1.0",
            "4 | NULL | NULL",
            "5 | -1.0 | 5.0",
            "6 | NULL | NULL",
            "7 | 0.0 | 0.0",
            "8 | 0.0 | 0.0",
            "9 | NULL | NULL",
            "i | start | end",
        ]
    );
}
