//! The 10 Cartesian marks, their texts and images, and their conditional values.

use std::sync::Arc;

use arrow::{
    array::{ArrayRef, Date32Array, DictionaryArray, RecordBatch, StructArray},
    datatypes::{DataType, Field, Int32Type},
};
use avenger_chart::prelude::*;
use avenger_chart_eval::{ChartEvaluator, EvaluatedChart, Registry};
use avenger_scenegraph::marks::{mark::SceneMark, text::text_origin};

use crate::support::*;

#[test]
fn symbols() {
    let symbols = CartesianLayer::symbol(
        cars(),
        SymbolMark::builder().x("weight").y("mpg").color("origin"),
    );
    let chart = Chart::builder(Plot::cartesian([symbols])).build().unwrap();
    render_both(&chart, "symbols");
}

#[test]
fn symbols_with_a_size_and_a_shape() {
    let symbols = CartesianLayer::symbol(
        cars(),
        SymbolMark::builder()
            .x("weight")
            .y(Encoding::scaled_field("mpg").scale(Scale::nice_count(5.0)))
            .shape("cylinders")
            .size("count"),
    );
    let chart = Chart::builder(Plot::cartesian([symbols])).build().unwrap();
    render_both(&chart, "symbols-size-shape");
}

/// Categories on `size` take a point scale, which spreads them over the range of sizes.
#[test]
fn symbols_sized_by_category() {
    let symbols = CartesianLayer::symbol(
        cars(),
        SymbolMark::builder().x("weight").y("mpg").size("origin"),
    );
    let chart = Chart::builder(Plot::cartesian([symbols])).build().unwrap();
    render_both(&chart, "symbols-size-category");
}

#[test]
fn lines() {
    let lines = CartesianLayer::line(
        series(),
        LineMark::builder().x("date").y("value").color("symbol"),
    );
    let chart = Chart::builder(Plot::cartesian([lines])).build().unwrap();
    render_both(&chart, "lines");
}

#[test]
fn trails() {
    let trails = CartesianLayer::trail(
        series(),
        TrailMark::builder()
            .x("date")
            .y("value")
            .color("symbol")
            .size("value"),
    );
    let chart = Chart::builder(Plot::cartesian([trails])).build().unwrap();
    render_both(&chart, "trails");
}

#[test]
fn areas() {
    let areas = CartesianLayer::area(
        series(),
        AreaMark::builder()
            .x("date")
            .y(Encoding::scaled_field("value").scale(Scale::builder().zero(true)))
            .color("symbol")
            .opacity(0.6),
    );
    let chart = Chart::builder(Plot::cartesian([areas])).build().unwrap();
    render_both(&chart, "areas");
}

#[test]
fn bars() {
    let bars = CartesianLayer::bar(
        categories(),
        BarMark::builder()
            .x("category")
            .y(Encoding::scaled_field("amount").scale(Scale::builder().zero(true))),
    );
    let chart = Chart::builder(Plot::cartesian([bars])).build().unwrap();
    render_both(&chart, "bars");
}

#[test]
fn horizontal_bars() {
    let bars = CartesianLayer::bar(
        categories(),
        BarMark::builder()
            .x(Encoding::scaled_field("amount").scale(Scale::builder().zero(true)))
            .y("category")
            .color("category"),
    );
    let chart = Chart::builder(Plot::cartesian([bars])).build().unwrap();
    render_both(&chart, "bars-horizontal");
}

/// A histogram: bars from the start to the end of each bin, which stand `bin-spacing` apart.
#[test]
fn histogram() {
    let starts: Vec<f64> = (0..8).map(|bin| bin as f64 * 5.0).collect();
    let ends: Vec<f64> = starts.iter().map(|start| start + 5.0).collect();
    let bins = RecordBatch::try_from_iter([
        ("start", numbers(&starts)),
        ("end", numbers(&ends)),
        (
            "count",
            numbers(&[2.0, 5.0, 9.0, 14.0, 11.0, 7.0, 3.0, 1.0]),
        ),
    ])
    .unwrap();
    let bars = CartesianLayer::bar(bins, BarMark::builder().x("start").x2("end").y("count"));
    let chart = Chart::builder(Plot::cartesian([bars])).build().unwrap();
    render_both(&chart, "bars-histogram");
}

/// The histogram of `histogram` from one column of spans, which gives `x` and `x2`, draws as the
/// histogram of two columns, with the column's name as the title of the axis.
#[test]
fn histogram_of_a_span_column() {
    let starts: Vec<f64> = (0..8).map(|bin| bin as f64 * 5.0).collect();
    let ends: Vec<f64> = starts.iter().map(|start| start + 5.0).collect();
    let spans = StructArray::from(vec![
        (
            Arc::new(Field::new("start", DataType::Float64, false)),
            numbers(&starts),
        ),
        (
            Arc::new(Field::new("end", DataType::Float64, false)),
            numbers(&ends),
        ),
    ]);
    let bins = RecordBatch::try_from_iter([
        ("bin", Arc::new(spans) as ArrayRef),
        (
            "count",
            numbers(&[2.0, 5.0, 9.0, 14.0, 11.0, 7.0, 3.0, 1.0]),
        ),
    ])
    .unwrap();
    let bars = CartesianLayer::bar(bins, BarMark::builder().x("bin").y("count"));
    let chart = Chart::builder(Plot::cartesian([bars])).build().unwrap();
    render_both(&chart, "bars-span-histogram");
}

