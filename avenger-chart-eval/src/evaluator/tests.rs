//! The installation of a new chart, which keeps the computed styles of an equal style tree.

use std::sync::Arc;

use arrow::array::{ArrayRef, Float64Array, RecordBatch, StringArray};
use avenger_chart::prelude::*;
use avenger_style::{Cascade, Env, HostInputs, ParseOptions, Sheet, SourceId, StyleTable};
use avenger_typst_label::LabelEngine;

use super::{ChartEvaluator, PreparedChart};
use crate::{Registry, UpdateOptions};

fn engine() -> LabelEngine {
    avenger_typst_label::bundled_label_engine()
        .with_number_formatting(Arc::new(
            avenger_format_number_d3::D3NumberFormatProvider::new(),
        ))
        .with_datetime_formatting(Arc::new(
            avenger_format_datetime_d3::D3DateTimeFormatProvider::new(),
        ))
}

fn cascade() -> Arc<Cascade> {
    cascade_with("")
}

fn cascade_with(css: &str) -> Arc<Cascade> {
    let mut no_files = |url: &str, _: Option<&str>| Err(format!("no file `{url}`"));
    let options = ParseOptions {
        allow_import: true,
        ..Default::default()
    };
    let (sheet, diagnostics) = Sheet::load(
        &format!("@import 'std:base.css'; {css}"),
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

/// A scatter plot of `x` and `y` colored by `group`.
fn scatter(x: &[f64]) -> Chart {
    let table = RecordBatch::try_from_iter([
        ("x", Arc::new(Float64Array::from(x.to_vec())) as ArrayRef),
        ("y", Arc::new(Float64Array::from(x.to_vec()))),
        (
            "group",
            Arc::new(StringArray::from_iter_values(
                (0..x.len()).map(|row| ["a", "b"][row % 2]),
            )),
        ),
    ])
    .unwrap();
    let symbols = CartesianLayer::symbol(table, SymbolMark::builder().x("x").y("y").color("group"));
    Chart::builder(Plot::cartesian([symbols])).build().unwrap()
}

#[test]
fn an_update_of_the_data_keeps_the_computed_styles_of_an_equal_tree() {
    let mut evaluator = ChartEvaluator::new(
        scatter(&[1.0, 2.0, 3.0]),
        cascade(),
        engine(),
        Registry::new(),
    )
    .unwrap();
    let host = HostInputs::sized(320.0, 240.0);
    evaluator.evaluate(&host).unwrap();
    let prepared =
        PreparedChart::new(scatter(&[4.0, 5.0, 6.0, 7.0]), &engine(), &Registry::new()).unwrap();
    evaluator.install(prepared, &UpdateOptions::new()).unwrap();
    assert!(evaluator.styles.is_some());
    assert!(evaluator.prepared.is_none());
    evaluator.evaluate(&host).unwrap();

    // A chart with another tree, here without a color legend, computes its styles again.
    let table = RecordBatch::try_from_iter([(
        "x",
        Arc::new(Float64Array::from(vec![1.0, 2.0])) as ArrayRef,
    )])
    .unwrap();
    let symbols = CartesianLayer::symbol(table, SymbolMark::builder().x("x").y("x"));
    let other = Chart::builder(Plot::cartesian([symbols])).build().unwrap();
    let prepared = PreparedChart::new(other, &engine(), &Registry::new()).unwrap();
    evaluator.install(prepared, &UpdateOptions::new()).unwrap();
    assert!(evaluator.styles.is_none());
    evaluator.evaluate(&host).unwrap();
}

// Give an ordinary shared concat two physical frames without changing the
// rules for user charts. Preferred widths become the solved plot widths.
fn separate_frames(chart: &Chart) -> avenger_chart::resolve::Resolved<'_> {
    use avenger_chart::resolve::Alignment;
    let mut resolved = chart.resolve();
    resolved.matches.tracks.clear();
    resolved.matches.owners.clear();
    for group in &mut resolved.scales {
        if matches!(group.channel, Channel::X | Channel::Y) {
            group.alignments = resolved
                .tree
                .plots
                .iter()
                .enumerate()
                .map(|(plot, p)| Alignment {
                    owner: p.path.clone(),
                    plots: vec![plot],
                })
                .collect();
        }
    }
    resolved
}

fn shared_x(widths: [f32; 2], scale: ScaleBuilder) -> ChartEvaluator {
    let rows = RecordBatch::try_from_iter([(
        "x",
        Arc::new(Float64Array::from(vec![0., 50., 100.])) as ArrayRef,
    )])
    .unwrap();
    let plots = widths.map(|width| {
        let symbols = CartesianLayer::symbol(
            rows.clone(),
            SymbolMark::builder()
                .x(Encoding::scaled_field("x").scale(scale.clone()))
                .shape(Encoding::direct_value("square"))
                .size(900.)
                .stroke_width(0.),
        );
        Plot::cartesian([symbols.clone(), symbols])
            .preferred_width(width)
            .max_width(width)
    });
    let chart = Chart::builder(
        Concat::new(Direction::Row)
            .resolve(Resolve::builder().x(Sharing::Shared))
            .children(plots),
    )
    .build()
    .unwrap();
    ChartEvaluator::new(chart, cascade(), engine(), Registry::new()).unwrap()
}

#[test]
fn a_shared_domain_maps_and_inverts_each_plots_own_pixels() {
    for widths in [[370., 320.], [320., 370.]] {
        let mut eval = shared_x(widths, Scale::explicit([0., 100.]));
        let out = eval
            .evaluate_with(&HostInputs::default(), separate_frames)
            .unwrap();
        for (plot, width) in out.plots.iter().zip(widths) {
            assert_eq!(plot.rect[2], width);
            for coords in std::iter::once(&plot.coords).chain(plot.layers.iter().map(|l| &l.coords))
            {
                let scale = coords.scale(0).unwrap();
                assert_eq!(scale.numeric_interval_range().unwrap(), (0., width as f64));
                for value in [0., 50., 100.] {
                    let pixel = value * width as f64 / 100.;
                    assert_eq!(scale.invert_scalar(pixel).unwrap(), value);
                }
            }
        }
        assert_eq!(eval.scales().len(), 1);
    }
}

#[test]
fn navigation_uses_the_initiating_range_and_saves_one_domain() {
    let mut eval = shared_x([370., 320.], Scale::explicit([0., 100.]));
    let host = HostInputs::default();
    eval.evaluate_with(&host, separate_frames).unwrap();
    let right = eval.scale_view_mut(1, Channel::X).unwrap();
    assert_eq!(right.invert_scalar(160.).unwrap(), 50.);
    *right = right.clone().with_domain_interval((10., 90.));
    let left = eval.scale_view_mut(0, Channel::X).unwrap();
    assert_eq!(left.invert_scalar(185.).unwrap(), 50.);
    *left = left.clone().with_domain_interval((20., 80.));
    assert_eq!(
        eval.scale_view(1, Channel::X)
            .unwrap()
            .invert_scalar(80.)
            .unwrap(),
        35.
    );
    let saved = eval.scale_views();
    assert_eq!(saved.len(), 1);
    eval.clear_scale_views();
    eval.evaluate_with(&host, separate_frames).unwrap();
    assert!(eval.set_scale_view(&saved[0].0, saved[0].1.clone()));
    let out = eval
        .evaluate_with(&HostInputs::sized(500., 200.), separate_frames)
        .unwrap();
    for plot in &out.plots {
        let x = plot.coords.scale(0).unwrap();
        assert_eq!(x.numeric_interval_domain().unwrap(), (20., 80.));
        assert_eq!(
            x.numeric_interval_range().unwrap(),
            (0., plot.rect[2] as f64)
        );
    }
    eval.clear_scale_view(1, Channel::X);
    assert!(!eval.shows_views());
    assert_eq!(
        eval.scales()[0].scale.numeric_interval_domain().unwrap(),
        (0., 100.)
    );
}

#[test]
fn the_shortest_usable_span_fits_marks_and_axes_after_resize() {
    let chart = || shared_x([370., 320.], Scale::builder().zero(false).enabled(false));
    let mut eval = chart();
    for width in [820., 400., 820.] {
        let host = HostInputs::sized(width, 240.);
        let out = eval.evaluate_with(&host, separate_frames).unwrap();
        let fresh = chart().evaluate_with(&host, separate_frames).unwrap();
        let group = eval.plot_group(0, Channel::X).unwrap();
        let prepared = eval.prepared.as_ref().unwrap();
        let fitting = &prepared.positions[group].as_ref().unwrap().fitting;
        let shortest = out
            .plots
            .iter()
            .map(|p| p.rect[2])
            .reduce(f32::min)
            .unwrap();
        let expected = fitting.at_pixels(shortest).unwrap().scale;
        assert!(expected.numeric_interval_domain().unwrap().0 < 0.);
        for (index, plot) in out.plots.iter().enumerate() {
            let x = plot.coords.scale(0).unwrap();
            assert_eq!(x.domain(), expected.domain());
            assert_eq!(
                eval.home_scale(index, Channel::X).unwrap().domain(),
                x.domain()
            );
            assert_eq!(
                x.domain(),
                fresh.plots[index].coords.scale(0).unwrap().domain()
            );
        }
        assert_eq!(prepared.guides.axes.len(), 2);
        if out.plots[0].rect[2] != out.plots[1].rect[2] {
            for axis in &prepared.guides.axes {
                assert_eq!(axis.view.as_ref(), Some(expected.domain()));
            }
        }
        assert!(eval.scale_views().is_empty());
        let revision = eval.revision;
        eval.evaluate_with(&host, separate_frames).unwrap();
        assert_eq!(
            eval.revision, revision,
            "stable axes should keep their measurements"
        );
    }
}

#[test]
fn a_missing_or_collapsed_member_does_not_choose_the_fit() {
    let mut eval = shared_x([370., 320.], Scale::builder().zero(false).enabled(false));
    eval.evaluate_with(&HostInputs::default(), separate_frames)
        .unwrap();
    let mut resolved = separate_frames(&eval.chart);
    let group = eval.plot_group(0, Channel::X).unwrap();
    let prepared = eval.prepared.as_ref().unwrap();
    let fitting = &prepared.positions[group].as_ref().unwrap().fitting;
    let expected = fitting.at_pixels(320.).unwrap().scale;
    let visible = Some([320., 100.]);
    for sizes in [[None, visible], [visible, Some([0., 100.])]] {
        let mut warnings = vec![];
        let scales = super::positions::cartesian(
            &resolved,
            prepared,
            &eval.kinds,
            &sizes,
            &eval.state.views,
            &mut warnings,
        )
        .unwrap();
        let fit = scales[group].as_ref().unwrap();
        assert_eq!(fit.common.domain(), expected.domain());
        assert!(warnings.is_empty());
        if sizes[0].is_some() {
            assert_eq!(fit.at(1).numeric_interval_range().unwrap(), (0., 0.));
        }
    }
    for sizes in [[Some([0., 100.]); 2], [visible, Some([10., 100.])]] {
        let mut warnings = vec![];
        let scales = super::positions::cartesian(
            &resolved,
            prepared,
            &eval.kinds,
            &sizes,
            &eval.state.views,
            &mut warnings,
        )
        .unwrap();
        assert_eq!(warnings.len(), 1);
        let fit = scales[group].as_ref().unwrap();
        assert_eq!(fit.at(0).domain(), fit.at(1).domain());
    }

    // The physically wider plot has fewer usable pixels after its inset.
    let mut wider = resolved.tree.plots[0].plot.clone();
    let Some(avenger_chart::proto::plot::Coord::Cartesian(cartesian)) = &mut wider.coord else {
        unreachable!()
    };
    cartesian.options.get_or_insert_default().inset_x = Some(35.);
    resolved.tree.plots[0].plot = &wider;
    let fits = super::positions::cartesian(
        &resolved,
        prepared,
        &eval.kinds,
        &[Some([370., 100.]), visible],
        &eval.state.views,
        &mut vec![],
    )
    .unwrap();
    let fit = fits[group].as_ref().unwrap();
    assert_eq!(fit.at(0).numeric_interval_range().unwrap(), (35., 335.));
    assert_eq!(
        fit.at(1).domain(),
        fitting.at_pixels(300.).unwrap().scale.domain()
    );
}

#[test]
fn shared_categories_keep_their_order_at_both_lengths() {
    for scale in [
        Scale::band(BandScale::builder()),
        Scale::point(PointScale::builder()),
    ] {
        let mut eval = shared_x([120., 60.], scale);
        let out = eval
            .evaluate_with(&HostInputs::default(), separate_frames)
            .unwrap();
        let first = out.plots[0].coords.scale(0).unwrap();
        let second = out.plots[1].coords.scale(0).unwrap();
        assert_eq!(first.domain(), second.domain());
        let padding =
            |s: &avenger_scales::scales::ConfiguredScale| s.option_f64("clip_padding_lower", 0.);
        assert_eq!(
            padding(&eval.home_scale(0, Channel::X).unwrap()),
            padding(first)
        );
        if first.scale_impl.scale_type() == "band" {
            assert!(
                padding(second) > padding(first),
                "expected padding on the narrower bands"
            );
        }
        assert_eq!(first.numeric_interval_range().unwrap(), (0., 120.));
        assert_eq!(second.numeric_interval_range().unwrap(), (0., 60.));
        assert_eq!(
            first.invert_category(60.).unwrap(),
            second.invert_category(30.).unwrap()
        );
    }
}

#[test]
fn a_reversed_y_family_maps_both_ends_of_each_bar_inside_the_inset() {
    let rows = RecordBatch::try_from_iter([
        ("lo", Arc::new(Float64Array::from(vec![0.])) as ArrayRef),
        ("hi", Arc::new(Float64Array::from(vec![100.])) as ArrayRef),
    ])
    .unwrap();
    let plots = [270., 180.].map(|height| {
        let y = Encoding::scaled_field("lo")
            .scale(Scale::explicit([0., 100.]).family("heights").reverse(true));
        let layer = CartesianLayer::bar(rows.clone(), BarMark::builder().y(y).y2("hi"));
        Plot::cartesian(CartesianPlot::new([layer]).options(Cartesian::builder().inset_y(10.)))
            .preferred_height(height)
            .max_height(height)
    });
    let chart = Chart::builder(Concat::new(Direction::Column).children(plots))
        .build()
        .unwrap();
    let mut eval = ChartEvaluator::new(chart, cascade(), engine(), Registry::new()).unwrap();
    let out = eval
        .evaluate_with(&HostInputs::default(), separate_frames)
        .unwrap();
    assert_eq!(eval.scales().len(), 1);
    let resolved = separate_frames(&eval.chart);
    for (index, height) in [270., 180.].into_iter().enumerate() {
        let layers = super::layer_scales(
            &resolved,
            index,
            &eval.fitted,
            &eval.prepared.as_ref().unwrap().scales,
        );
        assert!(std::ptr::eq(layers[&Channel::Y], layers[&Channel::Y2]));
        let y = out.plots[index].coords.scale(1).unwrap();
        assert_eq!(y.numeric_interval_range().unwrap(), (10., height - 10.));
        assert_eq!(y.invert_scalar(height / 2.).unwrap(), 50.);
    }
}

#[test]
fn a_saved_domain_survives_a_hidden_layout() {
    use avenger_chart::proto::{Layout, LayoutItem};
    let table = RecordBatch::try_from_iter([(
        "x",
        Arc::new(Float64Array::from(vec![0., 100.])) as ArrayRef,
    )])
    .unwrap();
    let layer = CartesianLayer::symbol(table, SymbolMark::builder().x("x"));
    let pair = Concat::new(Direction::Row)
        .resolve(Resolve::builder().x(Sharing::Shared))
        .children([Plot::cartesian([layer.clone()]), Plot::cartesian([layer])]);
    let item = Node::concat(pair).item(LayoutItem::builder().classes(["pair"]));
    let chart = Chart::builder(Layout::builder().children([item]))
        .build()
        .unwrap();
    let styles = cascade_with("@container (width < 400px) { .pair {display:none} }");
    let mut eval = ChartEvaluator::new(chart, styles, engine(), Registry::new()).unwrap();
    let visible = HostInputs::sized(640., 240.);
    let hidden = HostInputs::sized(300., 240.);
    eval.evaluate(&visible).unwrap();
    let view = eval.scale_view_mut(1, Channel::X).unwrap();
    *view = view.clone().with_domain_interval((10., 90.));
    let (key, domain) = eval.scale_views().pop().unwrap();
    eval.evaluate(&hidden).unwrap();
    assert!(eval.scale_view_mut(0, Channel::X).is_none());
    assert_eq!(eval.scale_views().len(), 1);
    eval.clear_scale_views();
    assert!(eval.set_scale_view(&key, domain));
    eval.evaluate(&hidden).unwrap();
    let shown = eval.evaluate(&visible).unwrap();
    for plot in &shown.plots {
        assert_eq!(
            plot.coords
                .scale(0)
                .unwrap()
                .numeric_interval_domain()
                .unwrap(),
            (10., 90.)
        );
    }
}

#[test]
fn tooltip_evaluator_extracts_css_surface_skips_backdrop_and_keeps_plots_compact() {
    use avenger_chart::proto::{Layout, TextBox, TextSyntax};
    use avenger_scenegraph::marks::mark::SceneMark;

    let body = Chart::builder(Layout::builder().children([NodeBuilder::from(
        TextBox::new("Hello").syntax(TextSyntax::PlainLines),
    )]))
    .build()
    .unwrap();
    let styles = cascade_with(
        "tooltip { background: #123456; border: 2px solid #abcdef; border-radius: 9px; padding: 6px; }",
    );
    let mut eval =
        ChartEvaluator::new_tooltip(body, styles.clone(), engine(), Registry::new()).unwrap();
    let tip = eval
        .evaluate_tooltip(&HostInputs::default(), [300.0, 200.0])
        .unwrap();
    assert!((tip.fill[0] - 0x12 as f32 / 255.0).abs() < 0.01);
    assert!((tip.fill[1] - 0x34 as f32 / 255.0).abs() < 0.01);
    assert!((tip.fill[2] - 0x56 as f32 / 255.0).abs() < 0.01);
    assert!((tip.stroke_width - 2.0).abs() < 0.01);
    assert!((tip.corner_radius - 9.0).abs() < 0.01);
    // No duplicate root "background" rect mark inside the tooltip interior.
    assert!(!tip
        .marks
        .iter()
        .any(|m| matches!(m, SceneMark::Rect(r) if r.name == "background")));

    // Bare plot inside a tooltip stays compact (does not trigger standalone 300px height).
    let mut plot_eval = ChartEvaluator::new_tooltip(
        scatter(&[1.0, 2.0, 3.0]),
        cascade(),
        engine(),
        Registry::new(),
    )
    .unwrap();
    let plot_tip = plot_eval
        .evaluate_tooltip(&HostInputs::default(), [400.0, 300.0])
        .unwrap();
    assert!(plot_tip.size[1] < 200.0, "got {:?}", plot_tip.size);

    // Every emitted mark is strictly passive.
    fn assert_passive(marks: &[SceneMark]) {
        for mark in marks {
            match mark {
                SceneMark::Group(g) => {
                    assert_eq!(g.interactive, Some(false), "{}", g.name);
                    assert_passive(&g.marks);
                }
                SceneMark::Rect(m) => assert_eq!(m.interactive, Some(false)),
                SceneMark::Symbol(m) => assert_eq!(m.interactive, Some(false)),
                SceneMark::Path(m) => assert_eq!(m.interactive, Some(false)),
                SceneMark::Line(m) => assert_eq!(m.interactive, Some(false)),
                SceneMark::Rule(m) => assert_eq!(m.interactive, Some(false)),
                SceneMark::Text(m) => assert_eq!(m.interactive, Some(false)),
                _ => {}
            }
        }
    }
    assert_passive(&plot_tip.marks);
}

#[test]
fn tooltip_evaluator_constrains_and_clips_overflow() {
    use avenger_chart::proto::{Layout, TextBox, TextSyntax};
    use avenger_scenegraph::marks::{group::Clip, mark::SceneMark};

    let body = Chart::builder(
        Layout::builder().children([NodeBuilder::from(
            TextBox::new("A very long label that exceeds the tooltip width budget")
                .syntax(TextSyntax::PlainLines),
        )]),
    )
    .build()
    .unwrap();
    let mut eval = ChartEvaluator::new_tooltip(body, cascade(), engine(), Registry::new()).unwrap();
    let tip = eval
        .evaluate_tooltip(&HostInputs::default(), [60.0, 12.0])
        .unwrap();
    assert!(
        tip.size[0] <= 60.01 && tip.size[1] <= 12.01,
        "{:?}",
        tip.size
    );
    let Some(SceneMark::Group(clip)) = tip.marks.first() else {
        panic!("expected clipping group");
    };
    assert_eq!(clip.name, "tooltip_clip");
    assert!(
        matches!(clip.clip, Clip::Rect { width, height, .. } if width <= 60.01 && height <= 12.01)
    );
}
