//! Statistics in the channels of mark calls: each lifted query gives the same charts, with the
//! same column names, as the staged query that a user could type for it.

use common::mounted;
mod common;

use avenger_chart::Chart;
use common::{charts_in, session_with};
use datafusion::prelude::{SessionConfig, SessionContext};

const PENGUINS: &str = "FROM penguins |> WHERE body_mass_g IS NOT NULL";

/// One target partition, so that an aggregate's rows come in one order.
fn session() -> SessionContext {
    session_with(SessionConfig::new().with_target_partitions(1))
}

async fn charts(query: &str) -> Vec<Chart> {
    charts_in(&session(), query).await
}

/// Asserts that `lifted` gives the charts of `staged`, and so does the printout of its stages,
/// which has nothing more to lift.
async fn same(lifted: &str, staged: &str) {
    let found = charts(lifted).await;
    assert!(!found.is_empty(), "{lifted}");
    assert_eq!(found, charts(staged).await, "{lifted}");
    let printed = mounted::lift(&session(), lifted).await.unwrap().text;
    assert_eq!(
        found,
        charts(&printed).await,
        "{lifted}\nprinted as\n{printed}"
    );
    let again = mounted::lift(&session(), &printed).await.unwrap().text;
    assert_eq!(again, printed, "the printout of {lifted} lifts again");
}

/// The message of the error of `query`.
async fn error(query: &str) -> String {
    match mounted::sql(&session(), query).await {
        Ok(frame) => match frame.collect().await {
            Ok(_) => panic!("no error: {query}"),
            Err(error) => error.to_string(),
        },
        Err(error) => error.to_string(),
    }
}

#[tokio::test]
async fn a_count_by_category() {
    same(
        &format!("{PENGUINS} |> AGGREGATE mark_bar(x => species, y => COUNT(*)) AS chart"),
        &format!(
            "{PENGUINS} |> AGGREGATE COUNT(*) AS `COUNT(*)` GROUP BY species \
             |> AGGREGATE mark_bar(x => species, y => `COUNT(*)`) AS chart"
        ),
    )
    .await;
}

#[tokio::test]
async fn a_mean_of_each_key_of_each_group() {
    same(
        &format!(
            "{PENGUINS} |> AGGREGATE mark_bar(x => species, y => AVG(body_mass_g), color => sex) AS \
             chart GROUP BY island"
        ),
        &format!(
            "{PENGUINS} |> AGGREGATE AVG(body_mass_g) AS `AVG(body_mass_g)` \
             GROUP BY island, species, sex \
             |> AGGREGATE mark_bar(x => species, y => y(`AVG(body_mass_g)`, title => 'Average of body_mass_g'), color => sex) AS chart \
             GROUP BY island"
        ),
    )
    .await;
}

#[tokio::test]
async fn a_measure_computes_over_its_aggregates_under_its_text() {
    same(
        &format!(
            "{PENGUINS} |> AGGREGATE mark_symbol(x => species, y => AVG(body_mass_g)   /  1000) AS chart"
        ),
        &format!(
            "{PENGUINS} |> AGGREGATE AVG(body_mass_g) AS m GROUP BY species \
             |> SELECT species, m / 1000 AS `AVG(body_mass_g) / 1000` \
             |> AGGREGATE mark_symbol(x => species, y => `AVG(body_mass_g) / 1000`) AS chart"
        ),
    )
    .await;
}

#[tokio::test]
async fn channel_functions_and_markers_keep_their_place() {
    same(
        &format!(
            "{PENGUINS} |> AGGREGATE mark_bar(x => species, y => y(COUNT(*), title => 'Penguins')) \
             AS chart"
        ),
        &format!(
            "{PENGUINS} |> AGGREGATE COUNT(*) AS `COUNT(*)` GROUP BY species \
             |> AGGREGATE mark_bar(x => species, y => y(`COUNT(*)`, title => 'Penguins')) AS chart"
        ),
    )
    .await;
    same(
        &format!(
            "{PENGUINS} |> AGGREGATE mark_bar(x => species, y => y(AVG(body_mass_g), \
             axis => axis(labels => labels(angle => -45))), fill => fill(value('red'))) AS chart"
        ),
        &format!(
            "{PENGUINS} |> AGGREGATE AVG(body_mass_g) AS `AVG(body_mass_g)` GROUP BY species \
             |> AGGREGATE mark_bar(x => species, y => y(`AVG(body_mass_g)`, title => 'Average of body_mass_g', \
             axis => axis(labels => labels(angle => -45))), fill => fill(value('red'))) AS chart"
        ),
    )
    .await;
}

#[tokio::test]
async fn a_channel_function_lifts_its_aggregate_and_sets_its_axis() {
    let charts = common::charts(&format!(
        "{PENGUINS} |> AGGREGATE mark_bar(x => species, \
         y => y(AVG(body_mass_g), axis => axis(labels => labels(angle => -45)))) AS chart"
    ))
    .await;
    let Some(avenger_chart::proto::node::Node::Plot(plot)) = &charts[0].root().node else {
        panic!("the root is a plot")
    };
    let layer = avenger_chart::LayerRef::of(plot).remove(0);
    let y = (layer.mark().unwrap())
        .encoding(avenger_chart::proto::Channel::Y)
        .unwrap();
    assert_eq!(
        (y.axis.as_ref())
            .and_then(|axis| axis.labels.as_ref())
            .and_then(|labels| labels.angle),
        Some(-45.0)
    );
    let table = charts[0].table(layer.table().unwrap());
    assert!(
        table.schema().field_with_name("AVG(body_mass_g)").is_ok(),
        "the column takes the text inside the channel function: {:?}",
        table.schema()
    );
    assert_eq!(table.num_rows(), 3, "one row for each species");
}

#[tokio::test]
async fn the_order_by_of_a_lifted_call_draws_by_an_aggregate() {
    same(
        &format!(
            "{PENGUINS} |> AGGREGATE mark_bar(x => species, y => COUNT(*) ORDER BY AVG(body_mass_g) DESC) \
             AS chart"
        ),
        &format!(
            "{PENGUINS} |> AGGREGATE COUNT(*) AS `COUNT(*)`, AVG(body_mass_g) AS m \
             GROUP BY species \
             |> AGGREGATE mark_bar(x => species, y => `COUNT(*)` ORDER BY m DESC) AS chart"
        ),
    )
    .await;
}

