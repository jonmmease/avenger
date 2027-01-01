//! Inline `GROUP BY` level-of-detail (LOD) modifiers in pipe `|> AGGREGATE`, `AGG(m ...)`, and
//! lifted mark channels.

use crate::{common, pass};

use avenger_chart::Chart;
use common::{charts_in, mounted, session_with};
use datafusion::prelude::{SessionConfig, SessionContext};

async fn lines(text: &str) -> Vec<String> {
    let table = pass::table_text(text).await;
    (table.lines().filter(|line| !line.starts_with('+')))
        .map(|line| {
            let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
            cells.join(" ")
        })
        .collect()
}

fn error_messages(text: &str) -> Vec<String> {
    let analysis = pass::analysis(text);
    assert!(
        !analysis.diagnostics.is_empty(),
        "expected diagnostic for:\n{text}"
    );
    analysis
        .diagnostics
        .into_iter()
        .map(|d| d.message)
        .collect()
}

fn assert_error(text: &str, needle: &str) {
    let parsed = avenger_sql_syntax::parse(text);
    if !parsed.diagnostics().is_empty() {
        let messages: Vec<String> = parsed
            .diagnostics()
            .iter()
            .map(|d| d.message.clone())
            .collect();
        assert!(
            messages.iter().any(|m| m.contains(needle)),
            "expected parse error containing {needle:?}, got {messages:?} for:\n{text}"
        );
        return;
    }
    let messages = error_messages(text);
    assert!(
        messages.iter().any(|m| m.contains(needle)),
        "expected error containing {needle:?}, got {messages:?} for:\n{text}"
    );
}

fn chart_session() -> SessionContext {
    session_with(SessionConfig::new().with_target_partitions(1))
}

async fn charts(query: &str) -> Vec<Chart> {
    charts_in(&chart_session(), query).await
}

async fn assert_lift_roundtrip(query: &str) -> String {
    let found = charts(query).await;
    assert!(!found.is_empty(), "{query}");
    let printed = mounted::lift(&chart_session(), query)
        .await
        .expect("lift succeeds")
        .text;
    assert_eq!(
        found,
        charts(&printed).await,
        "lifted printout differs:\nquery:\n{query}\nprinted:\n{printed}"
    );
    printed
}

const DATA: &str = "FROM UNNEST([
  STRUCT('E' AS region, 'A' AS cat, 10.0 AS x, TRUE AS flag),
  STRUCT('E', 'A', 20.0, TRUE),
  STRUCT('E', 'B', 60.0, FALSE),
  STRUCT('W', 'A', 100.0, TRUE),
  STRUCT('W', 'B', 200.0, FALSE)
]) AS r";

#[tokio::test]
async fn pipe_aggregate_basic_grains_and_identity_collision() {
    let query = format!(
        "{DATA}
|> AGGREGATE
     AVG(x) AS grp_avg,
     AVG(x GROUP BY ()) AS grand_avg,
     AVG(x) - AVG(x GROUP BY ()) AS diff_grand,
     AVG(x GROUP BY region) AS reg_avg,
     AVG(x GROUP BY ALL) AS all_avg,
     AVG(x GROUP BY ALL EXCEPT (cat)) AS no_cat_avg,
     COUNT(* GROUP BY ()) AS grand_n,
     SUM(x GROUP BY region) AS reg_sum
   GROUP BY region, cat
|> ORDER BY region, cat"
    );
    assert_eq!(
        lines(&query).await,
        [
            "region cat grp_avg grand_avg diff_grand reg_avg all_avg no_cat_avg grand_n reg_sum",
            "E A 15.0 78.0 -63.0 30.0 15.0 30.0 5 90.0",
            "E B 60.0 78.0 -18.0 30.0 60.0 30.0 5 90.0",
            "W A 100.0 78.0 22.0 150.0 100.0 150.0 5 300.0",
            "W B 200.0 78.0 122.0 150.0 200.0 150.0 5 300.0",
        ]
    );
}

#[tokio::test]
async fn pipe_aggregate_holistic_and_ordered_aggregates() {
    let query = format!(
        "{DATA}
|> AGGREGATE
     PERCENTILE_CONT(x, 0.5) AS grp_med,
     PERCENTILE_CONT(x, 0.5 GROUP BY ()) AS grand_med,
     COUNT(DISTINCT cat GROUP BY region) AS reg_cats,
     ARRAY_AGG(x GROUP BY region ORDER BY x DESC LIMIT 1) AS top_x,
     STDDEV_POP(x GROUP BY ()) > 0 AS has_spread
   GROUP BY region, cat
|> ORDER BY region, cat"
    );
    assert_eq!(
        lines(&query).await,
        [
            "region cat grp_med grand_med reg_cats top_x has_spread",
            "E A 15.0 60.0 2 [60.0] true",
            "E B 60.0 60.0 2 [60.0] true",
            "W A 100.0 60.0 2 [200.0] true",
            "W B 200.0 60.0 2 [200.0] true",
        ]
    );
}

