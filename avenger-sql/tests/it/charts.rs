//! Charts end to end: a query builds a chart, which avenger-chart-eval draws.

use crate::common;
use common::mounted;

use std::sync::Arc;

use avenger_chart::{
    proto::{self, node::Node},
    Chart, LayerRef,
};
use avenger_chart_eval::{ChartEvaluator, EvaluatedChart, Registry};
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
    cascade_with("")
}

/// The cascade of the base stylesheet and `css` after it.
fn cascade_with(css: &str) -> Arc<Cascade> {
    let mut no_files = |url: &str, _: Option<&str>| Err(format!("no file `{url}`"));
    let options = ParseOptions {
        allow_import: true,
        ..Default::default()
    };
    let (sheet, diagnostics) = Sheet::load(
        &format!("@import 'std:base.css';\n{css}"),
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
async fn a_grouped_box_plot_of_body_mass_by_species_and_sex() {
    let query = "IMPORT MODULE avenger.distribution.*;
FROM penguins
|> WHERE body_mass_g IS NOT NULL AND sex IS NOT NULL
|> AGGREGATE mark_boxplot(
     x => x(STRUCT(species AS species, sex AS sex), title => 'Species and sex'),
     y => body_mass_g,
     color => sex,
   ) AS chart";
    render(&one(query).await, "penguins-boxplot-grouped");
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
    let chart = one("IMPORT MODULE avenger.tools.*;
FROM penguins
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
    let boxes = charts(&format!("{BOXES} |> AGGREGATE mark_boxplot(k, v) AS chart")).await;
    assert_eq!(boxes.len(), 1);
    assert_eq!(table_rows(&boxes[0]), expected);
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

/// `chart` evaluated at 640 by 360, under the base stylesheet and `css`.
fn evaluated(chart: &Chart, css: &str) -> EvaluatedChart {
    let mut evaluator =
        ChartEvaluator::new(chart.clone(), cascade_with(css), engine(), Registry::new()).unwrap();
    evaluator
        .evaluate(&HostInputs::sized(640.0, 360.0))
        .unwrap()
}

/// The mark function and the path of roles, joined by dots, of each layer of `chart`, in tree
/// order, as its evaluation gives them.
fn layer_roles(chart: &Chart) -> Vec<(String, String)> {
    (evaluated(chart, "").plots.iter())
        .flat_map(|plot| &plot.layers)
        .map(|layer| (layer.mark_function.clone(), layer.roles.join(".")))
        .collect()
}

/// The stroke colors of the rules of the scene of `chart` evaluated at 640 by 360, under the base
/// stylesheet and `css`.
fn rule_strokes(chart: &Chart, css: &str) -> Vec<[f32; 4]> {
    fn walk(marks: &[SceneMark], out: &mut Vec<[f32; 4]>) {
        for mark in marks {
            match mark {
                SceneMark::Group(group) => walk(&group.marks, out),
                SceneMark::Rule(rule) => out.extend(
                    (rule
                        .stroke
                        .as_vec(rule.len as usize, rule.indices.as_ref())
                        .iter())
                    .map(|stroke| stroke.color_or_transparent()),
                ),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(&evaluated(chart, css).scene.marks, &mut out);
    out
}

#[tokio::test]
async fn a_stylesheet_restyles_the_median_of_a_box_plot() {
    let chart = one(&format!("{BOXES} |> AGGREGATE mark_boxplot(k, v) AS chart")).await;
    let white = [1.0, 1.0, 1.0, 1.0];
    // The base stylesheet draws the median white across its box.
    assert!(rule_strokes(&chart, "").contains(&white));
    // A project's rule of the role wins over the base stylesheet's.
    let restyled = rule_strokes(&chart, "mark[role=median] { stroke: #ff0000; }");
    assert!(!restyled.contains(&white), "{restyled:?}");
    assert!(restyled.contains(&[1.0, 0.0, 0.0, 1.0]), "{restyled:?}");
}

/// The paints and the sizes of the rules, the rects, and the symbols of the scene of `chart`
/// evaluated under the base stylesheet and `css`, each as its kind, its property, and its value.
fn mark_styles(chart: &Chart, css: &str) -> Vec<String> {
    /// Each of `values` as the text of the kind `kind` and the property `property`.
    fn texts<T>(
        kind: &str,
        property: &str,
        values: &[T],
        text: impl Fn(&T) -> String,
    ) -> Vec<String> {
        (values.iter())
            .map(|value| format!("{kind} {property} {}", text(value)))
            .collect()
    }
    fn walk(marks: &[SceneMark], out: &mut Vec<String>) {
        for mark in marks {
            match mark {
                SceneMark::Group(group) => walk(&group.marks, out),
                SceneMark::Rule(rule) => {
                    let (len, indices) = (rule.len as usize, rule.indices.as_ref());
                    out.extend(texts(
                        "rule",
                        "stroke",
                        &rule.stroke.as_vec(len, indices),
                        |c| format!("{:?}", c.color_or_transparent()),
                    ));
                    out.extend(texts(
                        "rule",
                        "stroke_width",
                        &rule.stroke_width.as_vec(len, indices),
                        f32::to_string,
                    ));
                }
                SceneMark::Rect(rect) => {
                    let (len, indices) = (rect.len as usize, rect.indices.as_ref());
                    out.extend(texts(
                        "rect",
                        "fill",
                        &rect.fill.as_vec(len, indices),
                        |c| format!("{:?}", c.color_or_transparent()),
                    ));
                    out.extend(texts(
                        "rect",
                        "stroke",
                        &rect.stroke.as_vec(len, indices),
                        |c| format!("{:?}", c.color_or_transparent()),
                    ));
                    out.extend(texts(
                        "rect",
                        "stroke_width",
                        &rect.stroke_width.as_vec(len, indices),
                        f32::to_string,
                    ));
                }
                SceneMark::Symbol(symbol) => {
                    let (len, indices) = (symbol.len as usize, symbol.indices.as_ref());
                    // A circle, or another shape as a path.
                    out.extend(texts(
                        "symbol",
                        "shape",
                        &symbol.shape_index.as_vec(len, indices),
                        |index| match format!("{:?}", symbol.shapes[*index]).as_str() {
                            "Circle" => "circle".to_string(),
                            _ => "path".to_string(),
                        },
                    ));
                    out.extend(texts(
                        "symbol",
                        "size",
                        &symbol.size.as_vec(len, indices),
                        f32::to_string,
                    ));
                    out.extend(texts(
                        "symbol",
                        "fill",
                        &symbol.fill.as_vec(len, indices),
                        |c| format!("{:?}", c.color_or_transparent()),
                    ));
                }
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(&evaluated(chart, css).scene.marks, &mut out);
    out.sort();
    out.dedup();
    out
}

#[tokio::test]
async fn the_style_options_of_a_box_plot_win_over_the_stylesheet() {
    let css = "mark[roles~=boxplot] { stroke: #0000ff; fill: #0000ff; stroke-width: 2; size: 40; shape: circle; }";
    let blue = "[0.0, 0.0, 1.0, 1.0]";
    // The options that a call leaves out leave the stylesheet in charge.
    let chart = one(&format!("{BOXES} |> AGGREGATE mark_boxplot(k, v) AS chart")).await;
    let styles = mark_styles(&chart, css);
    for style in [
        format!("rule stroke {blue}"),
        "rule stroke_width 2".to_string(),
        format!("rect fill {blue}"),
        format!("rect stroke {blue}"),
        "rect stroke_width 2".to_string(),
        "symbol shape circle".to_string(),
        "symbol size 40".to_string(),
        format!("symbol fill {blue}"),
    ] {
        assert!(styles.contains(&style), "{style}: {styles:?}");
    }
    // Each option that a call sets wins, from a literal or a variable.
    let (import, rows) = BOXES.split_once('\n').unwrap();
    let query = format!(
        "{import}\nDECLARE width FLOAT64 DEFAULT 7;\n{rows} |> AGGREGATE mark_boxplot(k, v, \
         box_fill => '#ff0000', box_stroke => '#00ff00', box_stroke_width => 5, \
         median_stroke => '#ffff00', median_stroke_width => 6, \
         whiskers_stroke => '#00ffff', whiskers_stroke_width => width, \
         outliers_shape => 'cross', outliers_size => 90, outliers_fill => '#ff00ff') AS chart"
    );
    let styles = mark_styles(&one(&query).await, css);
    for style in [
        "rect fill [1.0, 0.0, 0.0, 1.0]",
        "rect stroke [0.0, 1.0, 0.0, 1.0]",
        "rect stroke_width 5",
        "rule stroke [1.0, 1.0, 0.0, 1.0]",
        "rule stroke_width 6",
        "rule stroke [0.0, 1.0, 1.0, 1.0]",
        "rule stroke_width 7",
        "symbol shape path",
        "symbol size 90",
        "symbol fill [1.0, 0.0, 1.0, 1.0]",
    ] {
        assert!(styles.contains(&style.to_string()), "{style}: {styles:?}");
    }
    for style in [
        format!("rule stroke {blue}"),
        format!("rect fill {blue}"),
        format!("symbol fill {blue}"),
        "symbol size 40".to_string(),
    ] {
        assert!(!styles.contains(&style), "{style}: {styles:?}");
    }
}

#[tokio::test]
async fn a_box_plot_colors_its_parts_with_one_color_for_each_category() {
    let chart = one(&format!(
        "{BOXES} |> AGGREGATE mark_boxplot(k, v, color => k) AS chart"
    ))
    .await;
    // One legend, which the argument titles, beside the axis of the categories.
    let texts = drawn(&chart);
    let count = |text: &str| texts.iter().filter(|t| *t == text).count();
    assert_eq!((count("k"), count("a")), (2, 2), "{texts:?}");
    // The base stylesheet keeps the median white.
    assert!(rule_strokes(&chart, "").contains(&[1.0, 1.0, 1.0, 1.0]));
    // A nested category puts a box for each pair side by side.
    let grouped = one(&format!(
        "{BOXES} |> EXTEND v > 5 AS big \
         |> AGGREGATE mark_boxplot(STRUCT(k AS k, big AS big), v, color => big) AS chart"
    ))
    .await;
    assert_eq!(table_rows(&grouped)[1].len(), 3);
    // A color with two values for one category fails when the query runs.
    let query = format!(
        "{BOXES} |> EXTEND v > 5 AS big |> AGGREGATE mark_boxplot(k, v, color => big) AS chart"
    );
    let error = mounted::sql(&common::session(), &query)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("`color` takes one value for each `x`"),
        "{error}"
    );
}

#[tokio::test]
async fn the_parts_of_a_box_plot_have_roles_alone_overlaid_and_in_a_facet() {
    let part = |function: &str, roles: &str| (function.to_string(), roles.to_string());
    let parts = [
        part("mark_rule", "boxplot.whiskers"),
        part("mark_bar", "boxplot.box"),
        part("mark_rule", "boxplot.median"),
        part("mark_symbol", "boxplot.outliers"),
    ];
    let alone = one(&format!("{BOXES} |> AGGREGATE mark_boxplot(k, v) AS chart")).await;
    assert_eq!(layer_roles(&alone), parts);
    // An overlay moves the box plot's role to its parts, so their paths stay.
    let overlaid = one(&format!(
        "{BOXES} |> AGGREGATE layer(mark_boxplot(k, v), mark_rule(y => AVG(v))) AS chart"
    ))
    .await;
    let mut with_rule = parts.to_vec();
    with_rule.push(part("mark_rule", ""));
    assert_eq!(layer_roles(&overlaid), with_rule);
    // A facet with a role adds the role once, above the box plot's.
    let faceted = one(&format!(
        "{BOXES} |> EXTEND MOD(CAST(v AS INT64), 2) AS parity \
         |> AGGREGATE mark_boxplot(k, v) AS chart GROUP BY parity \
         |> AGGREGATE facet_wrap(chart, parity, role => 'panels') AS chart"
    ))
    .await;
    let panel: Vec<(String, String)> = (parts.iter())
        .map(|(function, roles)| (function.clone(), format!("panels.{roles}")))
        .collect();
    assert_eq!(layer_roles(&faceted), [panel.clone(), panel].concat());
}

#[tokio::test]
async fn an_array_literal_of_a_not_aggregate_parameter_sets_a_domain() {
    const SCALED_DOTS: &str = "CREATE AGGREGATE FUNCTION dots(v FLOAT64, \
        d ARRAY<FLOAT64> DEFAULT NULL NOT AGGREGATE) AS ((\
        FROM GROUP ROWS |> AGGREGATE mark_symbol(x => x(v, scale => scale(domain => d)), y => v)));";
    let rows = "FROM penguins |> WHERE body_mass_g IS NOT NULL";
    let given = drawn(
        &one(&format!(
            "{SCALED_DOTS} {rows} |> AGGREGATE dots(bill_length_mm, [0.0, 100.0]) AS chart"
        ))
        .await,
    );
    assert!(holds(&given, "100"), "{given:?}");
    // A call that leaves out the domain fits the rows.
    let fitted = drawn(
        &one(&format!(
            "{SCALED_DOTS} {rows} |> AGGREGATE dots(bill_length_mm) AS chart"
        ))
        .await,
    );
    assert!(!holds(&fitted, "100"), "{fitted:?}");
}

/// A SQL function that draws a symbol at each value `v` of the category `k`.
const DOTS: &str = "CREATE AGGREGATE FUNCTION dots(k ANY TYPE, v FLOAT64) AS ((
  FROM GROUP ROWS |> AGGREGATE mark_symbol(x => k, y => v)
));";

/// The drawn texts of the one chart of `query` after the function `DOTS`.
async fn dots(query: &str) -> Vec<String> {
    drawn(&one(&format!("{DOTS}\n{query}")).await)
}

#[tokio::test]
async fn an_argument_of_a_sql_function_titles_the_channels_of_its_marks() {
    // The text of each argument, as a mark's channel names its column.
    for (call, direct) in [
        (
            "dots(species, body_mass_g)",
            "mark_symbol(x => species, y => body_mass_g)",
        ),
        (
            "dots(penguins.species, penguins.body_mass_g)",
            "mark_symbol(x => penguins.species, y => penguins.body_mass_g)",
        ),
        (
            "dots(species, body_mass_g / 1000)",
            "mark_symbol(x => species, y => body_mass_g / 1000)",
        ),
    ] {
        let rows = "FROM penguins |> WHERE body_mass_g IS NOT NULL";
        let through = dots(&format!("{rows} |> AGGREGATE {call} AS chart")).await;
        let marked = dots(&format!("{rows} |> AGGREGATE {direct} AS chart")).await;
        assert_eq!(through, marked, "{call}");
    }
    // The title of the argument's channel function, and its scale.
    let texts = dots(
        "FROM penguins |> WHERE body_mass_g IS NOT NULL |> AGGREGATE dots(species, \
         y(body_mass_g, title => 'Body mass', scale => scale(zero => FALSE))) AS chart",
    )
    .await;
    assert!(holds(&texts, "Body mass"), "{texts:?}");
    assert!(!holds(&texts, "body_mass_g"), "{texts:?}");
    assert!(!holds(&texts, "0"), "{texts:?}");
}

#[tokio::test]
async fn a_title_of_a_mark_in_the_body_wins_over_the_argument() {
    let query = "CREATE AGGREGATE FUNCTION dots(k ANY TYPE, v FLOAT64) AS ((
  FROM GROUP ROWS |> AGGREGATE mark_symbol(x => k, y => y(v, title => 'Inner'))
));
FROM penguins |> WHERE body_mass_g IS NOT NULL
|> AGGREGATE dots(species, y(body_mass_g, title => 'Outer')) AS chart";
    let texts = drawn(&one(query).await);
    assert!(holds(&texts, "Inner"), "{texts:?}");
    assert!(!holds(&texts, "Outer"), "{texts:?}");
}

#[tokio::test]
async fn a_null_argument_leaves_the_channels_that_show_it_unset() {
    let function =
        "CREATE AGGREGATE FUNCTION f(k ANY TYPE, v FLOAT64, c ANY TYPE DEFAULT NULL) AS ((
  FROM GROUP ROWS |> AGGREGATE mark_symbol(x => k, y => v, color => c)
));
FROM penguins |> WHERE body_mass_g IS NOT NULL |> AGGREGATE";
    // A parameter that the call leaves out with a `NULL` default, and a `NULL` argument, draw no
    // legend.
    for call in [
        "f(island, body_mass_g)",
        "f(island, body_mass_g, c => NULL)",
    ] {
        let texts = drawn(&one(&format!("{function} {call} AS chart")).await);
        assert!(!holds(&texts, "Adelie"), "{call}: {texts:?}");
    }
    let texts = drawn(
        &one(&format!(
            "{function} f(island, body_mass_g, c => species) AS chart"
        ))
        .await,
    );
    assert!(
        holds(&texts, "species") && holds(&texts, "Adelie"),
        "{texts:?}"
    );
}

#[tokio::test]
async fn a_title_passes_through_the_steps_that_keep_the_scale_of_a_value() {
    let rows = "FROM penguins |> WHERE body_mass_g IS NOT NULL";
    for body in [
        // An aggregate, with a WHERE modifier, and a window.
        "FROM GROUP ROWS |> AGGREGATE mark_bar(x => k, y => AVG(v))",
        "FROM GROUP ROWS |> AGGREGATE mark_bar(x => k, y => MIN(v WHERE v > 0))",
        "FROM GROUP ROWS |> AGGREGATE mark_rule(x => k, y => PERCENTILE_CONT(v, 0.5))",
        // A column of EXTEND, of a window and of a parenthesized value, and the columns of an
        // aggregate's key and item.
        "FROM GROUP ROWS |> EXTEND PERCENTILE_CONT(v, 0.5) OVER (PARTITION BY k) AS m \
         |> AGGREGATE mark_rule(x => k, y => ANY_VALUE(m))",
        "FROM GROUP ROWS |> EXTEND (v) AS w |> AGGREGATE mark_symbol(x => k, y => w)",
        "FROM GROUP ROWS |> AGGREGATE MIN(v) AS lo GROUP BY k \
         |> AGGREGATE mark_rule(x => ANY_VALUE(k), y => ANY_VALUE(lo))",
        // A function that passes its parameter on.
        "FROM GROUP ROWS |> AGGREGATE inner_dots(k, v)",
    ] {
        let query = format!(
            "CREATE AGGREGATE FUNCTION inner_dots(k ANY TYPE, v FLOAT64) AS ((
  FROM GROUP ROWS |> AGGREGATE mark_symbol(x => k, y => v)
));
CREATE AGGREGATE FUNCTION f(k ANY TYPE, v FLOAT64) AS (({body}));
{rows} |> AGGREGATE f(species, y(body_mass_g, title => 'Body mass')) AS chart"
        );
        let texts = drawn(&one(&query).await);
        assert!(holds(&texts, "Body mass"), "{body}: {texts:?}");
        assert!(holds(&texts, "species"), "{body}: {texts:?}");
    }
    // A call that a mark titles by its argument takes the title of the argument's record.
    let query = format!(
        "CREATE AGGREGATE FUNCTION f(k ANY TYPE, v FLOAT64) AS ((
  FROM GROUP ROWS |> AGGREGATE mark_bar(x => k, y => stack(MAX(v)))
));
{rows} |> AGGREGATE f(species, y(body_mass_g, title => 'Body mass')) AS chart"
    );
    let texts = drawn(&one(&query).await);
    assert!(holds(&texts, "Body mass"), "{texts:?}");
    // A literal, which a mark's channel draws without a title, gives no title.
    let texts = dots(&format!(
        "{rows} |> AGGREGATE dots(species, 3000.0) AS chart"
    ))
    .await;
    assert!(!holds(&texts, "3000.0") && !holds(&texts, "v"), "{texts:?}");
    // A sum, arithmetic, and a CASE take no title of the argument.
    for body in [
        "FROM GROUP ROWS |> AGGREGATE mark_bar(x => k, y => SUM(v))",
        "FROM GROUP ROWS |> AGGREGATE mark_symbol(x => k, y => v * 2)",
        "FROM GROUP ROWS |> AGGREGATE mark_symbol(x => k, y => CASE WHEN v > 0 THEN v ELSE v END)",
    ] {
        let query = format!(
            "CREATE AGGREGATE FUNCTION f(k ANY TYPE, v FLOAT64) AS (({body}));
{rows} |> AGGREGATE f(species, y(body_mass_g, title => 'Body mass')) AS chart"
        );
        let texts = drawn(&one(&query).await);
        assert!(!holds(&texts, "Body mass"), "{body}: {texts:?}");
    }
}

