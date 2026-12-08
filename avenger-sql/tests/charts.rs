//! Charts end to end: a query builds a chart, which avenger-chart-eval draws.

mod common;

use std::sync::Arc;

use avenger_chart::{
    proto::{self, node::Node},
    Chart, LayerRef,
};
use avenger_chart_eval::{ChartEvaluator, Registry};
use avenger_format_datetime_googlesql::GoogleSqlDateTimeFormatProvider;
use avenger_format_number_googlesql::GoogleSqlNumberFormatProvider;
use avenger_render_fixtures::raster::{assert_baseline, svg_to_png};
use avenger_scenegraph::marks::mark::SceneMark;
use avenger_style::{Cascade, Env, HostInputs, ParseOptions, Sheet, SourceId, StyleTable};
use avenger_svg::SvgRenderer;
use avenger_typst_label::{EngineOptions, LabelEngine};
use common::charts;

/// The label engine, with the providers of GoogleSQL's patterns, which the charts of avenger-sql
/// name.
fn engine() -> LabelEngine {
    LabelEngine::new(EngineOptions {
        fonts: avenger_render_fixtures::scene::fonts(),
    })
    .with_number_formatting(Arc::new(GoogleSqlNumberFormatProvider::new()))
    .with_datetime_formatting(Arc::new(GoogleSqlDateTimeFormatProvider::new()))
}

/// The cascade of the base stylesheet.
fn cascade() -> Arc<Cascade> {
    let mut no_files = |url: &str, _: Option<&str>| Err(format!("no file `{url}`"));
    let options = ParseOptions {
        allow_import: true,
        ..Default::default()
    };
    let (sheet, diagnostics) = Sheet::load(
        "@import 'std:base.css';",
        None,
        SourceId(1),
        options,
        &mut no_files,
    );
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    Arc::new(Cascade::new(
        &StyleTable::new().with_author(sheet, Env::new()),
    ))
}

/// Renders `chart` at 320 by 240 and at 640 by 360 and compares each image with its baseline,
/// after writing both.
fn render(chart: &Chart, name: &str) {
    let mut evaluator =
        ChartEvaluator::new(chart.clone(), cascade(), engine(), Registry::new()).unwrap();
    let mut failures = Vec::new();
    for [width, height] in [[320.0, 240.0], [640.0, 360.0]] {
        let evaluated = evaluator
            .evaluate(&HostInputs::sized(width, height))
            .unwrap();
        let svg = SvgRenderer::new()
            .render_scene_graph(&evaluated.scene, &engine())
            .unwrap();
        let png = svg_to_png(&svg, 2.0);
        let name = format!("{name}-{width}x{height}");
        if let Err(failure) =
            std::panic::catch_unwind(|| assert_baseline(env!("CARGO_MANIFEST_DIR"), &png, &name))
        {
            failures.push(failure);
        }
    }
    if let Some(failure) = failures.pop() {
        std::panic::resume_unwind(failure);
    }
}

#[tokio::test]
async fn a_bar_chart_of_counts() {
    let query = "FROM penguins
|> AGGREGATE count(*) AS n GROUP BY species
|> AGGREGATE mark_bar(x => species, y => n ORDER BY species) AS chart";
    let charts = charts(query).await;
    assert_eq!(charts.len(), 1);
    render(&charts[0], "penguins-bar");
}

#[tokio::test]
async fn a_box_plot_of_body_mass_by_species() {
    let query = "IMPORT MODULE avenger.distribution.*;
FROM penguins
|> WHERE body_mass_g IS NOT NULL
|> AGGREGATE mark_boxplot(species, body_mass_g) AS chart";
    let charts = charts(query).await;
    assert_eq!(charts.len(), 1);
    render(&charts[0], "penguins-boxplot");
}

#[tokio::test]
async fn a_chart_for_each_group() {
    let query = "FROM penguins
|> AGGREGATE mark_symbol(
     x => x(flipper_length_mm, scale => scale(zero => FALSE)),
     y => y(body_mass_g, scale => scale(zero => FALSE)),
     color => island,
   ) AS chart
   GROUP BY species
|> ORDER BY species";
    let charts = charts(query).await;
    assert_eq!(charts.len(), 3, "one chart for each species");
    render(&charts[0], "penguins-adelie-symbols");
}

#[tokio::test]
async fn a_map_of_earthquakes() {
    let query = "FROM earthquakes
|> AGGREGATE mark_geo_symbol(
     longitude => longitude,
     latitude => latitude,
     size => size(magnitude, scale => scale(domain => [6, 9.5], range => [2, 120])),
     color => depth_km,
     coord => geo(
       projection => projection(type => 'equal_earth', fit => 'whole_sphere'),
       graticule => graticule(step => [30, 30]),
     ),
   ) AS chart";
    let charts = charts(query).await;
    assert_eq!(charts.len(), 1);
    render(&charts[0], "earthquakes-map");
}