/// The months of the `timeunit` transform, spans of dates with a `unit`, draw each bar from the
/// start of its month to its end, so the bars of the months differ in width.
#[test]
fn bars_of_a_month_timeunit_column() {
    // The first days of January to July 2024, as days since the epoch.
    let firsts = [19723, 19754, 19783, 19814, 19844, 19875, 19905];
    let units: DictionaryArray<Int32Type> = std::iter::repeat_n("month", 6).collect();
    let months = StructArray::from(vec![
        (
            Arc::new(Field::new("start", DataType::Date32, false)),
            Arc::new(Date32Array::from(firsts[..6].to_vec())) as ArrayRef,
        ),
        (
            Arc::new(Field::new("end", DataType::Date32, false)),
            Arc::new(Date32Array::from(firsts[1..].to_vec())) as ArrayRef,
        ),
        (
            Arc::new(Field::new(
                "unit",
                DataType::Dictionary(Box::new(DataType::Int32), Box::new(DataType::Utf8)),
                false,
            )),
            Arc::new(units) as ArrayRef,
        ),
    ]);
    let sales = RecordBatch::try_from_iter([
        ("month", Arc::new(months) as ArrayRef),
        ("sales", numbers(&[12.0, 9.0, 15.0, 11.0, 18.0, 14.0])),
    ])
    .unwrap();
    let bars = CartesianLayer::bar(sales, BarMark::builder().x("month").y("sales"));
    let chart = Chart::builder(Plot::cartesian([bars])).build().unwrap();
    render_both(&chart, "bars-month-timeunit");
}

/// Bins of uneven widths tick at their distinct edges, and uniform bins with an empty bin tick at
/// the lattice of their width, which keeps the edges of the empty bin.
#[test]
fn bins_tick_at_their_edges() {
    let uneven = RecordBatch::try_from_iter([
        ("start", numbers(&[0.0, 1.0, 3.0, 10.0])),
        ("end", numbers(&[1.0, 3.0, 10.0, 25.0])),
        ("count", numbers(&[4.0, 6.0, 9.0, 3.0])),
    ])
    .unwrap();
    let bars = CartesianLayer::bar(uneven, BarMark::builder().x("start").x2("end").y("count"));
    let chart = Chart::builder(Plot::cartesian([bars])).build().unwrap();
    render(&chart, [480.0, 240.0], "bars-uneven-bins");

    let gapped = RecordBatch::try_from_iter([
        ("start", numbers(&[0.0, 10.0, 30.0])),
        ("end", numbers(&[10.0, 20.0, 40.0])),
        ("count", numbers(&[4.0, 6.0, 2.0])),
    ])
    .unwrap();
    let bars = CartesianLayer::bar(gapped, BarMark::builder().x("start").x2("end").y("count"));
    let chart = Chart::builder(Plot::cartesian([bars])).build().unwrap();
    render(&chart, [480.0, 240.0], "bars-empty-bin");
}

/// Uniform bins tick across an explicit domain wider than their data, so the empty bins at its
/// end keep their ticks, and the kept ticks land on round values.
#[test]
fn bins_tick_across_their_domain() {
    let bins = RecordBatch::try_from_iter([
        ("start", numbers(&[0.0, 10.0, 20.0, 40.0, 50.0, 60.0, 70.0])),
        ("end", numbers(&[10.0, 20.0, 30.0, 50.0, 60.0, 70.0, 80.0])),
        ("count", numbers(&[3.0, 7.0, 9.0, 6.0, 4.0, 2.0, 1.0])),
    ])
    .unwrap();
    let bars = CartesianLayer::bar(
        bins,
        BarMark::builder()
            .x(Encoding::scaled_field("start").scale(Scale::explicit([0.0, 100.0])))
            .x2("end")
            .y("count"),
    );
    let chart = Chart::builder(Plot::cartesian([bars])).build().unwrap();
    render(&chart, [480.0, 240.0], "bars-bins-domain");
    render(&chart, [240.0, 200.0], "bars-bins-domain-narrow");
}

