//! Marks in the bands of band and nested band scales: band positions and levels, sizes as
//! fractions of a band, and custom scales of categories.

use std::sync::Arc;

use arrow::array::{
    ArrayRef, DictionaryArray, Int32Array, RecordBatch, StringArray, StringViewArray,
};
use avenger_chart::prelude::*;
use avenger_chart_eval::{ChartEvaluator, Registry};
use avenger_scenegraph::marks::mark::SceneMark;
use avenger_style::{Element, HostInputs, Property};

use crate::support::*;

/// A bar spans its band whatever its band position, and a point mark stands at its encoding's
/// `band_position` of its band, or at the middle without one.
#[test]
fn a_band_position_places_points_and_keeps_bars_across_their_bands() {
    let bars = |x: EncodingBuilder| {
        let bars = CartesianLayer::bar(
            categories(),
            BarMark::builder()
                .x(x)
                .y(Encoding::scaled_field("amount").scale(Scale::builder().zero(true))),
        );
        Chart::builder(Plot::cartesian([bars])).build().unwrap()
    };
    let spanned = bars(Encoding::scaled_field("category").scale(Scale::band(BandScale::builder())));
    let spanned = rect_lefts(&evaluate(&spanned, [320.0, 240.0]));
    let positioned = bars(
        Encoding::scaled_field("category")
            .scale(Scale::band(BandScale::builder()))
            .band_position(0.5),
    );
    let positioned = rect_lefts(&evaluate(&positioned, [320.0, 240.0]));
    for (spanned, positioned) in spanned.iter().zip(&positioned) {
        assert!(
            (spanned - positioned).abs() < 1e-3,
            "{spanned} {positioned}"
        );
    }

    let points = |x: EncodingBuilder| {
        let symbols = CartesianLayer::symbol(categories(), SymbolMark::builder().x(x).y("amount"));
        let chart = Chart::builder(Plot::cartesian([symbols])).build().unwrap();
        symbol_positions(&evaluate(&chart, [320.0, 240.0]))
    };
    let middle =
        points(Encoding::scaled_field("category").scale(Scale::band(BandScale::builder())));
    let start = points(
        Encoding::scaled_field("category")
            .scale(Scale::band(BandScale::builder()))
            .band_position(0.0),
    );
    let end = points(
        Encoding::scaled_field("category")
            .scale(Scale::band(BandScale::builder()))
            .band_position(1.0),
    );
    for ((middle, start), end) in middle.iter().zip(&start).zip(&end) {
        assert!(
            start.0 < middle.0 && middle.0 < end.0,
            "{start:?} {middle:?} {end:?}"
        );
        assert!(((start.0 + end.0) / 2.0 - middle.0).abs() < 1e-3);
    }
}

/// A percentage `size` is a fraction of a band: the thickness of a bar across its band, about the
/// band's middle, and the diameter of a symbol. Another mark warns and draws at the initial size.
#[test]
fn a_percentage_size_is_a_fraction_of_the_band() {
    let styled = |chart: &Chart, css: &str| {
        let mut evaluator =
            ChartEvaluator::new(chart.clone(), cascade_with(css), engine(), Registry::new())
                .unwrap();
        evaluator.evaluate(&host([320.0, 240.0])).unwrap()
    };

    let bars = CartesianLayer::bar(
        categories(),
        BarMark::builder()
            .x("category")
            .y(Encoding::scaled_field("amount").scale(Scale::builder().zero(true))),
    );
    let bars = Chart::builder(Plot::cartesian([bars])).build().unwrap();
    let full = rect_spans(&styled(&bars, ""));
    let half = rect_spans(&styled(&bars, "mark[type=bar] { size: 50%; }"));
    for ((x, x2), (hx, hx2)) in full.iter().zip(&half) {
        assert!(((hx2 - hx) - (x2 - x) / 2.0).abs() < 1e-3);
        assert!(((hx + hx2) / 2.0 - (x + x2) / 2.0).abs() < 1e-3);
    }

    // Symbols take a point scale of categories, which has no bands, unless they ask for a band
    // scale.
    let symbols = CartesianLayer::symbol(
        categories(),
        SymbolMark::builder()
            .x(Encoding::scaled_field("category").scale(Scale::band(BandScale::builder())))
            .y("amount"),
    );
    let points = Chart::builder(Plot::cartesian([symbols])).build().unwrap();
    let diameter = |css: &str| symbol_positions(&styled(&points, css))[0].2.sqrt();
    let half = diameter("mark[type=symbol] { size: 50%; }");
    let whole = diameter("mark[type=symbol] { size: 100%; }");
    assert!(
        half > 0.0 && (whole - 2.0 * half).abs() < 1e-3,
        "{half} {whole}"
    );

    let lines = CartesianLayer::line(categories(), LineMark::builder().x("category").y("amount"));
    let line = Chart::builder(Plot::cartesian([lines])).build().unwrap();
    let warned = styled(&line, "mark[type=line] { size: 50%; }");
    assert!(warns(&warned, "percentage `size`"), "{:?}", warned.warnings);
}

