//! The state of an evaluation: views of scales, identities, new clauses of selections, and updates
//! that carry fitted domains, views, clauses, and computed styles to a new chart.

use std::{collections::BTreeMap, sync::Arc};

use arrow::array::{ArrayRef, Float64Array, RecordBatch};
use avenger_chart::{prelude::*, resolve::Identity};
use avenger_chart_eval::{
    Carry, ChartEvaluator, EvaluatedChart, Fit, Layout, PreparedChart, Registry, ScaleIdentity,
    UpdateOptions, Views,
};
use avenger_color::ColorOrGradient;
use avenger_scenegraph::marks::group::Clip;
use avenger_selection::{
    Clause as SelectionClause, Condition as SelectionCondition, Resolution, SelectionState,
};

use crate::support::*;

/// The cars in a plot `cars`, with a layer `points`, colored gray outside the selection `brush`.
fn cars_chart(table: RecordBatch) -> Chart {
    cars_chart_of(table, "cars")
}

/// The chart of [`cars_chart`] whose plot has the id `plot`.
fn cars_chart_of(table: RecordBatch, plot: &str) -> Chart {
    let color = Encoding::scaled_field("origin").conditional([ConditionalValue::direct_value(
        Predicate::negate(Predicate::selected("brush")),
        "lightgray",
    )]);
    let symbols = CartesianLayer::symbol(
        table,
        SymbolMark::builder().x("weight").y("mpg").color(color),
    )
    .id("points");
    let plot = Plot::cartesian([symbols])
        .id(plot)
        .tools([Select::interval("brush", IntervalSelect::builder())]);
    Chart::builder(plot)
        .selections([Selection::new("brush", SelectionResolution::Union)])
        .build()
        .unwrap()
}

/// The clip of the group of the first plot of an evaluation.
fn clip(evaluated: &EvaluatedChart) -> &Clip {
    &plot_group(evaluated).clip
}

/// A state of the brush with one clause of `cars` over the weights from `low` to `high`.
fn brushed(low: f64, high: f64) -> BTreeMap<String, SelectionState> {
    let mut clause = SelectionClause::new("cars");
    clause.conditions.push(SelectionCondition::Range {
        column: "weight".into(),
        channel: Some("x".into()),
        ends: Arc::new(Float64Array::from(vec![low, high])) as ArrayRef,
        exclude_start: false,
        exclude_end: false,
        cells: None,
    });
    BTreeMap::from([(
        "brush".to_string(),
        SelectionState::new(Resolution::Union, vec![clause]),
    )])
}

/// Whether each symbol of the first plot is gray.
fn grays(evaluated: &EvaluatedChart) -> Vec<bool> {
    let symbol = plot_symbols(evaluated);
    (symbol.fill.as_vec(symbol.len as usize, None).into_iter())
        .map(|color| {
            matches!(color, ColorOrGradient::Color(color)
                if (color[0] - color[1]).abs() < 1e-3 && (color[1] - color[2]).abs() < 1e-3)
        })
        .collect()
}

#[test]
fn a_view_keeps_its_domain_at_every_size_and_shows_on_its_axis() {
    let chart = cars_chart(cars());
    let mut evaluator = evaluator(&chart);
    let fitted = evaluator.evaluate(&host([320.0, 240.0])).unwrap();
    assert_eq!(*clip(&fitted), Clip::None);
    let fitted_texts = scene_texts(&fitted.scene.marks);

    // A zoom into the weights from 2000 to 3000.
    let view = evaluator.scale_view_mut(0, Channel::X).unwrap();
    *view = view.clone().with_domain_interval((2000.0, 3000.0));
    for size in [[320.0, 240.0], [640.0, 360.0]] {
        let evaluated = evaluator.evaluate(&host(size)).unwrap();
        assert_eq!(domain(&evaluated, 0), (2000.0, 3000.0), "{size:?}");
        assert!(matches!(clip(&evaluated), Clip::Rect { .. }));
        assert_image(&evaluated, &format!("state-view-{}x{}", size[0], size[1]));
    }
    let viewed = evaluator.evaluate(&host([320.0, 240.0])).unwrap();
    assert_ne!(scene_texts(&viewed.scene.marks), fitted_texts);

    // Without the view, the scale fits again.
    evaluator.clear_scale_view(0, Channel::X);
    let cleared = evaluator.evaluate(&host([320.0, 240.0])).unwrap();
    assert_eq!(domain(&cleared, 0), domain(&fitted, 0));
    assert_eq!(scene_texts(&cleared.scene.marks), fitted_texts);
}