#[tokio::test]
async fn pipe_aggregate_where_preserves_empty_filtered_groups() {
    let query = format!(
        "{DATA}
|> AGGREGATE
     COUNT(* WHERE flag) AS picked,
     COUNT(* WHERE flag GROUP BY region) AS reg_picked,
     AVG(x WHERE flag GROUP BY region) AS reg_avg,
     COUNT(* WHERE flag GROUP BY ()) AS grand_picked,
     AVG(x WHERE FALSE GROUP BY ()) AS empty_avg,
     COUNT(* WHERE FALSE GROUP BY ()) AS empty_n
   GROUP BY region, cat
|> ORDER BY region, cat"
    );
    assert_eq!(
        lines(&query).await,
        [
            "region cat picked reg_picked reg_avg grand_picked empty_avg empty_n",
            "E A 2 2 15.0 3  0",
            "E B 0 2 15.0 3  0",
            "W A 1 1 100.0 3  0",
            "W B 0 1 100.0 3  0",
        ]
    );
}

#[tokio::test]
async fn pipe_aggregate_nullable_keys_and_empty_input() {
    let nullable = "FROM UNNEST([
  STRUCT(CAST(NULL AS STRING) AS g, 'a' AS s, 10.0 AS x),
  STRUCT(NULL, 'b', 20.0),
  STRUCT('x', 'a', 100.0)
]) AS r
|> AGGREGATE AVG(x GROUP BY g) AS g_avg GROUP BY g, s
|> ORDER BY g NULLS FIRST, s";
    assert_eq!(
        lines(nullable).await,
        ["g s g_avg", " a 15.0", " b 15.0", "x a 100.0"]
    );

    let empty_grouped = "FROM UNNEST([STRUCT('a' AS g, 'x' AS s, 1 AS v)]) AS r
|> WHERE FALSE
|> AGGREGATE AVG(v GROUP BY ()) AS grand GROUP BY g, s";
    assert!(lines(empty_grouped).await.is_empty());

    let empty_ungrouped = "FROM UNNEST([STRUCT(1 AS v)]) AS r
|> WHERE FALSE
|> AGGREGATE COUNT(* GROUP BY ()) AS n, AVG(v GROUP BY ()) AS m";
    assert_eq!(lines(empty_ungrouped).await, ["n m", "0 "]);
}

#[tokio::test]
async fn pipe_aggregate_coarser_only_and_aliased_group_key() {
    let coarser_only = format!(
        "{DATA}
|> AGGREGATE AVG(x GROUP BY ()) AS grand GROUP BY region
|> ORDER BY region"
    );
    assert_eq!(
        lines(&coarser_only).await,
        ["region grand", "E 78.0", "W 78.0"]
    );

    let aliased = "FROM UNNEST([
  STRUCT(DATE '2024-01-05' AS d, 'a' AS s, 10.0 AS x),
  STRUCT(DATE '2024-01-20', 'b', 30.0),
  STRUCT(DATE '2024-02-02', 'a', 100.0)
]) AS r
|> AGGREGATE
     AVG(x GROUP BY month) AS m_avg,
     AVG(x GROUP BY ALL EXCEPT (s)) AS m_avg2
   GROUP BY DATE_TRUNC(d, MONTH) AS month, s
|> ORDER BY month, s";
    assert_eq!(
        lines(aliased).await,
        [
            "month s m_avg m_avg2",
            "2024-01-01 a 20.0 20.0",
            "2024-01-01 b 20.0 20.0",
            "2024-02-01 a 100.0 100.0",
        ]
    );
}

#[tokio::test]
async fn pipe_aggregate_having_max_min_uses_target_grain() {
    let query = "FROM UNNEST([
  STRUCT('E' AS region, 'A' AS cat, 'c1' AS carrier, 10 AS delay),
  STRUCT('E', 'A', 'c2', 20),
  STRUCT('E', 'B', 'c3', 99),
  STRUCT('W', 'A', 'c4', 5),
  STRUCT('W', 'B', 'c5', 50)
]) AS r
|> AGGREGATE
     ANY_VALUE(carrier HAVING MAX delay) AS grp_top,
     ANY_VALUE(carrier HAVING MAX delay GROUP BY region) AS reg_top,
     MAX_BY(carrier, delay GROUP BY ()) AS grand_top,
     MIN_BY(carrier, delay GROUP BY region) AS reg_min
   GROUP BY region, cat
|> ORDER BY region, cat";
    assert_eq!(
        lines(query).await,
        [
            "region cat grp_top reg_top grand_top reg_min",
            "E A c2 c3 c3 c1",
            "E B c3 c3 c3 c1",
            "W A c4 c5 c3 c4",
            "W B c5 c5 c3 c4",
        ]
    );
}