#[tokio::test]
async fn items_beside_a_lifted_chart_join_on_the_groups() {
    let query = format!(
        "{PENGUINS} |> AGGREGATE COUNT(*) AS n, mark_bar(x => species, y => COUNT(*)) AS chart \
         GROUP BY island |> ORDER BY island"
    );
    let batches = mounted::sql(&session(), &query)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let batch = datafusion::arrow::compute::concat_batches(&batches[0].schema(), &batches).unwrap();
    let names: Vec<&str> = (batch.schema_ref().fields().iter())
        .map(|field| field.name().as_str())
        .collect();
    assert_eq!(names, ["island", "n", "chart"]);
    assert_eq!(batch.num_rows(), 3);
    same(
        &query,
        &format!(
            "{PENGUINS} |> AGGREGATE COUNT(*) AS `COUNT(*)` GROUP BY island, species \
             |> AGGREGATE mark_bar(x => species, y => `COUNT(*)`) AS chart GROUP BY island \
             |> ORDER BY island"
        ),
    )
    .await;
}

#[tokio::test]
async fn two_lifted_marks_and_a_layer_of_two_grains() {
    same(
        &format!(
            "{PENGUINS} |> AGGREGATE layer(mark_bar(x => species, y => COUNT(*)), \
             mark_rule(y => AVG(body_mass_g))) AS chart"
        ),
        &format!(
            "{PENGUINS} |> AGGREGATE COUNT(*) AS `COUNT(*)` GROUP BY species \
             |> AGGREGATE mark_bar(x => species, y => `COUNT(*)`) AS chart \
             |> CROSS JOIN ({PENGUINS} |> AGGREGATE AVG(body_mass_g) AS `AVG(body_mass_g)` \
             |> AGGREGATE mark_rule(y => y(`AVG(body_mass_g)`, title => 'Average of body_mass_g')) AS r) \
             |> SELECT layer(chart, r) AS chart"
        ),
    )
    .await;
}

/// The comments before a query stay before it, and out of the copies of the query in the
/// branches of its lifted calls.
#[tokio::test]
async fn the_comments_before_a_query_stay_out_of_its_branches() {
    same(
        &format!(
            "-- Bars and a rule.\n--\n-- A second paragraph.\n{PENGUINS} |> AGGREGATE \
             layer(mark_bar(x => species, y => COUNT(*)), mark_rule(y => AVG(body_mass_g))) AS chart"
        ),
        &format!(
            "{PENGUINS} |> AGGREGATE COUNT(*) AS `COUNT(*)` GROUP BY species \
             |> AGGREGATE mark_bar(x => species, y => `COUNT(*)`) AS chart \
             |> CROSS JOIN ({PENGUINS} |> AGGREGATE AVG(body_mass_g) AS `AVG(body_mass_g)` \
             |> AGGREGATE mark_rule(y => y(`AVG(body_mass_g)`, title => 'Average of body_mass_g')) AS r) \
             |> SELECT layer(chart, r) AS chart"
        ),
    )
    .await;
}

#[tokio::test]
async fn a_facet_of_lifted_charts() {
    same(
        &format!(
            "{PENGUINS} |> AGGREGATE mark_bar(x => species, y => COUNT(*)) AS chart GROUP BY island \
             |> AGGREGATE facet_column(chart, island) AS chart"
        ),
        &format!(
            "{PENGUINS} |> AGGREGATE COUNT(*) AS `COUNT(*)` GROUP BY island, species \
             |> AGGREGATE mark_bar(x => species, y => `COUNT(*)`) AS chart GROUP BY island \
             |> AGGREGATE facet_column(chart, island) AS chart"
        ),
    )
    .await;
}

#[tokio::test]
async fn a_flat_mark_beside_a_lifted_one_reads_the_rows() {
    let query = format!(
        "{PENGUINS} |> AGGREGATE layer(mark_symbol(x => bill_length_mm, y => bill_depth_mm), \
         mark_rule(y => AVG(bill_depth_mm))) AS chart"
    );
    assert_eq!(charts(&query).await.len(), 1);
}

#[tokio::test]
async fn the_where_modifier_selects_the_rows_of_a_mark_before_its_channels() {
    // A mark without statistics draws the rows that the condition selects.
    same(
        &format!(
            "{PENGUINS} |> AGGREGATE mark_symbol(x => bill_length_mm, y => body_mass_g \
             WHERE sex = 'MALE') AS chart"
        ),
        &format!(
            "{PENGUINS} |> WHERE sex = 'MALE' \
             |> AGGREGATE mark_symbol(x => bill_length_mm, y => body_mass_g) AS chart"
        ),
    )
    .await;
    // The aggregates of the channels read only those rows.
    same(
        &format!(
            "{PENGUINS} |> AGGREGATE mark_bar(x => species, y => AVG(body_mass_g) \
             WHERE sex = 'MALE') AS chart GROUP BY island |> ORDER BY island"
        ),
        &format!(
            "{PENGUINS} |> WHERE sex = 'MALE' \
             |> AGGREGATE AVG(body_mass_g) AS `AVG(body_mass_g)` GROUP BY island, species \
             |> AGGREGATE mark_bar(x => species, y => y(`AVG(body_mass_g)`, title => 'Average of body_mass_g')) AS chart GROUP BY island \
             |> ORDER BY island"
        ),
    )
    .await;
    // A group without such rows keeps its chart, which draws no rows, as without statistics.
    for mark in [
        "mark_bar(x => sex, y => COUNT(*) WHERE species = 'Gentoo')",
        "mark_symbol(x => sex, y => body_mass_g WHERE species = 'Gentoo')",
    ] {
        let found = charts(&format!(
            "{PENGUINS} |> AGGREGATE {mark} AS chart GROUP BY island |> ORDER BY island"
        ))
        .await;
        let rows: Vec<usize> = (found.iter())
            .map(|chart| chart.tables().iter().map(|batch| batch.num_rows()).sum())
            .collect();
        // Biscoe, Dream, and Torgersen: only Biscoe has Gentoo penguins.
        assert_eq!(rows.len(), 3, "{mark}");
        assert!(rows[0] > 0 && rows[1..] == [0, 0], "{mark}: {rows:?}");
    }
    // No staged query gives those charts, so the printout keeps the operator as written.
    let grouped = format!(
        "{PENGUINS} |> AGGREGATE mark_bar(x => sex, y => COUNT(*) WHERE species = 'Gentoo') AS chart \
         GROUP BY island"
    );
    let printed = mounted::lift(&session(), &grouped).await.unwrap().text;
    assert_eq!(printed, mounted::script(&grouped));
    // The condition of one call selects the rows of that call, and not those of another call of
    // the item or of another item, in the plan and in the printout.
    let layered = format!(
        "{PENGUINS} |> AGGREGATE layer(mark_symbol(x => species, y => AVG(body_mass_g) \
         WHERE sex = 'MALE'), mark_bar(x => species, y => AVG(body_mass_g))) AS chart, \
         COUNT(*) AS n"
    );
    same(&layered, &layered).await;
    let found = charts(&layered).await;
    let males = charts(&format!(
        "{PENGUINS} |> WHERE sex = 'MALE' \
         |> AGGREGATE mark_symbol(x => species, y => AVG(body_mass_g)) AS chart"
    ))
    .await;
    let all = charts(&format!(
        "{PENGUINS} |> AGGREGATE mark_bar(x => species, y => AVG(body_mass_g)) AS chart"
    ))
    .await;
    assert_eq!(
        found[0].tables(),
        [males[0].tables(), all[0].tables()].concat()
    );
    let batches = mounted::sql(&session(), &format!("{layered} |> SELECT n"))
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let n = datafusion::arrow::util::pretty::pretty_format_batches(&batches)
        .unwrap()
        .to_string();
    assert!(n.contains("| 342 |"), "{n}");
    // So do the windows of a stack.
    same(
        &format!(
            "{PENGUINS} |> AGGREGATE mark_bar(x => island, y => stack(COUNT(*)), color => species \
             WHERE body_mass_g > 4000) AS chart"
        ),
        &format!(
            "{PENGUINS} |> WHERE body_mass_g > 4000 \
             |> AGGREGATE mark_bar(x => island, y => stack(COUNT(*)), color => species) AS chart"
        ),
    )
    .await;
}