#[tokio::test]
async fn a_box_plot_titles_its_axes_by_its_arguments() {
    let rows = "IMPORT MODULE avenger.distribution.*;
FROM penguins |> WHERE body_mass_g IS NOT NULL";
    let count = |texts: &[String], text: &str| texts.iter().filter(|t| *t == text).count();
    // A title and a scale of the argument's channel function, on every part's channel.
    let texts = drawn(
        &one(&format!(
            "{rows} |> AGGREGATE mark_boxplot(x => species, y => y(body_mass_g, \
             title => 'Body mass', scale => scale(zero => FALSE))) AS chart"
        ))
        .await,
    );
    assert_eq!(count(&texts, "Body mass"), 1, "{texts:?}");
    assert!(!holds(&texts, "0"), "{texts:?}");
}

/// A table of the species and the body masses of the penguins, whose column `mass` takes the
/// options `options`.
fn masses(options: &str) -> String {
    format!(
        "CREATE TABLE p (species STRING, mass FLOAT64{options}) AS (
  FROM penguins |> WHERE body_mass_g IS NOT NULL |> SELECT species, body_mass_g
);"
    )
}

/// The options of the column `mass` that the tests of column options set.
const MASS_OPTIONS: &str = " OPTIONS (title = 'Body mass', scale = scale(zero => FALSE), \
axis = axis(orient => 'right'))";