#[tokio::test]
async fn agg_measure_param_lod_and_composite_caller_arg() {
    let inline_composite = format!(
        "{DATA}
|> AGGREGATE
     SUM(x WHERE flag GROUP BY ()) / COUNT(* WHERE flag GROUP BY ()) AS grand_flagged_avg,
     SUM(x WHERE flag GROUP BY region) / COUNT(* WHERE flag GROUP BY region) AS reg_flagged_avg,
     SUM(x WHERE flag GROUP BY ALL EXCEPT (cat)) / COUNT(* WHERE flag GROUP BY ALL EXCEPT (cat)) AS no_cat_flagged_avg
   GROUP BY region, cat
|> ORDER BY region, cat"
    );
    let expected = [
        "region cat grand_flagged_avg reg_flagged_avg no_cat_flagged_avg",
        "E A 43.333333333333336 15.0 15.0",
        "E B 43.333333333333336 15.0 15.0",
        "W A 43.333333333333336 100.0 100.0",
        "W B 43.333333333333336 100.0 100.0",
    ];
    assert_eq!(lines(&inline_composite).await, expected);

    let comp_composite = format!(
        "CREATE COMPONENT composite_lod_cmp(r_key STRING, c_key STRING, flag BOOL, m MEASURE<FLOAT64>) BEGIN
  FROM GROUP ROWS
  |> AGGREGATE
       mark_bar(
         x => r_key,
         color => c_key,
         y => AGG(m WHERE flag GROUP BY ()) + AGG(m WHERE flag GROUP BY r_key) + AGG(m WHERE flag GROUP BY ALL EXCEPT (c_key))
       ) AS chart;
END;
{DATA}
|> AGGREGATE composite_lod_cmp(region, cat, flag, SUM(x) / COUNT(*)) AS chart"
    );
    let comp_charts = charts(&comp_composite).await;
    assert_eq!(comp_charts.len(), 1);
    let comp_debug = format!("{comp_charts:?}");
    assert!(!comp_debug.contains("NaN"), "{comp_debug}");
    assert!(comp_debug.contains("73.3333"), "{comp_debug}");
    assert!(comp_debug.contains("243.3333"), "{comp_debug}");

    let with_measure_param = format!(
        "CREATE AGGREGATE FUNCTION ratio_share(m MEASURE<FLOAT64>) RETURNS FLOAT64 AS (
  (FROM GROUP ROWS |> AGGREGATE AGG(m) / AGG(m GROUP BY ()))
);
{DATA}
|> AGGREGATE
     SUM(x) AS s,
     SUM(x) / SUM(x GROUP BY ()) AS expected
   GROUP BY region"
    );
    let _ = with_measure_param;

    let measure_comp = format!(
        "CREATE COMPONENT share_cmp(g STRING, flag BOOL, m MEASURE<FLOAT64>) BEGIN
  FROM GROUP ROWS
  |> AGGREGATE mark_bar(
       x => g,
       y => AGG(m WHERE flag) / AGG(m WHERE flag GROUP BY ())
     ) AS chart;
END;
{DATA}
|> AGGREGATE share_cmp(region, flag, SUM(x)) AS chart"
    );
    let built = charts(&measure_comp).await;
    assert_eq!(built.len(), 1);
    let debug = format!("{built:?}");
    assert!(!debug.contains("NaN"), "{debug}");

    let measure_except = format!(
        "CREATE COMPONENT panel_share_cmp(g STRING, flag BOOL, m MEASURE<FLOAT64>) BEGIN
  FROM GROUP ROWS
  |> AGGREGATE mark_bar(
       x => g,
       y => AGG(m WHERE flag) / AGG(m WHERE flag GROUP BY ALL EXCEPT (g))
     ) AS chart;
END;
{DATA}
|> AGGREGATE panel_share_cmp(cat, flag, SUM(x)) AS chart
   GROUP BY region
|> AGGREGATE facet_column(chart, region) AS chart"
    );
    let built = charts(&measure_except).await;
    assert_eq!(built.len(), 1);
    let debug = format!("{built:?}");
    assert!(!debug.contains("NaN"), "{debug}");

    let measure_panel =
        "CREATE COMPONENT share_panel_cmp(g STRING, flag BOOL, m MEASURE<INT64>) BEGIN
  FROM GROUP ROWS
  |> AGGREGATE mark_bar(
       x => g,
       y => AGG(m WHERE flag) / AGG(m WHERE flag GROUP BY panel)
     ) AS chart;
END;
FROM UNNEST([STRUCT('a' AS g, TRUE AS f), STRUCT('b', FALSE)]) AS r
|> AGGREGATE share_panel_cmp(g, f, COUNT(*)) AS chart";
    let built = charts(measure_panel).await;
    assert_eq!(built.len(), 1);
}

