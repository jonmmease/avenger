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
    let css = "plot-area { contain-intrinsic-height: 120; }";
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
    let css = "plot-area { aspect-ratio: 2; }";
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
    let shared = heights(&wrap(Some(Track::fr(1.0))));
    let capped = heights(&wrap(Some(Track::fr(1.0).max(150.0))));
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
fn layout_reflows_at_the_padded_breakpoint() {
    use avenger_chart::proto::{FlexWrap, Layout, TextBox};
    let items = ["a", "b", "c"].map(|name| {
        Layout::builder()
            .gap(6.)
            .id(name)
            .interactive(true)
            .children([TextBox::new(name).min_width(60.)])
    });
    let chart = Chart::builder(
        Layout::builder()
            .flex_wrap(FlexWrap::Wrap)
            .gap(6.)
            .children(items)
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
        assert_eq!(rects[1][0], 70., "{rects:?}");
        assert_eq!(
            rects[2][1],
            if width == 200. { 4. } else { 4. + h + 6. },
            "{rects:?}"
        );
    }
}

#[test]
fn layout_text_reserves_the_candidate_width_and_uses_the_right_edge() {
    use avenger_chart::proto::{Layout, TextAlign, TextBox};
    let draw = |s: &str| {
        let chart = Chart::builder(
            Layout::builder().gap(6.).children([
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
fn layout_keeps_the_concats_tracks_and_legend_together_in_one_slot() {
    for grid in [false, true] {
        check_nested_concat(grid);
    }
}

fn check_nested_concat(grid: bool) {
    use avenger_chart::proto::{Layout, Node};
    let plot = || {
        Plot::cartesian([CartesianLayer::symbol(
            cars_dataset(),
            SymbolMark::builder().x("weight").y("mpg").color("origin"),
        )])
        .width(100.)
        .height(80.)
    };
    let pair = Concat::new(Direction::Row).children([plot(), plot()]);
    let mut layout = Layout::builder()
        .gap(6.)
        .children([Node::concat(pair), Node::plot(plot())]);
    if grid {
        layout = layout
            .display(avenger_chart::proto::LayoutDisplay::Grid)
            .grid_template_columns([Track::length(480.), Track::fr(1.)]);
    }
    let chart = Chart::builder(layout.classes(["pair"])).build().unwrap();
    let css =
        ".pair > plot:last-child { justify-self:end; background:aliceblue; border:1px solid navy }
               .pair > plot:last-child > plot-area { max-width:100px }";
    let mut eval =
        ChartEvaluator::new(chart, cascade_with(css), engine(), Registry::new()).unwrap();
    let out = eval.evaluate(&host([900., 240.])).unwrap();
    assert_eq!(out.plots.len(), 3);
    assert_eq!(
        scene_texts(&out.scene.marks)
            .iter()
            .filter(|s| *s == "origin")
            .count(),
        2
    );
    let rects = out.plots.iter().map(|plot| plot.rect).collect::<Vec<_>>();
    if grid {
        assert!(
            rects[1][0] + 100. <= 480. && rects[2][0] > 600.,
            "{rects:?}"
        );
    }
    assert!(rects.iter().all(|r| (r[2] - 100.).abs() < 0.5), "{rects:?}");
    assert!(out.scene.marks.iter().any(|m|matches!(m,avenger_scenegraph::marks::mark::SceneMark::Rect(r) if r.name.ends_with("/item"))));
    assert!(
        rects.windows(2).all(|pair| pair[0][0] + 100. < pair[1][0]),
        "{rects:?}"
    );
}

#[test]
fn layout_stretch_grows_the_target_and_preserves_the_contents() {
    use avenger_chart::proto::{CrossAlignment, Layout, TextBox};
    let row = |id: &str, width| {
        Layout::builder()
            .gap(6.)
            .id(id)
            .interactive(true)
            .children([TextBox::new(id).min_width(width), TextBox::new("end")])
    };
    let chart = Chart::builder(
        Layout::builder()
            .flex_direction(avenger_chart::proto::FlexDirection::Column)
            .align_items(CrossAlignment::Stretch)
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
        // A standalone column fits its contents across the main axis.
        let w = out.boxes[1].rect[2];
        assert!(w >= 80. && w < width);
        assert_eq!(out.boxes[0].rect[2], w);
        let ends = scene_text_positions(&out.scene.marks)
            .into_iter()
            .filter(|(s, _)| s == "end")
            .map(|(_, pos)| pos[0])
            .collect::<Vec<_>>();
        assert_eq!(ends, [31., 86.]);
    }
}

#[test]
fn layout_root_only_hits_its_measured_box() {
    use avenger_chart::proto::{Layout, TextBox};
    let chart = Chart::builder(
        Layout::builder()
            .gap(6.)
            .padding(4.)
            .interactive(true)
            .id("pick")
            .children([
                TextBox::new("a").min_width(14.),
                TextBox::new("b").min_width(40.),
            ]),
    )
    .padding_left(0.)
    .padding_right(0.)
    .padding_top(0.)
    .build()
    .unwrap();
    let out = evaluate(&chart, [400., 200.]);
    let b = &out.boxes[0];
    assert_eq!(b.rect[2], 400., "{b:?}");
    assert!(b.contains([1., 1.]));
    assert!(
        !b.contains([390., 190.]) && !b.contains([5., 150.]),
        "{b:?}"
    );
}

#[test]
fn layout_wrap_has_a_facet_header_on_each_label_and_target() {
    use avenger_chart::proto::{Layout, TextBox};
    let panels = Node::partitions(&cars_dataset(), "origin", PartitionOrder::Ascending, |_| {
        Ok(Layout::builder()
            .gap(6.)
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

#[test]
fn layout_cascades_sizing_and_alignment_on_the_direct_child() {
    use avenger_chart::proto::{JustifyContent, Layout, LayoutItem};
    let run = |justify: Option<JustifyContent>, css: &str| {
        let children = ["a", "b"].map(|id| {
            Node::layout(Layout::builder().id(id).interactive(true).padding(12.))
                .item(LayoutItem::builder().flex_basis(60.).flex_shrink(0.))
        });
        let mut row = Layout::builder()
            .classes(["tools"])
            .id("tools")
            .interactive(true)
            .children(children);
        if let Some(j) = justify {
            row = row.justify_content(j);
        }
        let chart = Chart::builder(row)
            .padding_left(0.)
            .padding_right(0.)
            .padding_top(0.)
            .padding_bottom(0.)
            .build()
            .unwrap();
        let mut eval =
            ChartEvaluator::new(chart, cascade_with(css), engine(), Registry::new()).unwrap();
        let out = eval.evaluate(&host([400., 200.])).unwrap();
        out.boxes.iter().map(|b| b.rect).collect::<Vec<_>>()
    };
    let first = run(None, "");
    assert_eq!(
        first,
        [[0., 0., 400., 24.], [0., 0., 60., 24.], [60., 0., 60., 24.]]
    );
    // A zero shrink factor still respects the minimum on the outer box.
    let bounded = run(None, ".tools > layout { min-width: 80px }");
    assert_eq!(bounded[1][2], 80.);
    let between = run(Some(JustifyContent::SpaceBetween), "");
    assert_eq!(between[2][0], 340.);
    assert_eq!(between, run(None, ".tools {justify-content:space-between}"));
    assert_eq!(
        first,
        run(
            Some(JustifyContent::Normal),
            ".tools {justify-content:space-between}"
        )
    );
    assert_eq!(
        between,
        run(
            Some(JustifyContent::Start),
            ".tools {justify-content:space-between !important}"
        )
    );
}

#[test]
fn layout_wraps_then_grows_each_line_with_its_own_weights() {
    use avenger_chart::proto::{FlexWrap, Layout, LayoutItem};
    for source in 0..3 {
        let children = [("a", 1.), ("b", 2.), ("c", 1.)].map(|(id, grow)| {
            let child = Node::layout(Layout::builder().id(id).interactive(true).padding(4.));
            match source {
                0 => child.item(LayoutItem::builder().flex_basis(100.).flex_grow(grow)),
                1 => child,
                _ => child.item(LayoutItem::builder().flex_grow(grow)),
            }
        });
        let row = Layout::builder().classes(["tools"]).children(children);
        let row = if source == 0 {
            row.flex_wrap(FlexWrap::Wrap).gap(10.)
        } else {
            row
        };
        let chart = Chart::builder(row)
            .padding_left(0.)
            .padding_right(0.)
            .padding_top(0.)
            .padding_bottom(0.)
            .build()
            .unwrap();
        let css=match source {
            0=>"",
            1=>".tools { flex-wrap:wrap; gap:10px } .tools > layout { flex:1 1 100px } #b {flex-grow:2}",
            _=>".tools {flex-wrap:wrap;gap:10px} .tools > layout {flex-basis:100px}",
        };
        let mut eval =
            ChartEvaluator::new(chart, cascade_with(css), engine(), Registry::new()).unwrap();
        for w in [320., 300., 320.] {
            let out = eval.evaluate(&host([w, 200.])).unwrap();
            let r = out.boxes.iter().map(|b| b.rect).collect::<Vec<_>>();
            if w == 320. {
                assert_eq!(
                    r,
                    [
                        [0., 0., 100., 8.],
                        [110., 0., 100., 8.],
                        [220., 0., 100., 8.]
                    ],
                    "source {source}"
                );
            } else {
                assert_eq!(
                    r,
                    [
                        [0., 0., 130., 8.],
                        [140., 0., 160., 8.],
                        [0., 18., 300., 8.]
                    ],
                    "source {source}"
                );
            }
        }
    }
}

#[test]
fn layout_validates_only_the_active_axis_after_a_resize() {
    use avenger_chart::proto::{Layout, LayoutItem, TextBox};
    let child = NodeBuilder::from(TextBox::new("label"))
        .item(LayoutItem::builder().min_height(90.).max_height(40.));
    let chart = Chart::builder(Layout::builder().classes(["tools"]).children([child]))
        .build()
        .unwrap();
    let css = "@container (width < 400px) { .tools {flex-direction:column} }
             @container (width < 300px) { .tools {flex-wrap:wrap} }";
    let mut eval =
        ChartEvaluator::new(chart, cascade_with(css), engine(), Registry::new()).unwrap();
    eval.evaluate(&host([500., 200.])).unwrap();
    for (width, reason) in [(350., "min-height"), (250., "flex-wrap")] {
        let err = eval
            .evaluate(&host([width, 200.]))
            .err()
            .unwrap()
            .to_string();
        assert!(err.contains(reason), "{err}");
    }
    eval.evaluate(&host([500., 200.])).unwrap();
}

#[test]
fn layout_checks_hidden_bounds_only_when_reserved() {
    use avenger_chart::proto::{Layout, LayoutDisplay, LayoutItem, TextBox};
    for reserve in [false, true] {
        let child = Node::layout(Layout::builder().display(LayoutDisplay::None)).item(
            LayoutItem::builder()
                .reserve(reserve)
                .min_width(60.)
                .max_width(40.),
        );
        let chart = Chart::builder(
            Layout::builder().children([child, NodeBuilder::from(TextBox::new("visible"))]),
        )
        .build()
        .unwrap();
        let result = evaluator(&chart).evaluate(&host([400., 100.]));
        if reserve {
            assert!(result.err().unwrap().to_string().contains("min-width"));
        } else {
            result.unwrap();
        }
    }
}

fn grid_tile(id: &str) -> NodeBuilder {
    Node::layout(
        avenger_chart::proto::Layout::builder()
            .id(id)
            .interactive(true)
            .padding(4.),
    )
}

fn grid_eval(layout: avenger_chart::proto::LayoutBuilder, css: &str) -> ChartEvaluator {
    let chart = Chart::builder(layout.classes(["dashboard"]))
        .padding_left(0.)
        .padding_right(0.)
        .padding_top(0.)
        .padding_bottom(0.)
        .build()
        .unwrap();
    ChartEvaluator::new(chart, cascade_with(css), engine(), Registry::new()).unwrap()
}

#[test]
fn listbox_paints_only_the_visible_rows_and_reveals_the_selection() {
    use avenger_chart::proto::{Layout, ListBox, ListOption};
    for n in [10, 1_000, 10_000] {
        let last = (n - 1).to_string();
        let rows = (0..n)
            .map(|i| {
                ListOption::builder()
                    .token(i.to_string())
                    .label(i.to_string())
            })
            .collect::<Vec<_>>();
        let list = Layout::builder()
            .id("list")
            .interactive(true)
            .listbox(ListBox::builder().options(rows).selected(last.clone()));
        let mut eval = grid_eval(list, ".dashboard {display:flex}");
        let out = eval.evaluate(&host([180., 140.])).unwrap();
        let field = out.boxes[0].listbox.as_ref().unwrap();
        let size = field.rect[3];
        let visible = field.visible(field.initial_scroll(size), size);
        assert_eq!(visible.end, n);
        assert!(visible.len() <= 10);
        assert_eq!(
            field.hit(field.tops[n - 1] + field.height / 2.),
            Some(n - 1)
        );
        let texts = scene_texts(&out.scene.marks);
        assert!(texts.iter().any(|text| text == &last));
        assert!(texts.len() <= visible.len() + 1);
    }
}

#[test]
fn grid_templates_from_sql_and_css_give_the_same_slots() {
    use avenger_chart::proto::{Layout, LayoutDisplay};
    let row = || Layout::builder().children([grid_tile("a"), grid_tile("b")]);
    let template = row()
        .display(LayoutDisplay::Grid)
        .grid_template_columns([Track::length(240.), Track::fr(1.)])
        .gap(16.)
        .padding(8.);
    let override_css = ".dashboard { display:flex }
        @container (width < 600px) { .dashboard {display:flex !important} }";
    let mut sql = grid_eval(template, override_css);
    let mut css = grid_eval(
        row(),
        ".dashboard {display:grid;grid-template-columns:240px 1fr;gap:16px;padding:8px}",
    );
    let rects = |e: &mut ChartEvaluator, width| {
        e.evaluate(&host([width, 200.]))
            .unwrap()
            .boxes
            .iter()
            .map(|b| b.rect)
            .collect::<Vec<_>>()
    };
    for e in [&mut sql, &mut css] {
        assert_eq!(
            rects(e, 912.),
            [[8., 8., 240., 184.], [264., 8., 640., 184.]]
        );
        assert_eq!(rects(e, 800.)[1][2], 528.);
    }
    assert_eq!(rects(&mut sql, 599.)[1][0], 32.);
    let mut natural = grid_eval(
        row(),
        ".dashboard{display:grid;grid-template-columns:100px auto;gap:10px}",
    );
    let out = natural.evaluate(&HostInputs::default()).unwrap();
    assert_eq!(out.boxes[1].rect, [110., 0., 8., 8.]);
    let mut dormant = grid_eval(
        row().grid_template_columns(vec![Track::builder(); 3]),
        "@container (width >= 600px) { .dashboard {display:grid} }",
    );
    assert_eq!(rects(&mut dormant, 599.)[1][0], 8.);
    // The unoccupied third auto track starts at zero. The other two
    // have an 8px floor before the remaining width is shared equally.
    assert!((rects(&mut dormant, 600.)[1][0] - (8. + 584. / 3.)).abs() < 0.001);
    let mut half = grid_eval(
        Layout::builder().children([grid_tile("a")]),
        ".dashboard{display:grid;grid-template-columns:0.5fr}",
    );
    assert_eq!(rects(&mut half, 200.)[0][2], 100.);
    let concat = Chart::builder(
        Concat::new(Direction::Row)
            .tracks([Track::fr(0.5)])
            .children([grid_tile("tile")]),
    )
    .padding_left(0.)
    .padding_right(0.)
    .padding_top(0.)
    .padding_bottom(0.)
    .build()
    .unwrap();
    assert_eq!(rects(&mut evaluator(&concat), 200.)[0][2], 100.);
}

#[test]
fn grid_resolves_only_active_lines_and_recovers_after_a_bad_breakpoint() {
    use avenger_chart::proto::{Layout, LayoutItem};
    let child = grid_tile("a").item(LayoutItem::builder().column_span(2).classes(["tile"]));
    let mut eval = grid_eval(
        Layout::builder().children([child]),
        "
        .dashboard {display:grid; grid-template-columns:100px 1fr 1fr;}
        .tile {grid-row:1;grid-column:2 / span 1;}
        @container (width < 600px) {.dashboard {grid-template-columns:1fr 1fr}}
        @container (width < 400px) {.dashboard {display:flex}}",
    );
    for width in [600., 599., 390., 600.] {
        let out = eval.evaluate(&host([width, 80.]));
        if width == 599. {
            let error = out.err().unwrap().to_string();
            for part in ["root.layout", "599", "item[0]", "grid-column"] {
                assert!(error.contains(part), "{error}");
            }
        } else if width == 600. {
            assert_eq!(out.unwrap().boxes[0].rect, [100., 0., 500., 80.]);
        } else {
            assert_eq!(out.unwrap().boxes[0].rect[2], 8.);
        }
    }
}

#[test]
fn grid_hidden_items_only_occupy_space_when_reserved() {
    use avenger_chart::proto::{ItemAlignment, Layout, LayoutDisplay, LayoutItem};
    for reserve in [false, true] {
        let hidden = Node::layout(Layout::builder().display(LayoutDisplay::None))
            .item(LayoutItem::builder().reserve(reserve));
        let last = grid_tile("b").item(LayoutItem::builder().justify_self(ItemAlignment::End));
        let mut eval = grid_eval(
            Layout::builder().children([grid_tile("a"), hidden, last]),
            ".dashboard {display:grid;grid-template-columns:1fr 1fr 1fr;align-items:center}",
        );
        let result = eval.evaluate(&host([300., 100.])).unwrap();
        let boxes = result.boxes.iter().map(|b| b.rect).collect::<Vec<_>>();
        assert_eq!(
            boxes,
            [
                [0., 46., 100., 8.],
                [if reserve { 292. } else { 192. }, 46., 8., 8.]
            ]
        );
    }
}

#[test]
fn grid_auto_placement_follows_the_active_template_and_keeps_reserved_spans() {
    use avenger_chart::proto::{Layout, LayoutItem};
    let blank = NodeBuilder::from(Empty::builder()).item(
        LayoutItem::builder()
            .reserve(true)
            .row(1)
            .column(1)
            .column_span(2),
    );
    let mut eval=grid_eval(Layout::builder().row_gap(0.).children([grid_tile("a"),blank,grid_tile("b")]),
        ".dashboard { display:grid; grid-template-columns:1fr 1fr 1fr; grid-template-rows:1fr 1fr; gap:16px }
         @container (width < 600px) { .dashboard { grid-template-columns:1fr 1fr } }
         @container (width < 400px) { .dashboard { display:flex; flex-direction:column } }");
    for (width, origins) in [
        (632., [[432., 0.], [0., 40.]]),
        (416., [[0., 40.], [216., 40.]]),
        (320., [[0., 0.], [0., 8.]]),
        (632., [[432., 0.], [0., 40.]]),
    ] {
        let out = eval.evaluate(&host([width, 80.])).unwrap();
        let actual = out
            .boxes
            .iter()
            .map(|b| [b.rect[0], b.rect[1]])
            .collect::<Vec<_>>();
        assert_eq!(actual, origins, "width {width}");
    }
}

#[test]
fn grid_reports_invalid_nested_layouts_in_source_order() {
    use avenger_chart::proto::{Layout, LayoutItem};
    let invalid = |id| {
        Node::layout(
            Layout::builder()
                .classes(["inner"])
                .children([grid_tile(id).item(LayoutItem::builder().row(1).column(2))]),
        )
    };
    let mut eval = grid_eval(
        Layout::builder().children([invalid("a"), invalid("b")]),
        ".inner {display:grid}",
    );
    let err = eval
        .evaluate(&host([500., 200.]))
        .err()
        .unwrap()
        .to_string();
    assert!(
        err.contains("root.layout.children[0].layout") && err.contains("column start is outside"),
        "{err}"
    );
}

#[test]
fn absolute_items_skip_grid_placement_and_recover_their_anchor_on_resize() {
    use avenger_chart::proto::{Layout, LayoutItem};
    let item = |id, class| grid_tile(id).item(LayoutItem::builder().classes([class]));
    let mut eval = grid_eval(Layout::builder().children([
        item("badge","badge"),item("base","base"),item("other","other")
    ]),".dashboard {display:grid;grid-template-columns: 100px 1fr;grid-template-rows:1fr;gap:10px}
        .base {anchor-name:--tile}
        .badge {position:absolute;position-anchor:--tile;top:10%;right:4px;width:24px;height:16px;grid-column:99}
        @container (width < 400px) {.other {anchor-name:--tile}}
        @container (width < 300px) {.other,.base {display:none}}");
    for (width, x, ambiguous) in [
        (500., 72., false),
        (380., 352., true),
        (280., 252., true),
        (500., 72., false),
    ] {
        let result = eval.evaluate(&host([width, 200.])).unwrap();
        let [left, top, w, h] = result.boxes[0].rect;
        assert_eq!([left, w], [x, 24.]);
        assert!((top - 20.).abs() < 1e-4 && (h - 16.).abs() < 1e-4);
        assert_eq!(warns(&result, "--tile"), ambiguous);
        if width >= 300. {
            assert_eq!(result.boxes[2].rect, [110., 0., width - 110., 200.]);
        }
    }
}

#[test]
fn positioning_uses_the_nearest_nonstatic_layout_without_moving_flow_siblings() {
    use avenger_chart::proto::{Layout, LayoutItem};
    let group = Node::layout(Layout::builder().classes(["inner"]).children([
        grid_tile("badge").item(LayoutItem::builder().classes(["badge"])),
        grid_tile("normal"),
    ]));
    let mut eval = grid_eval(
        Layout::builder().children([grid_tile("before"), group, grid_tile("after")]),
        ".dashboard {display:grid;grid-template-columns:80px 120px 1fr}
        .inner {position:relative;left:10px}
        .badge {position:absolute;inset:4px 5px auto auto;width:30px;height:18px}
        @container (width < 400px) {.inner {position:static}}
        @container (width < 300px) {.badge {position:static}}",
    );
    for (width, x) in [(500., 175.), (350., 315.), (280., 80.), (500., 175.)] {
        let result = eval.evaluate(&host([width, 200.])).unwrap();
        assert_eq!(result.boxes[1].rect[0], x);
        assert_eq!(result.boxes[3].rect[0], 200.);
    }
}

fn playfield() -> NodeBuilder {
    field_plot().into()
}

fn field_plot() -> PlotBuilder {
    let dot = CanvasLayer::symbol(
        cars_dataset().slice(0, 1),
        SymbolMark::builder()
            .x(Encoding::direct_value(50.))
            .y(Encoding::direct_value(25.)),
    );
    Plot::canvas(CanvasPlot::new([dot]).options(Canvas::builder().view_box([100., 50.])))
}

#[test]
fn positioned_badge_uses_the_fitted_canvas_and_outer_item_overrides() {
    use avenger_chart::proto::{Layout, LayoutItem};
    let field = playfield().item(LayoutItem::builder().classes(["field"]));
    let badge = Node::layout(
        Layout::builder()
            .interactive(true)
            .id("badge")
            .position("relative")
            .top("8px")
            .right("20px"),
    )
    .item(
        LayoutItem::builder()
            .position("absolute")
            .right("0")
            .width(40.)
            .height(20.)
            .position_anchor("--field")
            .position_area("center"),
    );
    let mut eval = grid_eval(
        Layout::builder().children([field, badge]),
        ".dashboard {display:grid} .field > plot-area {anchor-name:--field}
          .dashboard > plot {position:static;top:40px}",
    );
    for (size, expected) in [
        ([400., 100.], [260., 8.]),
        ([200., 200.], [160., 58.]),
        ([400., 100.], [260., 8.]),
    ] {
        let out = eval.evaluate(&host(size)).unwrap();
        assert_eq!(
            out.boxes[0].rect,
            [expected[0], expected[1], 40., 20.],
            "{:?}",
            out.warnings
        );
    }
}

#[test]
fn only_absolute_children_size_from_the_available_space() {
    use avenger_chart::proto::{Layout, LayoutItem};
    for display in [
        "display:grid",
        "display:flex",
        "display:flex;flex-direction:column",
    ] {
        let mut eval = grid_eval(
            Layout::builder().children([
                grid_tile("badge").item(
                    LayoutItem::builder()
                        .position("absolute")
                        .position_area("center")
                        .width(80.)
                        .max_width(40.)
                        .height(24.),
                ),
                grid_tile("bar").item(
                    LayoutItem::builder()
                        .position("absolute")
                        .left("5%")
                        .right("5%")
                        .bottom("0")
                        .height(10.),
                ),
            ]),
            &format!(".dashboard {{{display}; gap: 20px}}"),
        );
        let out = eval.evaluate(&host([200., 100.])).unwrap();
        assert_eq!(out.boxes[0].rect, [80., 38., 40., 24.]);
        assert_eq!(out.boxes[1].rect.map(f32::round), [10., 90., 180., 10.]);
    }
}

#[test]
fn absolute_text_respects_its_maximum_in_an_otherwise_empty_flex_box() {
    use avenger_chart::proto::{Layout, LayoutItem, TextBox};
    let label = NodeBuilder::from(TextBox::new(
        "A long label with a natural width above forty pixels",
    ))
    .item(
        LayoutItem::builder()
            .position("absolute")
            .right("8px")
            .max_width(40.),
    );
    let mut eval = grid_eval(
        Layout::builder().children([label]),
        ".dashboard {display:flex}",
    );
    let out = eval.evaluate(&host([300., 100.])).unwrap();
    assert_eq!(scene_text_positions(&out.scene.marks)[0].1[0], 252.);
}

#[test]
fn item_size_is_an_auto_flex_basis_and_a_definite_grid_size() {
    use avenger_chart::proto::{Layout, LayoutItem};
    let tile = |id| {
        grid_tile(id).item(
            LayoutItem::builder()
                .classes([id])
                .width(80.)
                .height(24.)
                .flex_grow(1.),
        )
    };
    let layout = Layout::builder().children([tile("a"), tile("b")]);
    let mut eval = grid_eval(
        layout,
        ".dashboard {display:flex}
      .dashboard > .b {flex-basis:40px}
      @container (width < 300px) {.dashboard {display:grid; grid-template-columns:1fr 1fr}}",
    );
    for (width, a, b) in [(320., 180., 140.), (280., 80., 80.), (320., 180., 140.)] {
        let out = eval.evaluate(&host([width, 100.])).unwrap();
        assert_eq!(out.boxes[0].rect, [0., 0., a, 24.]);
        assert_eq!(
            out.boxes[1].rect,
            [if width < 300. { 140. } else { a }, 0., b, 24.]
        );
    }
}

#[test]
fn relative_offsets_use_the_container_even_with_sizing_and_alignment_wrappers() {
    use avenger_chart::proto::{Layout, LayoutItem};
    let tile = grid_tile("child").item(
        LayoutItem::builder()
            .classes(["child"])
            .width(40.)
            .height(20.)
            .position("relative")
            .left("50%"),
    );
    let badge = grid_tile("badge").item(
        LayoutItem::builder()
            .position("absolute")
            .position_anchor("--self")
            .right("0")
            .width(20.)
            .height(20.),
    );
    let mut eval = grid_eval(
        Layout::builder()
            .children([tile, badge])
            .position("relative")
            .left("10px")
            .anchor_name("--self"),
        ".dashboard {display:grid;justify-items:start}
         @container (width < 350px) {.dashboard {display:flex}}",
    );
    for width in [400., 300.] {
        let out = eval.evaluate(&host([width, 100.])).unwrap();
        assert!(!warns(&out, "--self"));
        assert_eq!(out.boxes[0].rect[0], width / 2. + 10.);
        assert_eq!(out.boxes[1].rect[0], width - 10.);
    }
}

#[test]
fn flex_shrinks_plot_preferences_and_wraps_at_their_natural_widths() {
    use avenger_chart::proto::{FlexWrap, Layout, LayoutItem};
    let rails = || {
        [(60., 160.), (40., 90.)].map(|(min, preferred)| {
            let layer = CartesianLayer::symbol(cars(), SymbolMark::builder().x("weight"));
            Plot::cartesian(CartesianPlot::new([layer]).no_guides())
                .min_width(min)
                .preferred_width(preferred)
                .height(20.)
        })
    };
    let row =
        Layout::builder()
            .gap(6.)
            .children(rails().into_iter().zip([2., 1.]).map(|(rail, grow)| {
                NodeBuilder::from(rail).item(LayoutItem::builder().flex_grow(grow))
            }));
    let chart = Chart::builder(row)
        .padding_left(0.)
        .padding_right(0.)
        .build()
        .unwrap();
    let mut eval = evaluator(&chart);
    for (width, expected) in [
        (181., [112., 63.]),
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
    let chart = Chart::builder(
        Layout::builder()
            .gap(6.)
            .flex_wrap(FlexWrap::Wrap)
            .children(rails()),
    )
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
fn shared_inset_scales_keep_equal_widths_with_different_size_preferences() {
    let plot = || {
        let layer = CartesianLayer::symbol(cars(), SymbolMark::builder().x("weight"));
        Plot::cartesian(
            CartesianPlot::new([layer])
                .options(Cartesian::builder().inset_x(7.))
                .no_guides(),
        )
    };
    let chart = Chart::builder(
        Concat::new(Direction::Column)
            .resolve(Resolve::builder().x(Sharing::Shared))
            .children([
                plot().max_width(80.),
                plot().preferred_width(200.).classes(["second"]),
            ]),
    )
    .build()
    .unwrap();
    let mut eval = ChartEvaluator::new(
        chart,
        cascade_with(
            "chart {padding:0}
            @container (width > 500px) { .second > plot-area { min-width: 90px } }",
        ),
        engine(),
        Registry::new(),
    )
    .unwrap();
    let error = eval.evaluate(&host([600., 180.])).err().unwrap();
    assert!(error.to_string().contains("common width"), "{error}");
    for (width, want) in [(360., 80.), (12., 12.), (360., 80.)] {
        let out = eval.evaluate(&host([width, 180.])).unwrap();
        for plot in &out.plots {
            assert_eq!(plot.rect[2], want);
            assert_eq!(plot.input_bounds().is_none(), want == 12.);
            let range = plot
                .coords
                .scale(0)
                .unwrap()
                .numeric_interval_range()
                .unwrap();
            assert_eq!(range, if want == 12. { (6., 6.) } else { (7., 73.) });
        }
    }
}

#[test]
fn positioned_rail_uses_its_own_scale_insets_in_flex_and_grid() {
    use avenger_chart::proto::{Layout, LayoutItem};
    let layer = CartesianLayer::symbol(cars(), SymbolMark::builder().x("weight"));
    let rail = Plot::cartesian(
        CartesianPlot::new([layer])
            .options(Cartesian::builder().inset_x(7.))
            .no_guides(),
    )
    .preferred_width(90.)
    .height(20.)
    .classes(["rail"]);
    let field = playfield().item(LayoutItem::builder().min_width(200.).flex_grow(1.));
    let rail = NodeBuilder::from(rail).item(
        LayoutItem::builder()
            .position("absolute")
            .top("0")
            .right("0"),
    );
    let mut eval = grid_eval(
        Layout::builder().children([field, rail]),
        ".rail > plot-area { max-width: 80px }
         @container (width < 400px) { .dashboard { display: grid; grid-template-columns: 1fr } }",
    );
    for width in [500., 300., 500.] {
        let out = eval.evaluate(&host([width, 200.])).unwrap();
        let rail = &out.plots[1];
        assert_eq!(rail.rect, [width - 80., 0., 80., 20.]);
        assert_eq!(
            rail.coords
                .scale(0)
                .unwrap()
                .numeric_interval_range()
                .unwrap(),
            (7., 73.)
        );
    }
}

#[test]
fn an_absolute_child_inside_a_hosted_layout_takes_no_guide_space() {
    use avenger_chart::proto::{Layout, LayoutItem, ScopeKind, Side};
    let chart = |badge| {
        let plot = || {
            Plot::cartesian(
                CartesianPlot::new([CartesianLayer::symbol(
                    cars(),
                    SymbolMark::builder().x("weight"),
                )])
                .no_guides(),
            )
        };
        let mut children = vec![NodeBuilder::from(plot().width(100.).height(20.))];
        if badge {
            children.push(
                NodeBuilder::from(Layout::builder().interactive(true).id("badge")).item(
                    LayoutItem::builder()
                        .position("absolute")
                        .right("2px")
                        .top("3px")
                        .width(14.)
                        .height(30.)
                        .flex_grow(1.),
                ),
            );
        }
        let view = Chart::builder(Layout::builder().children(children))
            .build()
            .unwrap()
            .with_scope("player", ScopeKind::Component)
            .as_guide(Side::Bottom)
            .unwrap();
        Chart::builder(plot().overlay([view])).build().unwrap()
    };
    let mut plain = evaluator(&chart(false));
    let mut decorated = evaluator(&chart(true));
    for width in [360., 180., 360.] {
        let size = host([width, 200.]);
        let expected = plain.evaluate(&size).unwrap();
        let out = decorated.evaluate(&size).unwrap();
        assert_eq!(out.plots[0].rect, expected.plots[0].rect);
        assert_eq!(out.plots[1].rect, expected.plots[1].rect);
        let [x, y, w, _] = out.plots[1].rect;
        let badge = out
            .boxes
            .iter()
            .find(|b| b.target.as_ref().and_then(|t| t.given_id()) == Some("player.badge"))
            .unwrap();
        assert_eq!(badge.rect, [x + w - 16., y + 3., 14., 30.]);
    }
}

#[test]
fn hosted_controls_pack_by_minimum_then_grow_the_flexible_rail() {
    use avenger_chart::proto::{Layout, LayoutItem, ScopeKind, Side};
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
        let mut child = NodeBuilder::from(plot);
        if id == "rail" {
            child = child.item(LayoutItem::builder().flex_grow(1.).max_width(260.));
        }
        Chart::builder(Layout::builder().children([child]))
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
fn controls_share_only_the_length_their_active_layout_can_use() {
    use avenger_chart::proto::{Layout, ScopeKind, Side};
    let plot = || {
        Plot::cartesian(
            CartesianPlot::new([CartesianLayer::symbol(
                cars(),
                SymbolMark::builder().x("weight"),
            )])
            .no_guides(),
        )
    };
    for side in [Side::Bottom, Side::Right] {
        let vertical = side == Side::Right;
        let along = if vertical { 3 } else { 2 };
        let build = |id: &str, size: f32| {
            let rail = if vertical {
                plot().width(20.).min_height(40.).preferred_height(size)
            } else {
                plot().height(20.).min_width(40.).preferred_width(size)
            };
            Chart::builder(Layout::builder().classes([id]).children([rail]))
                .build()
                .unwrap()
                .with_scope(id, ScopeKind::Component)
                .focusable()
                .as_guide(side)
                .unwrap()
        };
        let chart = Chart::builder(plot().overlay([build("buttons", 120.), build("player", 160.)]))
            .padding_left(0.)
            .padding_right(0.)
            .padding_top(0.)
            .padding_bottom(0.)
            .build()
            .unwrap();
        let column = if vertical {
            ".buttons, .player {flex-direction: column}"
        } else {
            ""
        };
        let cap = if vertical { "max-height" } else { "max-width" };
        let length = if vertical { "height" } else { "width" };
        let track = if vertical { "rows" } else { "columns" };
        let growth = "component[guide] > layout.player > plot {flex-grow:1}";
        let cross = if vertical { "row" } else { "column" };
        let stretch = format!(".buttons {{flex-direction:{cross};align-items:stretch}}");
        let grid = format!(".player {{ display:grid;grid-template-{track}:1fr }}");
        let fixed = format!(".player {{ display:grid;grid-template-{track}:160px }}");
        let capped = format!(".buttons > plot {{ flex-grow: 1; {cap}:150px }}");
        let area_cap =
            format!(".buttons > plot {{flex-grow:1}} .buttons > plot > plot-area {{{cap}:150px}}");
        for (rules, want) in [
            (String::new(), [120., 160.]),
            (growth.to_string(), [120., 280.]),
            (format!("{growth} {capped}"), [150., 250.]),
            (format!("{growth} {area_cap}"), [150., 250.]),
            (grid, [120., 280.]),
            (fixed, [120., 160.]),
            (
                format!("{growth} {stretch} .buttons > plot {{align-self:start}}"),
                [120., 280.],
            ),
            (format!("{growth} {stretch}"), [180., 220.]),
            (
                format!("{growth} {stretch} .buttons > plot {{{cap}:150px}}"),
                [150., 250.],
            ),
            (
                format!("{growth} {stretch} .buttons > plot {{{length}:120px}}"),
                [120., 280.],
            ),
        ] {
            let css = format!("{column} {rules}");
            let mut eval =
                ChartEvaluator::new(chart.clone(), cascade_with(&css), engine(), Registry::new())
                    .unwrap();
            for length in [412., 180., 412.] {
                let size = if vertical {
                    [240., length]
                } else {
                    [length, 240.]
                };
                let result = eval.evaluate(&host(size)).unwrap();
                if length == 412. {
                    assert_eq!(result.boxes.len(), 2);
                    for (i, length) in want.into_iter().enumerate() {
                        assert_eq!(result.boxes[i].rect[along], length, "{side:?} {css}");
                        assert_eq!(result.plots[i + 1].rect[along], length, "{side:?} {css}");
                    }
                }
            }
        }
    }
}

#[test]
fn hosted_labels_stay_compact_and_a_nested_plot_keeps_its_natural_size() {
    use avenger_chart::proto::{FlexDirection, Layout, LayoutItem, ScopeKind, Side, TextBox};
    let plot = || {
        Plot::cartesian(
            CartesianPlot::new([CartesianLayer::symbol(
                cars(),
                SymbolMark::builder().x("weight"),
            )])
            .no_guides(),
        )
    };
    let labels = Layout::builder()
        .flex_direction(FlexDirection::Column)
        .children([Layout::builder().children([TextBox::new("A").min_width(60.)])]);
    let guide = |id: &str, view| {
        Chart::builder(view)
            .build()
            .unwrap()
            .with_scope(id, ScopeKind::Component)
            .focusable()
            .as_guide(Side::Bottom)
            .unwrap()
    };
    let player = Layout::builder()
        .children([NodeBuilder::from(plot()).item(LayoutItem::builder().flex_grow(1.))]);
    let chart = Chart::builder(plot().overlay([guide("labels", labels), guide("rail", player)]))
        .padding_left(0.)
        .padding_right(0.)
        .build()
        .unwrap();
    let result = evaluate(&chart, [412., 460.]);
    let rail = result.plots[1].rect;
    assert_eq!(&rail[2..], &[340., 200.]);
    assert!(result
        .boxes
        .iter()
        .any(|b| b.ring.is_some() && b.rect[2] == 60.));
}

#[test]
fn a_hosted_wrap_remeasures_its_height_and_keeps_one_outer_box() {
    for gap in [0., 6.] {
        check_hosted_wrap(gap);
    }
}

fn check_hosted_wrap(gap: f32) {
    use avenger_chart::proto::{FlexWrap, Layout, ScopeKind, Side, TextBox};
    let children = ["A", "B", "C"].map(|id| {
        Layout::builder()
            .id(id)
            .interactive(true)
            .children([TextBox::new(id).min_width(60.)])
    });
    let flow = Chart::builder(
        Layout::builder()
            .flex_wrap(FlexWrap::Wrap)
            .gap(gap)
            .children(children)
            .padding(4.),
    )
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
    let natural = 188. + gap * 2.;
    for width in [natural, natural - 1., 500.] {
        let result = eval.evaluate(&host([width, 220.])).unwrap();
        assert_eq!(result.boxes.len(), 4);
        let outer = result.boxes.iter().find(|b| b.ring.is_some()).unwrap();
        let items = result
            .boxes
            .iter()
            .filter(|b| b.target.is_some())
            .collect::<Vec<_>>();
        assert_eq!(outer.rect[2], width.min(natural));
        assert_eq!(items[0].rect[0], outer.rect[0] + 4.);
        assert_eq!(items[0].rect[1], outer.rect[1] + 4.);
        assert_eq!(
            items[0].rect[1] < items[2].rect[1],
            width < natural,
            "{:?}",
            result.boxes
        );
        assert!(outer.rect[1] + outer.rect[3] >= items[2].rect[1] + items[2].rect[3] + 3.99);
        assert_eq!(count(&chart, [width, 220.], "C"), 1);
    }
}

#[test]
fn a_hosted_plot_reserves_space_only_for_requested_guides() {
    use avenger_chart::proto::{Layout, ScopeKind, Side};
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
        let view = Chart::builder(Layout::builder().children([slider]))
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
fn a_guide_uses_the_plot_areas_computed_preferred_length_and_thickness() {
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
    let guide = Chart::builder(plot().classes(["rail"]))
        .build()
        .unwrap()
        .as_guide(Side::Bottom)
        .unwrap();
    let chart = Chart::builder(plot().overlay([guide.clone(), guide]))
        .padding_left(0.)
        .padding_right(0.)
        .build()
        .unwrap();
    let css =
        ".rail[guide] > plot-area { contain-intrinsic-width: 120px; contain-intrinsic-height: 26px; }";
    let evaluate = |css: &str| {
        let mut eval =
            ChartEvaluator::new(chart.clone(), cascade_with(css), engine(), Registry::new())
                .unwrap();
        eval.evaluate(&host([412., 220.])).unwrap()
    };
    let result = evaluate(css);
    let first = result.plots[1].rect;
    let second = result.plots[2].rect;
    // The controls share the line after one 12px gap.
    assert_eq!(&first[2..], &[200., 26.]);
    assert_eq!(first[1], second[1]);
    assert_eq!(second[0] - first[0], 212.);
    // Outer limits govern packing even when the plot area has no width hint.
    let area = ".rail > plot-area {height:26px}";
    let capped = evaluate(&format!("{area} .rail {{max-width:180px}}"));
    assert_eq!(capped.plots[1].rect[2], 180.);
    assert_eq!(capped.plots[1].rect[0], 116.);
    let row = evaluate(&format!("{area} .rail {{min-width:120px;max-width:180px}}"));
    assert_eq!(row.plots[1].rect[1], row.plots[2].rect[1]);
    assert_eq!(row.plots[1].rect[2], 180.);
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
    assert_eq!(second[0], first[0] + first[2] + 12.);
    assert_eq!(second[2], 348.);

    // A fixed inner plot uses one compact slot even when wrapped twice.
    let wrapped = Chart::builder(rail())
        .build()
        .unwrap()
        .with_scope("inner", avenger_chart::proto::ScopeKind::Component)
        .with_scope("outer", avenger_chart::proto::ScopeKind::Component)
        .as_guide(Side::Bottom)
        .unwrap();
    let row = Chart::builder(plot().overlay([wrapped, make(rail())]))
        .padding_left(0.)
        .padding_right(0.)
        .build()
        .unwrap();
    let mut eval = ChartEvaluator::new(
        row,
        cascade_with("component#inner > plot { width: 120px; }"),
        engine(),
        Registry::new(),
    )
    .unwrap();
    let out = eval.evaluate(&host([600., 220.])).unwrap();
    assert_eq!(out.plots[1].rect[2], 120.);
    assert_eq!(out.plots[2].rect[2], 468.);

    // A flexible component in a toolbar can grow only as far as its child.
    let inner = Chart::builder(rail())
        .build()
        .unwrap()
        .with_scope("fixed", avenger_chart::proto::ScopeKind::Component);
    let toolbar = Chart::builder(avenger_chart::proto::Layout::builder().children([inner]))
        .build()
        .unwrap()
        .as_guide(Side::Bottom)
        .unwrap();
    let row = Chart::builder(plot().overlay([toolbar, make(rail())]))
        .padding_left(0.)
        .padding_right(0.)
        .build()
        .unwrap();
    for (bound, width) in [("width:120px", 120.), ("max-width:180px", 180.)] {
        let css = format!("component#fixed {{flex-grow:1}} component#fixed > plot {{{bound}}}");
        let mut eval =
            ChartEvaluator::new(row.clone(), cascade_with(&css), engine(), Registry::new())
                .unwrap();
        let out = eval.evaluate(&host([600., 220.])).unwrap();
        assert_eq!(out.plots[1].rect[2], width, "{bound}");
        assert_eq!(out.plots[2].rect[2], 588. - width, "{bound}");
    }

    // The cap is on the drawing area. The local legend takes a separate share.
    let with_legend = || {
        Plot::cartesian([CartesianLayer::symbol(
            cars_dataset(),
            SymbolMark::builder()
                .color(Encoding::scaled_field("origin").legend(Legend::builder().title("Source"))),
        )])
        .preferred_width(160.)
        .max_width(160.)
        .height(90.)
    };
    let chart = Chart::builder(plot().overlay([make(with_legend()), make(rail())]))
        .padding_left(0.)
        .padding_right(0.)
        .build()
        .unwrap();
    let out = evaluate(&chart, [600., 300.]);
    assert_eq!(out.plots[1].rect[2], 160.);
    assert!(out.plots[2].rect[0] > 160.);
    assert_eq!(count(&chart, [600., 300.], "Source"), 1);

    // A CSS cap on the whole plot includes that same legend.
    let wrapped = Chart::builder(with_legend().max_width(350.))
        .build()
        .unwrap()
        .with_scope("capped", avenger_chart::proto::ScopeKind::Component)
        .as_guide(Side::Bottom)
        .unwrap();
    let chart = Chart::builder(plot().overlay([wrapped, make(rail())]))
        .padding_left(0.)
        .padding_right(0.)
        .build()
        .unwrap();
    let mut eval = ChartEvaluator::new(
        chart,
        cascade_with("component#capped > plot { max-width: 290px }"),
        engine(),
        Registry::new(),
    )
    .unwrap();
    let out = eval.evaluate(&host([760., 300.])).unwrap();
    assert_eq!(out.plots[2].rect[2], 458.);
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
fn repeated_layouts_reflow_at_fractional_widths_without_moving_the_labels() {
    use avenger_chart::proto::{FlexWrap, Layout, TextBox};
    let items = (0..48).map(|i| {
        Layout::builder()
            .id(format!("item{i}"))
            .interactive(true)
            .padding(4.)
            .children([TextBox::new("A").min_width(52.5)])
    });
    let chart = Chart::builder(
        Layout::builder()
            .flex_wrap(FlexWrap::Wrap)
            .children(items)
            .gap(6.),
    )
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

#[test]
fn hosted_badges_use_the_outer_box_or_the_fitted_frame_without_a_slab() {
    use avenger_chart::proto::{Layout, LayoutItem, Side};
    let view = || {
        Chart::builder(
            Layout::builder()
                .interactive(true)
                .id("badge")
                .position("relative")
                .top("8px")
                .right("35px"),
        )
        .build()
        .unwrap()
        .as_guide(Side::Bottom)
        .unwrap()
    };
    let chart = |view: Chart| {
        Chart::builder(field_plot().overlay([view]))
            .padding_left(0.)
            .padding_right(0.)
            .padding_top(0.)
            .padding_bottom(0.)
            .build()
            .unwrap()
    };
    let make = |area: &str, anchor: &str| {
        let badge = view()
            .with_control_item(LayoutItem {
                position: "absolute".into(),
                right: "0".into(),
                width: Some(40.),
                height: Some(20.),
                position_area: area.into(),
                position_anchor: anchor.into(),
                ..Default::default()
            })
            .unwrap();
        ChartEvaluator::new(
            chart(badge),
            cascade_with("plot > plot-area {anchor-name:--field}"),
            engine(),
            Registry::new(),
        )
        .unwrap()
    };
    let mut outer = make("none", "");
    let mut fitted = make("center", "");
    let mut named = make("none", "--field");
    for ([w, h], x, y) in [
        ([400., 100.], 100., 0.),
        ([200., 200.], 0., 50.),
        ([400., 100.], 100., 0.),
    ] {
        let out = outer.evaluate(&host([w, h])).unwrap();
        assert_eq!(out.plots[0].rect, [0., 0., w, h]);
        assert_eq!(out.boxes[0].rect, [w - 40., 8., 40., 20.]);
        assert_eq!(out.boxes[0].clip, None);
        for eval in [&mut fitted, &mut named] {
            let out = eval.evaluate(&host([w, h])).unwrap();
            assert_eq!(out.plots[0].rect, [0., 0., w, h]);
            assert_eq!(
                out.boxes[0].rect,
                [w - x - 40., 8. + y, 40., 20.],
                "{:?}",
                out.warnings
            );
            let clip = out.boxes[0].clip.unwrap();
            assert_eq!(
                [clip.x, clip.y, clip.width, clip.height],
                [x, y, w - x * 2., h - y * 2.]
            );
        }
    }
}

#[test]
fn a_control_switches_between_flow_relative_and_absolute_without_rebinding() {
    use avenger_chart::proto::{Layout, Side};
    let view = Chart::builder(Layout::builder().interactive(true).id("badge"))
        .build()
        .unwrap()
        .as_guide(Side::Bottom)
        .unwrap();
    let chart = Chart::builder(field_plot().overlay([view]))
        .build()
        .unwrap();
    let measure = |extra: &str| {
        ChartEvaluator::new(
            chart.clone(),
            cascade_with(&format!(
                "layout[guide] {{width:120px;height:40px;flex-grow:1;grid-row:2}} {extra}"
            )),
            engine(),
            Registry::new(),
        )
        .unwrap()
    };
    let mut plain = measure("");
    let mut moving = measure(
        "layout[guide]{position:relative;left:8px;top:-4px}
        @container (width > 500px){layout[guide]{position:absolute;left:auto;right:10%;top:4px}}",
    );
    for w in [600., 360., 600.] {
        let out = moving.evaluate(&host([w, 300.])).unwrap();
        let base = plain.evaluate(&host([w, 300.])).unwrap();
        let [x, y, width, height] = base.boxes[0].rect;
        assert_eq!([width, height], [120., 40.]);
        if w < 500. {
            assert_eq!(out.plots[0].rect, base.plots[0].rect);
            assert_eq!(out.boxes[0].rect, [x + 8., y - 4., width, height]);
        } else {
            assert!(out.plots[0].rect[3] > base.plots[0].rect[3]);
            assert_eq!(out.boxes[0].rect, [420., 4., width, height]);
        }
    }
    let mut missing = measure("layout[guide]{position:absolute;position-anchor:--missing}");
    let out = missing.evaluate(&host([400., 300.])).unwrap();
    let base = plain.evaluate(&host([400., 300.])).unwrap();
    assert_eq!(out.boxes[0].rect, base.boxes[0].rect);
    assert!(out
        .warnings
        .iter()
        .any(|w| matches!(w, avenger_chart_eval::EvalWarning::Anchor { .. })));
}

#[test]
fn hosted_badges_follow_the_plot_inside_its_guides() {
    use avenger_chart::proto::{Layout, LayoutItem, Side};
    let badge = Chart::builder(Layout::builder().interactive(true).id("badge"))
        .build()
        .unwrap()
        .as_guide(Side::Bottom)
        .unwrap()
        .with_control_item(LayoutItem {
            position: "absolute".into(),
            position_area: "center".into(),
            top: "4px".into(),
            right: "8px".into(),
            width: Some(40.),
            height: Some(20.),
            ..Default::default()
        })
        .unwrap();
    let plots = [
        Plot::cartesian([CartesianLayer::symbol(
            cars(),
            SymbolMark::builder().x("weight").y("mpg"),
        )]),
        Plot::polar([PolarLayer::rect(
            slices(),
            PolarRectMark::builder()
                .theta("start")
                .theta2("end")
                .color("category"),
        )]),
        #[cfg(feature = "geo")]
        Plot::geo(GeoPlot::new(
            Geo::new(Projection::builtin(ProjectionType::Mercator)),
            [GeoLayer::symbol(
                super::geo::cities(),
                GeoSymbolMark::builder().longitude("lon").latitude("lat"),
            )],
        )),
    ];
    for plot in plots {
        let chart = Chart::builder(plot.overlay([badge.clone()]))
            .build()
            .unwrap();
        let mut eval = evaluator(&chart);
        for size in [[400., 220.], [250., 360.]] {
            let out = eval.evaluate(&host(size)).unwrap();
            let [x, y, w, h] = out.plots[0].rect;
            let clip = out.boxes[0].clip.unwrap();
            assert_eq!([clip.x, clip.y, clip.width, clip.height], [x, y, w, h]);
            let rect = out.boxes[0].rect;
            assert!((rect[0] - (x + w - 48.)).abs() < 0.01);
            assert!((rect[1] - (y + 4.)).abs() < 0.01);
        }
    }
}

#[test]
fn shared_x_collapses_axes_inside_each_card() {
    use avenger_chart::proto::ScopeKind;
    let plot = |y: &str| {
        Plot::cartesian([CartesianLayer::symbol(
            cars_dataset(),
            SymbolMark::builder().x("weight").y(y),
        )])
    };
    let column = || Concat::new(Direction::Column).resolve(Resolve::builder().x(Sharing::Shared));
    let pair = Chart::builder(column().children([plot("mpg"), plot("horsepower")]))
        .build()
        .unwrap()
        .with_scope("pair", ScopeKind::Component);
    let single = Chart::builder(plot("mpg"))
        .build()
        .unwrap()
        .with_scope("single", ScopeKind::Component);
    let chart = Chart::builder(column().children([pair, single]))
        .build()
        .unwrap();
    let size = [420., 720.];
    let out = evaluate(&chart, size);
    assert_eq!(out.plots[0].rect[2], out.plots[1].rect[2]);
    assert_eq!(count(&chart, size, "weight"), 2);
}

#[test]
fn viewports_report_layout_content_and_plot_outer_vs_plot_area() {
    use avenger_chart::proto::{
        Canvas, CanvasLayer, CanvasPlot, Cartesian, Layout, LayoutItem, TextBox,
    };

    // 1. Non-interactive padded layout: reports content box, no plot_area, no EvaluatedBox.
    let child = NodeBuilder::from(TextBox::new("body").min_width(100.))
        .item(LayoutItem::builder().min_height(100.));
    let padded = Chart::builder(
        Layout::builder()
            .id("frame")
            .padding(12.)
            .border_color("#000000")
            .border_width(2.)
            .children([child]),
    )
    .padding_left(0.)
    .padding_right(0.)
    .padding_top(0.)
    .padding_bottom(0.)
    .build()
    .unwrap();
    let out = evaluate(&padded, [400., 300.]);
    assert!(out.boxes.is_empty());
    let vp = out.viewports.iter().find(|v| v.id == "frame").unwrap();
    assert!((vp.width - 372.).abs() < 0.5, "got {}", vp.width);
    assert!((vp.height - 100.).abs() < 0.5, "got {}", vp.height);
    assert_eq!(vp.plot_area, None);
    assert_eq!(vp.plot_index, None);

    // 2. Cartesian plot with axes and inset: outer > plot_area.
    let cart = Chart::builder(Plot::cartesian(
        CartesianPlot::new([CartesianLayer::symbol(
            cars_dataset(),
            SymbolMark::builder().x("weight").y("mpg"),
        )
        .id("dots")])
        .options(Cartesian::builder().inset_x(10.)),
    ))
    .build()
    .unwrap();
    let out = evaluate(&cart, [400., 300.]);
    let vp = out.viewports.iter().find(|v| v.id == "dots").unwrap();
    let pa = vp.plot_area.expect("plot has plot_area");
    assert!(
        vp.width > pa[0] + 15.0,
        "outer {} vs plot_area {}",
        vp.width,
        pa[0]
    );
    assert!(
        vp.height > pa[1] + 5.0,
        "outer {} vs plot_area {}",
        vp.height,
        pa[1]
    );
    assert_eq!(vp.plot_index, Some(0));

    // 3. Canvas plot with view_box inside a taller box: plot_area excludes gutters.
    let canvas = Chart::builder(Plot::canvas(
        CanvasPlot::new([CanvasLayer::rect(
            cars_dataset().slice(0, 1),
            CanvasRectMark::builder()
                .x(Encoding::direct_value(0.))
                .y(Encoding::direct_value(0.))
                .width(100.)
                .height(50.),
        )
        .id("art")])
        .options(Canvas::builder().view_box([100., 50.])),
    ))
    .padding_left(0.)
    .padding_right(0.)
    .padding_top(0.)
    .padding_bottom(0.)
    .build()
    .unwrap();
    let out = evaluate(&canvas, [200., 200.]);
    let vp = out.viewports.iter().find(|v| v.id == "art").unwrap();
    let pa = vp.plot_area.expect("canvas has plot_area");
    assert!((vp.width - 200.).abs() < 0.5, "got {}", vp.width);
    assert!((vp.height - 200.).abs() < 0.5, "got {}", vp.height);
    assert!((pa[0] - 200.).abs() < 0.5, "got {}", pa[0]);
    assert!((pa[1] - 100.).abs() < 0.5, "got {}", pa[1]);
}
