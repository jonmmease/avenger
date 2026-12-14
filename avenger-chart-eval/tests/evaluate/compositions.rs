//! Charts of several plots: concats, wraps, empty cells, facets and their titles and labels, tracks
//! and plot sizes, the chart's padding, part rules, merged legends, shared scales across plots, and
//! the titles of compositions, on the cars dataset.

use std::sync::Arc;

use arrow::array::{ArrayRef, Int64Array, RecordBatch};
use avenger_chart::prelude::*;
use avenger_chart_eval::{ChartEvaluator, Registry};
use avenger_style::HostInputs;

use crate::support::*;

/// The number of the scene's texts that are `text`.
fn count(chart: &Chart, size: [f32; 2], text: &str) -> usize {
    let evaluated = evaluate(chart, size);
    (scene_texts(&evaluated.scene.marks).iter())
        .filter(|known| *known == text)
        .count()
}

#[test]
fn a_row_of_plots_shares_its_color_legend() {
    let weights = CartesianLayer::symbol(
        cars_dataset(),
        SymbolMark::builder().x("weight").y("mpg").color("origin"),
    );
    let powers = CartesianLayer::symbol(
        cars_dataset(),
        SymbolMark::builder()
            .x("horsepower")
            .y("mpg")
            .color("origin"),
    );
    let row = |parts: PartRulesBuilder| {
        Chart::builder(Concat::new(Direction::Row).parts(parts).children([
            Plot::cartesian([weights.clone()]),
            Plot::cartesian([powers.clone()]),
        ]))
        .build()
        .unwrap()
    };
    let chart = row(PartRules::builder());
    render(&chart, [640.0, 300.0], "concat-row");

    // The color scale is shared, and the concat merges its legend into one.
    assert_eq!(count(&chart, [640.0, 300.0], "origin"), 1);
    // A rule that keeps legends draws the legend beside each plot.
    let kept = row(PartRules::builder().legend(PartRuleKind::Keep));
    assert_eq!(count(&kept, [640.0, 300.0], "origin"), 2);
    let evaluated = evaluate(&chart, [640.0, 300.0]);
    assert_eq!(evaluated.plots.len(), 2);
    let [left, right] = [evaluated.plots[0].rect, evaluated.plots[1].rect];
    assert!(left[0] + left[2] < right[0], "{left:?} {right:?}");
    // Each plot fits its own `x`.
    assert_ne!(domain(&evaluated, 0), {
        let x = evaluated.plots[1].coords.scale(0).unwrap();
        x.numeric_interval_domain().unwrap()
    });
}

#[test]
fn a_column_with_a_shared_x_draws_one_x_axis() {
    let plot = |y: &str| {
        let symbols =
            CartesianLayer::symbol(cars_dataset(), SymbolMark::builder().x("weight").y(y));
        Plot::cartesian([symbols])
    };
    let column = |rules: PartRulesBuilder| {
        Chart::builder(
            Concat::new(Direction::Column)
                .resolve(Resolve::builder().x(Sharing::Shared))
                .parts(rules)
                .children([plot("mpg"), plot("horsepower")]),
        )
        .build()
        .unwrap()
    };
    let collapsed = column(PartRules::builder());
    render(&collapsed, [360.0, 420.0], "concat-column-shared-x");
    // The axes of the shared `x` collapse into one, below the column, with one title.
    assert_eq!(count(&collapsed, [360.0, 420.0], "weight"), 1);
    let evaluated = evaluate(&collapsed, [360.0, 420.0]);
    let [top, bottom] = [evaluated.plots[0].rect, evaluated.plots[1].rect];
    assert_eq!(top[2], bottom[2], "the plots of a shared x have one width");

    // A rule that keeps the ticks and the labels draws them beside each plot.
    let kept = column(
        PartRules::builder()
            .axis_labels(PartRuleKind::Keep)
            .axis_ticks(PartRuleKind::Keep)
            .axis_title(PartRuleKind::Keep),
    );
    render(&kept, [360.0, 420.0], "concat-column-kept-axes");
    assert_eq!(count(&kept, [360.0, 420.0], "weight"), 2);
}

#[test]
fn a_facet_grid_of_nested_partitions_labels_its_rows_and_columns() {
    // A column that facets the origins, of rows that facet the cylinder counts, with an empty cell
    // where an origin has no cars of a count, so the columns line up.
    let counts = [3_i64, 4, 5, 6, 8];
    let rows = Node::partitions(
        &cars_dataset(),
        "origin",
        PartitionOrder::Ascending,
        |origin| {
            let cells = counts.map(|count| {
                let cell = rows_where(&origin, "cylinders", count);
                let node: NodeBuilder = match cell.num_rows() {
                    0 => Empty::builder().into(),
                    _ => Plot::cartesian([CartesianLayer::symbol(
                        cell,
                        SymbolMark::builder().x("weight").y("mpg"),
                    )])
                    .into(),
                };
                node.partition([PartitionValue::new(
                    "cylinders",
                    Value::scalar(Arc::new(Int64Array::from(vec![count])) as ArrayRef),
                )])
            });
            Ok(Concat::new(Direction::Row)
                .facet("cylinders")
                .children(cells))
        },
    )
    .unwrap();
    let chart = Chart::builder(
        Concat::new(Direction::Column)
            .facet("origin")
            .children(rows),
    )
    .build()
    .unwrap();
    render(&chart, [720.0, 520.0], "facet-grid");

    // Each origin labels its row once, and the columns' labels collapse into one row of labels.
    for origin in ["Europe", "Japan", "USA"] {
        assert_eq!(count(&chart, [720.0, 520.0], origin), 1, "{origin}");
    }
    for cylinders in ["3", "4", "5", "6", "8"] {
        assert_eq!(count(&chart, [720.0, 520.0], cylinders), 1, "{cylinders}");
    }
    assert_eq!(count(&chart, [720.0, 520.0], "cylinders"), 1);
    assert_eq!(count(&chart, [720.0, 520.0], "origin"), 1);
    // Six of the fifteen cells are empty.
    let evaluated = evaluate(&chart, [720.0, 520.0]);
    assert_eq!(evaluated.plots.len(), 9);
    // The axes stand on the edges of the grid, past its empty cells: one `x` axis below each
    // column and one `y` axis beside each row, with one title each.
    assert_eq!(count(&chart, [720.0, 520.0], "weight"), 1);
    assert_eq!(count(&chart, [720.0, 520.0], "mpg"), 1);
    let rects = (evaluated.plots.iter()).map(|plot| plot.rect);
    let [left, bottom] = rects.fold([f32::MAX, 0.0], |[left, bottom], rect| {
        [left.min(rect[0]), bottom.max(rect[1] + rect[3])]
    });
    let texts = scene_text_positions(&evaluated.scene.marks);
    let at = |label: &str| -> Vec<[f32; 2]> {
        (texts.iter())
            .filter(|(text, _)| text == label)
            .map(|(_, position)| *position)
            .collect()
    };
    let (thousands, forties) = (at("4,000"), at("40"));
    assert_eq!(thousands.len(), 5);
    assert!(
        thousands.iter().all(|[_, y]| *y > bottom),
        "{thousands:?} {bottom}"
    );
    assert_eq!(forties.len(), 3);
    assert!(forties.iter().all(|[x, _]| *x < left), "{forties:?} {left}");
}