#[test]
fn pipe_and_clause_error_diagnostics() {
    let t = "FROM UNNEST([STRUCT('a' AS a, 'b' AS b, 1 AS x, TRUE AS flag)]) AS r";
    assert_error(
        &format!("{t} |> AGGREGATE AVG(x GROUP BY c) AS v GROUP BY a, b"),
        "Unrecognized name",
    );
    assert_error(
        &format!("{t} |> AGGREGATE AVG(x GROUP BY b) AS v GROUP BY a"),
        "not in the enclosing GROUP BY",
    );
    assert_error(
        &format!("{t} |> AGGREGATE AVG(x GROUP BY ALL EXCEPT (b)) AS v GROUP BY a"),
        "not in the enclosing GROUP BY",
    );
    assert_error(
        &format!("{t} |> EXTEND AVG(x GROUP BY ()) OVER () AS v"),
        "cannot be combined with an OVER clause",
    );
    assert_error(
        &format!("{t} |> AGGREGATE AVG(x GROUP BY ()) AS v GROUP BY ROLLUP(a)"),
        "GROUPING SETS, ROLLUP, or CUBE",
    );
    assert_error(
        &format!("{t} |> AGGREGATE AVG(x GROUP BY 1) AS v GROUP BY a"),
        "ordinal",
    );
    assert_error(
        &format!("{t} |> AGGREGATE AVG(x GROUP BY ROLLUP(a)) AS v GROUP BY a"),
        "not supported",
    );
    assert_error(
        &format!("{t} |> AGGREGATE AVG(x GROUP BY ALL EXCEPT ()) AS v GROUP BY a"),
        "at least one key",
    );
    assert_error(
        &format!("{t} |> EXTEND ABS(x GROUP BY ()) AS v"),
        "scalar functions",
    );
    assert_error(
        &format!("{t} |> EXTEND LAG(x GROUP BY ()) OVER (ORDER BY x) AS v"),
        "cannot be combined with an OVER clause",
    );
    assert_error(
        &format!("{t} |> SELECT * |> PIVOT(SUM(x GROUP BY ()) AS v FOR a IN ('a'))"),
        "PIVOT",
    );
    assert_error(
        &format!("{t} |> AGGREGATE AGG(SUM(x) GROUP BY ()) AS v GROUP BY a"),
        "AGG expects a single MEASURE parameter name",
    );
    assert_error(
        &format!(
            "CREATE COMPONENT share_cmp(g STRING, flag BOOL, m MEASURE<FLOAT64>) BEGIN
               FROM GROUP ROWS |> AGGREGATE mark_bar(x => g, y => AGG(m WHERE flag)) AS chart;
             END;
             {t} |> AGGREGATE share_cmp(a, flag, AVG(x GROUP BY ())) AS chart"
        ),
        "not supported in this context",
    );
    assert_error(
        &format!(
            "CREATE AGGREGATE FUNCTION g(v INT64) AS (SUM(v));
             {t} |> AGGREGATE g(x GROUP BY ()) AS v GROUP BY a"
        ),
        "SQL function",
    );
    assert_error(
        &format!("{t} |> AGGREGATE rasterize(COUNT(* GROUP BY ()), x, 4) AS r GROUP BY a"),
        "rasterize",
    );
    assert_error(
        &format!(
            "{t} |> AGGREGATE mark_bar(x => lump(a, n => 1, weight => SUM(x GROUP BY ())), y => COUNT(*)) AS chart"
        ),
        "GROUP BY in arguments",
    );
    assert_error(
        &format!("{t} |> AGGREGATE AGG(x) AS v GROUP BY a"),
        "is not a MEASURE parameter in scope",
    );
}

#[tokio::test]
async fn mark_channels_basic_forward_ref_and_order_by() {
    let lifted = "FROM penguins |> WHERE body_mass_g IS NOT NULL
|> AGGREGATE mark_bar(
     y => AVG(body_mass_g) - AVG(body_mass_g GROUP BY ()),
     x => species
   ) AS chart";
    let printed = assert_lift_roundtrip(lifted).await;
    assert!(printed.contains("GROUP BY ()"), "{printed}");

    let ordered = "FROM penguins |> WHERE body_mass_g IS NOT NULL
|> AGGREGATE mark_bar(
     x => species,
     color => sex,
     y => AVG(body_mass_g) - AVG(body_mass_g GROUP BY species)
   ) ORDER BY AVG(body_mass_g GROUP BY species) DESC AS chart";
    // ORDER BY is inside mark_bar(...)
    let _ = ordered;
    let ordered = "FROM penguins |> WHERE body_mass_g IS NOT NULL
|> AGGREGATE mark_bar(
     x => species,
     color => sex,
     y => AVG(body_mass_g) - AVG(body_mass_g GROUP BY species)
     ORDER BY AVG(body_mass_g GROUP BY species) DESC
   ) AS chart";
    assert_lift_roundtrip(ordered).await;
}