#[tokio::test]
async fn the_errors_of_a_lifted_call() {
    for (query, expected) in [
        (
            format!("{PENGUINS} |> AGGREGATE mark_bar(x => species, y => body_mass_g + COUNT(*))"),
            "body_mass_g + COUNT(*) reads the column body_mass_g outside its aggregates, which \
             is neither a key of mark_bar nor a group",
        ),
        (
            format!(
                "{PENGUINS} |> AGGREGATE mark_bar(x => species, y => COUNT(*) ORDER BY island)"
            ),
            "The ORDER BY of mark_bar orders by island, which is neither a channel of the call, a \
             group, nor an aggregate",
        ),
        (
            format!("{PENGUINS} |> AGGREGATE mark_bar(x => species, y => SUM(COUNT(*)))"),
            "Aggregations of aggregations are not allowed",
        ),
        (
            format!(
                "{PENGUINS} |> AGGREGATE mark_bar(x => species, y => COUNT(*)) AS chart \
                 GROUP BY ROLLUP (island)"
            ),
            "bar computes statistics in its channels, which an AGGREGATE with GROUPING SETS, \
             ROLLUP, or CUBE cannot hold",
        ),
        (
            // A mark outside the items of a pipe AGGREGATE keeps the errors of main.
            format!("{PENGUINS} |> SELECT mark_bar(x => species, y => COUNT(*)) AS chart"),
            "Aggregations of aggregations are not allowed",
        ),
    ] {
        let message = error(&query).await;
        assert!(message.contains(expected), "{query}\n{message}");
    }
}

/// The names of the columns of the layer of `chart`, a plot of one layer.
fn layer_columns(chart: &Chart) -> Vec<String> {
    let Some(avenger_chart::proto::node::Node::Plot(plot)) = &chart.root().node else {
        panic!("a plot")
    };
    let layer = avenger_chart::LayerRef::of(plot).remove(0);
    let table = chart.table(layer.table().unwrap());
    (table.schema().fields().iter())
        .map(|field| field.name().clone())
        .collect()
}

#[tokio::test]
async fn a_histogram_bins_the_whole_input() {
    same(
        &format!("{PENGUINS} |> AGGREGATE mark_bar(x => bin(body_mass_g), y => COUNT(*)) AS chart"),
        &format!(
            "{PENGUINS} |> SET body_mass_g = bin(body_mass_g) OVER () \
             |> AGGREGATE COUNT(*) AS `COUNT(*)` GROUP BY body_mass_g \
             |> AGGREGATE mark_bar(x => body_mass_g, y => `COUNT(*)`) AS chart"
        ),
    )
    .await;
}

#[tokio::test]
async fn the_charts_of_the_groups_share_their_bins_or_take_their_own() {
    same(
        &format!(
            "{PENGUINS} |> AGGREGATE mark_bar(x => bin(body_mass_g), y => COUNT(*)) AS chart \
             GROUP BY island"
        ),
        &format!(
            "{PENGUINS} |> SET body_mass_g = bin(body_mass_g) OVER () \
             |> AGGREGATE COUNT(*) AS `COUNT(*)` GROUP BY island, body_mass_g \
             |> AGGREGATE mark_bar(x => body_mass_g, y => `COUNT(*)`) AS chart GROUP BY island"
        ),
    )
    .await;
    same(
        &format!(
            "{PENGUINS} |> AGGREGATE mark_bar(x => bin(body_mass_g) OVER panel, y => COUNT(*)) AS chart \
             GROUP BY island"
        ),
        &format!(
            "{PENGUINS} |> SET body_mass_g = bin(body_mass_g) OVER (PARTITION BY island) \
             |> AGGREGATE COUNT(*) AS `COUNT(*)` GROUP BY island, body_mass_g \
             |> AGGREGATE mark_bar(x => body_mass_g, y => `COUNT(*)`) AS chart GROUP BY island"
        ),
    )
    .await;
}

#[tokio::test]
async fn a_lumped_legend_and_a_weighted_lump() {
    same(
        &format!(
            "{PENGUINS} |> AGGREGATE mark_bar(x => island, y => COUNT(*), color => lump(species, n => 1)) \
             AS chart"
        ),
        &format!(
            "{PENGUINS} |> SET species = lump(species, n => 1) OVER () \
             |> AGGREGATE COUNT(*) AS `COUNT(*)` GROUP BY island, species \
             |> AGGREGATE mark_bar(x => island, y => `COUNT(*)`, color => species) AS chart"
        ),
    )
    .await;
    // The weight of a lump aggregates the rows of each category, so the legend is still a key.
    same(
        &format!(
            "{PENGUINS} |> AGGREGATE mark_bar(x => island, y => COUNT(*), \
             color => lump(species, n => 1, weight => SUM(body_mass_g))) AS chart"
        ),
        &format!(
            "{PENGUINS} |> SET species = lump(species, n => 1, weight => SUM(body_mass_g)) OVER () \
             |> AGGREGATE COUNT(*) AS `COUNT(*)` GROUP BY island, species \
             |> AGGREGATE mark_bar(x => island, y => `COUNT(*)`, color => species) AS chart"
        ),
    )
    .await;
}

#[tokio::test]
async fn a_window_that_reads_only_rows_is_a_key() {
    same(
        &format!(
            "{PENGUINS} |> AGGREGATE mark_bar(x => NTILE(4) OVER (ORDER BY body_mass_g), y => COUNT(*)) \
             AS chart"
        ),
        &format!(
            "{PENGUINS} |> EXTEND NTILE(4) OVER (ORDER BY body_mass_g) \
             AS `NTILE(4) OVER (ORDER BY body_mass_g)` \
             |> AGGREGATE COUNT(*) AS `COUNT(*)` GROUP BY `NTILE(4) OVER (ORDER BY body_mass_g)` \
             |> AGGREGATE mark_bar(x => `NTILE(4) OVER (ORDER BY body_mass_g)`, y => `COUNT(*)`) \
             AS chart"
        ),
    )
    .await;
}