/// A bar at an outer band level spans its group, and its rows add no leaf to the scale's domain:
/// grouped bars of sales by region and channel, behind which each region's total spans the band of
/// its region, from rows whose channel is null, so the totals differ in width.
#[test]
fn group_totals_span_their_groups_behind_their_members() {
    let sales = RecordBatch::try_from_iter([
        (
            "key",
            region_paths(
                &["East", "East", "East", "West", "West"],
                &[
                    Some("Web"),
                    Some("Store"),
                    Some("Phone"),
                    Some("Web"),
                    Some("Store"),
                ],
            ),
        ),
        ("sales", numbers(&[3.0, 5.0, 2.0, 4.0, 1.0])),
    ])
    .unwrap();
    let totals = RecordBatch::try_from_iter([
        ("key", region_paths(&["East", "West"], &[None, None])),
        ("sales", numbers(&[10.0, 5.0])),
    ])
    .unwrap();

    // A gap of a leaf step between the regions, and a tenth of a step between the channels.
    let key = || {
        Encoding::scaled_field("key").scale(Scale::nested_band(
            NestedBandScale::builder().padding_inner([1.0, 0.1]),
        ))
    };
    let zeroed_sales = || Encoding::scaled_field("sales").scale(Scale::builder().zero(true));
    let groups = CartesianLayer::bar(
        totals,
        BarMark::builder()
            .x(key().band_level(0))
            .y(zeroed_sales())
            .opacity(0.35),
    );
    let members = CartesianLayer::bar(sales, BarMark::builder().x(key()).y(zeroed_sales()));
    let chart = Chart::builder(Plot::cartesian([groups, members]))
        .build()
        .unwrap();
    render_both(&chart, "grouped-bars-totals");

    let evaluated = evaluate(&chart, [320.0, 240.0]);
    assert!(evaluated.warnings.is_empty(), "{:?}", evaluated.warnings);
    let rects: Vec<(Vec<f32>, Vec<f32>)> = (plot_group(&evaluated).marks.iter())
        .filter_map(|mark| match mark {
            SceneMark::Rect(rect) => {
                let len = rect.len as usize;
                let x = rect.x.as_vec(len, None);
                let x2 = rect
                    .x2
                    .as_ref()
                    .map_or_else(Vec::new, |x2| x2.as_vec(len, None));
                Some((x, x2))
            }
            _ => None,
        })
        .collect();
    let [(total_x, total_x2), (member_x, member_x2)] = rects.as_slice() else {
        panic!("two rect marks, not {}", rects.len());
    };
    // East's total spans its three members, and West's its two, so the totals differ in width.
    let spans = |members: std::ops::Range<usize>| {
        let low = member_x[members.clone()]
            .iter()
            .copied()
            .fold(f32::INFINITY, f32::min);
        let high = member_x2[members]
            .iter()
            .copied()
            .fold(f32::NEG_INFINITY, f32::max);
        (low, high)
    };
    for (index, members) in [(0, 0..3), (1, 3..5)] {
        let (low, high) = spans(members);
        assert!(
            (total_x[index] - low).abs() < 1e-3,
            "{} {low}",
            total_x[index]
        );
        assert!(
            (total_x2[index] - high).abs() < 1e-3,
            "{} {high}",
            total_x2[index]
        );
    }
    assert!(total_x2[0] - total_x[0] > total_x2[1] - total_x[1]);
}