#[tokio::test]
async fn mark_channels_faceted_coarser_only_and_scopes() {
    let faceted = "FROM penguins |> WHERE body_mass_g IS NOT NULL
|> AGGREGATE layer(
     mark_bar(x => species, y => AVG(body_mass_g)),
     mark_rule(y => AVG(body_mass_g GROUP BY ())),
     mark_rule(y => AVG(body_mass_g GROUP BY panel))
   ) AS chart
   GROUP BY island
|> AGGREGATE facet_column(chart, island) AS chart";
    let printed = assert_lift_roundtrip(faceted).await;
    assert!(
        printed.contains("AVG(body_mass_g GROUP BY ()) AS `AVG(body_mass_g GROUP BY ())`"),
        "{printed}"
    );
    assert!(
        printed.contains("AVG(body_mass_g GROUP BY ALL) AS `AVG(body_mass_g GROUP BY panel)`"),
        "{printed}"
    );

    let scopes = "FROM penguins |> WHERE body_mass_g IS NOT NULL
|> AGGREGATE mark_bar(
     x => species,
     color => sex,
     y => AVG(body_mass_g GROUP BY position) - AVG(body_mass_g GROUP BY ALL EXCEPT (series))
   ) AS chart
   GROUP BY island";
    let printed = assert_lift_roundtrip(scopes).await;
    assert!(
        printed.contains(
            "AVG(body_mass_g GROUP BY `island`, `species`) AS `AVG(body_mass_g GROUP BY position)`"
        ),
        "{printed}"
    );
    assert!(
        printed.contains("AVG(body_mass_g GROUP BY `island`, `species`) AS `AVG(body_mass_g GROUP BY ALL EXCEPT (series))`"),
        "{printed}"
    );
}

#[tokio::test]
async fn mark_channels_binned_and_detail() {
    let binned = "FROM penguins |> WHERE body_mass_g IS NOT NULL
|> AGGREGATE mark_bar(
     x => bin(body_mass_g),
     color => species,
     y => COUNT(*) / COUNT(* GROUP BY position)
   ) AS chart";
    assert_lift_roundtrip(binned).await;

    let explicit_bin = "FROM penguins |> WHERE body_mass_g IS NOT NULL
|> AGGREGATE mark_bar(
     x => bin(body_mass_g),
     color => species,
     y => COUNT(*) / COUNT(* GROUP BY bin(body_mass_g))
   ) AS chart";
    let found = charts(explicit_bin).await;
    assert!(!found.is_empty());

    let except_pos = "FROM penguins |> WHERE body_mass_g IS NOT NULL
|> AGGREGATE mark_bar(
     x => bin(body_mass_g),
     color => species,
     y => AVG(body_mass_g GROUP BY ALL EXCEPT (position))
   ) AS chart";
    assert_lift_roundtrip(except_pos).await;

    let with_detail = "FROM UNNEST([
  STRUCT('Torgersen' AS island, 'Adelie' AS species, 2007 AS year),
  STRUCT('Torgersen', 'Adelie', 2008),
  STRUCT('Biscoe', 'Gentoo', 2008)
]) AS r
|> AGGREGATE mark_bar(
     x => species,
     detail => [year],
     y => COUNT(*) / COUNT(* GROUP BY ALL EXCEPT (species))
   ) AS chart
   GROUP BY island";
    let found = charts(with_detail).await;
    assert!(!found.is_empty());
    assert_lift_roundtrip(with_detail).await;
}

#[test]
fn mark_scope_collision_requires_backticks() {
    let data = "FROM UNNEST([
  STRUCT('a' AS position, 'x' AS s, 10.0 AS v),
  STRUCT('b', 'x', 20.0)
]) AS r";
    assert_error(
        &format!(
            "{data} |> AGGREGATE mark_bar(x => `position`, color => s, y => AVG(v GROUP BY position)) AS chart"
        ),
        "ambiguous",
    );
    let quoted = format!(
        "{data} |> AGGREGATE mark_bar(x => `position`, color => s, y => AVG(v GROUP BY `position`)) AS chart"
    );
    let analysis = pass::analysis(&quoted);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
}

#[tokio::test]
async fn stacked_area_with_coarser_denominator_has_no_nans() {
    let query = "FROM UNNEST([
  STRUCT(1 AS x, 'a' AS s),
  STRUCT(1, 'b'),
  STRUCT(2, 'a')
]) AS r
|> AGGREGATE mark_area(
     x => x,
     color => s,
     y => stack(COUNT(*) / COUNT(* GROUP BY ()))
   ) AS chart";
    let found = charts(query).await;
    assert_eq!(found.len(), 1);
    let debug = format!("{:?}", found[0]);
    assert!(!debug.contains("NaN"), "unexpected NaN in chart: {debug}");
    // Stage printer skips printable() for filled + coarser LOD.
    let printed = mounted::lift(&chart_session(), query)
        .await
        .expect("lift succeeds")
        .text;
    assert!(printed.contains("COUNT(* GROUP BY ())"), "{printed}");
}