#[tokio::test]
async fn the_options_of_a_column_reach_the_channel_that_shows_it() {
    // A mark's channel takes the title and the options of its column as its own.
    let column = one(&format!(
        "{}\nFROM p |> AGGREGATE mark_symbol(x => species, y => mass) AS chart",
        masses(MASS_OPTIONS)
    ))
    .await;
    let code = one(&format!(
        "{}\nFROM p |> AGGREGATE mark_symbol(x => species, y => y(mass, title => 'Body mass', \
         scale => scale(zero => FALSE), axis => axis(orient => 'right'))) AS chart",
        masses("")
    ))
    .await;
    assert_eq!(column.message(), code.message());
    let texts = drawn(&column);
    assert!(
        holds(&texts, "Body mass") && !holds(&texts, "mass"),
        "{texts:?}"
    );
    // A shorthand of a channel option.
    let log = one(&format!(
        "{}\nFROM p |> AGGREGATE mark_symbol(x => species, y => mass) AS chart",
        masses(" OPTIONS (scale = 'log')")
    ))
    .await;
    let code = one(&format!(
        "{}\nFROM p |> AGGREGATE mark_symbol(x => species, y => y(mass, scale => 'log')) AS chart",
        masses("")
    ))
    .await;
    assert_eq!(log.message(), code.message());
}