/// A custom scale fits the kind of summary that its implementation states, so a custom scale of
/// categories on `y` runs down its plot, with its first category at the top.
/// Grouped bars take the paddings of the base stylesheet: groups half a bar apart, and the bars
/// of a group a tenth of a step apart.
#[test]
fn grouped_bars_take_the_paddings_of_the_styles() {
    let sales = RecordBatch::try_from_iter([
        (
            "key",
            region_paths(
                &["East", "East", "East", "West", "West"],
                &[
                    Some("Web"),
                    Some("Store"),
                    Some("Phone"),
                    Some("Web"),
                    Some("Store"),
                ],
            ),
        ),
        ("sales", numbers(&[3.0, 5.0, 2.0, 4.0, 1.0])),
    ])
    .unwrap();
    let bars = CartesianLayer::bar(sales, BarMark::builder().x("key").y("sales"));
    let chart = Chart::builder(Plot::cartesian([bars])).build().unwrap();
    render(&chart, [320.0, 240.0], "grouped-bars-styles");
}

/// A chart at its natural size draws a band scale at 20 pixels a step, so bars of 40 categories
/// stand wider than bars of 3, and a continuous direction keeps its 200 pixels.
#[test]
fn a_band_scale_gives_its_plot_a_natural_length_of_its_steps() {
    let natural = |count: usize, inset: f32, preference: Option<f32>| {
        let names: Vec<String> = (0..count).map(|index| format!("c{index}")).collect();
        let table = RecordBatch::try_from_iter([
            (
                "name",
                Arc::new(StringArray::from(names)) as arrow::array::ArrayRef,
            ),
            ("value", numbers(&vec![1.0; count])),
        ])
        .unwrap();
        let bars = CartesianLayer::bar(table, BarMark::builder().x("name").y("value"));
        let mut plot = Plot::cartesian(
            CartesianPlot::new([bars]).options(Cartesian::builder().inset_x(inset)),
        );
        if let Some(width) = preference {
            plot = plot.preferred_width(width);
        }
        let chart = Chart::builder(plot).build().unwrap();
        let evaluated = evaluator(&chart).evaluate(&HostInputs::default()).unwrap();
        let [_, _, width, height] = evaluated.plots[0].rect;
        (width, height)
    };
    let (three, height) = natural(3, 0., None);
    let (forty, _) = natural(40, 0., None);
    assert!((natural(3, 7., None).0 - three - 14.).abs() < 1.);
    assert_eq!(natural(3, 7., Some(125.)).0, 125.);
    // A band scale of n categories spans n - 0.1 + 2 * 0.05 steps.
    assert!((three - 20.0 * 3.0).abs() < 1.0, "{three}");
    assert!((forty - 20.0 * 40.0).abs() < 1.0, "{forty}");
    assert!((height - 200.0).abs() < 1.0, "{height}");
}