#[test]
fn a_view_that_does_not_move_drops() {
    let chart = cars_chart(cars());
    let mut evaluator = evaluator(&chart);
    evaluator.evaluate(&host([320.0, 240.0])).unwrap();
    // A press reads the view and moves nothing.
    assert!(evaluator.scale_view_mut(0, Channel::X).is_some());
    evaluator.evaluate(&host([320.0, 240.0])).unwrap();
    assert!(evaluator.scale_view(0, Channel::X).is_none());
    // A scale of categories has no view.
    let bars = CartesianLayer::bar(
        categories(),
        BarMark::builder()
            .x(Encoding::scaled_field("category").scale(Scale::band(BandScale::builder())))
            .y("amount"),
    );
    let bars = Chart::builder(Plot::cartesian([bars])).build().unwrap();
    let mut evaluator = crate::support::evaluator(&bars);
    evaluator.evaluate(&host([320.0, 240.0])).unwrap();
    assert!(evaluator.scale_view_mut(0, Channel::X).is_none());
    assert!(evaluator.scale_view_mut(0, Channel::Y).is_some());
}

#[test]
fn scales_take_the_identity_of_their_family_or_their_first_plot() {
    let chart = cars_chart(cars());
    let evaluator = evaluator(&chart);
    assert_eq!(
        evaluator.scale_identity(0, Channel::X),
        Some(&ScaleIdentity::Plot {
            plot: Identity::given("cars", BTreeMap::new()),
            channel: Channel::X,
            index: 0,
        })
    );
    let symbols = CartesianLayer::symbol(
        cars(),
        SymbolMark::builder()
            .x(Encoding::scaled_field("weight").scale(Scale::builder().family("weights")))
            .y("mpg"),
    );
    let family = Chart::builder(Plot::cartesian([symbols])).build().unwrap();
    let evaluator = crate::support::evaluator(&family);
    assert_eq!(
        evaluator.scale_identity(0, Channel::X),
        Some(&ScaleIdentity::Family {
            family: "weights".into(),
            channel: Channel::X,
        })
    );
    // A plot without an id gives its scales the identity of its path.
    assert_eq!(
        evaluator.scale_identity(0, Channel::Y),
        Some(&ScaleIdentity::Plot {
            plot: Identity {
                id: avenger_chart::resolve::Id::Path("root.plot".to_string()),
                partition: BTreeMap::new(),
            },
            channel: Channel::Y,
            index: 0,
        })
    );
}

#[test]
fn new_clauses_restyle_the_conditional_values() {
    let chart = cars_chart(cars());
    let mut evaluator = evaluator(&chart);
    let before = evaluator.evaluate(&host([320.0, 240.0])).unwrap();
    assert!(grays(&before).iter().all(|gray| !gray));
    evaluator.set_selections(brushed(2500.0, 3500.0));
    let after = evaluator.evaluate(&host([320.0, 240.0])).unwrap();
    let grays = grays(&after);
    assert!(grays.iter().any(|gray| *gray) && grays.iter().any(|gray| !gray));
    assert_eq!(evaluator.selections()["brush"].clauses.len(), 1);
}

#[test]
fn new_clauses_refit_a_selection_domain() {
    let symbols = CartesianLayer::symbol(
        cars(),
        SymbolMark::builder()
            .x(Encoding::scaled_field("weight")
                .scale(Scale::selection(SelectionDomain::new("brush", Channel::X))))
            .y("mpg"),
    );
    let chart = Chart::builder(Plot::cartesian([symbols]).id("cars"))
        .selections([Selection::new("brush", SelectionResolution::Union)])
        .build()
        .unwrap();
    let mut evaluator = evaluator(&chart);
    let fallback = domain(&evaluator.evaluate(&host([320.0, 240.0])).unwrap(), 0);
    assert!(fallback.0 <= 1800.0, "{fallback:?}");
    evaluator.set_selections(brushed(2500.0, 3000.0));
    let brushed = domain(&evaluator.evaluate(&host([320.0, 240.0])).unwrap(), 0);
    assert_eq!(brushed, (2500.0, 3000.0));
    // The domain reads the selection, so the scale has no view, and its navigation moves the
    // selection.
    assert!(evaluator.scale_view_mut(0, Channel::X).is_none());
    assert_eq!(
        evaluator.domain_selection(0, Channel::X).as_deref(),
        Some("brush")
    );
    assert_eq!(
        evaluator.selection_column(0, None, Channel::X).as_deref(),
        Some("weight")
    );
}