#[tokio::test]
async fn a_mark_skips_the_options_of_a_column_that_its_channel_does_not_take() {
    // `x` takes no legend, and `color` takes the legend.
    let table = "CREATE TABLE p (species STRING OPTIONS (legend = legend(orient => 'bottom')), \
mass FLOAT64) AS (FROM penguins |> WHERE body_mass_g IS NOT NULL |> SELECT species, body_mass_g);";
    let column = one(&format!(
        "{table}\nFROM p |> AGGREGATE mark_symbol(x => species, y => mass, color => species) AS chart"
    ))
    .await;
    let code = one(&format!(
        "{}\nFROM p |> AGGREGATE mark_symbol(x => species, y => mass, \
         color => color(species, legend => legend(orient => 'bottom'))) AS chart",
        masses("")
    ))
    .await;
    assert_eq!(column.message(), code.message());
}

#[tokio::test]
async fn the_options_of_a_mark_and_of_an_argument_win_over_the_options_of_a_column() {
    let table = masses(MASS_OPTIONS);
    // A mark's own title wins, and the column gives the rest.
    let mark = one(&format!(
        "{table}\nFROM p |> AGGREGATE mark_symbol(x => species, y => y(mass, title => 'Mine')) AS chart"
    ))
    .await;
    let code = one(&format!(
        "{}\nFROM p |> AGGREGATE mark_symbol(x => species, y => y(mass, title => 'Mine', \
         scale => scale(zero => FALSE), axis => axis(orient => 'right'))) AS chart",
        masses("")
    ))
    .await;
    assert_eq!(mark.message(), code.message());
    // An argument's title wins, and the column gives the rest through the function's body.
    let argument = one(&format!(
        "{DOTS}\n{table}\nFROM p |> AGGREGATE dots(species, y(mass, title => 'Mine')) AS chart"
    ))
    .await;
    assert_eq!(drawn(&argument), drawn(&mark));
    // A column's title reaches the body through an argument without a channel function.
    let texts = drawn(
        &one(&format!(
            "{DOTS}\n{table}\nFROM p |> AGGREGATE dots(species, mass) AS chart"
        ))
        .await,
    );
    assert!(holds(&texts, "Body mass"), "{texts:?}");
}