#[tokio::test]
async fn a_window_on_the_rows_inside_an_aggregate() {
    same(
        &format!(
            "{PENGUINS} |> AGGREGATE mark_bar(x => species, \
             y => AVG(body_mass_g - AVG(body_mass_g) OVER ())) AS chart"
        ),
        &format!(
            "{PENGUINS} |> EXTEND body_mass_g - AVG(body_mass_g) OVER () AS d \
             |> AGGREGATE AVG(d) AS `AVG(body_mass_g - AVG(body_mass_g) OVER ())` GROUP BY species \
             |> AGGREGATE mark_bar(x => species, y => `AVG(body_mass_g - AVG(body_mass_g) OVER ())`) \
             AS chart"
        ),
    )
    .await;
}

#[tokio::test]
async fn a_call_without_an_aggregate_takes_windows_on_its_rows() {
    same(
        &format!(
            "{PENGUINS} |> AGGREGATE mark_symbol(x => body_mass_g, \
             y => RANK() OVER (ORDER BY body_mass_g)) AS chart"
        ),
        &format!(
            "{PENGUINS} |> EXTEND RANK() OVER (ORDER BY body_mass_g) \
             AS `RANK() OVER (ORDER BY body_mass_g)` \
             |> AGGREGATE mark_symbol(x => body_mass_g, y => `RANK() OVER (ORDER BY body_mass_g)`) \
             AS chart"
        ),
    )
    .await;
}

#[tokio::test]
async fn timeunits_and_a_window_of_a_window() {
    let dates = "FROM UNNEST([DATE '2024-01-05', DATE '2024-01-20', DATE '2024-02-03', \
                 DATE '2024-03-15', DATE '2024-03-16', DATE '2024-03-17']) AS d";
    same(
        &format!(
            "{dates} |> AGGREGATE mark_bar(x => timeunit(d, unit => 'month'), y => COUNT(*)) AS chart"
        ),
        &format!(
            "{dates} |> SET d = timeunit(d, unit => 'month') OVER () \
             |> AGGREGATE COUNT(*) AS `COUNT(*)` GROUP BY d \
             |> AGGREGATE mark_bar(x => d, y => `COUNT(*)`) AS chart"
        ),
    )
    .await;
    same(
        &format!(
            "{dates} |> AGGREGATE mark_bar(x => lump(timeunit(d, unit => 'month'), n => 1), \
             y => COUNT(*)) AS chart"
        ),
        &format!(
            "{dates} |> SET d = timeunit(d, unit => 'month') OVER () \
             |> SET d = lump(d, n => 1) OVER () \
             |> AGGREGATE COUNT(*) AS `COUNT(*)` GROUP BY d \
             |> AGGREGATE mark_bar(x => d, y => `COUNT(*)`) AS chart"
        ),
    )
    .await;
}

#[tokio::test]
async fn a_lifted_value_leaves_a_column_its_name() {
    let charts = charts(&format!(
        "{PENGUINS} |> AGGREGATE mark_bar(x => bin(body_mass_g), y => COUNT(*), \
         color => body_mass_g) AS chart"
    ))
    .await;
    assert_eq!(
        layer_columns(&charts[0]),
        ["bin(body_mass_g)", "COUNT(*)", "body_mass_g"]
    );
}

#[tokio::test]
async fn the_errors_of_windows_on_the_rows() {
    for (query, expected) in [
        (
            format!("{PENGUINS} |> AGGREGATE mark_bar(x => species, y => ROW_NUMBER())"),
            "Analytic function ROW_NUMBER cannot be called without an OVER clause",
        ),
        (
            format!("{PENGUINS} |> EXTEND ROW_NUMBER() OVER panel AS n"),
            "panel",
        ),
    ] {
        let message = error(&query).await;
        assert!(message.contains(expected), "{query}\n{message}");
    }
}

/// The counts of the penguins by island and species, as `c`.
const COUNTS: &str = "|> AGGREGATE COUNT(*) AS `COUNT(*)` GROUP BY island, species";

#[tokio::test]
async fn a_default_stack_puts_the_first_series_on_top() {
    same(
        &format!(
            "{PENGUINS} |> AGGREGATE mark_bar(x => island, y => stack(COUNT(*)), color => species) \
             AS chart"
        ),
        &format!(
            "{PENGUINS} {COUNTS} \
             |> SET `COUNT(*)` = stack(`COUNT(*)`) OVER (PARTITION BY island \
             ORDER BY species DESC NULLS FIRST) \
             |> AGGREGATE mark_bar(x => island, y => `COUNT(*)`, color => species) AS chart"
        ),
    )
    .await;
}

#[tokio::test]
async fn an_order_of_a_stack_comes_first_and_the_default_breaks_its_ties() {
    same(
        &format!(
            "{PENGUINS} |> AGGREGATE mark_bar(x => island, \
             y => stack(COUNT(*)) OVER (position ORDER BY COUNT(*) DESC), color => species) AS chart"
        ),
        &format!(
            "{PENGUINS} {COUNTS} \
             |> SET `COUNT(*)` = stack(`COUNT(*)`) OVER (PARTITION BY island \
             ORDER BY `COUNT(*)` DESC, species DESC NULLS FIRST) \
             |> AGGREGATE mark_bar(x => island, y => `COUNT(*)`, color => species) AS chart"
        ),
    )
    .await;
}

#[tokio::test]
async fn a_horizontal_stack_and_a_normalized_stack() {
    same(
        &format!(
            "{PENGUINS} |> AGGREGATE mark_bar(y => island, x => stack(COUNT(*)), color => species) \
             AS chart"
        ),
        &format!(
            "{PENGUINS} {COUNTS} \
             |> SET `COUNT(*)` = stack(`COUNT(*)`) OVER (PARTITION BY island \
             ORDER BY species ASC NULLS LAST) \
             |> AGGREGATE mark_bar(y => island, x => `COUNT(*)`, color => species) AS chart"
        ),
    )
    .await;
    same(
        &format!(
            "{PENGUINS} |> AGGREGATE mark_bar(x => island, \
             y => stack(COUNT(*), offset => 'normalize'), color => species) AS chart"
        ),
        &format!(
            "{PENGUINS} {COUNTS} \
             |> SET `COUNT(*)` = stack(`COUNT(*)`, offset => 'normalize') OVER \
             (PARTITION BY island ORDER BY species DESC NULLS FIRST) \
             |> AGGREGATE mark_bar(x => island, y => `COUNT(*)`, color => species) AS chart"
        ),
    )
    .await;
}