#[test]
fn a_selection_records_the_column_of_the_layer_of_its_tool() {
    // Two layers of one plot draw `x` from two columns, and the box is the second layer's.
    let first = CartesianLayer::symbol(cars(), SymbolMark::builder().x("weight").y("mpg"));
    let second = CartesianLayer::symbol(cars(), SymbolMark::builder().x("mpg").y("mpg"))
        .id("second")
        .tools([Select::interval("brush", IntervalSelect::builder())]);
    let chart = Chart::builder(Plot::cartesian([first, second]).id("cars"))
        .selections([Selection::new("brush", SelectionResolution::Union)])
        .build()
        .unwrap();
    let evaluator = evaluator(&chart);
    let column = |layer| evaluator.selection_column(0, layer, Channel::X);
    assert_eq!(column(Some(1)).as_deref(), Some("mpg"));
    assert_eq!(column(Some(0)).as_deref(), Some("weight"));
    // A tool of the plot takes the first layer that draws the channel.
    assert_eq!(column(None).as_deref(), Some("weight"));
    // A non-interactive anchor layer is skipped in favor of the interactive layer.
    let anchor = CartesianLayer::symbol(cars(), SymbolMark::builder().x("weight").y("mpg"))
        .interactive(false);
    let data = CartesianLayer::symbol(cars(), SymbolMark::builder().x("mpg").y("mpg"));
    let anchored = Chart::builder(Plot::cartesian([anchor, data]).id("cars"))
        .selections([Selection::new("brush", SelectionResolution::Union)])
        .build()
        .unwrap();
    assert_eq!(
        crate::support::evaluator(&anchored)
            .selection_column(0, None, Channel::X)
            .as_deref(),
        Some("mpg")
    );
}

/// The first `rows` cars, and the cars after them with weights twice as large.
fn more_cars(rows: usize) -> RecordBatch {
    let cars = cars();
    let heavier = arrow::compute::kernels::numeric::mul(
        cars.column_by_name("weight").unwrap(),
        &Float64Array::new_scalar(2.0),
    )
    .unwrap();
    let mut columns = cars.columns().to_vec();
    columns[0] = heavier;
    let doubled = RecordBatch::try_new(cars.schema(), columns).unwrap();
    arrow::compute::concat_batches(&cars.schema(), [&cars.slice(0, rows), &doubled]).unwrap()
}

#[test]
fn an_update_refits_keeps_or_extends_the_fitted_domains() {
    let old = cars_chart(cars());
    let new = cars_chart(more_cars(4));
    let old_domain = domain(&evaluate(&old, [320.0, 240.0]), 0);
    let new_domain = domain(&evaluate(&new, [320.0, 240.0]), 0);
    assert!(new_domain.1 > old_domain.1 * 1.5);

    let (_, refit) = updated(&old, &new, &UpdateOptions::new());
    assert_eq!(domain(&refit, 0), new_domain);
    assert_eq!(*clip(&refit), Clip::None);

    let (_, kept) = updated(&old, &new, &UpdateOptions::new().fit(Fit::Keep));
    assert_eq!(domain(&kept, 0), old_domain);
    assert!(matches!(clip(&kept), Clip::Rect { .. }));

    // An extended fit takes the union of the old fit and the new rows, here the new rows'.
    let shrunk = cars_chart(cars().slice(0, 6));
    let (_, extended) = updated(&old, &shrunk, &UpdateOptions::new().fit(Fit::Extend));
    assert_eq!(domain(&extended, 0), old_domain);
    let (_, refit) = updated(&old, &shrunk, &UpdateOptions::new());
    assert_ne!(domain(&refit, 0), old_domain);

    // A fit of one identity overrides the fit of the others.
    let identity = ScaleIdentity::Plot {
        plot: Identity::given("cars", BTreeMap::new()),
        channel: Channel::X,
        index: 0,
    };
    let options = UpdateOptions::new()
        .fit(Fit::Keep)
        .fit_of(identity, Fit::Refit);
    let (_, overridden) = updated(&old, &new, &options);
    assert_eq!(domain(&overridden, 0), new_domain);
}