/// The rows of `table` whose `column` holds `value`.
fn rows_where(table: &RecordBatch, column: &str, value: i64) -> RecordBatch {
    let column = table.column_by_name(column).unwrap();
    let mask = arrow::compute::kernels::cmp::eq(column, &Int64Array::new_scalar(value)).unwrap();
    arrow::compute::filter_record_batch(table, &mask).unwrap()
}

/// The grid of the origins and the cylinder counts, whose column of origins has the `id`
/// `origins` and whose rows of counts have the `id` `counts`, each when it has one.
fn facet_grid(origins: Option<&str>, counts: Option<&str>) -> Chart {
    let rows = Node::partitions(
        &cars_dataset(),
        "origin",
        PartitionOrder::Ascending,
        |origin| {
            let cells = [4_i64, 6].map(|count| {
                let cell = rows_where(&origin, "cylinders", count);
                let node: NodeBuilder = match cell.num_rows() {
                    0 => Empty::builder().into(),
                    _ => Plot::cartesian([CartesianLayer::symbol(
                        cell,
                        SymbolMark::builder().x("weight").y("mpg"),
                    )])
                    .into(),
                };
                node.partition([PartitionValue::new(
                    "cylinders",
                    Value::scalar(Arc::new(Int64Array::from(vec![count])) as ArrayRef),
                )])
            });
            let row = Concat::new(Direction::Row)
                .facet("cylinders")
                .children(cells);
            Ok(match counts {
                Some(id) => row.id(id),
                None => row,
            })
        },
    )
    .unwrap();
    let column = Concat::new(Direction::Column)
        .facet("origin")
        .children(rows);
    let column = match origins {
        Some(id) => column.id(id),
        None => column,
    };
    Chart::builder(column).build().unwrap()
}

#[test]
fn a_plot_holds_the_facets_around_it_that_have_ids() {
    use arrow::array::AsArray;
    use arrow::datatypes::Int64Type;
    use avenger_chart::resolve::PlotFacet;

    let facet = |id: &str, column: &str| PlotFacet {
        id: id.to_string(),
        column: column.to_string(),
    };
    // Two facets, from the root, and the partition of the plot holds the value of each.
    let evaluated = evaluate(&facet_grid(Some("origins"), Some("counts")), [720.0, 520.0]);
    assert!(evaluated.plots.len() > 2);
    for plot in &evaluated.plots {
        assert_eq!(
            plot.facets,
            [facet("origins", "origin"), facet("counts", "cylinders")]
        );
        let partition = &plot.identity.partition;
        let origin = partition["origin"].as_string::<i32>().value(0);
        assert!(["Europe", "Japan", "USA"].contains(&origin));
        let count = partition["cylinders"].as_primitive::<Int64Type>().value(0);
        assert!([4, 6].contains(&count));
    }
    // A facet without an `id` is not among them.
    let evaluated = evaluate(&facet_grid(None, Some("counts")), [720.0, 520.0]);
    for plot in &evaluated.plots {
        assert_eq!(plot.facets, [facet("counts", "cylinders")]);
    }
    let evaluated = evaluate(&facet_grid(None, None), [720.0, 520.0]);
    assert!(evaluated.plots.iter().all(|plot| plot.facets.is_empty()));
    // A concat with an `id` and no facet is no facet.
    let layer =
        || CartesianLayer::symbol(cars_dataset(), SymbolMark::builder().x("weight").y("mpg"));
    let row = Concat::new(Direction::Row)
        .id("row")
        .children([Plot::cartesian([layer()]), Plot::cartesian([layer()])]);
    let evaluated = evaluate(&Chart::builder(row).build().unwrap(), [720.0, 320.0]);
    assert!(evaluated.plots.iter().all(|plot| plot.facets.is_empty()));
}

#[test]
fn a_wrapped_facet_labels_each_panel() {
    let panels = Node::partitions(
        &cars_dataset(),
        "origin",
        PartitionOrder::Ascending,
        |rows| {
            let symbols = CartesianLayer::symbol(rows, SymbolMark::builder().x("weight").y("mpg"));
            Ok(Plot::cartesian([symbols]))
        },
    )
    .unwrap();
    let chart = Chart::builder(Wrap::builder().facet("origin").children(panels))
        .build()
        .unwrap();
    render(&chart, [560.0, 460.0], "facet-wrap");

    // Each panel has its label, and the wrap merges the facets' titles into one.
    for origin in ["Europe", "Japan", "USA"] {
        assert_eq!(count(&chart, [560.0, 460.0], origin), 1, "{origin}");
    }
    assert_eq!(count(&chart, [560.0, 460.0], "origin"), 1);
    // The wrap reflows: a narrow chart stands its panels in more rows.
    let wide = evaluate(&chart, [560.0, 460.0]);
    let narrow = evaluate(&chart, [300.0, 700.0]);
    let rows = |evaluated: &avenger_chart_eval::EvaluatedChart| {
        let mut tops: Vec<f32> = (evaluated.plots.iter()).map(|plot| plot.rect[1]).collect();
        tops.dedup_by(|a, b| (*a - *b).abs() < 0.5);
        tops.len()
    };
    assert!(
        rows(&narrow) > rows(&wide),
        "{} {}",
        rows(&narrow),
        rows(&wide)
    );
}