#[tokio::test]
async fn a_stack_centered_with_windows_over_position() {
    let centered = "STRUCT(SUM(COUNT(*)) OVER (position ROWS UNBOUNDED PRECEDING) - COUNT(*) \
                    - SUM(COUNT(*)) OVER position / 2 AS start, \
                    SUM(COUNT(*)) OVER (position ROWS UNBOUNDED PRECEDING) \
                    - SUM(COUNT(*)) OVER position / 2 AS `end`)";
    let name = (centered.split_whitespace().collect::<Vec<_>>().join(" ")).replace('`', "\\`");
    same(
        &format!(
            "{PENGUINS} |> AGGREGATE mark_bar(x => island, y => {centered}, color => species) AS chart"
        ),
        &format!(
            "{PENGUINS} {COUNTS} \
             |> EXTEND STRUCT(SUM(`COUNT(*)`) OVER (PARTITION BY island \
             ORDER BY species DESC NULLS FIRST ROWS UNBOUNDED PRECEDING) - `COUNT(*)` \
             - SUM(`COUNT(*)`) OVER (PARTITION BY island) / 2 \
             AS start, SUM(`COUNT(*)`) OVER (PARTITION BY island ORDER BY species DESC NULLS FIRST \
             ROWS UNBOUNDED PRECEDING) - SUM(`COUNT(*)`) OVER (PARTITION BY island) / 2 \
             AS `end`) AS `{name}` \
             |> AGGREGATE mark_bar(x => island, y => `{name}`, color => species) AS chart"
        ),
    )
    .await;
}

/// The penguins with the start of the bin of their mass, where some bins lack a species.
const BINNED: &str = "FROM penguins |> WHERE body_mass_g IS NOT NULL \
                      |> EXTEND bin(body_mass_g) OVER () AS b \
                      |> EXTEND b.start AS mass";

#[tokio::test]
async fn a_stacked_area_fills_the_keys_that_a_series_lacks_with_zero() {
    same(
        &format!(
            "{BINNED} |> AGGREGATE mark_area(x => mass, y => stack(COUNT(*)), color => species) AS chart"
        ),
        &format!(
            "{BINNED} |> AGGREGATE COUNT(*) AS `COUNT(*)` GROUP BY mass, species \
             |> CALL impute(mass, [species], `COUNT(*)`, value => 0) \
             |> SET `COUNT(*)` = stack(`COUNT(*)`) OVER (PARTITION BY mass \
             ORDER BY species DESC NULLS FIRST) \
             |> AGGREGATE mark_area(x => mass, y => `COUNT(*)`, color => species) AS chart"
        ),
    )
    .await;
    // A stacked line takes the end of each layer.
    same(
        &format!(
            "{BINNED} |> AGGREGATE mark_line(x => mass, y => stack(COUNT(*)).`end`, color => species) \
             AS chart"
        ),
        &format!(
            "{BINNED} |> AGGREGATE COUNT(*) AS c GROUP BY mass, species \
             |> CALL impute(mass, [species], c, value => 0) \
             |> EXTEND stack(c) OVER (PARTITION BY mass ORDER BY species DESC NULLS FIRST).`end` \
             AS `stack(COUNT(*)).\\`end\\`` \
             |> AGGREGATE mark_line(x => mass, y => `stack(COUNT(*)).\\`end\\``, color => species) \
             AS chart"
        ),
    )
    .await;
}

#[tokio::test]
async fn a_bump_chart_ranks_without_a_fill_or_a_default_order() {
    same(
        &format!(
            "{PENGUINS} |> AGGREGATE mark_line(x => island, \
             y => RANK() OVER (position ORDER BY COUNT(*) DESC), color => species) AS chart"
        ),
        &format!(
            "{PENGUINS} {COUNTS} \
             |> EXTEND RANK() OVER (PARTITION BY island ORDER BY `COUNT(*)` DESC) \
             AS `RANK() OVER (position ORDER BY COUNT(*) DESC)` \
             |> AGGREGATE mark_line(x => island, y => `RANK() OVER (position ORDER BY COUNT(*) DESC)`, \
             color => species) AS chart"
        ),
    )
    .await;
}

#[tokio::test]
async fn windows_over_a_panel_and_over_a_series() {
    same(
        &format!(
            "{PENGUINS} |> AGGREGATE mark_symbol(x => species, \
             y => COUNT(*) / SUM(COUNT(*)) OVER panel) AS chart GROUP BY island"
        ),
        &format!(
            "{PENGUINS} {COUNTS} \
             |> EXTEND `COUNT(*)` / SUM(`COUNT(*)`) OVER (PARTITION BY island) \
             AS `COUNT(*) / SUM(COUNT(*)) OVER panel` \
             |> AGGREGATE mark_symbol(x => species, y => `COUNT(*) / SUM(COUNT(*)) OVER panel`) \
             AS chart GROUP BY island"
        ),
    )
    .await;
    for (window, staged) in [
        (
            "SUM(COUNT(*)) OVER (series ROWS UNBOUNDED PRECEDING)",
            "SUM(`COUNT(*)`) OVER (PARTITION BY island ORDER BY species ROWS UNBOUNDED PRECEDING)",
        ),
        (
            "NTH_VALUE(COUNT(*), 2) OVER series",
            "NTH_VALUE(`COUNT(*)`, 2) OVER (PARTITION BY island ORDER BY species)",
        ),
        (
            "LAG(COUNT(*)) OVER series",
            "LAG(`COUNT(*)`) OVER (PARTITION BY island ORDER BY species)",
        ),
        (
            "SUM(COUNT(*)) OVER series",
            "SUM(`COUNT(*)`) OVER (PARTITION BY island)",
        ),
    ] {
        same(
            &format!(
                "{PENGUINS} |> AGGREGATE mark_line(x => species, y => {window}, color => island) \
                 AS chart"
            ),
            &format!(
                "{PENGUINS} {COUNTS} |> EXTEND {staged} AS `{window}` \
                 |> AGGREGATE mark_line(x => species, y => `{window}`, color => island) AS chart"
            ),
        )
        .await;
    }
}