#[test]
fn an_update_keeps_or_drops_the_views() {
    let old = cars_chart(cars());
    let new = cars_chart(more_cars(4));
    let zoomed = |options: &UpdateOptions| {
        let mut evaluator = evaluator(&old);
        evaluator.evaluate(&host([320.0, 240.0])).unwrap();
        let view = evaluator.scale_view_mut(0, Channel::X).unwrap();
        *view = view.clone().with_domain_interval((2000.0, 3000.0));
        evaluator.evaluate(&host([320.0, 240.0])).unwrap();
        let prepared = PreparedChart::new(new.clone(), &engine(), &Registry::new()).unwrap();
        evaluator.install(prepared, options).unwrap();
        domain(&evaluator.evaluate(&host([320.0, 240.0])).unwrap(), 0)
    };
    assert_eq!(zoomed(&UpdateOptions::new()), (2000.0, 3000.0));
    assert_ne!(
        zoomed(&UpdateOptions::new().views(Views::Drop)),
        (2000.0, 3000.0)
    );
}

/// `table` with its miles per gallon a million times larger, so the labels of their axis are
/// wider.
fn large_mpg(table: &RecordBatch) -> RecordBatch {
    let larger = arrow::compute::kernels::numeric::mul(
        table.column_by_name("mpg").unwrap(),
        &Float64Array::new_scalar(1e6),
    )
    .unwrap();
    let mut columns = table.columns().to_vec();
    columns[table.schema().index_of("mpg").unwrap()] = larger;
    RecordBatch::try_new(table.schema(), columns).unwrap()
}

/// The rectangle of each plot of an evaluation.
fn rects(evaluated: &EvaluatedChart) -> Vec<[f32; 4]> {
    evaluated.plots.iter().map(|plot| plot.rect).collect()
}

/// Sets the view of the `y` of the first plot of `evaluator` to the domain from `low` to `high`,
/// and gives the rectangles of the plots at 320 by 240.
fn viewed(evaluator: &mut ChartEvaluator, low: f64, high: f64) -> Vec<[f32; 4]> {
    let view = evaluator.scale_view_mut(0, Channel::Y).unwrap();
    *view = view.clone().with_domain_interval((low, high));
    rects(&evaluator.evaluate(&host([320.0, 240.0])).unwrap())
}

#[test]
fn a_held_layout_keeps_the_room_of_the_widest_labels() {
    // The cars alone, and in a row of two plots whose shared `y` collapses into one axis at the
    // left of the row.
    let plot = |x: &str| {
        let symbols = CartesianLayer::symbol(cars(), SymbolMark::builder().x(x).y("mpg"));
        Plot::cartesian([symbols])
    };
    let row = Chart::builder(
        Concat::new(Direction::Row)
            .resolve(Resolve::builder().y(Sharing::Shared))
            .children([plot("weight"), plot("mpg")]),
    )
    .build()
    .unwrap();
    let size = [320.0, 240.0];
    for chart in [cars_chart(cars()), row] {
        let mut evaluator = evaluator(&chart);
        let first = rects(&evaluator.evaluate(&host(size)).unwrap());

        // A zoom far out shows wider labels, so the plot gives them room once.
        let wide = viewed(&mut evaluator, 0.0, 4e6);
        assert!(wide[0][0] > first[0][0] + 10.0, "{wide:?} {first:?}");
        // The labels of a zoom back in are narrower, and the plot stays where it is, at each
        // view.
        let narrow = viewed(&mut evaluator, 10.0, 20.0);
        assert_eq!(narrow[0][0], wide[0][0]);
        assert_eq!(viewed(&mut evaluator, 0.0, 4e6), narrow);
        assert_eq!(viewed(&mut evaluator, 10.0, 20.0), narrow);
        // A chart that is evaluated for the first time at the narrow view gives its labels less
        // room.
        let mut fresh = crate::support::evaluator(&chart);
        fresh.evaluate(&host(size)).unwrap();
        assert!(viewed(&mut fresh, 10.0, 20.0)[0][0] < narrow[0][0] - 10.0);

        // The layout holds without the view too, until it refits.
        evaluator.clear_scale_view(0, Channel::Y);
        assert_eq!(rects(&evaluator.evaluate(&host(size)).unwrap()), narrow);
        evaluator.refit_layout();
        assert_eq!(rects(&evaluator.evaluate(&host(size)).unwrap()), first);

        // New preferences of the reader refit the layout too: a reader who prefers the dark
        // color scheme gets the layout of a chart that is evaluated for the first time.
        viewed(&mut evaluator, 0.0, 4e6);
        evaluator.clear_scale_view(0, Channel::Y);
        let dark = rects(&evaluator.evaluate(&dark_host(size)).unwrap());
        let mut fresh = crate::support::evaluator(&chart);
        assert_eq!(dark, rects(&fresh.evaluate(&dark_host(size)).unwrap()));

        // Another size refits the layout too.
        viewed(&mut evaluator, 0.0, 4e6);
        evaluator.clear_scale_view(0, Channel::Y);
        let larger = [640.0, 360.0];
        let resized = rects(&evaluator.evaluate(&dark_host(larger)).unwrap());
        let mut fresh = crate::support::evaluator(&chart);
        assert_eq!(resized, rects(&fresh.evaluate(&dark_host(larger)).unwrap()));
    }
}