/// A host that gives a width and leaves the height free, such as an element of a page that takes
/// the width of its container, gets the scene of the height that the chart needs at that width: the
/// height of the styles for a plot without a size, which is taller in a wider host for a plot alone
/// in its chart, a height that follows the width for a plot that keeps its aspect, and more rows
/// for a wrap at a narrower width.
#[test]
fn a_free_height_is_the_height_that_the_chart_needs_at_its_width() {
    let at_width = |chart: &Chart, css: &str, width: f32| {
        let mut evaluator =
            ChartEvaluator::new(chart.clone(), cascade_with(css), engine(), Registry::new())
                .unwrap();
        let host = HostInputs {
            width: Some(width),
            ..Default::default()
        };
        evaluator.evaluate(&host).unwrap()
    };
    let plot = || {
        let symbols =
            CartesianLayer::symbol(cars_dataset(), SymbolMark::builder().x("weight").y("mpg"));
        Plot::cartesian([symbols])
    };
    let plain = Chart::builder(plot()).build().unwrap();

    // A plot without a size takes the width, and the height of the styles: 200 pixels, and more
    // for a plot alone in its chart in a host of 450 pixels or wider, up to 450.
    let [narrow, wide] = [320.0, 640.0].map(|width| at_width(&plain, "", width));
    assert_eq!([narrow.scene.width, wide.scene.width], [320.0, 640.0]);
    assert!(wide.plots[0].rect[2] > narrow.plots[0].rect[2] + 300.0);
    let heights = [320.0, 449.0, 450.0, 600.0, 720.0, 1200.0]
        .map(|width| at_width(&plain, "", width).plots[0].rect[3]);
    assert_eq!(heights, [200.0, 200.0, 300.0, 375.0, 450.0, 450.0]);
    // A rule of the chart's stylesheet takes the place of those heights.
    let css = "plot { contain-intrinsic-height: 120; }";
    assert_eq!(at_width(&plain, css, 800.0).plots[0].rect[3], 120.0);
    // A host that gives no width leaves the plot at its natural size, and a host that gives a
    // height stretches the plot to it.
    let mut evaluator =
        ChartEvaluator::new(plain.clone(), cascade_with(""), engine(), Registry::new()).unwrap();
    let natural = evaluator.evaluate(&HostInputs::default()).unwrap();
    assert_eq!(natural.plots[0].rect[2..], [200.0, 200.0]);
    let short = evaluator
        .evaluate(&HostInputs::sized(800.0, 300.0))
        .unwrap();
    assert_eq!(short.scene.height, 300.0);
    assert!(short.plots[0].rect[3] < 300.0);

    // A plot that keeps its aspect is as tall as its width gives.
    let css = "plot { aspect-ratio: 2; }";
    let [narrow, wide] = [320.0, 640.0].map(|width| at_width(&plain, css, width));
    for evaluated in [&narrow, &wide] {
        let [_, _, width, height] = evaluated.plots[0].rect;
        assert!((width / height - 2.0).abs() < 0.01, "{width} {height}");
    }
    assert!(wide.scene.height > narrow.scene.height + 100.0);

    // A wrap stands its panels in more rows at a narrower width, so the chart is taller.
    let panels = Node::partitions(
        &cars_dataset(),
        "origin",
        PartitionOrder::Ascending,
        |rows| {
            let symbols = CartesianLayer::symbol(rows, SymbolMark::builder().x("weight").y("mpg"));
            Ok(Plot::cartesian([symbols]))
        },
    )
    .unwrap();
    let wrap = Chart::builder(Wrap::builder().facet("origin").children(panels))
        .build()
        .unwrap();
    let rows = |evaluated: &avenger_chart_eval::EvaluatedChart| {
        let mut tops: Vec<f32> = (evaluated.plots.iter()).map(|plot| plot.rect[1]).collect();
        tops.dedup_by(|a, b| (*a - *b).abs() < 0.5);
        tops.len()
    };
    let [narrow, wide] = [300.0, 900.0].map(|width| at_width(&wrap, "", width));
    assert!(
        rows(&narrow) > rows(&wide),
        "{} {}",
        rows(&narrow),
        rows(&wide)
    );
    assert!(narrow.scene.height > wide.scene.height + 100.0);
    // The panels of a wrap keep the height of the styles in a wide host.
    for panel in &wide.plots {
        assert_eq!(panel.rect[3], 200.0);
    }
}

/// A chart whose plot has a fixed width needs that width with its guides. In a narrower host its
/// layout reaches past its canvas, and its smallest size gives the width at which it fits, where
/// an evaluation no longer overflows.
#[test]
fn a_chart_wider_than_its_host_overflows_and_gives_the_width_that_it_needs() {
    let plot = |width: Option<f32>| {
        let color = Encoding::scaled_field("origin");
        let symbols = CartesianLayer::symbol(
            cars_dataset(),
            SymbolMark::builder().x("weight").y("mpg").color(color),
        );
        match width {
            Some(width) => Plot::cartesian([symbols]).width(width),
            None => Plot::cartesian([symbols]),
        }
    };
    let fixed = Chart::builder(plot(Some(400.0))).build().unwrap();
    let mixed =
        Chart::builder(Concat::new(Direction::Row).children([plot(Some(400.0)), plot(None)]))
            .build()
            .unwrap();
    let free = Chart::builder(plot(None)).build().unwrap();
    let at = |evaluator: &mut ChartEvaluator, width: f32| {
        let host = HostInputs {
            width: Some(width),
            ..Default::default()
        };
        evaluator.evaluate(&host).unwrap()
    };

    let mut first = evaluator(&fixed);
    assert!(!first.overflows_width());
    assert_eq!(first.min_size().unwrap(), None);
    // The natural width of the chart is the width of its plot with its axis and its legend.
    let natural = first.evaluate(&HostInputs::default()).unwrap().scene.width;
    assert!(natural > 450.0, "{natural}");
    assert!(!first.overflows_width());
    // A host that holds the plot and cuts the legend overflows too.
    for width in [320.0, 450.0] {
        let evaluated = at(&mut first, width);
        assert_eq!(evaluated.scene.width, width);
        assert!(first.overflows_width(), "{width}");
        let [needed, _] = first.min_size().unwrap().unwrap();
        assert!((needed - natural).abs() < 0.5, "{needed} {natural}");
    }
    at(&mut first, 700.0);
    assert!(!first.overflows_width());

    // At the width that it needs, rounded up, a chart fits, and needs no more than that width.
    for chart in [&fixed, &mixed] {
        let mut second = evaluator(chart);
        at(&mut second, 320.0);
        assert!(second.overflows_width());
        let floor = second.min_size().unwrap().unwrap()[0].ceil();
        at(&mut second, floor);
        assert!(!second.overflows_width(), "{floor}");
        let [needed, _] = second.min_size().unwrap().unwrap();
        assert!(needed <= floor, "{needed} {floor}");
    }

    // A plot without a size gives its width up, so its chart fits a narrow host.
    let mut second = evaluator(&free);
    at(&mut second, 200.0);
    assert!(!second.overflows_width());
    assert!(second.min_size().unwrap().unwrap()[0] < 200.0);
}