#[tokio::test]
async fn a_set_operation_keeps_the_options_that_its_inputs_agree_on() {
    let chart = |table: String| async move {
        drawn(
            &one(&format!(
                "{table}\nCREATE TABLE q (species STRING, mass FLOAT64{MASS_OPTIONS}) AS (FROM p);
FROM p |> UNION ALL (FROM q) |> AGGREGATE mark_symbol(x => species, y => mass) AS chart"
            ))
            .await,
        )
    };
    let texts = chart(masses(MASS_OPTIONS)).await;
    assert!(holds(&texts, "Body mass"), "{texts:?}");
    // An input without the options gives none.
    let texts = chart(masses("")).await;
    assert!(
        holds(&texts, "mass") && !holds(&texts, "Body mass"),
        "{texts:?}"
    );
    // The branches of a pipe `CASE` agree, as the inputs of a set operation do.
    let texts = drawn(
        &one(&format!(
            "{}
DECLARE heavy BOOL DEFAULT TRUE;
FROM p |> CASE WHEN heavy THEN (|> WHERE mass > 4000) ELSE (|> WHERE mass <= 4000) END
|> AGGREGATE mark_symbol(x => species, y => mass) AS chart",
            masses(MASS_OPTIONS)
        ))
        .await,
    );
    assert!(holds(&texts, "Body mass"), "{texts:?}");
}

