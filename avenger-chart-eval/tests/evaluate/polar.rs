//! Polar plots: pies and donuts, rose and radial bar charts, radar charts, sunbursts with curved
//! texts, half circles, the fit of the outer radius to labels outside the circle, plots that share
//! a scale, and the coordinates of polar plots.

use std::sync::Arc;

use arrow::array::{ArrayRef, RecordBatch, StringArray};
use avenger_chart::prelude::*;
use avenger_chart_eval::{EvaluatedChart, Layout, PreparedChart, Registry, UpdateOptions};
use avenger_scenegraph::marks::{arc::SceneArcMark, mark::SceneMark};

use crate::support::*;

/// The arc marks of the scene, in the order that they draw.
fn arcs(evaluated: &EvaluatedChart) -> Vec<&SceneArcMark> {
    fn walk<'a>(marks: &'a [SceneMark], out: &mut Vec<&'a SceneArcMark>) {
        for mark in marks {
            match mark {
                SceneMark::Arc(arc) => out.push(arc),
                SceneMark::Group(group) => walk(&group.marks, out),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(&evaluated.scene.marks, &mut out);
    out
}

/// The largest outer radius of the arcs of `arc`.
fn outer_radius(arc: &SceneArcMark) -> f32 {
    (arc.outer_radius.as_vec(arc.len as usize, None).into_iter()).fold(0.0, f32::max)
}

#[test]
fn a_pie_spans_the_radius_of_its_plot() {
    let wedges = PolarLayer::rect(
        slices(),
        PolarRectMark::builder()
            .theta("start")
            .theta2("end")
            .color("category"),
    );
    let chart = Chart::builder(Plot::polar([wedges])).build().unwrap();
    render_both(&chart, "polar-pie");

    // The pie fills the shorter side of its plot.
    let evaluated = evaluate(&chart, [320.0, 240.0]);
    let plot = evaluated.plots[0].rect;
    let radius = outer_radius(arcs(&evaluated)[0]);
    assert!(
        (radius - plot[2].min(plot[3]) / 2.0).abs() < 1.0,
        "{radius} {plot:?}"
    );
}

#[test]
fn labels_outside_a_donut_shrink_its_circle() {
    let donut = |labels: bool| {
        let wedges = PolarLayer::rect(
            slices(),
            PolarRectMark::builder()
                .inset(1.0)
                .theta("start")
                .theta2("end")
                .color("category"),
        );
        let texts = PolarLayer::text(
            slices(),
            PolarTextMark::new("category")
                .theta("middle")
                .radius(Encoding::direct_value(1.0)),
        );
        let layers = match labels {
            true => vec![wedges, texts],
            false => vec![wedges],
        };
        let plot = PolarPlot::new(layers).options(Polar::builder().inner_radius(0.5));
        Chart::builder(Plot::polar(plot)).build().unwrap()
    };
    render_both(&donut(true), "polar-donut-labels");

    let plain = evaluate(&donut(false), [320.0, 240.0]);
    let labeled = evaluate(&donut(true), [320.0, 240.0]);
    let [plain, labeled] = [&plain, &labeled].map(|evaluated| outer_radius(arcs(evaluated)[0]));
    assert!(labeled < plain - 5.0, "{labeled} {plain}");
}

#[test]
fn a_rose_chart_draws_its_theta_axis_around_the_rim() {
    let bars = PolarLayer::bar(
        categories(),
        PolarBarMark::builder()
            .theta(
                Encoding::scaled_field("category")
                    .scale(Scale::band(BandScale::builder().padding_inner(0.1)))
                    .axis(Axis::builder()),
            )
            .radius(Encoding::scaled_field("amount").scale(Scale::builder().zero(true)))
            .color("category"),
    );
    let chart = Chart::builder(Plot::polar([bars])).build().unwrap();
    render_both(&chart, "polar-rose");

    // Each category labels its spoke once, and the first wedge centers on the start angle.
    let evaluated = evaluate(&chart, [320.0, 240.0]);
    for category in ["A", "B", "C", "D", "E", "F"] {
        let count = (scene_texts(&evaluated.scene.marks).iter())
            .filter(|text| *text == category)
            .count();
        assert_eq!(count, 2, "{category}: one label and one legend entry");
    }
    let wedges = arcs(&evaluated)[0];
    let [start, end] =
        [&wedges.start_angle, &wedges.end_angle].map(|angles| angles.as_vec(6, None));
    assert!(
        ((start[0] + end[0]) / 2.0).abs() < 1e-3,
        "{} {}",
        start[0],
        end[0]
    );
}

#[test]
fn a_held_layout_keeps_the_circle_of_a_polar_plot() {
    // A rose chart of the categories, whose names label the rim, without a legend.
    let rose = |names: [&str; 6]| {
        let table = RecordBatch::try_from_iter([
            (
                "category",
                Arc::new(StringArray::from(names.to_vec())) as ArrayRef,
            ),
            (
                "amount",
                categories().column_by_name("amount").unwrap().clone(),
            ),
        ])
        .unwrap();
        let bars = PolarLayer::bar(
            table,
            PolarBarMark::builder()
                .theta(
                    Encoding::scaled_field("category")
                        .scale(Scale::band(BandScale::builder().padding_inner(0.1)))
                        .axis(Axis::builder()),
                )
                .radius(Encoding::scaled_field("amount").scale(Scale::builder().zero(true))),
        );
        Chart::builder(Plot::polar([bars])).build().unwrap()
    };
    let long = rose([
        "Alpha category",
        "Bravo category",
        "Charlie category",
        "Delta category",
        "Echo category",
        "Foxtrot category",
    ]);
    let short = rose(["A", "B", "C", "D", "E", "F"]);
    let radius = |evaluated: &EvaluatedChart| outer_radius(arcs(evaluated)[0]);
    let long_radius = radius(&evaluate(&long, [320.0, 240.0]));
    let short_radius = radius(&evaluate(&short, [320.0, 240.0]));
    assert!(
        short_radius > long_radius + 10.0,
        "{short_radius} {long_radius}"
    );

    // The short names of an update keep the room of the long names, so the circle stays.
    let updated = |options: &UpdateOptions| {
        let mut evaluator = evaluator(&long);
        evaluator.evaluate(&host([320.0, 240.0])).unwrap();
        let prepared = PreparedChart::new(short.clone(), &engine(), &Registry::new()).unwrap();
        evaluator.install(prepared, options).unwrap();
        radius(&evaluator.evaluate(&host([320.0, 240.0])).unwrap())
    };
    // The fit of a circle settles within a hundredth of a pixel, so the circle stays within that.
    let held = updated(&UpdateOptions::new());
    assert!((held - long_radius).abs() < 0.05, "{held} {long_radius}");
    assert_eq!(
        updated(&UpdateOptions::new().layout(Layout::Refit)),
        short_radius
    );
}

#[test]
fn a_radial_bar_chart_runs_its_bars_around_part_of_the_circle() {
    let bars = PolarLayer::bar(
        categories(),
        PolarBarMark::builder()
            .orient(Orient::Horizontal)
            .radius(
                Encoding::scaled_field("category")
                    .scale(Scale::band(BandScale::builder().padding_inner(0.2)))
                    .axis(Axis::builder()),
            )
            .theta(
                Encoding::scaled_field("amount")
                    .scale(Scale::builder().zero(true))
                    .axis(Axis::builder()),
            ),
    );
    let plot = PolarPlot::new([bars]).options(Polar::builder().end_angle(270.0).inner_radius(0.2));
    let chart = Chart::builder(Plot::polar(plot)).build().unwrap();
    render_both(&chart, "polar-radial-bars");

    // Each bar starts at the start angle.
    let evaluated = evaluate(&chart, [320.0, 240.0]);
    let bars = arcs(&evaluated)[0];
    for angle in bars.start_angle.as_vec(6, None) {
        assert!(angle.abs() < 1e-3, "{angle}");
    }
}

#[test]
fn a_radar_chart_draws_straight_edges_and_a_web_of_polygons() {
    let theta = || {
        Encoding::scaled_field("skill")
            .scale(Scale::point(PointScale::builder()))
            .axis(Axis::builder().route(Route::Canvas))
    };
    let radius = || {
        Encoding::scaled_field("value")
            .scale(Scale::builder().explicit([0.0, 5.0]))
            .axis(Axis::builder().route(Route::Canvas).value_count(5.0))
    };
    let areas = PolarLayer::area(
        skills(),
        PolarAreaMark::builder()
            .route(Route::Canvas)
            .theta(theta())
            .radius(radius())
            .color("unit")
            .order("step")
            .fill_opacity(0.25),
    );
    let lines = PolarLayer::line(
        skills(),
        PolarLineMark::builder()
            .route(Route::Canvas)
            .theta(theta())
            .radius(radius())
            .color("unit")
            .order("step"),
    );
    let points = PolarLayer::symbol(
        skills(),
        PolarSymbolMark::builder()
            .theta(theta())
            .radius(radius())
            .color("unit"),
    );
    let chart = Chart::builder(Plot::polar([areas, lines, points]))
        .build()
        .unwrap();
    render_both(&chart, "polar-radar");
}

#[test]
fn a_sunburst_curves_the_names_of_its_rings() {
    let nodes = PolarLayer::rect(
        hierarchy(),
        PolarRectMark::builder()
            .inset(0.5)
            .theta("start")
            .theta2("end")
            .radius(Encoding::direct_field("inner"))
            .radius2(Encoding::direct_field("outer"))
            .color("parent"),
    );
    let names = PolarLayer::text(
        hierarchy(),
        PolarTextMark::new("name")
            .text_orient(PolarTextOrient::Tangential)
            .radius_side(RadiusSide::Middle)
            .theta("middle")
            .radius(Encoding::direct_field("ring"))
            .size(10.0),
    );
    let chart = Chart::builder(Plot::polar([nodes, names])).build().unwrap();
    render_both(&chart, "polar-sunburst");

    // The names follow paths along their rings.
    let evaluated = evaluate(&chart, [320.0, 240.0]);
    let curved = (evaluated.scene.marks.iter())
        .filter_map(|mark| match mark {
            SceneMark::Group(group) => Some(&group.marks),
            _ => None,
        })
        .flatten()
        .any(|mark| matches!(mark, SceneMark::Text(text) if text.text_path.is_some()));
    assert!(curved);
}

/// The angles of the text marks of the scene, in degrees, one for each text.
fn text_angles(evaluated: &EvaluatedChart) -> Vec<f32> {
    fn walk(marks: &[SceneMark], out: &mut Vec<f32>) {
        for mark in marks {
            match mark {
                SceneMark::Text(text) => out.extend(text.angle.as_vec(text.len as usize, None)),
                SceneMark::Group(group) => walk(&group.marks, out),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(&evaluated.scene.marks, &mut out);
    out
}

/// A polar text turns by its `angle` channel, which a polar text without an `orient` takes, and a
/// radial text turns along its spoke.
#[test]
fn a_polar_text_turns_by_its_angle() {
    let chart = |text: PolarTextMarkBuilder| {
        let texts = PolarLayer::text(categories(), text.theta("category").radius(0.5));
        Chart::builder(Plot::polar([texts])).build().unwrap()
    };
    let turned = evaluate(
        &chart(PolarTextMark::new("category").angle(Encoding::direct_value(30.0))),
        [320.0, 240.0],
    );
    let angles = text_angles(&turned);
    assert_eq!(angles.len(), 6, "{angles:?}");
    assert!(angles.iter().all(|angle| *angle == 30.0), "{angles:?}");
    let flat = evaluate(&chart(PolarTextMark::new("category")), [320.0, 240.0]);
    assert!(text_angles(&flat).iter().all(|angle| *angle == 0.0));
    let radial = evaluate(
        &chart(PolarTextMark::new("category").text_orient(PolarTextOrient::Radial)),
        [320.0, 240.0],
    );
    assert_ne!(text_angles(&radial), text_angles(&flat));
}

#[test]
fn a_half_circle_keeps_the_shape_of_its_box() {
    let band = PolarLayer::rect(
        slices(),
        PolarRectMark::builder()
            .theta("start")
            .theta2("end")
            .color("category"),
    );
    // The needle points at 0.62 on the scale of the band's angles, from the center to the rim.
    let needle = PolarLayer::rule(
        slices().slice(0, 1),
        PolarRuleMark::builder()
            .theta(0.62)
            .radius(Encoding::direct_value(0.0))
            .radius2(Encoding::direct_value(1.0))
            .stroke_width(3.0),
    );
    let plot = PolarPlot::new([band, needle]).options(
        Polar::builder()
            .start_angle(-90.0)
            .end_angle(90.0)
            .inner_radius(0.6),
    );
    let chart = Chart::builder(Plot::polar(plot)).build().unwrap();
    render_both(&chart, "polar-half");

    // The plot is twice as wide as it is tall.
    let evaluated = evaluate(&chart, [640.0, 360.0]);
    let [_, _, width, height] = evaluated.plots[0].rect;
    assert!((width / height - 2.0).abs() < 0.01, "{width} {height}");
}

#[test]
fn pies_that_share_theta_take_one_outer_radius() {
    let pie = |labels: bool| {
        let wedges = PolarLayer::rect(
            slices(),
            PolarRectMark::builder()
                .theta("start")
                .theta2("end")
                .color("category"),
        );
        let texts = PolarLayer::text(
            slices(),
            PolarTextMark::new("category")
                .theta("middle")
                .radius(Encoding::direct_value(1.0)),
        );
        let layers = match labels {
            true => vec![wedges, texts],
            false => vec![wedges],
        };
        Plot::polar(layers)
    };
    let chart = Chart::builder(
        Concat::new(Direction::Row)
            .resolve(Resolve::builder().theta(Sharing::Shared))
            .children([pie(true), pie(false)]),
    )
    .build()
    .unwrap();
    render(&chart, [640.0, 300.0], "polar-shared-pies");

    let evaluated = evaluate(&chart, [640.0, 300.0]);
    let arcs = arcs(&evaluated);
    assert_eq!(arcs.len(), 2);
    assert!((outer_radius(arcs[0]) - outer_radius(arcs[1])).abs() < 1e-3);
}

#[test]
fn the_coordinates_of_a_polar_plot_map_angles_and_radii_to_pixels() {
    let points = PolarLayer::symbol(
        slices(),
        PolarSymbolMark::builder().theta("middle").radius("amount"),
    );
    let chart = Chart::builder(Plot::polar([points])).build().unwrap();
    let evaluated = evaluate(&chart, [320.0, 240.0]);
    let coords = &evaluated.plots[0].coords;
    let table = slices();
    let [x, y] = coords
        .pixels([
            table.column_by_name("middle").unwrap(),
            table.column_by_name("amount").unwrap(),
        ])
        .unwrap();
    let symbols = symbol_positions(&evaluated);
    for (row, (symbol_x, symbol_y, _)) in symbols.iter().enumerate() {
        assert!((x.value(row) - symbol_x).abs() < 1e-3, "{row}");
        assert!((y.value(row) - symbol_y).abs() < 1e-3, "{row}");
    }
}