#[test]
fn an_update_holds_or_refits_the_layout() {
    let old = cars_chart(large_mpg(&cars()));
    let new = cars_chart(cars());
    let old_rects = rects(&evaluate(&old, [320.0, 240.0]));
    let new_rects = rects(&evaluate(&new, [320.0, 240.0]));
    assert!(old_rects[0][0] > new_rects[0][0] + 10.0);

    // By default, the labels of the new rows keep the room of the wider labels before them.
    let (_, held) = updated(&old, &new, &UpdateOptions::new());
    assert_eq!(rects(&held)[0][0], old_rects[0][0]);
    let (_, refit) = updated(&old, &new, &UpdateOptions::new().layout(Layout::Refit));
    assert_eq!(rects(&refit), new_rects);
}

#[test]
fn a_held_layout_keeps_colorbar_gap_and_width() {
    use avenger_scenegraph::marks::mark::SceneMark;

    fn colorbar_chart(hi: f64) -> Chart {
        let batch = RecordBatch::try_new(
            Arc::new(arrow::datatypes::Schema::new(vec![
                arrow::datatypes::Field::new("x", arrow::datatypes::DataType::Float64, false),
                arrow::datatypes::Field::new("y", arrow::datatypes::DataType::Float64, false),
                arrow::datatypes::Field::new("v", arrow::datatypes::DataType::Float64, false),
            ])),
            vec![
                Arc::new(Float64Array::from(vec![0.0, 1.0])),
                Arc::new(Float64Array::from(vec![0.0, 1.0])),
                Arc::new(Float64Array::from(vec![0.0, hi])),
            ],
        )
        .unwrap();
        let layer = CartesianLayer::symbol(
            batch,
            SymbolMark::builder().x("x").y("y").fill(
                Encoding::scaled_field("v")
                    .scale(Scale::builder().values(vec!["#440154", "#fde725"]))
                    .legend(Legend::builder().title("v")),
            ),
        );
        Chart::builder(Plot::cartesian([layer])).build().unwrap()
    }

    // Returns (background_width, gradient_top_y_in_colorbar, gradient_height).
    fn colorbar_metrics(evaluated: &EvaluatedChart) -> (f32, f32, f32) {
        fn has_gradient(marks: &[SceneMark]) -> bool {
            marks.iter().any(|mark| match mark {
                SceneMark::Rect(r) => !r.gradients.is_empty(),
                SceneMark::Group(g) => has_gradient(&g.marks),
                _ => false,
            })
        }
        fn find_gradient(marks: &[SceneMark], origin: [f32; 2]) -> Option<(f32, f32)> {
            for mark in marks {
                match mark {
                    SceneMark::Rect(r) if !r.gradients.is_empty() => {
                        let y = r.y.as_vec(1, None)[0];
                        let y2 = r.y2.as_ref().unwrap().as_vec(1, None)[0];
                        return Some((origin[1] + y.min(y2), (y2 - y).abs()));
                    }
                    SceneMark::Group(g) => {
                        if let Some(found) = find_gradient(
                            &g.marks,
                            [origin[0] + g.origin[0], origin[1] + g.origin[1]],
                        ) {
                            return Some(found);
                        }
                    }
                    _ => {}
                }
            }
            None
        }
        for mark in &evaluated.scene.marks {
            if let SceneMark::Group(group) = mark {
                if has_gradient(&group.marks) {
                    let SceneMark::Rect(bg) = &group.marks[0] else {
                        panic!("expected colorbar background rect first");
                    };
                    let bg_w = bg.width.as_ref().unwrap().as_vec(1, None)[0];
                    let (grad_y, grad_h) =
                        find_gradient(&group.marks, [0.0, 0.0]).expect("gradient rect");
                    return (bg_w, grad_y, grad_h);
                }
            }
        }
        panic!("colorbar group not found");
    }

    let wide = colorbar_chart(1_000_000.0);
    let narrow = colorbar_chart(13.0);
    let wide_eval = evaluate(&wide, [320.0, 240.0]);
    let narrow_eval = evaluate(&narrow, [320.0, 240.0]);
    let (wide_w, wide_gy, wide_gh) = colorbar_metrics(&wide_eval);
    let (narrow_w, narrow_gy, narrow_gh) = colorbar_metrics(&narrow_eval);
    assert!(
        wide_gy > narrow_gy,
        "expected overhanging 1,000 label to push gradient down: wide={wide_gy} narrow={narrow_gy}"
    );
    assert!(
        wide_w > narrow_w,
        "expected wider colorbar for 1,000 labels: wide={wide_w} narrow={narrow_w}"
    );

    // Updating with default Layout::Hold keeps the plot rect, colorbar width, and title-to-bar gap.
    let (_, held) = updated(&wide, &narrow, &UpdateOptions::new());
    assert_eq!(rects(&held)[0], rects(&wide_eval)[0]);
    assert_eq!(colorbar_metrics(&held), (wide_w, wide_gy, wide_gh));

    // Layout::Refit shrinks both back to the fresh narrow evaluation.
    let (_, refit) = updated(&wide, &narrow, &UpdateOptions::new().layout(Layout::Refit));
    assert_eq!(colorbar_metrics(&refit), (narrow_w, narrow_gy, narrow_gh));
}