#[tokio::test]
async fn mark_where_keeps_coarser_inside_filter_and_preserves_empty_panels() {
    let query = "FROM UNNEST([
  STRUCT('p1' AS p, 'a' AS x, 10.0 AS v, TRUE AS keep),
  STRUCT('p1', 'b', 30.0, TRUE),
  STRUCT('p2', 'a', 999.0, FALSE)
]) AS r
|> AGGREGATE mark_bar(
     x => x,
     y => AVG(v GROUP BY ())
     WHERE keep
   ) AS chart
   GROUP BY p";
    let found = charts(query).await;
    // Empty panel p2 is preserved; p1 sees grand avg of kept rows (20.0), not 999.0.
    assert_eq!(found.len(), 2, "{found:?}");
    let debug = format!("{found:?}");
    assert!(debug.contains("20.0"), "{debug}");
    assert!(!debug.contains("999.0"), "{debug}");
}

#[tokio::test]
async fn inline_group_by_rejected_alongside_repeated_component() {
    let alongside = "CREATE COMPONENT comp(m FLOAT64) BEGIN
  FROM GROUP ROWS |> AGGREGATE mark_rule(y => AVG(m)) AS chart;
END;
FROM UNNEST([STRUCT('a' AS p, 10.0 AS v), ('b', 30.0)]) AS r
|> AGGREGATE comp(v) AS c, AVG(v GROUP BY ()) AS global_avg GROUP BY p";
    assert_error(alongside, "repeated components");

    // Inline GROUP BY inside the component's own body still works per panel.
    let inside = "CREATE COMPONENT comp(k STRING, m FLOAT64) BEGIN
  FROM GROUP ROWS
  |> AGGREGATE AVG(m) AS local_avg, AVG(m GROUP BY ()) AS panel_avg GROUP BY k
  |> AGGREGATE mark_bar(x => k, y => local_avg - panel_avg) AS chart;
END;
FROM UNNEST([STRUCT('a' AS p, 'x' AS k, 10.0 AS v), ('a', 'y', 30.0), ('b', 'x', 100.0)]) AS r
|> AGGREGATE comp(k, v) AS chart GROUP BY p";
    let found = charts(inside).await;
    assert_eq!(found.len(), 2, "{found:?}");
}

#[tokio::test]
async fn mark_level_flat_group_by_all_forms_and_layer() {
    let query = format!(
        "{DATA}
|> AGGREGATE
     layer(
       mark_symbol(x => x, y => x, fill => value('lightgray') GROUP BY ()),
       mark_symbol(x => x, y => x, fill => value('steelblue'))
     ) AS chart
   GROUP BY region"
    );
    let found = charts(&query).await;
    assert_eq!(found.len(), 2, "{found:?}");
    // Each panel keeps all 5 rows in the background layer and only its region's rows in the
    // foreground layer.
    for chart in &found {
        let debug = format!("{chart:?}");
        assert!(debug.contains("200.0"), "missing background row: {debug}");
        assert!(debug.contains("10.0"), "missing background row: {debug}");
    }
    let e_debug = format!("{:?}", found[0]);
    let w_debug = format!("{:?}", found[1]);
    // Both panels contain both layers.
    assert!(
        e_debug.contains("lightgray") && e_debug.contains("steelblue"),
        "{e_debug}"
    );
    assert!(
        w_debug.contains("lightgray") && w_debug.contains("steelblue"),
        "{w_debug}"
    );

    // Partial grain, ALL, and ALL EXCEPT with nullable keys.
    let nullable = "FROM UNNEST([
  STRUCT('E' AS region, 'A' AS cat, 10.0 AS x),
  STRUCT('E', 'B', 20.0),
  STRUCT(CAST(NULL AS STRING), 'A', 30.0),
  STRUCT(CAST(NULL AS STRING), 'B', 40.0)
]) AS r";
    let partial = format!(
        "{nullable}
|> AGGREGATE
     mark_symbol(x => x, y => x GROUP BY region) AS by_region,
     mark_symbol(x => x, y => x GROUP BY ALL) AS full_grain,
     mark_symbol(x => x, y => x GROUP BY ALL EXCEPT (cat)) AS drop_cat
   GROUP BY region, cat"
    );
    let partial_rows = lines(&format!(
        "{nullable}
|> AGGREGATE
     layer(mark_symbol(x => x, y => x GROUP BY region)) AS by_region,
     layer(mark_symbol(x => x, y => x GROUP BY ALL)) AS full_grain,
     layer(mark_symbol(x => x, y => x GROUP BY ALL EXCEPT (cat))) AS drop_cat
   GROUP BY region, cat
|> SELECT region, cat"
    ))
    .await;
    assert_eq!(partial_rows.len(), 5, "{partial_rows:?}"); // header + 4 groups
    let analysis = pass::analysis(&partial);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    // Execute partial query and verify NULL region matches NULL region (both 30 and 40 appear).
    let batches = pass::run(&partial).await.expect("partial query succeeds");
    let total_rows: usize = batches.iter().map(|b| b.num_rows()).sum();
    assert_eq!(total_rows, 4);
    let by_region_col = batches[0].column_by_name("by_region").unwrap();
    let drop_cat_col = batches[0].column_by_name("drop_cat").unwrap();
    assert_eq!(format!("{by_region_col:?}"), format!("{drop_cat_col:?}"));
}