#[test]
fn a_custom_scale_of_categories_runs_down_the_plot() {
    let symbols = CartesianLayer::symbol(
        categories(),
        SymbolMark::builder()
            .x("amount")
            .y(Encoding::scaled_field("category").scale(Scale::custom("dots"))),
    );
    let chart = Chart::builder(Plot::cartesian([symbols])).build().unwrap();

    let registry =
        Registry::new().with_scale("dots", Arc::new(avenger_scales::scales::point::PointScale));
    let mut evaluator = ChartEvaluator::new(chart, cascade(), engine(), registry).unwrap();
    let evaluated = evaluator.evaluate(&host([320.0, 240.0])).unwrap();
    let ys: Vec<f32> = symbol_positions(&evaluated)
        .iter()
        .map(|(_, y, _)| *y)
        .collect();
    assert!(ys.windows(2).all(|pair| pair[0] < pair[1]), "{ys:?}");
    // Its axis is the axis of a point scale, whose title the base stylesheet stands 4 from its
    // labels, as on the axes of other scales of categories.
    let tree = evaluator.style_tree();
    let title = (tree.nodes())
        .find(|node| {
            let data = tree.node(*node);
            data.element == Element::Title
                && (tree.parent(*node)).is_some_and(|axis| {
                    let axis = tree.node(axis);
                    axis.element == Element::Axis && axis.attribute_str("channel") == Some("y")
                })
        })
        .expect("the title of the y axis");
    let styles = evaluator.styles(&host([320.0, 240.0]));
    assert_eq!(styles[title].number(Property::Margin), Some(4.0));
}

/// A rule at a value, with `x` on the band scale of bars and without `x2`, runs across each band
/// from its start to its end, as the bars do, so a rule marks a value inside each bar.
#[test]
fn a_rule_at_a_value_runs_across_its_band() {
    let table = RecordBatch::try_from_iter([
        (
            "category",
            Arc::new(StringArray::from(vec!["A", "B", "C", "D", "E", "F"])) as ArrayRef,
        ),
        ("amount", numbers(&[28.0, 55.0, 43.0, 91.0, 81.0, 53.0])),
        ("middle", numbers(&[14.0, 27.5, 21.5, 45.5, 40.5, 26.5])),
    ])
    .unwrap();
    let bars = CartesianLayer::bar(
        table.clone(),
        BarMark::builder()
            .x("category")
            .y(Encoding::scaled_field("amount").scale(Scale::builder().zero(true))),
    );
    let rules = CartesianLayer::rule(
        table,
        RuleMark::builder()
            .x("category")
            .y("middle")
            .stroke(Encoding::direct_value("black")),
    );
    let chart = Chart::builder(Plot::cartesian([bars, rules]))
        .build()
        .unwrap();
    render_both(&chart, "rules-across-bands");

    let evaluated = evaluate(&chart, [320.0, 240.0]);
    let rule = (plot_group(&evaluated).marks.iter())
        .find_map(|mark| match mark {
            SceneMark::Rule(rule) => Some(rule),
            _ => None,
        })
        .expect("a rule mark");
    let len = rule.len as usize;
    let rules: Vec<(f32, f32)> = (rule.x.as_vec(len, None).into_iter())
        .zip(rule.x2.as_vec(len, None))
        .collect();
    let bars = rect_spans(&evaluated);
    assert_eq!(rules.len(), bars.len());
    for ((x, x2), (bx, bx2)) in rules.iter().zip(&bars) {
        assert!(
            (x - bx).abs() < 1e-3 && (x2 - bx2).abs() < 1e-3,
            "{x} {x2} {bx} {bx2}"
        );
    }
}

/// A rule with `x` and `y` both on band scales and without `x2` or `y2` has no direction to run
/// across a band, so it is an error of the chart.
#[test]
fn a_rule_on_two_bands_without_a_partner_is_an_error() {
    let band = || Encoding::scaled_field("category").scale(Scale::band(BandScale::builder()));
    let rules = CartesianLayer::rule(categories(), RuleMark::builder().x(band()).y(band()));
    let chart = Chart::builder(Plot::cartesian([rules])).build().unwrap();
    let error = match evaluator(&chart).evaluate(&host([320.0, 240.0])) {
        Ok(_) => panic!("a rule on two bands evaluates"),
        Err(error) => error.to_string(),
    };
    assert!(error.contains("`x2`") && error.contains("`y2`"), "{error}");
}