/// A window outside the aggregates of a channel value that holds an aggregate runs on the
/// aggregated rows beside it, as a window runs after a `GROUP BY`, and its stages print it there.
#[tokio::test]
async fn a_window_beside_an_aggregate_runs_on_the_aggregated_rows() {
    let rank = "RANK() OVER (PARTITION BY island ORDER BY species)";
    let lifted = format!(
        "{PENGUINS} |> AGGREGATE mark_line(x => species, y => {rank} * 1000 + COUNT(*), \
         color => island) AS chart"
    );
    same(
        &lifted,
        &format!(
            "{PENGUINS} |> AGGREGATE COUNT(*) AS `COUNT(*)` GROUP BY species, island \
             |> EXTEND {rank} * 1000 + `COUNT(*)` AS `{rank} * 1000 + COUNT(*)` \
             |> AGGREGATE mark_line(x => species, y => `{rank} * 1000 + COUNT(*)`, \
             color => island) AS chart"
        ),
    )
    .await;
    let printed = mounted::lift(&session(), &lifted).await.unwrap().text;
    assert_eq!(charts(&lifted).await, charts(&printed).await, "{printed}");
    // A window call of a window function's body that reads no argument runs beside the
    // aggregate of the argument, over the window of the call or a window of the mark call.
    let rows = |found: &[Chart]| -> Vec<_> {
        (found.iter().flat_map(|chart| chart.tables()))
            .map(|batch| batch.columns().to_vec())
            .collect()
    };
    let ranked = "CREATE FUNCTION ranked(v INT64) OVER w AS (RANK() OVER w * 1000 + v);";
    for window in ["OVER (PARTITION BY island ORDER BY species)", "OVER series"] {
        let called = format!(
            "{ranked} {PENGUINS} |> AGGREGATE mark_line(x => species, \
             y => ranked(COUNT(*)) {window}, color => island) AS chart"
        );
        let printed = mounted::lift(&session(), &called).await.unwrap().text;
        let found = charts(&called).await;
        assert_eq!(rows(&found), rows(&charts(&printed).await), "{printed}");
        assert_eq!(rows(&found), rows(&charts(&lifted).await), "{window}");
    }
    // On the aggregated rows, a window reads only the keys and the groups.
    let message = error(&format!(
        "{PENGUINS} |> AGGREGATE mark_line(x => species, \
         y => LAG(body_mass_g) OVER (ORDER BY species) + COUNT(*)) AS chart"
    ))
    .await;
    assert!(
        message.contains("reads the column body_mass_g outside its aggregates"),
        "{message}"
    );
}
/// A window function in a mark's channel takes its own window over the aggregated rows, and the
/// stages print its call.
#[tokio::test]
async fn a_window_function_in_a_channel_takes_its_own_window() {
    let change = "CREATE FUNCTION change(v INT64) OVER w AS (v - LAG(v) OVER w);";
    let window = "OVER (PARTITION BY island ORDER BY species)";
    let lifted = format!(
        "{change} {PENGUINS} |> AGGREGATE mark_line(x => species, \
         y => change(COUNT(*)) {window}, color => island) AS chart"
    );
    let called = charts(&lifted).await;
    let printed = mounted::lift(&session(), &lifted).await.unwrap().text;
    assert_eq!(called, charts(&printed).await, "{printed}");
    let written = charts(&format!(
        "{PENGUINS} |> AGGREGATE mark_line(x => species, \
         y => COUNT(*) - LAG(COUNT(*)) {window}, color => island) AS chart"
    ))
    .await;
    // The charts differ in the name of the channel's field, its text.
    let rows = |found: &[Chart]| -> Vec<_> {
        (found.iter().flat_map(|chart| chart.tables()))
            .map(|batch| batch.columns().to_vec())
            .collect()
    };
    assert_eq!(called.len(), 1);
    assert_eq!(rows(&called), rows(&written));
}

/// A window function over a window of a mark call takes the window's default order, whether or
/// not each window call of its body reads the order of its rows, so that its body reads one window,
/// which the stages print.
#[tokio::test]
async fn a_window_function_over_a_window_of_a_mark_call_reads_one_window() {
    // The running sum reads the order of its rows only through its RANGE frame, which a window
    // of a mark call without the default order would end at the last row of its partition.
    let step = "CREATE FUNCTION step(v INT64) OVER w AS (\
                SUM(v) OVER (w RANGE BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) - LAG(v, 1, 0) OVER w);";
    let rows = |found: &[Chart]| -> Vec<_> {
        (found.iter().flat_map(|chart| chart.tables()))
            .map(|batch| batch.columns().to_vec())
            .collect()
    };
    for (named, window, printed_window) in [
        (
            "panel",
            "OVER (ORDER BY species, island DESC)",
            "OVER (ORDER BY `species` ASC NULLS LAST, `island` DESC NULLS FIRST)",
        ),
        (
            "position",
            "OVER (PARTITION BY species ORDER BY island DESC)",
            "OVER (PARTITION BY `species` ORDER BY `island` DESC NULLS FIRST)",
        ),
        (
            "series",
            "OVER (PARTITION BY island ORDER BY species)",
            "OVER (PARTITION BY `island` ORDER BY `species` ASC NULLS LAST)",
        ),
    ] {
        let lifted = format!(
            "{step} {PENGUINS} |> AGGREGATE mark_line(x => species, \
             y => step(COUNT(*)) OVER {named}, color => island) AS chart"
        );
        let called = charts(&lifted).await;
        let printed = mounted::lift(&session(), &lifted).await.unwrap().text;
        assert!(
            printed.contains(&format!("step(`COUNT(*)`) {printed_window}")),
            "{printed}"
        );
        assert_eq!(rows(&called), rows(&charts(&printed).await), "{printed}");
        let frame = window.replace(')', " RANGE BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW)");
        let written = charts(&format!(
            "{PENGUINS} |> AGGREGATE mark_line(x => species, \
             y => SUM(COUNT(*)) {frame} - LAG(COUNT(*), 1, 0) {window}, \
             color => island) AS chart"
        ))
        .await;
        assert_eq!(rows(&called), rows(&written), "{named}");
    }
}

/// A call of a window function without `OVER` in a mark's channel takes the function's
/// `mark_window`, as `stack(COUNT(*))` takes `position`, with the window's default order, and the
/// stages print the window. Its `mark_title` titles the call by an argument, as `stack`'s first
/// argument titles it.
#[tokio::test]
async fn a_window_function_takes_its_mark_window_without_over() {
    let layers = "CREATE FUNCTION layers(v FLOAT64) OVER w \
                  OPTIONS (mark_window = 'position', mark_title = 'v') AS (\
                  STRUCT(SUM(v) OVER (w ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) - v AS start, \
                  SUM(v) OVER (w ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) AS `end`));";
    // The values of each table, without the names of its columns and its fields.
    let values = |found: &[Chart]| -> Vec<String> {
        (found.iter().flat_map(|chart| chart.tables()))
            .flat_map(|batch| batch.columns().to_vec())
            .map(|column| {
                datafusion::arrow::util::pretty::pretty_format_columns("c", &[column])
                    .unwrap()
                    .to_string()
            })
            .collect()
    };
    // A path fills the keys that a series lacks with zero before it stacks.
    for mark in ["mark_bar", "mark_area"] {
        let called = format!(
            "{layers} {PENGUINS} |> AGGREGATE {mark}(x => species, y => layers(COUNT(*)), \
             color => island) AS chart"
        );
        let found = charts(&called).await;
        let stacked = charts(&format!(
            "{PENGUINS} |> AGGREGATE {mark}(x => species, y => stack(COUNT(*)), \
             color => island) AS chart"
        ))
        .await;
        assert_eq!(values(&found), values(&stacked), "{mark}");
        // The argument of `v` titles the call, as the argument of `stack` titles it.
        let fields = |found: &[Chart]| -> Vec<String> {
            (found.iter().flat_map(|chart| chart.tables()))
                .flat_map(|batch| {
                    batch
                        .schema()
                        .fields()
                        .iter()
                        .map(|f| f.name().clone())
                        .collect::<Vec<_>>()
                })
                .collect()
        };
        assert_eq!(fields(&found), fields(&stacked), "{mark}");
        let printed = mounted::lift(&session(), &called).await.unwrap().text;
        assert!(
            printed.contains(
                "layers(`COUNT(*)`) OVER (PARTITION BY `species` ORDER BY `island` DESC NULLS FIRST)"
            ),
            "{printed}"
        );
        assert_eq!(values(&found), values(&charts(&printed).await), "{printed}");
    }
}

