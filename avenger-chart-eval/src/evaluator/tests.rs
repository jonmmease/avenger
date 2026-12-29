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

fn text_tooltip(text: &str, css: &str, budget: [f32; 2]) -> super::EvaluatedTooltip {
    use avenger_chart::proto::{Layout, TextBox, TextSyntax};
    let body = Chart::builder(Layout::builder().children([NodeBuilder::from(
        TextBox::new(text).syntax(TextSyntax::PlainLines),
    )]))
    .build()
    .unwrap();
    let styles = if css.is_empty() {
        cascade()
    } else {
        cascade_with(css)
    };
    let mut eval = ChartEvaluator::new_tooltip(body, styles, engine(), Registry::new()).unwrap();
    eval.evaluate_tooltip(&HostInputs::default(), budget)
        .unwrap()
}

fn assert_passive(marks: &[avenger_scenegraph::marks::mark::SceneMark]) {
    use avenger_scenegraph::marks::mark::SceneMark;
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

#[test]
fn tooltip_evaluator_extracts_css_surface_skips_backdrop_and_keeps_plots_compact() {
    use avenger_scenegraph::marks::mark::SceneMark;
    let tip = text_tooltip(
        "Hello",
        "tooltip { background: #123456; border: 2px solid #abcdef; border-radius: 9px; padding: 6px; }",
        [300.0, 200.0],
    );
    let expected = [0x12, 0x34, 0x56].map(|c| c as f32 / 255.0);
    assert!(tip.fill[..3]
        .iter()
        .zip(expected)
        .all(|(a, b)| (a - b).abs() < 0.01));
    assert!((tip.stroke_width - 2.0).abs() < 0.01 && (tip.corner_radius - 9.0).abs() < 0.01);
    assert!(!tip
        .marks
        .iter()
        .any(|m| matches!(m, SceneMark::Rect(r) if r.name == "background")));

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
    assert_passive(&plot_tip.marks);
}

#[test]
fn tooltip_evaluator_constrains_and_clips_overflow() {
    use avenger_scenegraph::marks::{group::Clip, mark::SceneMark};
    let tip = text_tooltip(
        "A very long label that exceeds the tooltip width budget",
        "",
        [60.0, 12.0],
    );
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

fn first_symbol(
    scene: &avenger_scenegraph::scene_graph::SceneGraph,
) -> avenger_scenegraph::marks::symbol::SceneSymbolMark {
    use avenger_scenegraph::marks::mark::SceneMark;
    fn walk(marks: &[SceneMark]) -> Option<avenger_scenegraph::marks::symbol::SceneSymbolMark> {
        for mark in marks {
            match mark {
                SceneMark::Symbol(sym) => return Some(sym.clone()),
                SceneMark::Group(group) => {
                    if let Some(found) = walk(&group.marks) {
                        return Some(found);
                    }
                }
                _ => {}
            }
        }
        None
    }
    walk(&scene.marks).expect("symbol mark")
}

#[test]
fn symbol_pan_zoom_reuses_base_buffers_and_guards_ineligible_scales() {
    let make_chart = |x_scale: Option<ScaleBuilder>, y_scale: Option<ScaleBuilder>| {
        let xs: Vec<f64> = (0..10).map(|i| 1.0 + i as f64 * 10.0).collect();
        let ys: Vec<f64> = (0..10).map(|i| 5.0 + i as f64 * 8.0).collect();
        let table = RecordBatch::try_from_iter([
            ("x", Arc::new(Float64Array::from(xs)) as ArrayRef),
            ("y", Arc::new(Float64Array::from(ys))),
        ])
        .unwrap();
        let x_enc = match x_scale {
            Some(s) => Encoding::scaled_field("x").scale(s),
            None => Encoding::scaled_field("x"),
        };
        let y_enc = match y_scale {
            Some(s) => Encoding::scaled_field("y").scale(s),
            None => Encoding::scaled_field("y"),
        };
        let sym = SymbolMark::builder().x(x_enc).y(y_enc);
        let layer = CartesianLayer::symbol(table, sym);
        Chart::builder(Plot::cartesian([layer])).build().unwrap()
    };

    let host = HostInputs::sized(400.0, 300.0);

    // 1. Linear pan/zoom reuses cached x/y buffers and matches fresh evaluation within 1e-3 px.
    let mut ev =
        ChartEvaluator::new(make_chart(None, None), cascade(), engine(), Registry::new()).unwrap();
    let initial = first_symbol(&ev.evaluate(&host).unwrap().scene);
    assert!(initial.x_adjustment.is_none() && initial.y_adjustment.is_none());

    {
        let xv = ev.scale_view_mut(0, Channel::X).unwrap();
        *xv = xv.clone().with_domain_interval((20.0, 70.0));
    }
    {
        let yv = ev.scale_view_mut(0, Channel::Y).unwrap();
        *yv = yv.clone().with_domain_interval((-10.0, 60.0));
    }
    let moved = first_symbol(&ev.evaluate(&host).unwrap().scene);
    assert!(moved.x_adjustment.is_some() && moved.y_adjustment.is_some());
    assert_eq!(moved.x, initial.x);
    assert_eq!(moved.y, initial.y);

    let mut fresh =
        ChartEvaluator::new(make_chart(None, None), cascade(), engine(), Registry::new()).unwrap();
    fresh.evaluate(&host).unwrap();
    {
        let xv = fresh.scale_view_mut(0, Channel::X).unwrap();
        *xv = xv.clone().with_domain_interval((20.0, 70.0));
    }
    {
        let yv = fresh.scale_view_mut(0, Channel::Y).unwrap();
        *yv = yv.clone().with_domain_interval((-10.0, 60.0));
    }
    let expected = first_symbol(&fresh.evaluate(&host).unwrap().scene);
    for (a, b) in moved.x_vec().iter().zip(expected.x_vec()) {
        assert!((a - b).abs() < 1e-3, "x mismatch: {a} vs {b}");
    }
    for (a, b) in moved.y_vec().iter().zip(expected.y_vec()) {
        assert!((a - b).abs() < 1e-3, "y mismatch: {a} vs {b}");
    }

    // 2. Extreme zoom (> 1e4x) rebases the cached base buffers cleanly.
    {
        let xv = ev.scale_view_mut(0, Channel::X).unwrap();
        *xv = xv.clone().with_domain_interval((50.0, 50.005));
    }
    let rebased = first_symbol(&ev.evaluate(&host).unwrap().scene);
    assert!(rebased.x_adjustment.is_none());

    // 3. Selection updates invalidate cached symbol marks.
    let before_sel = first_symbol(&ev.evaluate(&host).unwrap().scene);
    ev.set_selections(std::collections::BTreeMap::new());
    let after_sel = first_symbol(&ev.evaluate(&host).unwrap().scene);
    assert!(after_sel.x_adjustment.is_none() && after_sel.y_adjustment.is_none());
    assert_eq!(before_sel.len, after_sel.len);

    // 4. Non-linear scales bypass adjustments safely (clamp/round are covered in linear.rs).
    let mut ineligible = ChartEvaluator::new(
        make_chart(Some(Scale::builder().log(LogScale::builder())), None),
        cascade(),
        engine(),
        Registry::new(),
    )
    .unwrap();
    ineligible.evaluate(&host).unwrap();
    {
        let xv = ineligible.scale_view_mut(0, Channel::X).unwrap();
        *xv = xv.clone().with_domain_interval((10.0, 60.0));
    }
    let sym = first_symbol(&ineligible.evaluate(&host).unwrap().scene);
    assert!(sym.x_adjustment.is_none());

    // 5. Direct fractional positions recompute pixel coordinates when the plot resizes.
    let direct_chart = || {
        let xs: Vec<f64> = (0..10).map(|i| 1.0 + i as f64 * 10.0).collect();
        let table =
            RecordBatch::try_from_iter([("x", Arc::new(Float64Array::from(xs)) as ArrayRef)])
                .unwrap();
        let sym = SymbolMark::builder()
            .x(Encoding::scaled_field("x"))
            .y(Encoding::direct_value(0.5));
        Chart::builder(Plot::cartesian([CartesianLayer::symbol(table, sym)]))
            .build()
            .unwrap()
    };
    let mut direct_ev =
        ChartEvaluator::new(direct_chart(), cascade(), engine(), Registry::new()).unwrap();
    let initial_direct = first_symbol(&direct_ev.evaluate(&host).unwrap().scene);
    let tall = HostInputs::sized(400.0, 600.0);
    let resized_direct = first_symbol(&direct_ev.evaluate(&tall).unwrap().scene);
    let mut fresh_tall =
        ChartEvaluator::new(direct_chart(), cascade(), engine(), Registry::new()).unwrap();
    let expected_direct = first_symbol(&fresh_tall.evaluate(&tall).unwrap().scene);
    assert!(
        resized_direct.y_vec()[0] > initial_direct.y_vec()[0] + 100.0,
        "direct y stayed at {} after resize from {}",
        resized_direct.y_vec()[0],
        initial_direct.y_vec()[0]
    );
    for (a, b) in resized_direct.y_vec().iter().zip(expected_direct.y_vec()) {
        assert!((a - b).abs() < 1e-3, "direct y mismatch: {a} vs {b}");
    }
}

#[cfg(feature = "geo")]
#[test]
fn orthogonal_geo_symbols_reuse_buffers_wrap_and_slice_masks() {
    use avenger_scenegraph::marks::symbol::SceneSymbolMark;

    fn geo_symbol_chart(
        proj: ProjectionType,
        pan_mode: Option<PanMode>,
        lons: &[f64],
        lats: &[f64],
        with_selection: bool,
    ) -> Chart {
        let table = RecordBatch::try_from_iter([
            (
                "lon",
                Arc::new(Float64Array::from(lons.to_vec())) as ArrayRef,
            ),
            ("lat", Arc::new(Float64Array::from(lats.to_vec()))),
        ])
        .unwrap();
        let mut sym = GeoSymbolMark::builder().longitude("lon").latitude("lat");
        if with_selection {
            let color =
                Encoding::direct_value("steelblue").conditional([ConditionalValue::direct_value(
                    Predicate::selected("pick"),
                    "crimson",
                )]);
            sym = sym.color(color);
        }
        let projection = if proj == ProjectionType::Identity {
            Projection::builtin(proj)
        } else {
            Projection::builtin(proj).whole_sphere()
        };
        let mut options = Geo::new(projection);
        if let Some(mode) = pan_mode {
            options = options.navigation(GeoNavigation::builder().pan_mode(mode));
        }
        let layer = GeoLayer::symbol(table, sym);
        let mut builder = Chart::builder(Plot::geo(GeoPlot::new(options, [layer])));
        if with_selection {
            builder = builder.selections([Selection::new("pick", SelectionResolution::Global)]);
        }
        builder.build().unwrap()
    }

    let host = HostInputs::sized(400.0, 300.0);
    let lons = [-170.0, -90.0, 0.0, 90.0, 170.0];
    let lats = [-40.0, 0.0, 25.0, 50.0, -10.0];

    let assert_matches_projector =
        |ev: &ChartEvaluator, sym: &SceneSymbolMark, lons: &[f64], lats: &[f64]| {
            let Some(crate::ProjectionView::Geo(proj)) = ev.projection_view(0) else {
                panic!("expected geo projection view");
            };
            let projector = proj.build().unwrap();
            let xs: Vec<f32> = sym.x_iter().collect();
            let ys: Vec<f32> = sym.y_iter().collect();
            assert_eq!(xs.len(), lons.len());
            for i in 0..lons.len() {
                let (px, py) = projector.project_point(lons[i], lats[i]).unwrap();
                assert!(
                    (xs[i] - px as f32).abs() < 0.05 && (ys[i] - py as f32).abs() < 0.05,
                    "pt {i} ({}, {}): got ({}, {}), expected ({px}, {py})",
                    lons[i],
                    lats[i],
                    xs[i],
                    ys[i]
                );
            }
        };

    // 1. Mercator with PanMode::Translate reuses buffers with affine adjustments and no wrap.
    let mut ev = ChartEvaluator::new(
        geo_symbol_chart(
            ProjectionType::Mercator,
            Some(PanMode::Translate),
            &lons,
            &lats,
            false,
        ),
        cascade(),
        engine(),
        Registry::new(),
    )
    .unwrap();
    let initial = first_symbol(&ev.evaluate(&host).unwrap().scene);
    assert!(initial.x_adjustment.is_none() && initial.y_adjustment.is_none());
    assert!(initial.x_wrap.is_none());
    if let Some(crate::ProjectionView::Geo(proj)) = ev.projection_view_mut(0) {
        let view = proj.view.as_mut().unwrap();
        view.scale *= 2.0;
        view.translate[0] += 35.0;
        view.translate[1] -= 20.0;
    }
    let moved = first_symbol(&ev.evaluate(&host).unwrap().scene);
    assert!(moved.x_adjustment.is_some() && moved.y_adjustment.is_some());
    assert!(moved.x_wrap.is_none());
    assert_eq!(moved.x, initial.x);
    assert_eq!(moved.y, initial.y);
    assert_matches_projector(&ev, &moved, &lons, &lats);

    // 2. Mercator with default PanMode::Longitude wraps across the antimeridian while reusing buffers.
    let mut ev = ChartEvaluator::new(
        geo_symbol_chart(ProjectionType::Mercator, None, &lons, &lats, false),
        cascade(),
        engine(),
        Registry::new(),
    )
    .unwrap();
    let initial = first_symbol(&ev.evaluate(&host).unwrap().scene);
    if let Some(crate::ProjectionView::Geo(proj)) = ev.projection_view_mut(0) {
        proj.rotate[0] += 150.0;
        let view = proj.view.as_mut().unwrap();
        view.scale *= 1.5;
        view.translate[1] += 12.0;
    }
    let wrapped = first_symbol(&ev.evaluate(&host).unwrap().scene);
    assert!(wrapped.x_wrap.is_some());
    assert_eq!(wrapped.x, initial.x);
    assert_eq!(wrapped.y, initial.y);
    assert_matches_projector(&ev, &wrapped, &lons, &lats);

    // 3. Representative orthogonal projections (Miller, Identity) reuse buffers.
    for proj in [ProjectionType::Miller, ProjectionType::Identity] {
        let mut ev = ChartEvaluator::new(
            geo_symbol_chart(proj, Some(PanMode::Translate), &lons, &lats, false),
            cascade(),
            engine(),
            Registry::new(),
        )
        .unwrap();
        let initial = first_symbol(&ev.evaluate(&host).unwrap().scene);
        if let Some(crate::ProjectionView::Geo(p)) = ev.projection_view_mut(0) {
            let view = p.view.as_mut().unwrap();
            view.scale *= 1.4;
            view.translate[0] -= 18.0;
            view.translate[1] += 10.0;
        }
        let panned = first_symbol(&ev.evaluate(&host).unwrap().scene);
        assert!(
            panned.x_adjustment.is_some() || panned.y_adjustment.is_some(),
            "{proj:?}"
        );
        assert_eq!(panned.x, initial.x, "{proj:?}");
        assert_eq!(panned.y, initial.y, "{proj:?}");
    }

    // 4. Selection invalidates cache and preserves per-row masks when Mercator filters a polar row.
    let polar_lons = [0.0, 10.0, 20.0];
    let polar_lats = [89.0, 0.0, 30.0];
    let mut ev = ChartEvaluator::new(
        geo_symbol_chart(
            ProjectionType::Mercator,
            None,
            &polar_lons,
            &polar_lats,
            true,
        ),
        cascade(),
        engine(),
        Registry::new(),
    )
    .unwrap();
    let initial = first_symbol(&ev.evaluate(&host).unwrap().scene);
    assert_eq!(initial.len, 2);
    if let Some(crate::ProjectionView::Geo(p)) = ev.projection_view_mut(0) {
        p.rotate[0] += 40.0;
    }
    let cached = first_symbol(&ev.evaluate(&host).unwrap().scene);
    assert!(cached.x_wrap.is_some());

    let mut clause = avenger_selection::Clause::new("");
    clause.conditions.push(avenger_selection::Condition::Range {
        column: "lat".into(),
        channel: None,
        ends: Arc::new(Float64Array::from(vec![20.0, 40.0])) as ArrayRef,
        exclude_start: false,
        exclude_end: false,
        cells: None,
    });
    let selections = std::collections::BTreeMap::from([(
        "pick".to_string(),
        avenger_selection::SelectionState::new(avenger_selection::Resolution::Global, vec![clause]),
    )]);
    ev.set_selections(selections);
    let restyled = first_symbol(&ev.evaluate(&host).unwrap().scene);
    assert!(restyled.x_adjustment.is_none() && restyled.x_wrap.is_none());
    assert_eq!(restyled.len, 2);
    let fills = restyled.fill.as_vec(2, None);
    // Row 0 is lat=0 (unselected -> steelblue, blue > red), row 1 is lat=30 (selected -> crimson, red > blue).
    match (&fills[0], &fills[1]) {
        (avenger_color::ColorOrGradient::Color(c0), avenger_color::ColorOrGradient::Color(c1)) => {
            assert!(c0[2] > c0[0], "row 0 should be steelblue, got {c0:?}");
            assert!(c1[0] > c1[2], "row 1 should be crimson, got {c1:?}");
        }
        other => panic!("unexpected fills: {other:?}"),
    }

    // 5. Non-orthogonal projection bypasses symbol adjustment cache.
    {
        let proj = ProjectionType::Orthographic;
        let mut ev = ChartEvaluator::new(
            geo_symbol_chart(proj, None, &lons, &lats, false),
            cascade(),
            engine(),
            Registry::new(),
        )
        .unwrap();
        ev.evaluate(&host).unwrap();
        if let Some(crate::ProjectionView::Geo(p)) = ev.projection_view_mut(0) {
            p.rotate[0] += 30.0;
        }
        let sym = first_symbol(&ev.evaluate(&host).unwrap().scene);
        assert!(
            sym.x_adjustment.is_none() && sym.y_adjustment.is_none() && sym.x_wrap.is_none(),
            "{proj:?}"
        );
    }

    // 6. Scalar NULL latitude produces 0 kept symbols instead of broadcasting (0°, 0°).
    {
        let table = RecordBatch::try_from_iter([(
            "lon",
            Arc::new(Float64Array::from(vec![10.0, 20.0, 30.0])) as ArrayRef,
        )])
        .unwrap();
        let sym = GeoSymbolMark::builder()
            .longitude("lon")
            .latitude(Encoding::direct_value(
                avenger_chart::builder::Value::scalar(Arc::new(Float64Array::new_null(1))),
            ));
        let chart = Chart::builder(Plot::geo(GeoPlot::new(
            Geo::new(Projection::builtin(ProjectionType::Mercator).whole_sphere()),
            [GeoLayer::symbol(table, sym)],
        )))
        .build()
        .unwrap();
        let mut ev = ChartEvaluator::new(chart, cascade(), engine(), Registry::new()).unwrap();
        let scene = ev.evaluate(&host).unwrap().scene;
        let sym = first_symbol(&scene);
        assert_eq!(sym.len, 0);
    }
}

#[cfg(feature = "geo")]
#[test]
fn geo_raster_direct_placement_antimeridian_split_opacity_and_reproject_seam() {
    use arrow::array::{ListArray, StructArray};
    use arrow::buffer::OffsetBuffer;
    use arrow::datatypes::{DataType, Field, Fields};
    use avenger_scenegraph::marks::{
        image::{SceneImageMark, SceneImageSource},
        mark::SceneMark,
    };

    fn first_image(scene: &avenger_scenegraph::scene_graph::SceneGraph) -> SceneImageMark {
        fn walk(marks: &[SceneMark]) -> Option<SceneImageMark> {
            for mark in marks {
                match mark {
                    SceneMark::Image(img) => return Some(img.as_ref().clone()),
                    SceneMark::Group(group) => {
                        if let Some(found) = walk(&group.marks) {
                            return Some(found);
                        }
                    }
                    _ => {}
                }
            }
            None
        }
        walk(&scene.marks).expect("image mark")
    }

    fn geo_raster_table(proj_name: &str, lon_dom: [f64; 2], lat_dom: [f64; 2]) -> RecordBatch {
        let coord_fields = Fields::from(vec![
            Field::new("kind", DataType::Utf8, false),
            Field::new("projection", DataType::Utf8, false),
            Field::new("crs", DataType::Utf8, true),
        ]);
        let coord: ArrayRef = Arc::new(StructArray::new(
            coord_fields,
            vec![
                Arc::new(StringArray::from(vec!["orthogonal"])),
                Arc::new(StringArray::from(vec![proj_name])),
                Arc::new(StringArray::from(vec![Some("EPSG:3857")])),
            ],
            None,
        ));
        let f64_pair = |a: f64, b: f64| -> ArrayRef {
            Arc::new(ListArray::new(
                Arc::new(Field::new("item", DataType::Float64, true)),
                OffsetBuffer::from_lengths([2]),
                Arc::new(Float64Array::from(vec![a, b])),
                None,
            ))
        };
        // 4x2 grid: top row has higher values [10, 20, 30, 40], bottom row [1, 2, 3, 4].
        let vals: ArrayRef = Arc::new(ListArray::new(
            Arc::new(Field::new("item", DataType::Float64, true)),
            OffsetBuffer::from_lengths([8]),
            Arc::new(Float64Array::from(vec![
                10.0, 20.0, 30.0, 40.0, 1.0, 2.0, 3.0, 4.0,
            ])),
            None,
        ));
        let r_fields = Fields::from(vec![
            Field::new("width", DataType::Int64, false),
            Field::new("height", DataType::Int64, false),
            Field::new("coord", coord.data_type().clone(), false),
            Field::new(
                "longitude_domain",
                DataType::List(Arc::new(Field::new("item", DataType::Float64, true))),
                false,
            ),
            Field::new(
                "latitude_domain",
                DataType::List(Arc::new(Field::new("item", DataType::Float64, true))),
                false,
            ),
            Field::new(
                "values",
                DataType::List(Arc::new(Field::new("item", DataType::Float64, true))),
                false,
            ),
        ]);
        let r_col: ArrayRef = Arc::new(StructArray::new(
            r_fields,
            vec![
                Arc::new(arrow::array::Int64Array::from(vec![4])),
                Arc::new(arrow::array::Int64Array::from(vec![2])),
                coord,
                f64_pair(lon_dom[0], lon_dom[1]),
                f64_pair(lat_dom[0], lat_dom[1]),
                vals,
            ],
            None,
        ));
        RecordBatch::try_from_iter([("r", r_col)]).unwrap()
    }

    fn geo_raster_chart(
        proj_type: ProjectionType,
        proj_name: &str,
        lon_dom: [f64; 2],
        lat_dom: [f64; 2],
        reflect_y: bool,
        with_opacity_selection: bool,
    ) -> Chart {
        let table = geo_raster_table(proj_name, lon_dom, lat_dom);
        let mut mark = GeoRasterMark::builder().raster("r");
        if with_opacity_selection {
            let opacity =
                Encoding::direct_value(0.25).conditional([ConditionalValue::direct_value(
                    Predicate::selected("pick"),
                    1.0,
                )]);
            mark = mark.opacity(opacity);
        }
        let projection = if proj_type == ProjectionType::Identity {
            Projection::builtin(proj_type).reflect_y(reflect_y)
        } else {
            Projection::builtin(proj_type).whole_sphere()
        };
        let layer = GeoLayer::raster(table, mark);
        let mut builder = Chart::builder(Plot::geo(GeoPlot::new(Geo::new(projection), [layer])));
        if with_opacity_selection {
            builder = builder.selections([Selection::new("pick", SelectionResolution::Global)]);
        }
        builder.build().unwrap()
    }

    let host = HostInputs::sized(400.0, 400.0);

    // 1. Both spherical (`Mercator`) and planar (`Identity`, testing vertical flip) orthogonal
    //    surfaces render directly as a 4x2 SceneImageMark.
    for (proj_type, proj_name) in [
        (ProjectionType::Mercator, "mercator"),
        (ProjectionType::Identity, "identity"),
    ] {
        let mut ev = ChartEvaluator::new(
            geo_raster_chart(
                proj_type,
                proj_name,
                [-120.0, 120.0],
                [-50.0, 50.0],
                false,
                false,
            ),
            cascade(),
            engine(),
            Registry::new(),
        )
        .unwrap();
        let img_mark = first_image(&ev.evaluate(&host).unwrap().scene);
        assert_eq!(img_mark.len, 1, "{proj_name}");
        let SceneImageSource::Inline(rgba) = img_mark.image.as_vec(1, None)[0].clone() else {
            panic!("expected inline image for {proj_name}");
        };
        assert_eq!((rgba.width, rgba.height), (4, 2), "{proj_name}");
        // On Identity without reflect_y, y grows downward so lat_hi (row 0 in GeoRaster) is flipped
        // to the bottom row (row 1).
        if proj_type == ProjectionType::Identity {
            let top_px = &rgba.data[0..4];
            let bot_px = &rgba.data[4 * 4..4 * 4 + 4];
            assert_ne!(top_px, bot_px);
            let mut ev_flip = ChartEvaluator::new(
                geo_raster_chart(
                    ProjectionType::Identity,
                    "identity",
                    [-120.0, 120.0],
                    [-50.0, 50.0],
                    true,
                    false,
                ),
                cascade(),
                engine(),
                Registry::new(),
            )
            .unwrap();
            let img_flip = first_image(&ev_flip.evaluate(&host).unwrap().scene);
            let SceneImageSource::Inline(rgba_flip) = img_flip.image.as_vec(1, None)[0].clone()
            else {
                panic!("expected inline image");
            };
            assert_eq!(&rgba_flip.data[0..4], bot_px);
            assert_eq!(&rgba_flip.data[4 * 4..4 * 4 + 4], top_px);
        }
    }

    // 1b. Identity without reflect_y keeps opacity masks aligned after vertical flip (Bug #1).
    let mut ev_id = ChartEvaluator::new(
        geo_raster_chart(
            ProjectionType::Identity,
            "identity",
            [-120.0, 120.0],
            [-20.0, 60.0],
            false,
            true,
        ),
        cascade(),
        engine(),
        Registry::new(),
    )
    .unwrap();
    ev_id.evaluate(&host).unwrap();
    let mut lat_clause = avenger_selection::Clause::new("");
    lat_clause
        .conditions
        .push(avenger_selection::Condition::Range {
            column: "r".into(),
            channel: Some("latitude".into()),
            ends: Arc::new(Float64Array::from(vec![20.0, 60.0])),
            exclude_start: false,
            exclude_end: false,
            cells: None,
        });
    ev_id.set_selections(std::collections::BTreeMap::from([(
        "pick".to_string(),
        avenger_selection::SelectionState::new(
            avenger_selection::Resolution::Global,
            vec![lat_clause],
        ),
    )]));
    let id_masked = first_image(&ev_id.evaluate(&host).unwrap().scene);
    let SceneImageSource::Inline(id_rgba) = id_masked.image.as_vec(1, None)[0].clone() else {
        panic!("expected inline image");
    };
    // With reflect_y = false, higher latitudes [20, 60] sit on the bottom row (row 1).
    assert!(
        id_rgba.data[4 * 4 + 3] > id_rgba.data[3],
        "bottom row (lat 20..60) should be brighter than top row (lat -20..20)"
    );

    // 2. Antimeridian 2-quad split under PanMode::Longitude with a non-column-aligned cut (Bug #2).
    let mut ev = ChartEvaluator::new(
        geo_raster_chart(
            ProjectionType::Mercator,
            "mercator",
            [-180.0, 180.0],
            [-60.0, 60.0],
            false,
            false,
        ),
        cascade(),
        engine(),
        Registry::new(),
    )
    .unwrap();
    let full = first_image(&ev.evaluate(&host).unwrap().scene);
    assert_eq!(full.len, 1);
    let full_w = full.width.as_vec(1, None)[0];
    if let Some(crate::ProjectionView::Geo(p)) = ev.projection_view_mut(0) {
        p.rotate[0] += 100.0;
    }
    let split = first_image(&ev.evaluate(&host).unwrap().scene);
    assert_eq!(split.len, 2);
    let xs = split.x.as_vec(2, None);
    let widths = split.width.as_vec(2, None);
    assert!((widths[0] + widths[1] - full_w).abs() < 0.05);
    let seam_delta = (xs[0] + widths[0] - xs[1]).rem_euclid(full_w);
    assert!(
        seam_delta.min(full_w - seam_delta) < 0.05,
        "split quads must align modulo period_px: xs={xs:?}, widths={widths:?}, full_w={full_w}"
    );

    // 3. Zero-SQL opacity masking with Condition::CyclicRange (normal and wrapping intervals).
    let mut ev = ChartEvaluator::new(
        geo_raster_chart(
            ProjectionType::Mercator,
            "mercator",
            [-180.0, 180.0],
            [-60.0, 60.0],
            false,
            true,
        ),
        cascade(),
        engine(),
        Registry::new(),
    )
    .unwrap();
    ev.evaluate(&host).unwrap();
    // Normal cyclic range covering only western longitudes [-180, 0) -> cols 0, 1 selected, cols 2, 3 dimmed.
    let mut clause = avenger_selection::Clause::new("");
    clause
        .conditions
        .push(avenger_selection::Condition::CyclicRange {
            column: "r".into(),
            channel: Some("longitude".into()),
            start: -180.0,
            end: 0.0,
            period: 360.0,
            cells: None,
        });
    ev.set_selections(std::collections::BTreeMap::from([(
        "pick".to_string(),
        avenger_selection::SelectionState::new(avenger_selection::Resolution::Global, vec![clause]),
    )]));
    let masked = first_image(&ev.evaluate(&host).unwrap().scene);
    let SceneImageSource::Inline(rgba) = masked.image.as_vec(1, None)[0].clone() else {
        panic!("expected inline image");
    };
    assert!(
        rgba.data[3] > rgba.data[3 * 4 + 3],
        "west col should be brighter than east col"
    );

    // Wrapping cyclic range [100, -100] -> cols 0 (-135) and 3 (135) selected; cols 1 (-45) and 2 (45) dimmed.
    let mut wrap_clause = avenger_selection::Clause::new("");
    wrap_clause
        .conditions
        .push(avenger_selection::Condition::CyclicRange {
            column: "r".into(),
            channel: Some("longitude".into()),
            start: 100.0,
            end: -100.0,
            period: 360.0,
            cells: None,
        });
    ev.set_selections(std::collections::BTreeMap::from([(
        "pick".to_string(),
        avenger_selection::SelectionState::new(
            avenger_selection::Resolution::Global,
            vec![wrap_clause],
        ),
    )]));
    let wrapped = first_image(&ev.evaluate(&host).unwrap().scene);
    let SceneImageSource::Inline(w_rgba) = wrapped.image.as_vec(1, None)[0].clone() else {
        panic!("expected inline image");
    };
    assert!(
        w_rgba.data[3] > w_rgba.data[4 + 3],
        "col 0 should be brighter than col 1"
    );
    assert!(
        w_rgba.data[3 * 4 + 3] > w_rgba.data[2 * 4 + 3],
        "col 3 should be brighter than col 2"
    );

    // 4. Reprojection seam: non-orthogonal, mismatched orthogonal, and tilted projections return
    //    EvalError::Unsupported.
    for (proj_type, source_proj) in [
        (ProjectionType::EqualEarth, "mercator"),
        (ProjectionType::Mercator, "equirectangular"),
    ] {
        let mut ev = ChartEvaluator::new(
            geo_raster_chart(
                proj_type,
                source_proj,
                [-120.0, 120.0],
                [-50.0, 50.0],
                false,
                false,
            ),
            cascade(),
            engine(),
            Registry::new(),
        )
        .unwrap();
        let err = match ev.evaluate(&host) {
            Err(err) => err,
            Ok(_) => panic!("expected Unsupported error for {proj_type:?}/{source_proj}"),
        };
        assert!(
            matches!(err, crate::EvalError::Unsupported(_)),
            "{proj_type:?}/{source_proj}: {err:?}"
        );
    }
    let mut tilted = ChartEvaluator::new(
        geo_raster_chart(
            ProjectionType::Mercator,
            "mercator",
            [-120.0, 120.0],
            [-50.0, 50.0],
            false,
            false,
        ),
        cascade(),
        engine(),
        Registry::new(),
    )
    .unwrap();
    tilted.evaluate(&host).unwrap();
    if let Some(crate::ProjectionView::Geo(p)) = tilted.projection_view_mut(0) {
        p.rotate[1] = 15.0;
    }
    assert!(matches!(
        tilted.evaluate(&host),
        Err(crate::EvalError::Unsupported(_))
    ));
}