#[tokio::test]
async fn a_worded_call_titles_its_channel_by_its_argument() {
    for (call, title) in [
        ("AVG(body_mass_g)", "Average of body_mass_g"),
        ("MIN(body_mass_g)", "Minimum of body_mass_g"),
        ("MAX(body_mass_g)", "Maximum of body_mass_g"),
        ("SUM(body_mass_g)", "Sum of body_mass_g"),
        ("COUNT(body_mass_g)", "Count of body_mass_g"),
        ("PERCENTILE_CONT(body_mass_g, 0.5)", "Median of body_mass_g"),
        (
            "PERCENTILE_CONT(body_mass_g, 0.9)",
            "90th percentile of body_mass_g",
        ),
        (
            "PERCENTILE_DISC(body_mass_g, 0.01)",
            "1st percentile of body_mass_g",
        ),
        // The argument that titles a call.
        ("stack(SUM(body_mass_g))", "Sum of body_mass_g"),
        // A call whose clauses change what it summarizes, `COUNT(*)`, and a call of arithmetic
        // keep their text.
        ("COUNT(DISTINCT island)", "COUNT(DISTINCT island)"),
        ("COUNT(*)", "COUNT(*)"),
        ("AVG(body_mass_g / 1000)", "AVG(body_mass_g / 1000)"),
    ] {
        let texts = drawn(
            &one(&format!(
                "FROM penguins |> WHERE body_mass_g IS NOT NULL \
                 |> AGGREGATE mark_bar(x => species, y => {call}) AS chart"
            ))
            .await,
        );
        assert!(holds(&texts, title), "{call}: {texts:?}");
    }
}