/// The `mark_title` of a function titles its call in a mark's channel by its argument for the
/// parameter, positional or named, and a call of a function without one by its text.
#[tokio::test]
async fn a_function_titles_its_call_by_its_mark_title() {
    let functions = "CREATE FUNCTION twice(x FLOAT64, factor FLOAT64) AS (x * factor) \
                     OPTIONS (mark_title = 'x'); \
                     CREATE FUNCTION thrice(x FLOAT64) AS (x * 3);";
    let fields = |found: &[Chart]| -> Vec<String> {
        (found.iter().flat_map(|chart| chart.tables()))
            .flat_map(|batch| {
                (batch.schema().fields().iter())
                    .map(|field| field.name().clone())
                    .collect::<Vec<_>>()
            })
            .collect()
    };
    for (y, title) in [
        ("twice(SUM(body_mass_g), 2)", "SUM(body_mass_g)"),
        (
            "twice(factor => 2, x => SUM(body_mass_g))",
            "SUM(body_mass_g)",
        ),
        ("thrice(SUM(body_mass_g))", "thrice(SUM(body_mass_g))"),
    ] {
        let found = charts(&format!(
            "{functions} {PENGUINS} |> AGGREGATE mark_bar(x => species, y => {y}) AS chart"
        ))
        .await;
        assert_eq!(fields(&found), ["species", title], "{y}");
    }
}

#[tokio::test]
async fn a_discretizer_of_an_aggregate_bins_the_aggregated_rows() {
    same(
        &format!(
            "{PENGUINS} |> AGGREGATE mark_symbol(x => species, y => COUNT(*), \
             color => bin(COUNT(*)).start) AS chart"
        ),
        &format!(
            "{PENGUINS} |> AGGREGATE COUNT(*) AS `COUNT(*)` GROUP BY species \
             |> EXTEND bin(`COUNT(*)`) OVER () AS b \
             |> EXTEND b.start AS `bin(COUNT(*)).start` \
             |> AGGREGATE mark_symbol(x => species, y => `COUNT(*)`, color => `bin(COUNT(*)).start`) \
             AS chart"
        ),
    )
    .await;
}

#[tokio::test]
async fn the_errors_of_windows_on_the_aggregated_rows() {
    let message = error(&format!(
        "{PENGUINS} |> AGGREGATE mark_bar(x => species, y => COUNT(stack(COUNT(*))))"
    ))
    .await;
    assert!(
        message.contains("Aggregations of aggregations are not allowed"),
        "{message}"
    );
}

/// Asserts that the printout of each of `cases`, by name, equals its baseline in
/// `tests/baselines/liftings/`. A difference writes the printout to `tests/output/liftings/`,
/// which a copy into the baselines accepts.
async fn printouts(cases: &[(&str, String)]) {
    let manifest = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let output = manifest.join("tests/output/liftings");
    std::fs::create_dir_all(&output).unwrap();
    let mut differ = Vec::new();
    for (name, query) in cases {
        let lifted = mounted::lift(&session(), query).await.unwrap();
        let printed = lifted
            .text
            .strip_prefix("IMPORT MODULE fixture.*;\n")
            .unwrap()
            .to_owned()
            + "\n";
        let baseline = manifest.join(format!("tests/baselines/liftings/{name}.sql"));
        if std::fs::read_to_string(&baseline).unwrap_or_default() != printed {
            std::fs::write(output.join(format!("{name}.sql")), &printed).unwrap();
            differ.push(*name);
        }
    }
    assert!(
        differ.is_empty(),
        "the printouts of {differ:?} differ from their baselines; see tests/output/liftings/"
    );
}

#[tokio::test]
async fn the_printouts_of_the_stages() {
    printouts(&[
        (
            "count",
            "FROM penguins\n|> AGGREGATE mark_bar(x => species, y => COUNT(*)) AS chart".to_string(),
        ),
        (
            "facet-histograms",
            "FROM penguins\n|> WHERE body_mass_g IS NOT NULL\n\
             |> AGGREGATE mark_bar(x => bin(body_mass_g), y => COUNT(*)) AS chart GROUP BY island\n\
             |> AGGREGATE facet_column(chart, island) AS chart"
                .to_string(),
        ),
        (
            "stacked-area",
            format!(
                "{BINNED}\n|> AGGREGATE mark_area(x => mass, y => stack(COUNT(*)), color => species) \
                 AS chart"
            ),
        ),
        (
            "items",
            "FROM penguins\n|> AGGREGATE COUNT(*) AS n, mark_bar(x => species, y => COUNT(*)) AS chart \
             GROUP BY island"
                .to_string(),
        ),
        (
            "share",
            "FROM penguins\n|> AGGREGATE mark_symbol(x => species, y => COUNT(*) / SUM(COUNT(*)) \
             OVER panel) AS chart GROUP BY island"
                .to_string(),
        ),
        ("long-call", LONG_CALL.to_string()),
        ("long-impute", LONG_IMPUTE.to_string()),
        ("long-branch", LONG_BRANCH.to_string()),
    ])
    .await;
}

/// A mark call longer than a line, with nested calls and an array, written on one line.
const LONG_CALL: &str = "IMPORT MODULE avenger.tools.*;\nFROM penguins\n|> AGGREGATE mark_symbol(x => x(species, title => 'Species', \
     axis => axis(grid => FALSE)), y => y(AVG(body_mass_g), scale => scale(zero => FALSE), \
     axis => axis(labels => labels(angle => -45), title => title('Mean body mass (g)', font_size => 14))), \
     color => species, tools => [navigate(), tooltip(nearest => TRUE, max_radius => 20)] ORDER BY \
     species) AS chart GROUP BY island";

/// A stacked area whose stage of `impute` is longer than a line.
const LONG_IMPUTE: &str = "FROM penguins\n|> WHERE body_mass_g IS NOT NULL\n\
     |> EXTEND bin(body_mass_g) OVER () AS b\n|> EXTEND b.start AS mass\n\
     |> AGGREGATE mark_area(x => mass, y => stack(SUM(flipper_length_mm)), color => species, \
     stroke => sex) AS chart GROUP BY island";