#[test]
fn an_update_holds_the_space_of_a_hidden_colorbar_until_refit() {
    use avenger_scenegraph::marks::mark::SceneMark;

    fn has_gradient(marks: &[SceneMark]) -> bool {
        marks.iter().any(|mark| match mark {
            SceneMark::Rect(r) => !r.gradients.is_empty(),
            SceneMark::Group(g) => has_gradient(&g.marks),
            _ => false,
        })
    }

    fn colorbar_chart(hi: f64, show_legend: bool) -> Chart {
        let batch = RecordBatch::try_new(
            Arc::new(arrow::datatypes::Schema::new(vec![
                arrow::datatypes::Field::new("x", arrow::datatypes::DataType::Float64, false),
                arrow::datatypes::Field::new("y", arrow::datatypes::DataType::Float64, false),
                arrow::datatypes::Field::new("v", arrow::datatypes::DataType::Float64, false),
            ])),
            vec![
                Arc::new(Float64Array::from(vec![0.0, 1.0])),
                Arc::new(Float64Array::from(vec![0.0, 1.0])),
                Arc::new(Float64Array::from(vec![0.0, hi])),
            ],
        )
        .unwrap();
        let mut fill =
            Encoding::scaled_field("v").scale(Scale::builder().values(vec!["#440154", "#fde725"]));
        fill = match show_legend {
            true => fill.legend(Legend::builder().title("v")),
            false => fill.no_legend(),
        };
        let layer = CartesianLayer::symbol(batch, SymbolMark::builder().x("x").y("y").fill(fill));
        Chart::builder(Plot::cartesian([layer])).build().unwrap()
    }

    fn colorbar_metrics(evaluated: &EvaluatedChart) -> (f32, f32, f32) {
        fn find_gradient(marks: &[SceneMark], origin: [f32; 2]) -> Option<(f32, f32)> {
            for mark in marks {
                match mark {
                    SceneMark::Rect(r) if !r.gradients.is_empty() => {
                        let y = r.y.as_vec(1, None)[0];
                        let y2 = r.y2.as_ref().unwrap().as_vec(1, None)[0];
                        return Some((origin[1] + y.min(y2), (y2 - y).abs()));
                    }
                    SceneMark::Group(g) => {
                        if let Some(found) = find_gradient(
                            &g.marks,
                            [origin[0] + g.origin[0], origin[1] + g.origin[1]],
                        ) {
                            return Some(found);
                        }
                    }
                    _ => {}
                }
            }
            None
        }
        for mark in &evaluated.scene.marks {
            if let SceneMark::Group(group) = mark {
                if has_gradient(&group.marks) {
                    let SceneMark::Rect(bg) = &group.marks[0] else {
                        panic!("expected colorbar background rect first");
                    };
                    let bg_w = bg.width.as_ref().unwrap().as_vec(1, None)[0];
                    let (grad_y, grad_h) =
                        find_gradient(&group.marks, [0.0, 0.0]).expect("gradient rect");
                    return (bg_w, grad_y, grad_h);
                }
            }
        }
        panic!("colorbar group not found");
    }

    let wide = colorbar_chart(1_000_000.0, true);
    let hidden = colorbar_chart(1_000_000.0, false);
    let narrow = colorbar_chart(13.0, true);

    let mut evaluator = evaluator(&wide);
    let wide_eval = evaluator.evaluate(&host([320.0, 240.0])).unwrap();
    let wide_rects = rects(&wide_eval);
    let wide_cb = colorbar_metrics(&wide_eval);

    let fresh_hidden = evaluate(&hidden, [320.0, 240.0]);
    assert!(
        rects(&fresh_hidden)[0][2] > wide_rects[0][2],
        "expected fresh hidden chart to have a wider plot"
    );

    // Updating to hidden with default Layout::Hold keeps the plot rect and omits the colorbar.
    let prepared_hidden = PreparedChart::new(hidden.clone(), &engine(), &Registry::new()).unwrap();
    evaluator
        .install(prepared_hidden, &UpdateOptions::new())
        .unwrap();
    let held_hidden = evaluator.evaluate(&host([320.0, 240.0])).unwrap();
    assert_eq!(rects(&held_hidden)[0], wide_rects[0]);
    assert!(
        !has_gradient(&held_hidden.scene.marks),
        "expected no colorbar when hidden"
    );

    // Re-showing a narrower colorbar still keeps both the plot rect and the held colorbar floor.
    let prepared_narrow = PreparedChart::new(narrow, &engine(), &Registry::new()).unwrap();
    evaluator
        .install(prepared_narrow, &UpdateOptions::new())
        .unwrap();
    let held_narrow = evaluator.evaluate(&host([320.0, 240.0])).unwrap();
    assert_eq!(rects(&held_narrow)[0], wide_rects[0]);
    assert_eq!(colorbar_metrics(&held_narrow), wide_cb);

    // Updating back to hidden and refitting collapses the reserved slot.
    let prepared_hidden = PreparedChart::new(hidden, &engine(), &Registry::new()).unwrap();
    evaluator
        .install(prepared_hidden, &UpdateOptions::new())
        .unwrap();
    let _ = evaluator.evaluate(&host([320.0, 240.0])).unwrap();
    evaluator.refit_layout();
    let refit_hidden = evaluator.evaluate(&host([320.0, 240.0])).unwrap();
    assert_eq!(rects(&refit_hidden)[0], rects(&fresh_hidden)[0]);
}