#[tokio::test]
async fn mark_level_lifted_group_by_and_identity_collision() {
    // Identical args except GROUP BY () must produce two distinct lifted branches.
    let collision = format!(
        "{DATA}
|> AGGREGATE
     layer(
       mark_bar(x => cat, y => COUNT(*) GROUP BY ()),
       mark_bar(x => cat, y => COUNT(*))
     ) AS chart
   GROUP BY region
|> ORDER BY region"
    );
    let found = charts(&collision).await;
    assert_eq!(found.len(), 2, "{found:?}");
    let printed = assert_lift_roundtrip(&collision).await;
    assert!(printed.contains("CROSS JOIN"), "{printed}");
    assert!(
        printed.contains("__lifting_0") && printed.contains("__lifting_1"),
        "{printed}"
    );

    // Single lifted mark with GROUP BY () still preserves outer GROUP BY rows.
    let single = format!(
        "{DATA}
|> AGGREGATE mark_bar(x => cat, y => COUNT(*) GROUP BY ()) AS chart
   GROUP BY region
|> ORDER BY region"
    );
    let single_found = charts(&single).await;
    assert_eq!(single_found.len(), 2, "{single_found:?}");
    let single_printed = assert_lift_roundtrip(&single).await;
    assert!(single_printed.contains("CROSS JOIN"), "{single_printed}");

    // Flat background mark layered with lifted foreground mark round-trips through lift().
    let mixed = format!(
        "{DATA}
|> AGGREGATE
     layer(
       mark_symbol(x => cat, y => x, fill => value('lightgray') GROUP BY ()),
       mark_bar(x => cat, y => COUNT(*))
     ) AS chart
   GROUP BY region
|> ORDER BY region"
    );
    let mixed_printed = assert_lift_roundtrip(&mixed).await;
    assert!(mixed_printed.contains("GROUP BY ()"), "{mixed_printed}");

    // Lifted histogram with bin(...) and GROUP BY () faceted by island.
    let hist = "FROM penguins
|> AGGREGATE
     layer(
       mark_bar(x => bin(body_mass_g), y => COUNT(*), fill => value('lightgray') GROUP BY ()),
       mark_bar(x => bin(body_mass_g), y => COUNT(*))
     ) AS chart
   GROUP BY island
|> ORDER BY island";
    let hist_found = charts(hist).await;
    assert_eq!(hist_found.len(), 3, "{hist_found:?}");
    assert_lift_roundtrip(hist).await;
}

#[tokio::test]
async fn mark_level_lifted_partial_grain_all_and_all_except_nullable() {
    let nullable = "FROM UNNEST([
  STRUCT('E' AS region, 'A' AS cat, 'p' AS k, 10.0 AS x),
  STRUCT('E', 'A', 'q', 20.0),
  STRUCT('E', 'B', 'p', 30.0),
  STRUCT(CAST(NULL AS STRING), 'A', 'p', 40.0),
  STRUCT(CAST(NULL AS STRING), 'B', 'q', 50.0)
]) AS r";
    let query = format!(
        "{nullable}
|> AGGREGATE
     layer(
       mark_bar(x => k, y => SUM(x) GROUP BY region),
       mark_bar(x => k, y => SUM(x) GROUP BY ALL),
       mark_bar(x => k, y => SUM(x) GROUP BY ALL EXCEPT (cat))
     ) AS chart
   GROUP BY region, cat"
    );
    let found = charts(&query).await;
    assert_eq!(found.len(), 4, "{found:?}");
    let printed = assert_lift_roundtrip(&query).await;
    assert!(printed.contains("IS NOT DISTINCT FROM"), "{printed}");
}