/// A row height that is a share with a maximum gives each row of a wrap its share of the height,
/// up to the maximum, as a track of avenger-layout with a maximum does.
#[test]
fn a_wrap_with_a_row_height_share_stops_its_rows_at_the_maximum() {
    let wrap = |row_height: Option<TrackBuilder>| {
        let panels = Node::partitions(
            &cars_dataset(),
            "origin",
            PartitionOrder::Ascending,
            |rows| {
                let symbols =
                    CartesianLayer::symbol(rows, SymbolMark::builder().x("weight").y("mpg"));
                Ok(Plot::cartesian([symbols]))
            },
        )
        .unwrap();
        let wrap = Wrap::builder().facet("origin").max_columns(1);
        let wrap = match row_height {
            Some(row_height) => wrap.row_height(row_height),
            None => wrap,
        };
        Chart::builder(wrap.children(panels)).build().unwrap()
    };
    let heights = |chart: &Chart| -> Vec<f32> {
        (evaluate(chart, [400.0, 900.0]).plots.iter())
            .map(|plot| plot.rect[3])
            .collect()
    };
    let shared = heights(&wrap(Some(Track::share(1.0))));
    let capped = heights(&wrap(Some(Track::share(1.0).max(150.0))));
    assert_eq!(shared.len(), 3);
    assert_eq!(capped.len(), 3);
    for (shared, capped) in shared.iter().zip(&capped) {
        assert!(*capped <= 150.0, "{capped}");
        assert!(capped < shared, "{capped} {shared}");
    }
    // A share of weight 1 is the height of a row without a size.
    assert_eq!(heights(&wrap(None)), shared);
}

#[test]
fn an_empty_cell_keeps_its_track() {
    let plot = || {
        let symbols =
            CartesianLayer::symbol(cars_dataset(), SymbolMark::builder().x("weight").y("mpg"));
        Plot::cartesian([symbols])
    };
    let chart = Chart::builder(Concat::new(Direction::Row).children([
        NodeBuilder::from(plot()),
        Empty::builder().into(),
        plot().into(),
    ]))
    .build()
    .unwrap();
    let evaluated = evaluate(&chart, [600.0, 240.0]);
    let [first, second] = [evaluated.plots[0].rect, evaluated.plots[1].rect];
    // The empty middle cell keeps a track as wide as a plot's.
    let gap = second[0] - (first[0] + first[2]);
    assert!(gap > first[2] * 0.5, "{first:?} {second:?}");
}

#[test]
fn a_plot_width_fixes_its_column_and_the_padding_surrounds_the_chart() {
    let plot = |width: Option<f32>| {
        let symbols =
            CartesianLayer::symbol(cars_dataset(), SymbolMark::builder().x("weight").y("mpg"));
        let plot = Plot::cartesian([symbols]);
        match width {
            Some(width) => plot.width(width),
            None => plot,
        }
    };
    let chart = |padding: f32| {
        Chart::builder(Concat::new(Direction::Row).children([plot(Some(120.0)), plot(None)]))
            .padding_top(padding)
            .padding_right(padding)
            .padding_bottom(padding)
            .padding_left(padding)
            .build()
            .unwrap()
    };
    let evaluated = evaluate(&chart(5.0), [640.0, 300.0]);
    assert!((evaluated.plots[0].rect[2] - 120.0).abs() < 0.5);
    assert!(evaluated.plots[1].rect[2] > 120.0);
    // A wider padding moves the plots in and leaves the scene's size alone.
    let padded = evaluate(&chart(40.0), [640.0, 300.0]);
    assert_eq!(padded.scene.width, 640.0);
    assert!(padded.plots[0].rect[1] > evaluated.plots[0].rect[1] + 30.0);
}

#[test]
fn titles_of_compositions_run_along_their_side() {
    let plot = |title: &str| {
        let symbols = CartesianLayer::symbol(
            cars_dataset(),
            SymbolMark::builder().x("weight").y("mpg").color("origin"),
        );
        Plot::cartesian([symbols]).title(title)
    };
    let chart = Chart::builder(
        Concat::new(Direction::Row)
            .title(
                Title::builder()
                    .text("Fuel economy")
                    .subtitle("By weight, in two panels"),
            )
            .children([plot("Left"), plot("Right")]),
    )
    .build()
    .unwrap();
    render(&chart, [640.0, 320.0], "concat-titles");
    for title in ["Fuel economy", "Left", "Right"] {
        assert_eq!(count(&chart, [640.0, 320.0], title), 1, "{title}");
    }
}

#[test]
fn stack_flow_reflows_at_the_padded_breakpoint() {
    use avenger_chart::proto::{Direction, FlowPanel, FlowWrap, Panel, TextBox};
    for wrap in [FlowWrap::Greedy, FlowWrap::Column] {
        let items = ["a", "b", "c"].map(|name| {
            Panel::new(Direction::Row)
                .id(name)
                .interactive(true)
                .children([TextBox::new(name).min_width(60.)])
        });
        let chart = Chart::builder(
            FlowPanel::builder()
                .children(items)
                .wrap_mode(wrap)
                .padding(4.),
        )
        .padding_left(0.)
        .padding_right(0.)
        .padding_top(0.)
        .padding_bottom(0.)
        .build()
        .unwrap();
        let mut eval = evaluator(&chart);
        for width in [200., 199., 200.] {
            let evaluated = eval.evaluate(&host([width, 200.])).unwrap();
            let boxes = evaluated.boxes;
            assert_eq!(boxes.len(), 3);
            let rects = boxes.iter().map(|b| b.rect).collect::<Vec<_>>();
            let [x, y, w, h] = rects[0];
            assert_eq!([x, y, w], [4., 4., 60.], "{rects:?}");
            assert_eq!(
                rects[1][0],
                if width == 200. || wrap == FlowWrap::Greedy {
                    70.
                } else {
                    4.
                },
                "{rects:?}"
            );
            assert_eq!(
                rects[2][1],
                if width == 200. {
                    4.
                } else if wrap == FlowWrap::Greedy {
                    4. + h + 6.
                } else {
                    4. + 2. * (h + 6.)
                },
                "{rects:?}"
            );
        }
    }
}