#[test]
fn a_control_reserves_the_held_width_of_its_axis_before_placing_its_neighbor() {
    use avenger_chart::proto::{Axis, Side};
    let make = |table| {
        let guide = |data, id: &str| {
            let plot = Plot::cartesian([CartesianLayer::symbol(
                data,
                SymbolMark::builder().y(Encoding::scaled_field("mpg").axis(Axis::builder())),
            )])
            .id(id)
            .width(42.)
            .height(70.);
            Chart::builder(plot)
                .build()
                .unwrap()
                .as_guide(Side::Bottom)
                .unwrap()
        };
        let host = Plot::cartesian([CartesianLayer::symbol(
            cars(),
            SymbolMark::builder().x("weight"),
        )]);
        Chart::builder(host.overlay([guide(table, "a"), guide(cars(), "b")]))
            .build()
            .unwrap()
    };
    let old = make(large_mpg(&cars()));
    let new = make(cars());
    let before = rects(&evaluate(&old, [320., 240.]));
    let (_, held) = updated(&old, &new, &UpdateOptions::new());
    let (_, refit) = updated(&old, &new, &UpdateOptions::new().layout(Layout::Refit));
    assert!(before[2][0] > rects(&refit)[2][0] + 10.);
    assert_eq!(rects(&held)[2][0], before[2][0]);
}