/// The bars of a Gantt chart span their value axis, so the axis keeps the ticks of its scale.
#[test]
fn a_gantt_chart_keeps_the_ticks_of_its_scale() {
    let tasks = RecordBatch::try_from_iter([
        (
            "task",
            Arc::new(arrow::array::StringArray::from(vec![
                "Plan", "Build", "Ship",
            ])) as ArrayRef,
        ),
        ("start", numbers(&[0.0, 3.0, 11.0])),
        ("end", numbers(&[3.0, 11.0, 13.0])),
    ])
    .unwrap();
    let bars = CartesianLayer::bar(tasks, BarMark::builder().y("task").x("start").x2("end"));
    let chart = Chart::builder(Plot::cartesian([bars])).build().unwrap();
    render(&chart, [480.0, 200.0], "bars-gantt");
}

#[test]
fn a_rect_without_y_spans_the_height_of_its_band() {
    let rects = CartesianLayer::rect(
        categories(),
        RectMark::builder().x("category").color("amount"),
    );
    let chart = Chart::builder(Plot::cartesian([rects])).build().unwrap();
    render_both(&chart, "rects-bands");
}

#[test]
fn rules() {
    let rules = CartesianLayer::rule(
        cars(),
        RuleMark::builder()
            .x("weight")
            .y("mpg")
            .y2(15.0)
            .color("origin")
            .stroke_dasharray(Encoding::direct_value("4 2")),
    );
    let chart = Chart::builder(Plot::cartesian([rules])).build().unwrap();
    render_both(&chart, "rules");
}

/// A direct position is a fraction of the plot, so a text at 1 on `x` and `y` stands at the plot's
/// top right corner, and one at 0 at its bottom left corner, at every size of the chart.
#[test]
fn direct_positions_are_fractions_of_the_plot() {
    let corner = |text: &str, at: f64| {
        let table = RecordBatch::try_from_iter([(
            "one",
            Arc::new(arrow::array::Int64Array::from(vec![1])) as arrow::array::ArrayRef,
        )])
        .unwrap();
        CartesianLayer::text(
            table,
            TextMark::new(Encoding::direct_value(text))
                .x(Encoding::direct_value(at))
                .y(Encoding::direct_value(at)),
        )
    };
    let symbols = CartesianLayer::symbol(cars(), SymbolMark::builder().x("weight").y("mpg"));
    let chart = Chart::builder(Plot::cartesian([
        symbols,
        corner("top right", 1.0),
        corner("bottom left", 0.0),
    ]))
    .build()
    .unwrap();
    for size in [[320.0, 240.0], [640.0, 360.0]] {
        let evaluated = evaluate(&chart, size);
        let [x, y, width, height] = evaluated.plots[0].rect;
        let texts = scene_text_positions(&evaluated.scene.marks);
        let at = |label: &str| {
            (texts.iter())
                .find(|(text, _)| text == label)
                .map(|(_, position)| *position)
                .unwrap()
        };
        let near =
            |a: [f32; 2], b: [f32; 2]| (a[0] - b[0]).abs() < 0.01 && (a[1] - b[1]).abs() < 0.01;
        assert!(
            near(at("top right"), [x + width, y]),
            "{:?} {:?}",
            at("top right"),
            evaluated.plots[0].rect
        );
        assert!(
            near(at("bottom left"), [x, y + height]),
            "{:?} {:?}",
            at("bottom left"),
            evaluated.plots[0].rect
        );
    }
}

#[test]
fn texts() {
    let texts = CartesianLayer::text(
        categories(),
        TextMark::new(Encoding::direct_field("amount"))
            .x("category")
            .y("amount")
            .color("category"),
    );
    let chart = Chart::builder(Plot::cartesian([texts])).build().unwrap();
    render_both(&chart, "texts");
}

#[test]
fn image_marks() {
    let icons = CartesianLayer::image(
        images(),
        ImageMark::new(Encoding::direct_field("image"))
            .image_rendering(ImageRendering::Pixelated)
            .x("x")
            .y("y")
            .width(24.0)
            .height(24.0),
    );
    let chart = Chart::builder(Plot::cartesian([icons])).build().unwrap();
    render_both(&chart, "images");
}

#[test]
fn images_with_sizes_from_columns() {
    let icons = CartesianLayer::image(
        images(),
        ImageMark::new(Encoding::direct_field("image"))
            .image_rendering(ImageRendering::Pixelated)
            .x("x")
            .y("y")
            .width("size")
            .height("size"),
    );
    let chart = Chart::builder(Plot::cartesian([icons])).build().unwrap();
    render_both(&chart, "images-sizes");
}

#[test]
fn texts_with_weights_and_styles_from_columns() {
    let texts = CartesianLayer::text(
        labels(),
        TextMark::new(Encoding::direct_field("name"))
            .x("x")
            .y("y")
            .font_weight("weight")
            .font_style("style"),
    );
    let chart = Chart::builder(Plot::cartesian([texts])).build().unwrap();
    render_both(&chart, "texts-fonts");
}