/// An indented `AGGREGATE` of an item beside a mark call longer than a line, which plans as a
/// branch.
const LONG_BRANCH: &str =
    "FROM (\n    FROM penguins\n    |> AGGREGATE COUNT(*) AS n, mark_symbol(x => \
     x(species, title => 'Species', axis => axis(grid => FALSE)), y => y(AVG(body_mass_g), \
     scale => scale(zero => FALSE)), color => species) AS chart GROUP BY island\n)";

#[tokio::test]
async fn the_printout_of_a_long_call_plans_its_charts() {
    // The printout breaks the long calls, with trailing commas, and plans the same charts.
    for query in [LONG_CALL, LONG_IMPUTE, LONG_BRANCH] {
        let printed = mounted::lift(&session(), query).await.unwrap().text;
        assert!(printed.contains("(\n    "), "{printed}");
        assert_eq!(charts(query).await, charts(&printed).await, "{printed}");
        let again = mounted::lift(&session(), &printed).await.unwrap().text;
        assert_eq!(again, printed);
    }
}

#[tokio::test]
async fn an_unaliased_item_and_a_key_expression_print_as_written() {
    // An item without an alias prints without one, and a key that is an expression keeps the
    // alias that its stage reads it by.
    let query = format!(
        "{PENGUINS} |> AGGREGATE mark_rect(x => island, y => CAST(body_mass_g > 4000 AS STRING), \
         color => COUNT(*))"
    );
    let printed = mounted::lift(&session(), &query).await.unwrap().text;
    assert!(!printed.contains("``"), "{printed}");
    assert!(
        printed
            .contains("CAST(body_mass_g > 4000 AS STRING) AS `CAST(body_mass_g > 4000 AS STRING)`"),
        "{printed}"
    );
    let rows = mounted::sql(&session(), &printed)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    assert_eq!(rows.iter().map(|batch| batch.num_rows()).sum::<usize>(), 1);
}

#[tokio::test]
async fn a_printout_keeps_the_rest_of_the_script() {
    let script = "-- The counts of the species.\nDECLARE n INT64 DEFAULT 1;\n\n\
                  FROM penguins\n  -- Only the weighed penguins.\n  |> WHERE body_mass_g IS NOT NULL\n  \
                  |> AGGREGATE mark_bar(x => species, y => COUNT(*)) AS chart\n";
    let lifted = mounted::lift(&session(), script).await.unwrap();
    let before = "IMPORT MODULE fixture.*;\n-- The counts of the species.\nDECLARE n INT64 DEFAULT 1;\n\nFROM penguins\n  \
                  -- Only the weighed penguins.\n  |> WHERE body_mass_g IS NOT NULL\n  ";
    assert!(lifted.text.starts_with(before), "{}", lifted.text);
    assert!(lifted.text.ends_with(" AS `chart`\n"), "{}", lifted.text);
    assert_eq!(lifted.generated.len(), 1);
    // A query with nothing to lift comes back as written.
    let flat = "FROM penguins |> AGGREGATE COUNT(*) AS n GROUP BY species";
    let lifted = mounted::lift(&session(), flat).await.unwrap();
    assert_eq!(lifted.text, mounted::script(flat));
    assert!(lifted.generated.is_empty());
}

/// A call in a mark's channel of a window function with a one-value parameter of `values`, whose
/// argument is a variable, takes its mark window and its title through the check of its result,
/// lifts, and fails for a value outside the values when it runs.
#[tokio::test]
async fn a_mark_windows_call_checks_a_variable_of_its_values() {
    let script = |value: &str| {
        format!(
            "DECLARE start STRING DEFAULT '{value}';
             CREATE FUNCTION layers(v FLOAT64, start STRING NOT AGGREGATE OPTIONS (values = ['zero', 'one'])) OVER w \
             OPTIONS (mark_window = 'position', mark_title = 'v') AS (\
             STRUCT(SUM(v) OVER (w ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) - v + IF(start = 'one', 1, 0) AS start, \
             SUM(v) OVER (w ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW) + IF(start = 'one', 1, 0) AS `end`));
             {PENGUINS} |> AGGREGATE mark_bar(x => species, y => layers(COUNT(*), start), color => island) AS chart"
        )
    };
    let tables = |found: &[Chart]| -> Vec<String> {
        (found.iter().flat_map(|chart| chart.tables()))
            .map(|batch| {
                datafusion::arrow::util::pretty::pretty_format_batches(std::slice::from_ref(batch))
                    .unwrap()
                    .to_string()
            })
            .collect()
    };
    let called = script("zero");
    let found = charts(&called).await;
    let stacked = charts(&format!(
        "{PENGUINS} |> AGGREGATE mark_bar(x => species, y => stack(COUNT(*)), color => island) AS chart"
    ))
    .await;
    assert_eq!(tables(&found), tables(&stacked));
    let printed = mounted::lift(&session(), &called).await.unwrap().text;
    assert_eq!(tables(&found), tables(&charts(&printed).await), "{printed}");
    let message = error(&script("two")).await;
    assert!(
        message.contains("`start` takes one of 'zero', 'one'"),
        "{message}"
    );
}

#[tokio::test]
async fn a_lifted_call_of_a_column_with_options_plans_the_charts_of_its_stages() {
    // The column of the stage keeps the record of the call, so the printout writes no title.
    let table = "CREATE TABLE p (species STRING, mass FLOAT64 OPTIONS (title = 'Body mass', \
                 scale = scale(zero => FALSE))) AS (FROM penguins |> WHERE body_mass_g IS NOT NULL \
                 |> SELECT species, body_mass_g);";
    same(
        &format!("{table}\nFROM p |> AGGREGATE mark_bar(x => species, y => AVG(mass)) AS chart"),
        &format!(
            "{table}\nFROM p |> AGGREGATE AVG(mass) AS `AVG(mass)` GROUP BY species \
             |> AGGREGATE mark_bar(x => species, y => `AVG(mass)`) AS chart"
        ),
    )
    .await;
}

#[tokio::test]
async fn a_value_by_the_smallest_key_in_each_category() {
    let source =
        "FROM UNNEST([STRUCT('a' AS g, 1 AS y, 2 AS seq), STRUCT('a',2,1), STRUCT('b',7,8)])";
    for call in ["MIN_BY(y, seq)", "ANY_VALUE(y HAVING MIN seq)"] {
        same(
            &format!("{source} |> AGGREGATE mark_bar(x => g, y => {call} ORDER BY g) AS chart"),
            &format!(
                "{source} |> AGGREGATE {call} AS `{call}` GROUP BY g
                |> AGGREGATE mark_bar(x => g, y => `{call}` ORDER BY g) AS chart"
            ),
        )
        .await;
    }
}