#[test]
fn stack_text_reserves_the_candidate_width_and_uses_the_right_edge() {
    use avenger_chart::proto::{Direction, Panel, TextAlign, TextBox};
    let draw = |s: &str| {
        let chart = Chart::builder(
            Panel::new(Direction::Row).children([
                TextBox::new(s)
                    .measure_over(Value::list(Arc::new(arrow::array::StringArray::from(
                        vec!["100", "99"],
                    ))))
                    .text_align(TextAlign::End),
                TextBox::new("after"),
            ]),
        )
        .build()
        .unwrap();
        scene_text_positions(&evaluate(&chart, [400., 100.]).scene.marks)
    };
    let a = draw("9");
    let b = draw("100");
    assert_eq!(a.len(), 2);
    assert_eq!(a[0].1, b[0].1);
    assert_eq!(a[1].1, b[1].1);
    assert!(draw("10000")[1].1[0] > b[1].1[0]);
}

#[test]
fn stack_keeps_the_concats_tracks_and_legend_together_in_one_slot() {
    use avenger_chart::proto::{Node, Panel};
    let plot = || {
        Plot::cartesian([CartesianLayer::symbol(
            cars_dataset(),
            SymbolMark::builder().x("weight").y("mpg").color("origin"),
        )])
        .width(100.)
        .height(80.)
    };
    let pair = Concat::new(Direction::Row).children([plot(), plot()]);
    let chart = Chart::builder(
        Panel::new(Direction::Row).children([Node::concat(pair), Node::plot(plot())]),
    )
    .build()
    .unwrap();
    let out = evaluate(&chart, [900., 240.]);
    assert_eq!(out.plots.len(), 3);
    assert_eq!(
        scene_texts(&out.scene.marks)
            .iter()
            .filter(|s| *s == "origin")
            .count(),
        2
    );
    let rects = out.plots.iter().map(|plot| plot.rect).collect::<Vec<_>>();
    assert!(rects.iter().all(|r| (r[2] - 100.).abs() < 0.5), "{rects:?}");
    assert!(
        rects.windows(2).all(|pair| pair[0][0] + 100. < pair[1][0]),
        "{rects:?}"
    );
}

#[test]
fn stack_stretch_grows_the_target_and_preserves_the_contents() {
    use avenger_chart::proto::{Panel, StackAlign, TextBox};
    let row = |id: &str, width| {
        Panel::new(Direction::Row)
            .id(id)
            .interactive(true)
            .children([TextBox::new(id).min_width(width), TextBox::new("end")])
    };
    let chart = Chart::builder(
        Panel::new(Direction::Column)
            .align_items(StackAlign::Stretch)
            .children([row("a", 25.), row("b", 80.)]),
    )
    .padding_left(0.)
    .padding_right(0.)
    .build()
    .unwrap();
    let mut eval = evaluator(&chart);
    for width in [240., 360.] {
        let out = eval.evaluate(&host([width, 180.])).unwrap();
        assert_eq!(out.boxes.len(), 2);
        for b in out.boxes {
            assert_eq!(b.rect[2], width);
        }
        let ends = scene_text_positions(&out.scene.marks)
            .into_iter()
            .filter(|(s, _)| s == "end")
            .map(|(_, pos)| pos[0])
            .collect::<Vec<_>>();
        assert_eq!(ends, [31., 86.]);
    }
}

#[test]
fn stack_root_only_hits_its_measured_box() {
    use avenger_chart::proto::{Panel, TextBox};
    let chart = Chart::builder(
        Panel::new(Direction::Row)
            .padding(4.)
            .interactive(true)
            .id("pick")
            .children([
                TextBox::new("a").min_width(14.),
                TextBox::new("b").min_width(40.),
            ]),
    )
    .padding_left(0.)
    .padding_top(0.)
    .build()
    .unwrap();
    let out = evaluate(&chart, [400., 200.]);
    let b = &out.boxes[0];
    assert_eq!(b.rect[2], 68., "{b:?}");
    assert!(b.contains([1., 1.]));
    assert!(
        !b.contains([390., 190.]) && !b.contains([5., 150.]),
        "{b:?}"
    );
}

#[test]
fn stack_wrap_has_a_facet_header_on_each_label_and_target() {
    use avenger_chart::proto::{Panel, TextBox};
    let panels = Node::partitions(&cars_dataset(), "origin", PartitionOrder::Ascending, |_| {
        Ok(Panel::new(Direction::Row)
            .id("pick")
            .interactive(true)
            .children([TextBox::new("pick")]))
    })
    .unwrap();
    let chart = Chart::builder(Wrap::builder().facet("origin").children(panels))
        .build()
        .unwrap();
    let out = evaluate(&chart, [600., 180.]);
    let labels = scene_texts(&out.scene.marks);
    for origin in ["Europe", "Japan", "USA"] {
        assert!(labels.iter().any(|s| s == origin), "{labels:?}");
    }
    assert_eq!(out.boxes.len(), 3);
    assert_ne!(out.boxes[0].panel, out.boxes[1].panel);
}

fn playfield() -> NodeBuilder {
    let dot = CanvasLayer::symbol(
        cars_dataset().slice(0, 1),
        SymbolMark::builder()
            .x(Encoding::direct_value(50.))
            .y(Encoding::direct_value(25.)),
    );
    Plot::canvas(CanvasPlot::new([dot]).options(Canvas::builder().view_box([100., 50.]))).into()
}

fn badge() -> NodeBuilder {
    use avenger_chart::proto::{Panel, TextBox};
    Panel::new(Direction::Row)
        .id("badge")
        .interactive(true)
        .children([TextBox::new("9").min_width(42.)])
        .into()
}

#[test]
fn overlay_anchors_follow_the_chart_or_the_letterboxed_plot() {
    use avenger_chart::proto::{Anchored, OverlayAnchor::*, OverlayReference, TextBox};
    for (anchor, x, y) in [
        (TopLeft, 0., 0.),
        (Top, 0.5, 0.),
        (TopRight, 1., 0.),
        (Left, 0., 0.5),
        (Center, 0.5, 0.5),
        (Unspecified, 0.5, 0.5),
        (Right, 1., 0.5),
        (BottomLeft, 0., 1.),
        (Bottom, 0.5, 1.),
        (BottomRight, 1., 1.),
    ] {
        let nested = Anchored::builder().children([playfield(), TextBox::new("note").into()]);
        for relative in [OverlayReference::Chart, OverlayReference::Plot] {
            let chart = Chart::builder(
                Anchored::builder()
                    .children([nested.clone().into(), badge()])
                    .relative_to(relative)
                    .anchor(anchor)
                    .inset(8.)
                    .dx(-12.)
                    .dy(4.),
            )
            .padding_left(0.)
            .padding_right(0.)
            .padding_top(0.)
            .padding_bottom(0.)
            .build()
            .unwrap();
            let mut eval = evaluator(&chart);
            for [width, height] in [[300., 300.], [400., 200.]] {
                let result = eval.evaluate(&host([width, height])).unwrap();
                let [left, top, w, h] = result.boxes[0].rect;
                let gutter = if relative == OverlayReference::Plot {
                    (height - width / 2.) / 2.
                } else {
                    0.
                };
                assert_eq!(w, 42.);
                assert_eq!(left, -4. + x * (width - 16. - w));
                assert_eq!(top, gutter + 12. + y * (height - 2. * gutter - 16. - h));
                assert_eq!(result.plots[0].rect, [0., 0., width, height]);
            }
        }
    }
}