#[test]
fn texts_wrap_at_their_widths() {
    let texts = CartesianLayer::text(
        labels(),
        TextMark::new(Encoding::direct_field("name"))
            .x("x")
            .y("y")
            .width("width"),
    );
    let wrapped = Chart::builder(Plot::cartesian([texts])).build().unwrap();
    render_both(&wrapped, "texts-wrapped");

    // A fixed width, and one line with an ellipsis where the width cuts it.
    let texts = CartesianLayer::text(
        labels(),
        TextMark::new(Encoding::direct_field("name"))
            .width_mode(TextWidthMode::Fixed)
            .max_lines(1)
            .text_overflow(TextOverflow::Ellipsis)
            .x("x")
            .y("y")
            .width(70.0),
    );
    let cut = Chart::builder(Plot::cartesian([texts])).build().unwrap();
    render_both(&cut, "texts-cut");
}

#[test]
fn a_wrapped_label_at_the_edge_stays_inside_its_plot() {
    let texts = CartesianLayer::text(
        labels(),
        TextMark::new(Encoding::direct_field("name"))
            .x("x")
            .y("y")
            .width(90.0),
    );
    let chart = Chart::builder(Plot::cartesian([texts])).build().unwrap();

    let engine = engine();
    let mut evaluator = evaluator(&chart);
    for size in [[320.0, 240.0], [640.0, 360.0]] {
        let evaluated = evaluator.evaluate(&host(size)).unwrap();
        let [_, _, width, height] = evaluated.plots[0].rect;
        let text = (plot_group(&evaluated).marks.iter())
            .find_map(|mark| match mark {
                SceneMark::Text(text) => Some(text),
                _ => None,
            })
            .expect("a text mark");
        for label in text.labels() {
            let bounds = engine.bounds(&label.label).unwrap();
            let [x, y] = text_origin(&bounds, label.position, label.align, label.baseline);
            assert!(
                x >= -0.5 && x + bounds.width <= width + 0.5,
                "{x} + {} in {width}",
                bounds.width
            );
            assert!(
                y >= -0.5 && y + bounds.height <= height + 0.5,
                "{y} + {} in {height}",
                bounds.height
            );
        }
    }
}

#[test]
fn paths() {
    let paths = CartesianLayer::path(
        cars(),
        PathMark::new(Encoding::direct_value(
            "M -8 -4 L 4 -4 L 4 -8 L 12 0 L 4 8 L 4 4 L -8 4 Z",
        ))
        .x("weight")
        .y("mpg")
        .angle(Encoding::direct_field("count"))
        .color("origin"),
    );
    let chart = Chart::builder(Plot::cartesian([paths])).build().unwrap();
    render_both(&chart, "paths");
}

/// The path of a row is the first conditional value that selects it.
#[test]
fn a_conditional_path_draws_for_the_rows_that_it_selects() {
    // A line, and an arrow for the rows that the brush selects.
    let path = Encoding::direct_value("M 0 0 L 8 0").conditional([ConditionalValue::direct_value(
        Predicate::selected("brush"),
        "M 0 0 L 8 0 L 8 8 L 0 8 Z",
    )]);
    let paths = CartesianLayer::path(cars(), PathMark::new(path).x("weight").y("mpg"));
    let plot = Plot::cartesian([paths])
        .id("plot")
        .tools([Select::interval("brush", IntervalSelect::builder())]);
    // The brush starts with the weights from 2500 to 3500.
    let brush = Selection::new("brush", SelectionResolution::Union).initial([Clause::new([
        ValueRange::new("weight")
            .channel(Channel::X)
            .low(2500.0)
            .high(3500.0),
    ])
    .owner("plot")]);
    let chart = Chart::builder(plot).selections([brush]).build().unwrap();

    let evaluated = evaluate(&chart, [320.0, 240.0]);
    let paths = (plot_group(&evaluated).marks.iter())
        .find_map(|mark| match mark {
            SceneMark::Path(path) => Some(path.path.as_vec(path.len as usize, None)),
            _ => None,
        })
        .expect("a path mark");
    for (path, weight) in paths.iter().zip(weights()) {
        let events = path.iter().count();
        let inside = (2500.0..=3500.0).contains(&weight);
        assert_eq!(events > 3, inside, "{weight}: {events} events");
    }
}

/// Under Typst syntax, a formatted value is plain text, so its `$` does not open math.
#[test]
fn a_formatted_value_under_typst_syntax_is_escaped() {
    let texts = CartesianLayer::text(
        categories(),
        TextMark::new(Encoding::direct_field("amount"))
            .x("category")
            .y("amount")
            .format("$,.2f")
            .syntax(TextSyntax::Typst),
    );
    // The text's pattern is a pattern of numbers, so the chart names its syntax.
    let chart = Chart::builder(Plot::cartesian([texts]))
        .number_format_syntax("d3")
        .build()
        .unwrap();

    let text = (plot_group(&evaluate(&chart, [320.0, 240.0])).marks.iter())
        .find_map(|mark| match mark {
            SceneMark::Text(text) => Some(text.text.as_vec(text.len as usize, None)),
            _ => None,
        })
        .expect("a text mark");
    assert!(text[0].contains("\\$"), "{text:?}");
}