#[tokio::test]
async fn a_worded_call_wraps_the_title_of_a_column_and_passes_its_options_when_it_keeps_its_scale()
{
    let table = masses(MASS_OPTIONS);
    let chart = |channel: &str| {
        let query = format!(
            "{table}\nFROM p |> AGGREGATE mark_symbol(x => species, y => {channel}) AS chart"
        );
        async move { one(&query).await.message().clone() }
    };
    // `AVG` keeps the scale of its argument, and `SUM` passes only the title.
    assert_eq!(
        chart("AVG(mass)").await,
        chart(
            "y(AVG(mass), title => 'Average of Body mass', scale => scale(zero => FALSE), \
             axis => axis(orient => 'right'))"
        )
        .await
    );
    assert_eq!(
        chart("SUM(mass)").await,
        chart("y(SUM(mass), title => 'Sum of Body mass')").await
    );
    // A call with a `WHERE` modifier keeps its text and passes the options on.
    assert_eq!(
        chart("MIN(mass WHERE mass > 0)").await,
        chart(
            "y(MIN(mass WHERE mass > 0), scale => scale(zero => FALSE), \
             axis => axis(orient => 'right'))"
        )
        .await
    );
}

#[tokio::test]
async fn an_alias_names_a_plain_column_and_keeps_the_title_of_a_titled_one() {
    let staged = |table: String| async move {
        drawn(
            &one(&format!(
                "{table}\nFROM p |> AGGREGATE AVG(mass) AS m GROUP BY species \
                 |> AGGREGATE mark_bar(x => species, y => m) AS chart"
            ))
            .await,
        )
    };
    let texts = staged(masses("")).await;
    assert!(
        holds(&texts, "m") && !holds(&texts, "Average of mass"),
        "{texts:?}"
    );
    let texts = staged(masses(MASS_OPTIONS)).await;
    assert!(holds(&texts, "Average of Body mass"), "{texts:?}");
    // A worded call of the column of a stage wraps its title.
    let texts = drawn(
        &one(&format!(
            "{}\nFROM p |> AGGREGATE AVG(mass) AS m GROUP BY species \
             |> AGGREGATE mark_rule(y => MAX(m)) AS chart",
            masses(MASS_OPTIONS)
        ))
        .await,
    );
    assert!(
        holds(&texts, "Maximum of Average of Body mass"),
        "{texts:?}"
    );
}