#[test]
fn overlay_uses_the_plot_inside_the_guides_in_each_coordinate_system() {
    use avenger_chart::proto::{Anchored, OverlayAnchor, OverlayReference};
    let plots = [
        Plot::cartesian([CartesianLayer::symbol(
            cars_dataset(),
            SymbolMark::builder().x("weight").y("mpg").color("origin"),
        )]),
        Plot::polar([PolarLayer::symbol(
            cars_dataset(),
            PolarSymbolMark::builder().theta("weight").radius("mpg"),
        )]),
        #[cfg(feature = "geo")]
        Plot::geo(GeoPlot::new(
            Geo::new(Projection::builtin(ProjectionType::Mercator)),
            [GeoLayer::symbol(
                cars_dataset(),
                GeoSymbolMark::builder().longitude("mpg").latitude("mpg"),
            )],
        )),
    ];
    for plot in plots {
        let plot = plot.title("Measurements");
        let size = [500., 320.];
        let plain = evaluate(&Chart::builder(plot.clone()).build().unwrap(), size);
        let [x, y, w, _] = plain.plots[0].rect;
        for (relative, right, top) in [
            (OverlayReference::Plot, x + w, y),
            (OverlayReference::Chart, size[0], 0.),
        ] {
            let chart = Chart::builder(
                Anchored::builder()
                    .children([plot.clone().into(), badge()])
                    .anchor(OverlayAnchor::TopRight)
                    .relative_to(relative)
                    .inset(8.),
            )
            .build()
            .unwrap();
            let result = evaluate(&chart, size);
            assert_eq!(result.plots[0].rect, plain.plots[0].rect);
            let [left, t, width, _] = result.boxes[0].rect;
            assert!((left + width - (right - 8.)).abs() < 0.01);
            assert!((t - (top + 8.)).abs() < 0.01);
        }
    }
}

#[test]
fn overlay_stretches_only_the_requested_axes_and_clips_before_offsets() {
    use avenger_chart::proto::{Anchored, OverlayReference, OverlayStretch::*};
    for stretch in [X, Y, Both] {
        let chart = Chart::builder(
            Anchored::builder()
                .children([playfield(), badge()])
                .stretch(stretch)
                .inset(8.),
        )
        .build()
        .unwrap();
        let result = evaluate(&chart, [300., 200.]);
        let [_, _, w, h] = result.boxes[0].rect;
        assert_eq!(w, if stretch == Y { 42. } else { 284. });
        if stretch == X {
            assert!(h < 40.)
        } else {
            assert_eq!(h, 184.)
        }
    }
    for relative in [OverlayReference::Chart, OverlayReference::Plot] {
        for clip in [Option::None, Some(false), Some(true)] {
            let mut overlay = Anchored::builder()
                .children([playfield(), badge()])
                .relative_to(relative)
                .anchor(avenger_chart::proto::OverlayAnchor::TopLeft)
                .dy(-5.);
            if let Some(c) = clip {
                overlay = overlay.clip(c);
            }
            let chart = Chart::builder(overlay)
                .padding_left(0.)
                .padding_right(0.)
                .padding_top(0.)
                .padding_bottom(0.)
                .build()
                .unwrap();
            let result = evaluate(&chart, [300., 300.]);
            let b = &result.boxes[0];
            let top = if relative == OverlayReference::Plot {
                75.
            } else {
                0.
            };
            assert!(b.contains([10., top + 1.]));
            assert_eq!(
                b.contains([10., top - 1.]),
                !clip.unwrap_or(relative == OverlayReference::Plot)
            );
        }
    }
}

#[test]
fn overlay_preserves_facet_headers_shared_scales_and_base_geometry() {
    use avenger_chart::proto::{Anchored, OverlayReference, TextBox};
    let draw = |decorated| {
        let cells = Node::partitions(
            &cars_dataset(),
            "origin",
            PartitionOrder::Ascending,
            |rows| {
                let p = Plot::cartesian([CartesianLayer::symbol(
                    rows,
                    SymbolMark::builder().x("weight").y("mpg").color("origin"),
                )])
                .title("Measurements");
                let node: NodeBuilder = if decorated {
                    Anchored::builder()
                        .relative_to(OverlayReference::Plot)
                        .children([NodeBuilder::from(p), TextBox::new("badge").into()])
                        .into()
                } else {
                    p.into()
                };
                Ok(node)
            },
        )
        .unwrap();
        let chart = Chart::builder(Wrap::builder().facet("origin").children(cells))
            .build()
            .unwrap();
        evaluate(&chart, [720., 360.])
    };
    let plain = draw(false);
    let decorated = draw(true);
    let labels = scene_texts(&decorated.scene.marks);
    for (index, origin) in ["Europe", "Japan", "USA"].iter().enumerate() {
        assert!(labels.iter().any(|s| s == origin));
        assert_eq!(plain.plots[index].rect, decorated.plots[index].rect);
        assert_eq!(plain.plots[index].identity, decorated.plots[index].identity);
        assert_eq!(
            plain.plots[index]
                .coords
                .scale(0)
                .unwrap()
                .numeric_interval_domain()
                .unwrap(),
            decorated.plots[index]
                .coords
                .scale(0)
                .unwrap()
                .numeric_interval_domain()
                .unwrap()
        );
    }
}

#[test]
fn overlay_clip_applies_to_nested_paint_at_both_device_scales() {
    use avenger_chart::proto::{Anchored, OverlayAnchor, OverlayReference, OverlayStretch};
    let paint = Plot::canvas([CanvasLayer::rect(
        cars_dataset().slice(0, 1),
        CanvasRectMark::builder().fill(Encoding::direct_value("#ff0000")),
    )]);
    for clip in [false, true] {
        let nested = Anchored::builder()
            .children([playfield(), NodeBuilder::from(paint.clone())])
            .stretch(OverlayStretch::Both)
            .clip(false);
        let chart = Chart::builder(
            Anchored::builder()
                .relative_to(OverlayReference::Plot)
                .anchor(OverlayAnchor::TopLeft)
                .dy(-10.)
                .stretch(OverlayStretch::Both)
                .children([playfield(), NodeBuilder::from(nested)])
                .clip(clip),
        )
        .padding_left(0.)
        .padding_right(0.)
        .padding_top(0.)
        .padding_bottom(0.)
        .build()
        .unwrap();
        let out = evaluate(&chart, [100., 100.]);
        let svg = avenger_svg::SvgRenderer::new()
            .render_scene_graph(&out.scene, &engine())
            .unwrap();
        for scale in [1, 2] {
            let image = avenger_render_fixtures::raster::svg_to_png(&svg, scale as f32);
            let red = |y| image.get_pixel(50 * scale, y * scale).0 == [255, 0, 0, 255];
            assert!(red(30));
            assert_eq!(red(20), !clip);
        }
    }
}