/// An `auto` size is an inline image's own size in pixels, one `auto` dimension follows the
/// image's aspect, and a URL image, whose size is unknown before it loads, warns.
#[test]
fn an_auto_image_size_is_the_images_own_size() {
    let styled = |chart: &Chart, css: &str| {
        let mut evaluator =
            ChartEvaluator::new(chart.clone(), cascade_with(css), engine(), Registry::new())
                .unwrap();
        evaluator.evaluate(&host([320.0, 240.0])).unwrap()
    };

    let icons = CartesianLayer::image(
        images(),
        ImageMark::new(Encoding::direct_field("image"))
            .x("x")
            .y("y"),
    );
    let chart = Chart::builder(Plot::cartesian([icons])).build().unwrap();
    let own = styled(&chart, "mark[type=image] { width: auto; height: auto; }");
    assert!(image_sizes(&own).iter().all(|size| *size == (4.0, 4.0)));
    let wide = styled(&chart, "mark[type=image] { width: 20; height: auto; }");
    assert!(image_sizes(&wide).iter().all(|size| *size == (20.0, 20.0)));

    let urls = CartesianLayer::image(
        images(),
        ImageMark::new(Encoding::direct_value("https://example.com/icon.png"))
            .x("x")
            .y("y"),
    );
    let urls = Chart::builder(Plot::cartesian([urls])).build().unwrap();
    let unknown = styled(&urls, "mark[type=image] { width: auto; }");
    assert!(
        warns(&unknown, "`auto` size of a URL image"),
        "{:?}",
        unknown.warnings
    );
}