#[tokio::test]
async fn argument_title_draws_the_same_caption_as_the_axis() {
    for (argument, title) in [
        ("body_mass_g", "body_mass_g"),
        ("x(body_mass_g, title => 'Weight')", "Weight"),
    ] {
        let sql = format!(
            "CREATE COMPONENT panel(v FLOAT64) BEGIN
            FROM GROUP ROWS |> AGGREGATE vconcat(
                text_box(ARGUMENT_TITLE(v)), mark_symbol(x => v)
            ) AS chart;
        END;
        FROM penguins |> AGGREGATE panel({argument}) AS chart"
        );
        let texts = drawn(&one(&sql).await);
        assert_eq!(
            texts.iter().filter(|t| t.as_str() == title).count(),
            2,
            "{texts:?}"
        );
    }
}

#[tokio::test]
async fn argument_title_is_lexical_in_a_tool() {
    let sql = "DECLARE caption STRING;
        CREATE TOOL note(label STRING NOT AGGREGATE) BEGIN
            FROM one_row |> AGGREGATE mark_text(text => ARGUMENT_TITLE(label)) AS chart;
        END;
        FROM penguins |> AGGREGATE mark_symbol(x => body_mass_g, tools => [note(caption)]) AS chart";
    let text = drawn(&one(sql).await);
    assert!(holds(&text, "caption"), "{text:?}");
}