fn collect_scene_texts(marks: &[SceneMark], out: &mut Vec<String>) {
    for mark in marks {
        match mark {
            SceneMark::Text(text) => out.extend(text.text_iter().cloned()),
            SceneMark::Group(group) => collect_scene_texts(&group.marks, out),
            _ => {}
        }
    }
}

fn grouped_sales_batch() -> RecordBatch {
    let keys = arrow::array::StructArray::from(vec![
        (
            Arc::new(arrow::datatypes::Field::new(
                "region",
                arrow::datatypes::DataType::Utf8,
                false,
            )),
            Arc::new(StringArray::from(vec!["East", "East", "West", "West"])) as ArrayRef,
        ),
        (
            Arc::new(arrow::datatypes::Field::new(
                "product",
                arrow::datatypes::DataType::Utf8,
                false,
            )),
            Arc::new(StringArray::from(vec!["Web", "Store", "Web", "Store"])) as ArrayRef,
        ),
    ]);
    RecordBatch::try_from_iter([
        ("key", Arc::new(keys) as ArrayRef),
        (
            "region",
            Arc::new(StringArray::from(vec!["East", "East", "West", "West"])),
        ),
        (
            "product",
            Arc::new(StringArray::from(vec!["Web", "Store", "Web", "Store"])),
        ),
        ("sales", numbers(&[3.0, 5.0, 4.0, 2.0])),
    ])
    .unwrap()
}

fn eval_texts(chart: &Chart, css: &str) -> Vec<String> {
    let mut eval =
        ChartEvaluator::new(chart.clone(), cascade_with(css), engine(), Registry::new()).unwrap();
    let evaluated = eval.evaluate(&host([360.0, 260.0])).unwrap();
    let mut texts = Vec::new();
    collect_scene_texts(&evaluated.scene.marks, &mut texts);
    texts
}

#[test]
fn grouped_bars_auto_hide_leaf_labels_when_encoded_by_visible_legend() {
    let sales = grouped_sales_batch();
    let bars = CartesianLayer::bar(
        sales.clone(),
        BarMark::builder().x("key").y("sales").color("product"),
    );
    let chart = Chart::builder(Plot::cartesian([bars])).build().unwrap();
    let texts = eval_texts(&chart, "");
    // "Web" and "Store" appear only once each (in the legend), not repeated on the x axis.
    assert_eq!(
        texts.iter().filter(|t| t.as_str() == "Web").count(),
        1,
        "{texts:?}"
    );
    assert_eq!(
        texts.iter().filter(|t| t.as_str() == "Store").count(),
        1,
        "{texts:?}"
    );
    // Outer level title remains without the hidden leaf field name.
    assert!(texts.iter().any(|t| t == "region"), "{texts:?}");
    assert!(!texts.iter().any(|t| t == "region / product"), "{texts:?}");

    // Explicit `level(labels => TRUE)` forces leaf labels back on.
    let explicit_bars = CartesianLayer::bar(
        sales.clone(),
        BarMark::builder()
            .x(Encoding::scaled_field("key").axis(Axis::builder().levels([
                NestedAxisLevel::builder(),
                NestedAxisLevel::builder().labels(true),
            ])))
            .y("sales")
            .color("product"),
    );
    let explicit_chart = Chart::builder(Plot::cartesian([explicit_bars]))
        .build()
        .unwrap();
    let explicit_texts = eval_texts(&explicit_chart, "");
    assert_eq!(
        explicit_texts
            .iter()
            .filter(|t| t.as_str() == "Web")
            .count(),
        3,
        "{explicit_texts:?}"
    );
    assert!(
        explicit_texts.iter().any(|t| t == "region / product"),
        "{explicit_texts:?}"
    );

    // CSS `display: block` on the leaf level label also forces leaf labels back on.
    let css_texts = eval_texts(
        &chart,
        "axis > level:last-of-type > label { display: block; }",
    );
    assert_eq!(
        css_texts.iter().filter(|t| t.as_str() == "Web").count(),
        3,
        "{css_texts:?}"
    );

    // Hidden legend (`legend => FALSE`) keeps leaf labels visible.
    let no_legend_bars = CartesianLayer::bar(
        sales.clone(),
        BarMark::builder()
            .x("key")
            .y("sales")
            .color(Encoding::scaled_field("product").legend(Legend::builder().display(false))),
    );
    let no_legend_chart = Chart::builder(Plot::cartesian([no_legend_bars]))
        .build()
        .unwrap();
    let no_legend_texts = eval_texts(&no_legend_chart, "");
    assert_eq!(
        no_legend_texts
            .iter()
            .filter(|t| t.as_str() == "Web")
            .count(),
        2,
        "{no_legend_texts:?}"
    );

    // Hidden legend via CSS (`legend { display: none; }`) keeps leaf labels visible.
    let css_hidden_legend_texts = eval_texts(&chart, "legend { display: none; }");
    assert_eq!(
        css_hidden_legend_texts
            .iter()
            .filter(|t| t.as_str() == "Web")
            .count(),
        2,
        "{css_hidden_legend_texts:?}"
    );

    // Coloring by the outer level keeps leaf labels visible.
    let outer_color_bars = CartesianLayer::bar(
        sales.clone(),
        BarMark::builder().x("key").y("sales").color("region"),
    );
    let outer_color_chart = Chart::builder(Plot::cartesian([outer_color_bars]))
        .build()
        .unwrap();
    let outer_color_texts = eval_texts(&outer_color_chart, "");
    assert_eq!(
        outer_color_texts
            .iter()
            .filter(|t| t.as_str() == "Web")
            .count(),
        2,
        "{outer_color_texts:?}"
    );
}