#[test]
fn an_update_holds_the_layout_of_the_facets_that_stay() {
    // A panel for each origin, each with its own `y`. The panel of the USA has the wide labels.
    let facets = |table: &RecordBatch| {
        let panels = Node::partitions(table, "origin", PartitionOrder::Ascending, |rows| {
            let symbols = CartesianLayer::symbol(rows, SymbolMark::builder().x("weight").y("mpg"));
            Ok(Plot::cartesian([symbols]))
        })
        .unwrap();
        Chart::builder(
            Concat::new(Direction::Row)
                .facet("origin")
                .resolve(Resolve::builder().y(Sharing::Independent))
                .children(panels),
        )
        .build()
        .unwrap()
    };
    let of = |origin: &str| {
        let origins = cars().column_by_name("origin").unwrap().clone();
        let mask = arrow::compute::kernels::cmp::eq(
            &origins,
            &arrow::array::StringArray::new_scalar(origin),
        )
        .unwrap();
        arrow::compute::filter_record_batch(&cars(), &mask).unwrap()
    };
    let schema = cars().schema();
    let old = facets(
        &arrow::compute::concat_batches(
            &schema,
            [&of("Europe"), &of("Japan"), &large_mpg(&of("USA"))],
        )
        .unwrap(),
    );
    // The new chart has no panel of Japan, so the panel of the USA is the second child.
    let new =
        facets(&arrow::compute::concat_batches(&schema, [&of("Europe"), &of("USA")]).unwrap());
    let fresh = evaluate(&new, [480.0, 240.0]);
    let mut evaluator = evaluator(&old);
    evaluator.evaluate(&host([480.0, 240.0])).unwrap();
    let prepared = PreparedChart::new(new.clone(), &engine(), &Registry::new()).unwrap();
    evaluator.install(prepared, &UpdateOptions::new()).unwrap();
    let held = evaluator.evaluate(&host([480.0, 240.0])).unwrap();
    assert_eq!(held.plots.len(), 2);
    // The panel of the USA keeps the room of its wide labels, and the panel of Europe has the
    // room of its own.
    let gap = |evaluated: &EvaluatedChart| {
        let [europe, usa] = [evaluated.plots[0].rect, evaluated.plots[1].rect];
        usa[0] - (europe[0] + europe[2])
    };
    assert!(
        gap(&held) > gap(&fresh) + 10.0,
        "{} {}",
        gap(&held),
        gap(&fresh)
    );
    assert_eq!(held.plots[0].rect[0], fresh.plots[0].rect[0]);
}

#[test]
fn an_update_keeps_or_resets_the_clauses() {
    let old = cars_chart(cars());
    let new = cars_chart(more_cars(4));
    let carried = |options: &UpdateOptions| {
        let mut evaluator = evaluator(&old);
        evaluator.set_selections(brushed(2500.0, 3500.0));
        evaluator.evaluate(&host([320.0, 240.0])).unwrap();
        let prepared = PreparedChart::new(new.clone(), &engine(), &Registry::new()).unwrap();
        evaluator.install(prepared, options).unwrap();
        evaluator.selections()["brush"].clauses.len()
    };
    assert_eq!(carried(&UpdateOptions::new()), 1);
    assert_eq!(carried(&UpdateOptions::new().selections(Carry::Reset)), 0);
    assert_eq!(
        carried(&UpdateOptions::new().selection("brush", Carry::Reset)),
        0
    );

    // A clause of a plot of the old chart that the new chart lacks does not carry, and a clause
    // whose owner neither chart has, such as a plot of another chart, carries.
    let other = cars_chart_of(more_cars(4), "other");
    let mut evaluator = evaluator(&old);
    let mut states = brushed(2500.0, 3500.0);
    let mut elsewhere = states["brush"].clauses[0].clone();
    elsewhere.owner = "elsewhere".into();
    states.get_mut("brush").unwrap().clauses.push(elsewhere);
    evaluator.set_selections(states);
    let prepared = PreparedChart::new(other, &engine(), &Registry::new()).unwrap();
    evaluator.install(prepared, &UpdateOptions::new()).unwrap();
    let clauses = &evaluator.selections()["brush"].clauses;
    let owners: Vec<&str> = clauses.iter().map(|clause| clause.owner.as_str()).collect();
    assert_eq!(owners, ["elsewhere"]);
}

#[test]
fn a_chart_prepares_on_another_thread() {
    fn sendable<T: Send>(_: &T) {}
    let chart = cars_chart(cars());
    let prepared =
        std::thread::spawn(move || PreparedChart::new(chart, &engine(), &Registry::new()).unwrap())
            .join()
            .unwrap();
    sendable(&prepared);
    let mut evaluator = evaluator(&cars_chart(cars()));
    sendable(&evaluator);
    evaluator.install(prepared, &UpdateOptions::new()).unwrap();
    evaluator.evaluate(&host([320.0, 240.0])).unwrap();
}