#[tokio::test]
async fn a_facet_of_scatter_plots_by_island() {
    let query = "FROM penguins
|> WHERE body_mass_g IS NOT NULL
|> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm, color => species) AS chart
   GROUP BY island
|> AGGREGATE facet_column(chart, island) AS chart";
    let charts = charts(query).await;
    assert_eq!(charts.len(), 1);
    render(&charts[0], "facet-col-islands");
}

#[tokio::test]
async fn a_grid_of_scatter_plots_by_sex_and_island() {
    let query = "FROM penguins
|> WHERE body_mass_g IS NOT NULL AND sex IS NOT NULL
|> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm, color => species) AS chart
   GROUP BY sex, island
|> AGGREGATE facet_column(chart, island) AS chart GROUP BY sex
|> AGGREGATE facet_row(chart, sex) AS chart";
    let charts = charts(query).await;
    assert_eq!(charts.len(), 1);
    render(&charts[0], "facet-grid-sex-island");
}

#[tokio::test]
async fn a_facet_of_layers_by_island() {
    let query = "FROM penguins
|> WHERE body_mass_g IS NOT NULL
|> AGGREGATE AVG(bill_depth_mm) AS mean GROUP BY island, species
|> AGGREGATE layer(
     mark_bar(x => species, y => mean, color => species),
     mark_symbol(x => species, y => mean, fill => 'black')) AS chart
   GROUP BY island
|> AGGREGATE facet_column(chart, island) AS chart";
    let charts = charts(query).await;
    assert_eq!(charts.len(), 1);
    render(&charts[0], "facet-col-layers");
}

#[tokio::test]
async fn a_histogram_of_lifted_bins() {
    let query = "FROM penguins
|> WHERE body_mass_g IS NOT NULL
|> AGGREGATE mark_bar(x => bin(body_mass_g), y => COUNT(*)) AS chart";
    let charts = charts(query).await;
    render(&charts[0], "lifted-histogram");
}

#[tokio::test]
async fn a_facet_of_histograms_with_shared_bins() {
    let query = "FROM penguins
|> WHERE body_mass_g IS NOT NULL
|> AGGREGATE mark_bar(x => bin(body_mass_g), y => COUNT(*)) AS chart GROUP BY island
|> AGGREGATE facet_column(chart, island) AS chart";
    let charts = charts(query).await;
    render(&charts[0], "lifted-facet-histograms");
}

#[tokio::test]
async fn a_lifted_stacked_bar() {
    let query = "FROM penguins
|> AGGREGATE mark_bar(x => island, y => stack(COUNT(*)), color => species) AS chart";
    let charts = charts(query).await;
    render(&charts[0], "lifted-stacked-bar");
}

#[tokio::test]
async fn a_lifted_stacked_area_with_zero_fill() {
    let query = "FROM penguins
|> WHERE body_mass_g IS NOT NULL
|> SET body_mass_g = bin(body_mass_g, maxbins => 30) OVER ()
|> SET body_mass_g = body_mass_g.start
|> AGGREGATE mark_area(x => body_mass_g, y => stack(COUNT(*)), color => species) AS chart";
    let charts = charts(query).await;
    render(&charts[0], "lifted-stacked-area");
}

/// The texts of the scene of `chart` evaluated at 640 by 360, through the label engine with the
/// providers of GoogleSQL's patterns.
fn drawn(chart: &Chart) -> Vec<String> {
    fn walk(marks: &[SceneMark], out: &mut Vec<String>) {
        for mark in marks {
            match mark {
                SceneMark::Group(group) => walk(&group.marks, out),
                SceneMark::Text(text) => out.extend(text.text.as_vec(text.len as usize, None)),
                _ => {}
            }
        }
    }
    let message = chart.message();
    assert_eq!(message.number_format_syntax, "googlesql");
    assert_eq!(message.datetime_format_syntax, "googlesql");
    let mut evaluator =
        ChartEvaluator::new(chart.clone(), cascade(), engine(), Registry::new()).unwrap();
    let evaluated = evaluator
        .evaluate(&HostInputs::sized(640.0, 360.0))
        .unwrap();
    let mut out = Vec::new();
    walk(&evaluated.scene.marks, &mut out);
    out
}

/// The one chart of `query`.
async fn one(query: &str) -> Chart {
    let mut charts = charts(query).await;
    assert_eq!(charts.len(), 1);
    charts.remove(0)
}

/// Whether `texts` holds `text`.
fn holds(texts: &[String], text: &str) -> bool {
    texts.iter().any(|t| t == text)
}