#[test]
fn grouped_bars_auto_hide_with_aliased_leaf_and_layered_labels() {
    // Leaf field name `p` differs from legend column name `product`, matched by values.
    let aliased_keys = arrow::array::StructArray::from(vec![
        (
            Arc::new(arrow::datatypes::Field::new(
                "region",
                arrow::datatypes::DataType::Utf8,
                false,
            )),
            Arc::new(StringArray::from(vec!["East", "East", "West", "West"])) as ArrayRef,
        ),
        (
            Arc::new(arrow::datatypes::Field::new(
                "p",
                arrow::datatypes::DataType::Utf8,
                false,
            )),
            Arc::new(StringArray::from(vec!["Web", "Store", "Web", "Store"])) as ArrayRef,
        ),
    ]);
    let batch = RecordBatch::try_from_iter([
        ("key", Arc::new(aliased_keys) as ArrayRef),
        (
            "product",
            Arc::new(StringArray::from(vec!["Web", "Store", "Web", "Store"])),
        ),
        ("sales", numbers(&[3.0, 5.0, 4.0, 2.0])),
        (
            "label",
            Arc::new(StringArray::from(vec!["3", "5", "4", "2"])),
        ),
    ])
    .unwrap();
    let bars = CartesianLayer::bar(
        batch.clone(),
        BarMark::builder().x("key").y("sales").color("product"),
    );
    let labels = CartesianLayer::text(
        batch,
        TextMark::new(Encoding::direct_field("label"))
            .x("key")
            .y("sales"),
    );
    let chart = Chart::builder(Plot::cartesian([bars, labels]))
        .build()
        .unwrap();
    let texts = eval_texts(&chart, "");
    assert_eq!(
        texts.iter().filter(|t| t.as_str() == "Web").count(),
        1,
        "{texts:?}"
    );
    assert_eq!(
        texts.iter().filter(|t| t.as_str() == "Store").count(),
        1,
        "{texts:?}"
    );
    assert!(texts.iter().any(|t| t == "region"), "{texts:?}");
}