/// An ordinal range of dashes as Arrow lists draws those dashes, one for each series.
#[test]
fn a_range_of_dash_lists_draws_its_dashes() {
    use arrow::{
        array::{ArrayRef, ListArray},
        datatypes::Float64Type,
    };
    let dashes: ArrayRef = Arc::new(ListArray::from_iter_primitive::<Float64Type, _, _>([
        Some(vec![Some(1.0), Some(2.0)]),
        Some(vec![Some(4.0), Some(5.0)]),
        Some(vec![Some(6.0), Some(1.0)]),
    ]));
    let lines = CartesianLayer::line(
        series(),
        LineMark::builder()
            .x("date")
            .y("value")
            .detail("symbol")
            .stroke_dasharray(
                Encoding::scaled_field("symbol").scale(Scale::values(Value::list(dashes))),
            ),
    );
    let chart = Chart::builder(Plot::cartesian([lines])).build().unwrap();
    let evaluated = evaluate(&chart, [320.0, 240.0]);
    assert!(evaluated.warnings.is_empty(), "{:#?}", evaluated.warnings);
    let dashes: Vec<Option<Vec<f32>>> = (plot_group(&evaluated).marks.iter())
        .filter_map(|mark| match mark {
            SceneMark::Line(line) => Some(line.stroke_dash.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        dashes,
        [
            Some(vec![1.0, 2.0]),
            Some(vec![4.0, 5.0]),
            Some(vec![6.0, 1.0])
        ]
    );
}

/// A range that only reverses draws the stylesheet's palette in reverse.
#[test]
fn a_range_that_only_reverses_reverses_the_stylesheets_palette() {
    let chart = |reverse: bool| {
        let symbols = CartesianLayer::symbol(
            cars(),
            SymbolMark::builder()
                .x("weight")
                .y("mpg")
                .color(Encoding::scaled_field("origin").scale(Scale::builder().reverse(reverse))),
        );
        Chart::builder(Plot::cartesian([symbols])).build().unwrap()
    };
    // The legend's colors, each once, in the order of its entries.
    let colors = |reverse| {
        let mut colors = Vec::new();
        for color in legend_symbol_fills(&evaluate(&chart(reverse), [320.0, 240.0])) {
            if !colors.contains(&color) {
                colors.push(color);
            }
        }
        colors
    };
    let mut forward = colors(false);
    let reversed = colors(true);
    assert_eq!(forward.len(), 3);
    forward.reverse();
    assert_eq!(forward, reversed);
}

/// `reverse` reverses the range that wins the cascade: the spec's palette, or a palette that a
/// stylesheet sets over it with `!important`.
#[test]
fn reverse_reverses_the_range_that_wins_the_cascade() {
    let chart = |reverse: bool| {
        let scale = Scale::builder().scheme("tableau10").reverse(reverse);
        let symbols = CartesianLayer::symbol(
            cars(),
            SymbolMark::builder()
                .x("weight")
                .y("mpg")
                .color(Encoding::scaled_field("origin").scale(scale)),
        );
        Chart::builder(Plot::cartesian([symbols])).build().unwrap()
    };
    // The legend's colors, each once, in the order of its entries.
    let colors = |reverse, css| {
        let evaluator =
            ChartEvaluator::new(chart(reverse), cascade_with(css), engine(), Registry::new());
        let evaluated = evaluator.unwrap().evaluate(&host([320.0, 240.0])).unwrap();
        let mut colors = Vec::new();
        for color in legend_symbol_fills(&evaluated) {
            if !colors.contains(&color) {
                colors.push(color);
            }
        }
        colors
    };
    let mut spec = colors(false, "");
    assert_eq!(spec.len(), 3);
    spec.reverse();
    assert_eq!(colors(true, ""), spec);
    let important = "scale { scheme: dark2 !important; }";
    let mut stylesheet = colors(false, important);
    assert_ne!(stylesheet, colors(false, ""));
    stylesheet.reverse();
    assert_eq!(colors(true, important), stylesheet);
}

/// A layer whose mark computes `display: none` draws no marks and has no rows, and its values
/// still fit the scales, so the axes stay as they are.
#[test]
fn a_hidden_layer_draws_nothing_and_keeps_its_domains() {
    let symbols = CartesianLayer::symbol(cars(), SymbolMark::builder().x("weight").y("mpg"));
    let chart = Chart::builder(Plot::cartesian([symbols])).build().unwrap();
    let mut evaluator = ChartEvaluator::new(
        chart.clone(),
        cascade_with("mark { display: none; }"),
        engine(),
        Registry::new(),
    )
    .unwrap();
    let hidden = evaluator.evaluate(&host([320.0, 240.0])).unwrap();
    let shown = evaluate(&chart, [320.0, 240.0]);
    assert!(hidden.plots[0].layers[0].marks.is_empty());
    assert!(!(plot_group(&hidden).marks.iter()).any(|mark| matches!(mark, SceneMark::Symbol(_))));
    let pixels = |evaluated: &EvaluatedChart| {
        let [x, y] = evaluated.plots[0]
            .coords
            .pixels([&numbers(&[2000.0, 4000.0]), &numbers(&[20.0, 30.0])])
            .unwrap();
        (x, y)
    };
    assert_eq!(pixels(&hidden), pixels(&shown));
}

/// An image that spans its four coordinates asks for the size that it draws at, whatever its
/// width and height styles, which do not apply to it.
#[test]
fn a_spanning_image_asks_for_the_size_that_it_draws_at() {
    use avenger_scenegraph::marks::image::SceneImageSource;
    let table = RecordBatch::try_from_iter([
        ("x", numbers(&[0.0])),
        ("x2", numbers(&[10.0])),
        ("y", numbers(&[0.0])),
        ("y2", numbers(&[10.0])),
    ])
    .unwrap();
    let images = CartesianLayer::image(
        table,
        ImageMark::new(Encoding::direct_value("https://example.com/icon.png"))
            .x("x")
            .x2("x2")
            .y("y")
            .y2("y2"),
    );
    let chart = Chart::builder(Plot::cartesian([images])).build().unwrap();
    let image = |css: &str| {
        let mut evaluator =
            ChartEvaluator::new(chart.clone(), cascade_with(css), engine(), Registry::new())
                .unwrap();
        let evaluated = evaluator.evaluate(&host([320.0, 240.0])).unwrap();
        assert!(evaluated.warnings.is_empty(), "{:#?}", evaluated.warnings);
        let image = (plot_group(&evaluated).marks.iter())
            .find_map(|mark| match mark {
                SceneMark::Image(image) => Some(image.clone()),
                _ => None,
            })
            .expect("an image mark");
        let SceneImageSource::Resource(resource) = &image.image.as_vec(1, None)[0] else {
            panic!("a URL resource");
        };
        let [width, height] = [
            image.width.as_vec(1, None)[0],
            image.height.as_vec(1, None)[0],
        ];
        ([resource.width, resource.height], [width, height])
    };
    let (wide, drawn) = image("mark[type=image] { width: 100; height: 10; }");
    let (tall, _) = image("mark[type=image] { width: 10; height: 100; }");
    assert_eq!(wide, tall);
    assert_eq!(wide, drawn.map(|size| size.round() as u32));
}

fn canvas_evaluator(chart: &Chart) -> ChartEvaluator {
    ChartEvaluator::new(
        chart.clone(),
        cascade_with("chart { padding: 0; }"),
        engine(),
        Registry::new(),
    )
    .unwrap()
}

#[test]
fn canvas_marks_scale_once_inside_the_fitted_frame() {
    let table = RecordBatch::try_from_iter([("x", numbers(&[1_000_000_015.]))]).unwrap();
    let layer = |x: f64| Encoding::direct_value(x);
    let plot = CanvasPlot::new([
        CanvasLayer::rect(
            table.clone(),
            CanvasRectMark::builder()
                .x(Encoding::direct_field("x"))
                .y(layer(4.))
                .width(12.)
                .height(10.)
                .corner_radius(2.),
        ),
        CanvasLayer::symbol(
            table.clone(),
            SymbolMark::builder()
                .x(Encoding::direct_field("x"))
                .y(layer(4.))
                .size(16.),
        ),
        CanvasLayer::text(
            table.clone(),
            TextMark::new(Encoding::direct_value("ABC")).size(10.),
        ),
        CanvasLayer::image(
            table.clone(),
            ImageMark::new(Encoding::direct_value("icon.png"))
                .width(16.)
                .height(6.),
        ),
        CanvasLayer::rule(
            table.clone(),
            RuleMark::builder()
                .x(layer(1_000_000_010.))
                .stroke_width(2.),
        ),
        CanvasLayer::path(
            table.clone(),
            PathMark::new(Encoding::direct_value("M0,0L5,5"))
                .x(layer(1_000_000_015.))
                .y(layer(4.)),
        ),
        CanvasLayer::line(
            table,
            LineMark::builder()
                .x(layer(1_000_000_015.))
                .y(layer(4.))
                .stroke_width(2.),
        ),
    ])
    .options(Canvas::builder().view_box([1_000_000_005., -1., 100., 50.]));
    let chart = Chart::builder(Plot::canvas(plot)).build().unwrap();
    let mut eval = canvas_evaluator(&chart);
    for scale in [0.5, 2.] {
        let evaluated = eval.evaluate(&host([100. * scale, 100. * scale])).unwrap();
        let plot = &evaluated.plots[0];
        let group = plot_group(&evaluated);
        assert_eq!(
            plot.coords
                .projection()
                .position([10. * scale, 30. * scale]),
            Some([1_000_000_015., 4.])
        );
        assert_eq!(group.origin, [plot.rect[0], plot.rect[1] + 25. * scale]);
        assert_eq!(rect_spans(&evaluated), [(10. * scale, 22. * scale)]);
        assert_eq!(
            symbol_positions(&evaluated),
            [(10. * scale, 5. * scale, 16. * scale * scale)]
        );
        assert_eq!(image_sizes(&evaluated), [(16. * scale, 6. * scale)]);
        let [SceneMark::Rect(rect), _, SceneMark::Text(text), _, SceneMark::Rule(rule), SceneMark::Path(path), SceneMark::Line(line)] =
            group.marks.as_slice()
        else {
            panic!("expected all canvas marks")
        };
        assert_eq!(rect.corner_radius.as_vec(1, None), [2. * scale]);
        assert_eq!(text.font_size.as_vec(1, None), [10. * scale]);
        assert_eq!(rule.stroke_width.as_vec(1, None), [2. * scale]);
        assert_eq!(line.stroke_width, 2. * scale);
        let transform = path.transform_vec()[0];
        assert_eq!(
            (transform.m11, transform.m31, transform.m32),
            (scale, 10. * scale, 5. * scale)
        );
    }
}

#[test]
fn canvas_uses_its_natural_size_until_the_host_constrains_it() {
    use avenger_style::HostInputs;
    let make = |options: CanvasBuilder| {
        let layer = CanvasLayer::symbol(cars(), SymbolMark::builder());
        Chart::builder(Plot::canvas(CanvasPlot::new([layer]).options(options)))
            .build()
            .unwrap()
    };
    let bare = canvas_evaluator(&make(Canvas::builder()))
        .evaluate(&HostInputs::default())
        .unwrap();
    assert_eq!(bare.plots[0].rect[2..], [200., 200.]);
    let mut eval = canvas_evaluator(&make(Canvas::builder().view_box([320., 180.])));
    for (width, height, want) in [
        (None, None, [320., 180.]),
        (Some(640.), None, [640., 360.]),
        (None, Some(90.), [160., 90.]),
        (None, None, [320., 180.]), // A height-only resize leaves the natural width intact.
        (Some(300.), Some(300.), [300., 300.]),
    ] {
        let got = eval
            .evaluate(&HostInputs {
                width,
                height,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(got.plots[0].rect[2..], want);
    }
}

#[test]
fn a_canvas_preference_wins_over_the_view_box_when_one_side_is_free() {
    use avenger_style::HostInputs;
    let plot = || {
        Plot::canvas(
            CanvasPlot::new([CanvasLayer::symbol(cars(), SymbolMark::builder())])
                .options(Canvas::builder().view_box([240., 100.])),
        )
    };
    for (plot, width, height, want) in [
        (plot().preferred_height(50.), None, None, [120., 50.]),
        (plot().preferred_width(120.), None, None, [120., 50.]),
        (
            plot().preferred_height(180.),
            Some(600.),
            None,
            [600., 180.],
        ),
        (plot().preferred_width(160.), None, Some(300.), [160., 300.]),
        (plot().preferred_width(160.), Some(600.), None, [600., 250.]),
        (
            plot().preferred_height(180.),
            None,
            Some(300.),
            [720., 300.],
        ),
    ] {
        let chart = Chart::builder(plot).build().unwrap();
        let got = canvas_evaluator(&chart)
            .evaluate(&HostInputs {
                width,
                height,
                ..Default::default()
            })
            .unwrap();
        let size = &got.plots[0].rect[2..];
        assert!(
            (size[0] - want[0]).abs() < 0.001 && (size[1] - want[1]).abs() < 0.001,
            "{size:?} vs {want:?}"
        );
    }
    // Clearing the inline preference restores the view box ratio.
    let chart = Chart::builder(plot().preferred_height(180.))
        .build()
        .unwrap();
    let mut eval = ChartEvaluator::new(
        chart,
        cascade_with("chart {padding:0} plot-area {contain-intrinsic-height:none !important}"),
        engine(),
        Registry::new(),
    )
    .unwrap();
    let out = eval
        .evaluate(&HostInputs {
            width: Some(600.),
            ..Default::default()
        })
        .unwrap();
    assert!((out.plots[0].rect[3] - 250.).abs() < 0.001);
}

#[test]
fn canvas_clips_the_stroke_at_the_fitted_edge_at_each_device_scale() {
    let edge = CanvasLayer::rule(
        cars().slice(0, 1),
        RuleMark::builder()
            .y(Encoding::direct_value(0.))
            .stroke(Encoding::direct_value("#ff0000"))
            .stroke_width(8.),
    );
    let chart = Chart::builder(Plot::canvas(
        CanvasPlot::new([edge]).options(Canvas::builder().view_box([100., 50.])),
    ))
    .build()
    .unwrap();
    let frame = canvas_evaluator(&chart)
        .evaluate(&host([100., 100.]))
        .unwrap();
    let svg = avenger_svg::SvgRenderer::new()
        .render_scene_graph(&frame.scene, &engine())
        .unwrap();
    for scale in [1, 2] {
        let image = avenger_render_fixtures::raster::svg_to_png(&svg, scale as f32);
        let pixel = |y| image.get_pixel(50 * scale, y * scale).0;
        assert_eq!(pixel(24), pixel(10));
        assert_eq!(pixel(26), [255, 0, 0, 255]);
    }
}

#[test]
fn a_canvas_without_a_view_box_keeps_css_pixel_geometry() {
    let box_mark = CanvasLayer::rect(
        cars().slice(0, 1),
        CanvasRectMark::builder()
            .x(Encoding::direct_value(1.))
            .y(Encoding::direct_value(1.))
            .width(12.)
            .height(12.),
    );
    let chart = Chart::builder(Plot::canvas([box_mark]).width(14.).height(14.))
        .build()
        .unwrap();
    let mut eval = canvas_evaluator(&chart);
    for width in [120., 300.] {
        let frame = eval.evaluate(&host([width, 80.])).unwrap();
        assert_eq!(frame.plots[0].rect[2..], [14., 14.]);
        assert_eq!(rect_spans(&frame), [(1., 13.)]);
    }
}

#[test]
fn an_unanchored_canvas_path_starts_at_logical_zero() {
    let path = CanvasLayer::path(
        cars().slice(0, 1),
        PathMark::new(Encoding::direct_value("M10,20L50,50")),
    );
    let plot = CanvasPlot::new([path]).options(Canvas::builder().view_box([10., 20., 100., 50.]));
    let chart = Chart::builder(Plot::canvas(plot)).build().unwrap();
    let frame = canvas_evaluator(&chart)
        .evaluate(&host([200., 100.]))
        .unwrap();
    let SceneMark::Path(path) = &plot_group(&frame).marks[0] else {
        panic!()
    };
    let transform = path.transform_vec()[0];
    assert_eq!(
        (transform.m11, transform.m31, transform.m32),
        (2., -20., -40.)
    );
}

#[test]
fn a_missing_canvas_position_breaks_a_line_and_skips_a_rectangle() {
    let y: ArrayRef = Arc::new(arrow::array::Float64Array::from(vec![
        Some(1.),
        None,
        Some(3.),
    ]));
    let table = RecordBatch::try_from_iter([("x", numbers(&[1., 2., 3.])), ("y", y)]).unwrap();
    let line = CanvasLayer::line(
        table.clone(),
        LineMark::builder()
            .x(Encoding::direct_field("x"))
            .y(Encoding::direct_field("y")),
    );
    let rect = CanvasLayer::rect(
        table,
        CanvasRectMark::builder()
            .x(Encoding::direct_field("x"))
            .width(Encoding::direct_field("y")),
    );
    let chart = Chart::builder(Plot::canvas([line, rect])).build().unwrap();
    let frame = canvas_evaluator(&chart)
        .evaluate(&host([100., 100.]))
        .unwrap();
    let SceneMark::Line(line) = &plot_group(&frame).marks[0] else {
        panic!()
    };
    assert_eq!(line.defined.as_vec(3, None), [true, false, true]);
    assert_eq!(rect_spans(&frame), [(1., 2.), (3., 6.)]);
}