#[tokio::test]
async fn an_axis_formats_its_labels_with_a_googlesql_pattern() {
    let chart = one("FROM penguins
|> WHERE body_mass_g IS NOT NULL
|> AGGREGATE mark_symbol(
     x => x(body_mass_g, axis => axis(labels => labels(format => \"%'.0f\"))),
     y => y(bill_length_mm, axis => axis(labels => '%.1f mm')),
   ) AS chart")
    .await;
    let texts = drawn(&chart);
    assert!(holds(&texts, "4,000"), "{texts:?}");
    assert!(holds(&texts, "40.0 mm"), "{texts:?}");
}

#[tokio::test]
async fn a_legend_formats_its_labels_with_a_googlesql_pattern() {
    let chart = one("FROM penguins
|> WHERE body_mass_g IS NOT NULL
|> AGGREGATE mark_symbol(
     x => bill_length_mm,
     y => bill_depth_mm,
     color => color(body_mass_g, legend => legend(labels => \"%'.1f\")),
   ) AS chart")
    .await;
    let texts = drawn(&chart);
    assert!(holds(&texts, "4,000.0"), "{texts:?}");
}

#[tokio::test]
async fn a_text_mark_formats_its_values_with_a_googlesql_pattern() {
    let chart = one("FROM penguins
|> AGGREGATE COUNT(*) AS n GROUP BY species
|> AGGREGATE mark_text(x => species, y => n, text => n, format => '%05d') AS chart")
    .await;
    let texts = drawn(&chart);
    for count in ["00152", "00068", "00124"] {
        assert!(holds(&texts, count), "{texts:?}");
    }
}

#[tokio::test]
async fn a_tooltip_field_takes_a_googlesql_pattern() {
    let chart = one("FROM penguins
|> WHERE body_mass_g IS NOT NULL
|> AGGREGATE mark_symbol(
     x => bill_length_mm,
     y => body_mass_g,
     tools => [tooltip(fields => [field(column => 'body_mass_g', format => \"%'.0f g\")])],
   ) AS chart")
    .await;
    // The tooltip formats its values in the app, when it shows, so the chart reads and evaluates
    // with the pattern.
    let Some(Node::Plot(plot)) = &chart.root().node else {
        panic!("a plot");
    };
    let layer = LayerRef::of(plot).remove(0);
    let Some(proto::layer_tool::Kind::Tooltip(tooltip)) = &layer.tools()[0].kind else {
        panic!("a tooltip");
    };
    assert_eq!(tooltip.fields[0].format, "%'.0f g");
    drawn(&chart);
}

#[tokio::test]
async fn a_date_axis_formats_its_labels_with_format_date_elements() {
    let days = "FROM UNNEST([
     STRUCT(DATE '2024-01-01' AS day, 3 AS n),
     STRUCT(DATE '2024-04-01' AS day, 5 AS n),
     STRUCT(DATE '2024-09-01' AS day, 4 AS n),
   ])";
    let chart = one(&format!(
        "{days}
|> AGGREGATE mark_line(x => x(day, axis => axis(labels => '%Y-%m')), y => n ORDER BY day) AS chart"
    ))
    .await;
    let texts = drawn(&chart);
    assert!(holds(&texts, "2024-04"), "{texts:?}");

    // Without a pattern, the provider's default ticks.
    let chart = one(&format!(
        "{days}\n|> AGGREGATE mark_line(x => day, y => n ORDER BY day) AS chart"
    ))
    .await;
    assert!(!drawn(&chart).is_empty());
}

#[tokio::test]
async fn compositions_of_marks_with_patterns_name_googlesql() {
    let marks = "mark_bar(x => species, y => y(n, axis => axis(labels => '%.1f'))),
     mark_text(x => species, y => n, text => n, format => '%05d')";
    let counts = "FROM penguins |> AGGREGATE COUNT(*) AS n GROUP BY species, island";
    let layered = one(&format!(
        "{counts}
|> AGGREGATE layer(
     {marks},
   ) AS chart"
    ))
    .await;
    let texts_of_layer = drawn(&layered);
    assert!(holds(&texts_of_layer, "100.0"), "{texts_of_layer:?}");

    let concat = one(&format!(
        "{counts}
|> AGGREGATE mark_bar(x => species, y => y(n, axis => axis(labels => '%.1f'))) AS chart GROUP BY island
|> AGGREGATE hconcat_agg(chart ORDER BY island) AS chart"
    ))
    .await;
    assert!(holds(&drawn(&concat), "40.0"));

    let facet = one(&format!(
        "{counts}
|> AGGREGATE layer({marks}) AS chart GROUP BY island
|> AGGREGATE facet_column(chart, island) AS chart"
    ))
    .await;
    let texts = drawn(&facet);
    assert!(holds(&texts, "00052"), "{texts:?}");
    assert!(holds(&texts, "40.0"), "{texts:?}");
}

#[tokio::test]
async fn a_chart_without_patterns_takes_the_default_ticks() {
    let chart = one("FROM penguins
|> AGGREGATE COUNT(*) AS n GROUP BY species
|> AGGREGATE mark_bar(x => species, y => n) AS chart")
    .await;
    let texts = drawn(&chart);
    assert!(holds(&texts, "0") && holds(&texts, "Adelie"), "{texts:?}");
}

/// The rows of the values of a box plot: `k` is `a` for 1 to 9 and two rows of 100, and `b` for
/// 10, 20, and 30. The quartiles of `a` are 3.5 and 8.5 and its median 6, so its fences stand at
/// -4 and 16, and the quartiles of `b` are 15 and 25 and its median 20, with fences at 0 and 40.
const BOXES: &str = "IMPORT MODULE avenger.distribution.*;
FROM UNNEST([1, 2, 3, 4, 5, 6, 7, 8, 9, 100, 100]) AS v
|> SELECT 'a' AS k, CAST(v AS FLOAT64) AS v
|> UNION ALL (FROM UNNEST([10, 20, 30]) AS v |> SELECT 'b' AS k, CAST(v AS FLOAT64) AS v)";

/// The rows of each table of `chart`, each a line of its cells joined by a space, sorted.
fn table_rows(chart: &Chart) -> Vec<Vec<String>> {
    (chart.tables().iter())
        .map(|table| {
            let text =
                datafusion::arrow::util::pretty::pretty_format_batches(std::slice::from_ref(table))
                    .unwrap()
                    .to_string();
            let mut rows: Vec<String> = (text.lines().skip(3))
                .filter(|line| !line.starts_with('+'))
                .map(|line| {
                    let cells: Vec<&str> =
                        line.trim_matches('|').split('|').map(str::trim).collect();
                    cells.join(" ")
                })
                .collect();
            rows.sort();
            rows
        })
        .collect()
}

#[tokio::test]
async fn a_box_plot_draws_whiskers_boxes_medians_and_outliers() {
    let rows = |rows: &[&str]| rows.iter().map(|row| row.to_string()).collect::<Vec<_>>();
    let expected = vec![
        // The whiskers, to the most extreme values inside the fences.
        rows(&["a 1.0 9.0", "b 10.0 30.0"]),
        // The boxes, from the first quartile to the third.
        rows(&["a 3.5 8.5", "b 15.0 25.0"]),
        // The medians.
        rows(&["a 6.0", "b 20.0"]),
        // A symbol at each row outside the fences.
        rows(&["a 100.0", "a 100.0"]),
    ];
    for call in [
        "mark_boxplot(k, v)",
        "mark_boxplot(x => k, y => v)",
        "mark_boxplot(y => v, x => k, extent => 1.5)",
    ] {
        let charts = charts(&format!("{BOXES} |> AGGREGATE {call} AS chart")).await;
        assert_eq!(charts.len(), 1, "{call}");
        assert_eq!(table_rows(&charts[0]), expected, "{call}");
    }
    // A smaller extent moves the fences of `a` to 3 and 9, and those of `b` to 14 and 26.
    let charts = charts(&format!(
        "{BOXES} |> AGGREGATE mark_boxplot(k, v, extent => 0.1) AS chart"
    ))
    .await;
    let found = table_rows(&charts[0]);
    assert_eq!(found[0], rows(&["a 3.0 9.0", "b 20.0 20.0"]));
    assert_eq!(
        found[3],
        rows(&["a 1.0", "a 100.0", "a 100.0", "a 2.0", "b 10.0", "b 30.0"])
    );
}

#[tokio::test]
async fn a_box_plot_composes_as_a_chart() {
    let layers = |chart: &Chart| match &chart.root().node {
        Some(Node::Plot(plot)) => LayerRef::of(plot).len(),
        node => panic!("a plot: {node:?}"),
    };
    // In `layer` with another mark of the same item.
    let layered = charts(&format!(
        "{BOXES} |> AGGREGATE layer(mark_boxplot(k, v), mark_rule(y => AVG(v))) AS chart"
    ))
    .await;
    assert_eq!(layers(&layered[0]), 5);
    // The charts of a GROUP BY, in a facet.
    let faceted = charts(&format!(
        "{BOXES} |> EXTEND MOD(CAST(v AS INT64), 2) AS parity \
         |> AGGREGATE mark_boxplot(k, v) AS chart GROUP BY parity \
         |> AGGREGATE facet_wrap(chart, parity) AS chart"
    ))
    .await;
    let Some(Node::Wrap(wrap)) = &faceted[0].root().node else {
        panic!("a wrap");
    };
    assert_eq!(wrap.children.len(), 2);
    for child in &wrap.children {
        let Some(Node::Plot(plot)) = &child.node else {
            panic!("a plot");
        };
        assert_eq!(LayerRef::of(plot).len(), 4);
    }
}