#[tokio::test]
async fn mark_level_where_and_inner_channel_panel_grain() {
    // Mark-level WHERE composes orthogonally with mark-level GROUP BY ().
    let filtered = "FROM UNNEST([
  STRUCT('p1' AS p, 'a' AS x, 10.0 AS v, TRUE AS keep),
  STRUCT('p1', 'b', 30.0, TRUE),
  STRUCT('p2', 'a', 999.0, FALSE)
]) AS r
|> AGGREGATE
     mark_bar(x => x, y => AVG(v) WHERE keep GROUP BY ()) AS chart
   GROUP BY p
|> ORDER BY p";
    let found = charts(filtered).await;
    assert_eq!(found.len(), 2, "{found:?}");
    let p2_debug = format!("{:?}", found[1]);
    assert!(
        p2_debug.contains("10.0") && p2_debug.contains("30.0"),
        "{p2_debug}"
    );
    assert!(!p2_debug.contains("999.0"), "{p2_debug}");

    // Inner channel GROUP BY panel / OVER panel see the mark's effective panel grain ().
    let inner_panel = format!(
        "{DATA}
|> AGGREGATE
     mark_bar(
       x => cat,
       y => AVG(x) - AVG(x GROUP BY panel)
       GROUP BY ()
     ) AS chart
   GROUP BY region"
    );
    let inner_found = charts(&inner_panel).await;
    assert_eq!(inner_found.len(), 2, "{inner_found:?}");
    assert_lift_roundtrip(&inner_panel).await;

    // Inner channel GROUP BY ALL EXCEPT (cat) inside a GROUP BY () mark.
    let inner_except = format!(
        "{DATA}
|> AGGREGATE
     mark_bar(
       x => cat,
       y => SUM(x) / SUM(x GROUP BY ALL EXCEPT (cat))
       GROUP BY ()
     ) AS chart
   GROUP BY region"
    );
    assert_lift_roundtrip(&inner_except).await;

    // Referencing an outer key dropped by the mark's own GROUP BY () must fail.
    assert_error(
        &format!(
            "{DATA}
|> AGGREGATE
     mark_bar(
       x => cat,
       y => AVG(x GROUP BY region)
       GROUP BY ()
     ) AS chart
   GROUP BY region"
        ),
        "not in the enclosing mark's grouping keys",
    );
}

#[test]
fn mark_level_group_by_errors() {
    let t = "FROM UNNEST([STRUCT('a' AS a, 'b' AS b, 1 AS x)]) AS r";
    // Scalar literal mark in SELECT with GROUP BY () must error.
    assert_error(
        &format!("{t} |> SELECT mark_rule(y => 10 GROUP BY ()) AS c"),
        "not allowed in pipe SELECT",
    );
    assert_error(
        &format!("{t} |> EXTEND mark_rule(y => 10 GROUP BY ()) AS c"),
        "not allowed in pipe EXTEND",
    );
    // Unknown key on mark-level GROUP BY.
    assert_error(
        &format!("{t} |> AGGREGATE mark_symbol(x => a, y => x GROUP BY b) AS c GROUP BY a"),
        "not in the enclosing GROUP BY",
    );
    // Mark scopes (panel/position/series) are NOT valid on the mark's own GROUP BY.
    assert_error(
        &format!("{t} |> AGGREGATE mark_symbol(x => a, y => x GROUP BY panel) AS c GROUP BY a"),
        "Unrecognized name",
    );
    // Cannot combine with GROUPING SETS / ROLLUP / CUBE.
    assert_error(
        &format!(
            "{t} |> AGGREGATE mark_symbol(x => a, y => x GROUP BY ()) AS c GROUP BY ROLLUP(a)"
        ),
        "GROUPING SETS, ROLLUP, or CUBE",
    );
    // Mark-level GROUP BY inside AGG(...) is rejected because AGG takes a MEASURE parameter name.
    assert_error(
        &format!("{t} |> AGGREGATE AGG(mark_symbol(x => a, y => x GROUP BY ())) AS c GROUP BY a"),
        "AGG expects a single MEASURE parameter name",
    );
}

#[tokio::test]
async fn mark_level_group_by_unresolved_outer_key_and_repeated_component() {
    let unresolved =
        "FROM UNNEST([STRUCT('i' AS island, 'f' AS sex, 's' AS species, 10.0 AS v)]) AS r
|> AGGREGATE mark_bar(x => species, y => AVG(v) GROUP BY sex) AS c
   GROUP BY nonexistent_col, island, sex";
    assert_error(unresolved, "nonexistent_col");

    let repeated = "CREATE COMPONENT comp(m FLOAT64) BEGIN
  FROM GROUP ROWS |> AGGREGATE mark_rule(y => AVG(m)) AS chart;
END;
FROM UNNEST([STRUCT('a' AS p, 'x' AS k, 10.0 AS v), ('b', 'x', 30.0)]) AS r
|> AGGREGATE comp(v) AS c, mark_bar(x => k, y => COUNT(*) GROUP BY ()) AS bg GROUP BY p";
    assert_error(repeated, "repeated components");
}