#[test]
fn overlay_in_a_stack_includes_the_plot_title_and_legend() {
    use avenger_chart::proto::{Anchored, OverlayAnchor, Panel, TextBox};
    let plot = Plot::cartesian([CartesianLayer::symbol(
        cars_dataset(),
        SymbolMark::builder().x("weight").y("mpg").color("origin"),
    )])
    .title("Measurements");
    let left = Anchored::builder()
        .children([plot.into(), badge()])
        .anchor(OverlayAnchor::TopRight);
    let chart = Chart::builder(
        Panel::new(Direction::Row).children([NodeBuilder::from(left), TextBox::new("Side").into()]),
    )
    .build()
    .unwrap();
    let out = evaluate(&chart, [700., 400.]);
    let [x, y, w, _] = out.plots[0].rect;
    let [left, top, width, _] = out.boxes[0].rect;
    assert!(
        top < y && left + width > x + w,
        "{:?} {:?}",
        out.boxes[0].rect,
        out.plots[0].rect
    );
}

#[test]
fn stacks_shrink_plot_preferences_and_flow_wraps_at_their_natural_widths() {
    use avenger_chart::proto::{FlowPanel, Panel, Track};
    let rails = || {
        [(60., 160.), (40., 90.)].map(|(min, preferred)| {
            let layer = CartesianLayer::symbol(cars(), SymbolMark::builder().x("weight"));
            Plot::cartesian(CartesianPlot::new([layer]).no_guides())
                .min_width(min)
                .preferred_width(preferred)
                .height(20.)
        })
    };
    let stack = Panel::new(Direction::Row)
        .children(rails())
        .tracks([Track::share(2.), Track::share(1.)]);
    let chart = Chart::builder(stack)
        .padding_left(0.)
        .padding_right(0.)
        .build()
        .unwrap();
    let mut eval = evaluator(&chart);
    for (width, expected) in [
        (181., [110., 65.]),
        (106., [60., 40.]),
        (286., [180., 100.]),
    ] {
        let out = eval.evaluate(&host([width, 100.])).unwrap();
        assert_eq!(
            [out.plots[0].rect[2], out.plots[1].rect[2]],
            expected,
            "{width}"
        );
    }
    let chart = Chart::builder(FlowPanel::builder().children(rails()))
        .padding_left(0.)
        .padding_right(0.)
        .build()
        .unwrap();
    for width in [256., 255.] {
        let out = evaluate(&chart, [width, 100.]);
        assert_eq!(out.plots[0].rect[1] == out.plots[1].rect[1], width == 256.);
    }
}

#[test]
fn hosted_controls_pack_by_minimum_then_grow_the_flexible_rail() {
    use avenger_chart::proto::{Panel, ScopeKind, Side, Track};
    let base = Plot::cartesian(
        CartesianPlot::new([CartesianLayer::symbol(
            cars(),
            SymbolMark::builder().x("weight"),
        )])
        .no_guides(),
    );
    let item = |id: &str, min: f32, preferred: f32| {
        let plot = Plot::cartesian(
            CartesianPlot::new([CartesianLayer::symbol(
                cars(),
                SymbolMark::builder().x("weight"),
            )])
            .no_guides(),
        )
        .min_width(min)
        .preferred_width(preferred)
        .height(20.);
        let track = if id == "rail" {
            Track::share(1.).max(260.)
        } else {
            Track::builder()
        };
        Chart::builder(Panel::new(Direction::Row).children([plot]).tracks([track]))
            .build()
            .unwrap()
            .with_scope(id, ScopeKind::Component)
            .as_guide(Side::Bottom)
            .unwrap()
    };
    let chart = Chart::builder(base.overlay([
        item("left", 30., 30.),
        item("rail", 80., 200.),
        item("end", 100., 100.),
    ]))
    .padding_left(0.)
    .padding_right(0.)
    .build()
    .unwrap();
    let mut eval = evaluator(&chart);
    for (width, rail, wrap) in [
        (304., 150., false),
        (234., 80., false),
        (233., 191., true),
        (400., 246., false),
        (520., 260., false),
    ] {
        let result = eval.evaluate(&host([width, 220.])).unwrap();
        let areas: Vec<_> = result.plots.iter().map(|p| p.rect).collect();
        assert_eq!(areas.len(), 4);
        assert_eq!(areas[1][2], 30., "{width}: {areas:?}");
        assert_eq!(areas[2][2], rail, "{width}: {areas:?}");
        assert_eq!(areas[3][1] > areas[1][1], wrap, "{width}: {areas:?}");
    }
}

#[test]
fn a_hosted_flow_remeasures_its_height_and_keeps_one_outer_box() {
    use avenger_chart::proto::{FlowPanel, Panel, ScopeKind, Side, TextBox};
    let children = ["A", "B", "C"].map(|id| {
        Panel::new(Direction::Row)
            .id(id)
            .interactive(true)
            .children([TextBox::new(id).min_width(60.)])
    });
    let flow = Chart::builder(FlowPanel::builder().children(children).padding(4.))
        .build()
        .unwrap()
        .with_scope("tags", ScopeKind::Component)
        .focusable()
        .as_guide(Side::Bottom)
        .unwrap();
    let base = Plot::cartesian(
        CartesianPlot::new([CartesianLayer::symbol(
            cars(),
            SymbolMark::builder().x("weight"),
        )])
        .no_guides(),
    );
    let chart = Chart::builder(base.overlay([flow]))
        .padding_left(0.)
        .padding_right(0.)
        .build()
        .unwrap();
    let mut eval = evaluator(&chart);
    for width in [200., 199., 500.] {
        let result = eval.evaluate(&host([width, 220.])).unwrap();
        assert_eq!(result.boxes.len(), 4);
        let outer = result.boxes.iter().find(|b| b.ring.is_some()).unwrap();
        let items = result
            .boxes
            .iter()
            .filter(|b| b.target.is_some())
            .collect::<Vec<_>>();
        assert_eq!(outer.rect[2], width.min(200.));
        assert_eq!(items[0].rect[0], outer.rect[0] + 4.);
        assert_eq!(items[0].rect[1], outer.rect[1] + 4.);
        assert_eq!(
            items[0].rect[1] < items[2].rect[1],
            width < 200.,
            "{:?}",
            result.boxes
        );
        assert!(outer.rect[1] + outer.rect[3] >= items[2].rect[1] + items[2].rect[3] + 3.99);
        assert_eq!(count(&chart, [width, 220.], "C"), 1);
    }
}