#[test]
fn single_level_nested_band_is_never_auto_hidden() {
    let single_keys = arrow::array::StructArray::from(vec![(
        Arc::new(arrow::datatypes::Field::new(
            "product",
            arrow::datatypes::DataType::Utf8,
            false,
        )),
        Arc::new(StringArray::from(vec!["Web", "Store"])) as ArrayRef,
    )]);
    let batch = RecordBatch::try_from_iter([
        ("key", Arc::new(single_keys) as ArrayRef),
        ("product", Arc::new(StringArray::from(vec!["Web", "Store"]))),
        ("sales", numbers(&[3.0, 5.0])),
    ])
    .unwrap();
    let bars = CartesianLayer::bar(
        batch,
        BarMark::builder()
            .x(Encoding::scaled_field("key").scale(Scale::nested_band(
                NestedBandScale::builder()
                    .padding_inner([0.1])
                    .padding_outer([0.0]),
            )))
            .y("sales")
            .color("product"),
    );
    let chart = Chart::builder(Plot::cartesian([bars])).build().unwrap();
    let texts = eval_texts(&chart, "");
    // Appears on both the x axis and the legend.
    assert_eq!(
        texts.iter().filter(|t| t.as_str() == "Web").count(),
        2,
        "{texts:?}"
    );
    assert_eq!(
        texts.iter().filter(|t| t.as_str() == "Store").count(),
        2,
        "{texts:?}"
    );
}

#[test]
fn grouped_bars_auto_hide_with_utf8_view_and_dictionary_legend() {
    let utf8_keys = arrow::array::StructArray::from(vec![
        (
            Arc::new(arrow::datatypes::Field::new(
                "region",
                arrow::datatypes::DataType::Utf8,
                false,
            )),
            Arc::new(StringArray::from(vec!["East", "East", "West", "West"])) as ArrayRef,
        ),
        (
            Arc::new(arrow::datatypes::Field::new(
                "product",
                arrow::datatypes::DataType::Utf8,
                false,
            )),
            Arc::new(StringArray::from(vec!["Web", "Store", "Web", "Store"])) as ArrayRef,
        ),
    ]);

    // 1. `Utf8` leaf matched against `Utf8View` legend column.
    let view_batch = RecordBatch::try_from_iter([
        ("key", Arc::new(utf8_keys.clone()) as ArrayRef),
        (
            "product",
            Arc::new(StringViewArray::from(vec!["Web", "Store", "Web", "Store"])) as ArrayRef,
        ),
        ("sales", numbers(&[3.0, 5.0, 4.0, 2.0])),
    ])
    .unwrap();
    let view_chart = Chart::builder(Plot::cartesian([CartesianLayer::bar(
        view_batch,
        BarMark::builder().x("key").y("sales").color("product"),
    )]))
    .build()
    .unwrap();
    let view_texts = eval_texts(&view_chart, "");
    assert_eq!(
        view_texts.iter().filter(|t| t.as_str() == "Web").count(),
        1,
        "{view_texts:?}"
    );
    assert!(view_texts.iter().any(|t| t == "region"), "{view_texts:?}");

    // 2. `Utf8` leaf matched against dictionary-encoded `Utf8` legend column.
    let dict_legend = DictionaryArray::try_new(
        Int32Array::from(vec![0, 1, 0, 1]),
        Arc::new(StringArray::from(vec!["Web", "Store"])) as ArrayRef,
    )
    .unwrap();
    let dict_batch = RecordBatch::try_from_iter([
        ("key", Arc::new(utf8_keys) as ArrayRef),
        ("product", Arc::new(dict_legend) as ArrayRef),
        ("sales", numbers(&[3.0, 5.0, 4.0, 2.0])),
    ])
    .unwrap();
    let dict_chart = Chart::builder(Plot::cartesian([CartesianLayer::bar(
        dict_batch,
        BarMark::builder().x("key").y("sales").color("product"),
    )]))
    .build()
    .unwrap();
    let dict_texts = eval_texts(&dict_chart, "");
    assert_eq!(
        dict_texts.iter().filter(|t| t.as_str() == "Web").count(),
        1,
        "{dict_texts:?}"
    );
    assert!(dict_texts.iter().any(|t| t == "region"), "{dict_texts:?}");
}