#[test]
fn a_hosted_plot_reserves_space_only_for_requested_guides() {
    use avenger_chart::proto::{Panel, ScopeKind, Side};
    for explicit in [false, true] {
        let mut x = Encoding::scaled_field("weight");
        let mut color = Encoding::scaled_field("origin");
        if explicit {
            x = x.axis(Axis::builder().title("Frame"));
            color = color.legend(Legend::builder().title("Source"));
        }
        let slider = Plot::cartesian([CartesianLayer::symbol(
            cars_dataset(),
            SymbolMark::builder().x(x).color(color),
        )])
        .width(170.)
        .height(28.);
        let view = Chart::builder(Panel::new(Direction::Row).children([slider]))
            .build()
            .unwrap()
            .with_scope("slider", ScopeKind::Component)
            .as_guide(Side::Bottom)
            .unwrap();
        let host = Plot::cartesian([CartesianLayer::symbol(
            cars_dataset(),
            SymbolMark::builder().x("mpg"),
        )]);
        let chart = Chart::builder(host.overlay([view])).build().unwrap();
        let size = [620., 410.];
        for title in ["Frame", "Source"] {
            assert_eq!(count(&chart, size, title), usize::from(explicit), "{title}");
        }
        for title in ["weight", "origin"] {
            assert_eq!(count(&chart, size, title), 0, "{title}");
        }
        assert_eq!(count(&chart, size, "mpg"), 1);
    }
}

#[test]
fn a_capped_control_leaves_the_rest_of_the_line_for_its_neighbor() {
    use avenger_chart::proto::Side;
    let plot = || {
        Plot::cartesian(
            CartesianPlot::new([CartesianLayer::symbol(
                cars(),
                SymbolMark::builder().x("weight"),
            )])
            .no_guides(),
        )
    };
    let make = |p| {
        Chart::builder(p)
            .build()
            .unwrap()
            .as_guide(Side::Bottom)
            .unwrap()
    };
    let rail = || plot().min_width(80.).preferred_width(160.).height(20.);
    let chart = Chart::builder(plot().overlay([make(rail().max_width(240.)), make(rail())]))
        .padding_left(0.)
        .padding_right(0.)
        .build()
        .unwrap();
    let out = evaluate(&chart, [600., 220.]);
    let first = out.plots[1].rect;
    let second = out.plots[2].rect;
    assert_eq!(first[2], 240.);
    assert_eq!(second[0], first[0] + first[2]);
    assert_eq!(second[2], 360.);

    // The cap is on the drawing area. The local legend takes a separate share.
    let with_legend = Plot::cartesian([CartesianLayer::symbol(
        cars_dataset(),
        SymbolMark::builder()
            .color(Encoding::scaled_field("origin").legend(Legend::builder().title("Source"))),
    )])
    .preferred_width(160.)
    .max_width(160.)
    .height(90.);
    let chart = Chart::builder(plot().overlay([make(with_legend), make(rail())]))
        .padding_left(0.)
        .padding_right(0.)
        .build()
        .unwrap();
    let out = evaluate(&chart, [600., 300.]);
    assert_eq!(out.plots[1].rect[2], 160.);
    assert!(out.plots[2].rect[0] > 160.);
    assert_eq!(count(&chart, [600., 300.], "Source"), 1);
}

#[test]
fn reading_a_host_color_scale_adds_no_categories_or_legends() {
    use arrow::array::StringArray;
    use avenger_chart::proto::{Channel, ScopeKind, Side};
    let plot = |values: Vec<Option<&str>>| {
        let table =
            RecordBatch::try_from_iter([("kind", Arc::new(StringArray::from(values)) as ArrayRef)])
                .unwrap();
        Plot::cartesian([CartesianLayer::symbol(
            table,
            SymbolMark::builder().color("kind"),
        )])
    };
    let view = Chart::builder(plot(vec![Some("alpha"), Some("other"), None]))
        .build()
        .unwrap()
        .with_scope("reader", ScopeKind::Component)
        .as_control(Side::Bottom, &[Channel::Color])
        .unwrap();
    let chart = Chart::builder(plot(vec![Some("alpha"), Some("beta")]).overlay([view]))
        .build()
        .unwrap();
    let size = [420., 280.];
    for word in ["alpha", "beta", "kind"] {
        assert_eq!(count(&chart, size, word), 1, "{word}");
    }
    assert_eq!(count(&chart, size, "other"), 0);
}

#[test]
fn repeated_stacks_reflow_at_fractional_widths_without_moving_the_labels() {
    use avenger_chart::proto::{FlowPanel, Panel, TextBox};
    let items = (0..48).map(|i| {
        Panel::new(Direction::Row)
            .id(format!("item{i}"))
            .interactive(true)
            .padding(4.)
            .children([TextBox::new("A").min_width(52.5)])
    });
    let chart = Chart::builder(FlowPanel::builder().children(items).gap(6.))
        .padding_left(0.)
        .padding_right(0.)
        .build()
        .unwrap();
    let mut eval = evaluator(&chart);
    // Three items at 60.5 px each and two gaps at 6 px each.
    for (width, columns) in [(193.5, 3), (193.25, 2), (525.5, 7), (193.5, 3)] {
        let out = eval
            .evaluate(&HostInputs {
                width: Some(width),
                ..Default::default()
            })
            .unwrap();
        let first = &out.boxes[0];
        assert_eq!(out.boxes.len(), 48);
        assert_eq!(first.rect[2], 60.5);
        assert_eq!(
            out.boxes
                .iter()
                .take_while(|item| item.rect[1] == first.rect[1])
                .count(),
            columns
        );
        assert_eq!(out.boxes[1].rect[0] - first.rect[0], 66.5);
        assert_eq!(
            scene_texts(&out.scene.marks)
                .iter()
                .filter(|s| *s == "A")
                .count(),
            48
        );
        let [_, y, _, h] = out.boxes[47].rect;
        assert!(y + h <= out.scene.height);
    }
}
