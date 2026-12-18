//! The widgets of plots and of widget leaves: where they stand, the values that their clauses and
//! their variables give them, and the clauses and the values that they write.

use arrow::array::Array;
use avenger_chart::prelude::*;
use avenger_chart_eval::{
    ChartEvaluator, EvaluatedChart, Registry, SliderComparison as Comparison, WidgetSpec,
    WidgetValue, Written,
};
use avenger_style::{Element, HostInputs};
use avenger_widgets::{Text, WidgetStyle};

use crate::support::*;

/// A domain that the renderer fits to a summary of the values of `column` of the cars.
fn fit(column: &str) -> WidgetDomainBuilder {
    WidgetDomain::summary(summary_of(&cars_dataset(), column))
}

/// A plot of the cars that declares `widgets`, in a chart with the selection `filter` and its
/// initial `clauses`.
fn cars_with(
    widgets: Vec<WidgetBuilder>,
    clauses: Vec<ClauseBuilder>,
    side: Option<Side>,
) -> Chart {
    let widgets = widgets.into_iter().map(|widget| match side {
        Some(side) => widget.orient(side),
        None => widget,
    });
    let symbols = CartesianLayer::symbol(
        cars_dataset(),
        SymbolMark::builder().x("weight").y("mpg").color("origin"),
    );
    Chart::builder(Plot::cartesian([symbols]).widgets(widgets))
        .number_format_syntax("d3")
        .datetime_format_syntax("d3")
        .selections([Selection::new("filter", SelectionResolution::Intersect).initial(clauses)])
        .build()
        .unwrap()
}

/// The rectangle of the first plot.
fn plot_rect(evaluated: &EvaluatedChart) -> [f32; 4] {
    evaluated.plots[0].rect
}

#[test]
fn a_slider_stands_above_its_plot_at_the_value_of_its_clause() {
    let slider = Widget::slider(
        SliderWidget::new(SelectionTarget::new("filter", "weight"), fit("weight"))
            .comparison(SliderComparison::AtLeast)
            .step(100.0)
            .readout(Labels::builder().format(",.0f")),
    )
    .id("weight")
    .title("Weight at least");
    let clause =
        Clause::new([Condition::range(ValueRange::new("weight").low(2500.0))]).owner("weight");
    let chart = cars_with(vec![slider], vec![clause], None);
    let evaluated = render(&chart, [320.0, 240.0], "widget-slider");

    assert!(evaluated.warnings.is_empty(), "{:#?}", evaluated.warnings);
    let [widget] = &evaluated.widgets[..] else {
        panic!("one widget: {:#?}", evaluated.widgets);
    };
    // A widget's `Title` is Typst markup.
    assert_eq!(widget.title, Text::markup("Weight at least"));
    let WidgetSpec::Slider {
        comparison, domain, ..
    } = &widget.spec
    else {
        panic!("a slider: {:?}", widget.spec);
    };
    assert_eq!(*comparison, Comparison::AtLeast);
    assert_eq!(*domain, [1613.0, 5140.0]);
    assert_eq!(
        evaluator(&chart).widget_value(widget),
        WidgetValue::Number(2500.0)
    );
    // The widget stands above the plot.
    let rect = widget.rect;
    let plot = plot_rect(&evaluated);
    assert!(rect[1] + rect[3] <= plot[1], "{rect:?} {plot:?}");
}

#[test]
fn a_radio_group_and_a_check_box_list_list_their_items() {
    let radio = Widget::radio(
        RadioWidget::new(SelectionTarget::new("filter", "origin"), fit("origin"))
            .clear_label("All"),
    )
    .id("origin");
    let checkboxes = Widget::checkboxes(CheckboxesWidget::new(
        SelectionTarget::new("filter", "cylinders"),
        fit("cylinders"),
    ))
    .id("cylinders");
    let clause =
        Clause::new([Condition::set([SetColumn::new("origin", ["Japan"])])]).owner("origin");
    let chart = cars_with(vec![radio, checkboxes], vec![clause], Some(Side::Right));
    let evaluated = render(&chart, [480.0, 320.0], "widget-radio-checkboxes");

    assert!(evaluated.warnings.is_empty(), "{:#?}", evaluated.warnings);
    let evaluator = evaluator(&chart);
    let [radio, checkboxes] = &evaluated.widgets[..] else {
        panic!("two widgets: {:#?}", evaluated.widgets);
    };
    let WidgetSpec::Radio { labels, clear, .. } = &radio.spec else {
        panic!("a radio group: {:?}", radio.spec);
    };
    assert_eq!(labels, &["Europe", "Japan", "USA"]);
    assert_eq!(clear.as_deref(), Some("All"));
    assert_eq!(evaluator.widget_value(radio), WidgetValue::Item(Some(1)));
    // Without a clause, every box is checked.
    assert_eq!(
        evaluator.widget_value(checkboxes),
        WidgetValue::Items(vec![0, 1, 2, 3, 4])
    );
    // Both stand right of the plot, the check box list below the radio group.
    let plot = plot_rect(&evaluated);
    let (radio, checkboxes) = (radio.rect, checkboxes.rect);
    assert!(radio[0] >= plot[0] + plot[2], "{radio:?} {plot:?}");
    assert_eq!(checkboxes[0], radio[0]);
    assert!(
        checkboxes[1] >= radio[1] + radio[3],
        "{checkboxes:?} {radio:?}"
    );
}

#[test]
fn widgets_on_a_dark_host_draw_for_a_dark_surface() {
    let radio = Widget::radio(
        RadioWidget::new(SelectionTarget::new("filter", "origin"), fit("origin"))
            .clear_label("All"),
    )
    .id("origin");
    let checkboxes = Widget::checkboxes(CheckboxesWidget::new(
        SelectionTarget::new("filter", "cylinders"),
        fit("cylinders"),
    ))
    .id("cylinders");
    let clause =
        Clause::new([Condition::set([SetColumn::new("origin", ["Japan"])])]).owner("origin");
    let chart = cars_with(vec![radio, checkboxes], vec![clause], Some(Side::Right));
    // The chart takes the host's background, its texts its contrast, and its widgets the dark
    // widget style.
    let evaluated = render_dark(&chart, [480.0, 320.0], "dark-widget-radio-checkboxes");
    assert!(evaluated.warnings.is_empty(), "{:#?}", evaluated.warnings);
    let [radio, _] = &evaluated.widgets[..] else {
        panic!("two widgets: {:#?}", evaluated.widgets);
    };
    assert_eq!(radio.style.background, WidgetStyle::dark().background);
}

#[test]
fn widgets_share_a_row_until_their_side_is_full() {
    let slider = Widget::slider(
        SliderWidget::new(SelectionTarget::new("filter", "weight"), fit("weight"))
            .comparison(SliderComparison::AtLeast)
            .step(100.0),
    )
    .id("weight")
    .title("Weight at least");
    let checkbox = |key: &str, checkbox: CheckboxWidgetBuilder, title: &str| {
        Widget::checkbox(checkbox).id(key).title(title)
    };
    let eight = CheckboxWidget::new(SelectionTarget::new("filter", "cylinders")).value(8_i64);
    let japan = CheckboxWidget::new(SelectionTarget::new("filter", "origin")).value("Japan");
    let chart = cars_with(
        vec![
            slider,
            checkbox("eight", eight, "Eight cylinders"),
            checkbox("japan", japan, "Japan only"),
        ],
        Vec::new(),
        None,
    );
    let rows = |evaluated: &EvaluatedChart| {
        (evaluated.widgets.iter())
            .map(|widget| widget.rect[1])
            .collect::<Vec<_>>()
    };

    // A wide plot holds the three widgets in one row above it.
    let wide = render(&chart, [720.0, 320.0], "widget-row");
    assert!(wide.warnings.is_empty(), "{:#?}", wide.warnings);
    let [first, second, third] = rows(&wide)[..] else {
        panic!("three widgets: {:#?}", wide.widgets);
    };
    assert!(first == second && second == third, "{:?}", rows(&wide));
    let [slider, eight, _] = [0, 1, 2].map(|index| wide.widgets[index].rect);
    assert!(eight[0] >= slider[0] + slider[2], "{eight:?} {slider:?}");

    // A narrow one moves the widgets that pass its width to a row farther out.
    let narrow = render(&chart, [320.0, 320.0], "widget-row-wrapped");
    assert!(narrow.warnings.is_empty(), "{:#?}", narrow.warnings);
    let rows = rows(&narrow);
    let plot = plot_rect(&narrow);
    let bottom = narrow.widgets[0].rect[1] + narrow.widgets[0].rect[3];
    assert!(bottom <= plot[1], "{rows:?} {plot:?}");
    assert!(rows.iter().any(|&row| row < rows[0]), "{rows:?}");
}

#[test]
fn a_widget_without_a_title_takes_its_column_as_plain_text() {
    let checkbox = Widget::checkbox(
        CheckboxWidget::new(SelectionTarget::new("filter", "cylinders")).value(8_i64),
    )
    .id("eight");
    let chart = cars_with(vec![checkbox], Vec::new(), Some(Side::Bottom));
    let evaluated = evaluate(&chart, [360.0, 320.0]);
    let [widget] = &evaluated.widgets[..] else {
        panic!("one widget: {:#?}", evaluated.widgets);
    };
    assert_eq!(widget.title, Text::plain("cylinders"));
}

#[test]
fn a_range_slider_and_a_check_box_stand_below_their_plot() {
    let range = Widget::range_slider(
        RangeSliderWidget::new(
            SelectionTarget::new("filter", "mpg"),
            WidgetDomain::explicit(vec![10.0, 50.0]),
        )
        .step(1.0),
    )
    .id("mpg")
    .title("Miles per gallon");
    let checkbox = Widget::checkbox(
        CheckboxWidget::new(SelectionTarget::new("filter", "cylinders")).value(8_i64),
    )
    .id("eight")
    .title("Eight cylinders");
    let clauses = vec![
        Clause::new([Condition::range(
            ValueRange::new("mpg").low(20.0).high(35.0),
        )])
        .owner("mpg"),
        Clause::new([Condition::set([SetColumn::new("cylinders", [8_i64])])]).owner("eight"),
    ];
    let chart = cars_with(vec![range, checkbox], clauses, Some(Side::Bottom));
    let evaluated = render(&chart, [360.0, 320.0], "widget-range-checkbox");

    assert!(evaluated.warnings.is_empty(), "{:#?}", evaluated.warnings);
    let evaluator = evaluator(&chart);
    let [range, checkbox] = &evaluated.widgets[..] else {
        panic!("two widgets: {:#?}", evaluated.widgets);
    };
    assert_eq!(
        evaluator.widget_value(range),
        WidgetValue::Range([20.0, 35.0])
    );
    assert_eq!(evaluator.widget_value(checkbox), WidgetValue::Checked(true));
    let plot = plot_rect(&evaluated);
    assert!(range.rect[1] >= plot[1] + plot[3], "{range:?}");
    assert!(checkbox.rect[1] >= range.rect[1] + range.rect[3]);
}

#[test]
fn a_widget_writes_the_clause_that_gives_its_value() {
    let slider = Widget::slider(
        SliderWidget::new(SelectionTarget::new("filter", "weight"), fit("weight"))
            .comparison(SliderComparison::AtMost),
    )
    .id("weight");
    let radio = Widget::radio(RadioWidget::new(
        SelectionTarget::new("filter", "origin"),
        fit("origin"),
    ))
    .id("origin");
    let checkboxes = Widget::checkboxes(CheckboxesWidget::new(
        SelectionTarget::new("filter", "cylinders"),
        fit("cylinders"),
    ))
    .id("cylinders");
    let range = Widget::range_slider(RangeSliderWidget::new(
        SelectionTarget::new("filter", "mpg"),
        WidgetDomain::explicit(vec![10.0, 50.0]),
    ))
    .id("mpg");
    let chart = cars_with(vec![slider, radio, checkboxes, range], Vec::new(), None);
    let evaluated = evaluate(&chart, [480.0, 480.0]);
    let mut evaluator = evaluator(&chart);
    let filter = |evaluator: &avenger_chart_eval::ChartEvaluator| {
        evaluator.selections()["filter"].clauses.clone()
    };
    assert!(filter(&evaluator).is_empty());

    let values = [
        WidgetValue::Number(3000.0),
        WidgetValue::Item(Some(2)),
        WidgetValue::Items(vec![0, 2]),
        WidgetValue::Range([10.0, 30.0]),
    ];
    for (widget, value) in evaluated.widgets.iter().zip(&values) {
        // The clear state of each writes no clause.
        let clear = evaluator.widget_value(widget);
        assert!(widget.clause_for(&clear).is_none(), "{}", widget.id);
        let written = evaluator.write_widget(widget, value);
        assert_eq!(written, Some(Written::Selection("filter".to_string())));
        assert_eq!(&evaluator.widget_value(widget), value, "{}", widget.id);
    }
    let clauses = filter(&evaluator);
    assert_eq!(clauses.len(), 4);
    // The range slider's end at the end of its domain is open.
    let mpg = clauses.iter().find(|clause| clause.owner == "mpg");
    let Some(avenger_selection::Condition::Range { ends, .. }) =
        mpg.map(|clause| &clause.conditions[0])
    else {
        panic!("a range: {mpg:?}");
    };
    assert!(ends.is_null(0) && ends.is_valid(1));

    // A new evaluation shows the values that the clauses give.
    let evaluated_again = evaluator.evaluate(&host([480.0, 480.0])).unwrap();
    assert_eq!(
        evaluator.widget_value(&evaluated_again.widgets[1]),
        WidgetValue::Item(Some(2))
    );

    // Writing the clear state removes a clause.
    let radio = &evaluated.widgets[1];
    evaluator.write_widget(radio, &WidgetValue::Item(None));
    assert_eq!(filter(&evaluator).len(), 3);
    assert_eq!(evaluator.widget_value(radio), WidgetValue::Item(None));
}

#[test]
fn a_wrap_draws_the_widget_of_its_plots_once() {
    let wrapped = || {
        let panels = Node::partitions(
            &cars_dataset(),
            "origin",
            PartitionOrder::Ascending,
            |rows| {
                let weights = WidgetDomain::summary(summary_of(&rows, "weight"));
                let slider = Widget::slider(
                    SliderWidget::new(SelectionTarget::new("filter", "weight"), weights)
                        .comparison(SliderComparison::AtLeast),
                )
                .id("weight");
                let symbols =
                    CartesianLayer::symbol(rows, SymbolMark::builder().x("weight").y("mpg"));
                Ok(Plot::cartesian([symbols]).widgets([slider]))
            },
        )
        .unwrap();
        Chart::builder(Wrap::builder().facet("origin").children(panels))
            .number_format_syntax("d3")
            .datetime_format_syntax("d3")
            .selections([Selection::new("filter", SelectionResolution::Intersect)])
            .build()
            .unwrap()
    };

    // The wrap holds the copies of its plots as one widget, which it draws once.
    let merged = render(&wrapped(), [560.0, 460.0], "widget-wrap-merged");
    let [widget] = &merged.widgets[..] else {
        panic!("one widget: {:#?}", merged.widgets);
    };
    // The domain is the weights of every panel.
    let WidgetSpec::Slider { domain, .. } = &widget.spec else {
        panic!("a slider");
    };
    assert_eq!(*domain, [1613.0, 5140.0]);
}

#[test]
fn a_stylesheet_colors_and_places_widgets() {
    let slider = Widget::slider(
        SliderWidget::new(SelectionTarget::new("filter", "weight"), fit("weight")).step(500.0),
    )
    .id("weight");
    let clause = Clause::new([Condition::range(
        ValueRange::new("weight")
            .low(3000.0)
            .high(3500.0)
            .exclude_end(true),
    )])
    .owner("weight");
    let chart = cars_with(vec![slider], vec![clause], None);
    let mut evaluator = avenger_chart_eval::ChartEvaluator::new(
        chart,
        cascade_with("#weight { accent-color: darkorange; orient: left; }"),
        engine(),
        avenger_chart_eval::Registry::new(),
    )
    .unwrap();
    let evaluated = evaluator.evaluate(&host([400.0, 260.0])).unwrap();
    assert_image(&evaluated, "widget-styled");
    let widget = &evaluated.widgets[0];
    let orange = [1.0, 140.0 / 255.0, 0.0, 1.0];
    let fill = widget.style.accent.normal.fill;
    assert!(
        (fill.iter().zip(orange)).all(|(a, b)| (a - b).abs() < 1e-3),
        "{fill:?}"
    );
    let plot = plot_rect(&evaluated);
    assert!(
        widget.rect[0] + widget.rect[2] <= plot[0],
        "{:?}",
        widget.rect
    );
}

#[test]
fn a_focus_visible_rule_styles_the_focus_ring_of_widgets() {
    let style = |css: &str| {
        let slider = Widget::slider(
            SliderWidget::new(SelectionTarget::new("filter", "weight"), fit("weight")).step(500.0),
        )
        .id("weight");
        let clause = Clause::new([Condition::range(
            ValueRange::new("weight")
                .low(3000.0)
                .high(3500.0)
                .exclude_end(true),
        )])
        .owner("weight");
        let chart = cars_with(vec![slider], vec![clause], None);
        let mut evaluator = avenger_chart_eval::ChartEvaluator::new(
            chart,
            cascade_with(css),
            engine(),
            avenger_chart_eval::Registry::new(),
        )
        .unwrap();
        let evaluated = evaluator.evaluate(&host([400.0, 260.0])).unwrap();
        evaluated.widgets[0].style.clone()
    };
    // `auto` keeps the widget's own ring.
    let own = avenger_widgets::WidgetStyle::default();
    let plain = style("");
    assert_eq!(
        (plain.focus_color, plain.focus_width, plain.focus_offset),
        (own.focus_color, own.focus_width, own.focus_offset)
    );
    let styled = style("widget:focus-visible { outline: 3 solid red; outline-offset: 1; }");
    assert_eq!(styled.focus_color, [1.0, 0.0, 0.0, 1.0]);
    assert_eq!((styled.focus_width, styled.focus_offset), (3.0, 1.0));
    let none = style("#weight:focus-visible { outline-style: none; }");
    assert_eq!(none.focus_width, 0.0);
}

#[test]
fn mode_widgets_turn_the_modes_that_decide_the_active_tools() {
    let symbols = CartesianLayer::symbol(
        cars_dataset(),
        SymbolMark::builder().x("weight").y("mpg").color("origin"),
    )
    .tools([LayerToolBuilder::from(
        Tooltip::builder().modes(["tooltips"]),
    )])
    .id("points");
    let widgets = [
        Widget::mode(ModeWidget::group("drag"))
            .id("drag")
            .orient(Side::Right),
        Widget::mode(ModeWidget::toggle("tooltips"))
            .id("tooltips")
            .orient(Side::Right),
    ];
    let tools = [
        ToolBuilder::from(Navigate::builder().modes(["pan"])),
        ToolBuilder::from(Select::interval("filter", IntervalSelect::builder()).modes(["box"])),
    ];
    let plot = Plot::cartesian([symbols]).id("cars").tools(tools);
    let chart = Chart::builder(plot.widgets(widgets))
        .number_format_syntax("d3")
        .selections([Selection::new("filter", SelectionResolution::Global)])
        .modes([
            Mode::new("pan").label("Pan").group("drag"),
            Mode::new("box").label("Box").group("drag"),
            Mode::new("tooltips").label("Tooltips").on(true),
        ])
        .build()
        .unwrap();
    let mut evaluator = evaluator(&chart);
    let evaluated = evaluator.evaluate(&host([480.0, 320.0])).unwrap();
    assert_image(&evaluated, "widget-mode");
    assert!(evaluated.warnings.is_empty(), "{:#?}", evaluated.warnings);
    let [group, toggle] = &evaluated.widgets[..] else {
        panic!("two widgets: {:#?}", evaluated.widgets);
    };
    assert_eq!(group.target, avenger_chart_eval::WidgetTarget::Modes);
    // A widget of a group has no title, and a widget of a toggle takes the toggle's label, which
    // is Typst markup, as the labels of the group's modes are.
    assert_eq!(
        (&group.title, &toggle.title),
        (&Text::plain(""), &Text::markup("Tooltips"))
    );
    let WidgetSpec::ModeGroup { modes, labels } = &group.spec else {
        panic!("a widget of a group: {:?}", group.spec);
    };
    assert_eq!(modes, &["pan", "box"]);
    assert_eq!(labels, &[Text::markup("Pan"), Text::markup("Box")]);

    // The group starts in its first mode, and the toggle on.
    let [pan, select, tooltips] = ["pan", "box", "tooltips"].map(|mode| vec![mode.to_string()]);
    assert_eq!(evaluator.modes(), ["pan", "tooltips"]);
    assert_eq!(evaluator.widget_value(group), WidgetValue::Item(Some(0)));
    assert_eq!(evaluator.widget_value(toggle), WidgetValue::Checked(true));
    assert!(evaluator.is_active(&pan) && !evaluator.is_active(&select));
    assert!(evaluator.is_active(&tooltips) && evaluator.is_active(&[]));

    // The widgets turn the modes and write no clause.
    assert_eq!(
        evaluator.write_widget(group, &WidgetValue::Item(Some(1))),
        None
    );
    assert_eq!(
        evaluator.write_widget(toggle, &WidgetValue::Checked(false)),
        None
    );
    assert_eq!(evaluator.modes(), ["box"]);
    assert_eq!(evaluator.widget_value(group), WidgetValue::Item(Some(1)));
    assert_eq!(evaluator.widget_value(toggle), WidgetValue::Checked(false));
    assert!(!evaluator.is_active(&pan) && evaluator.is_active(&select));
    assert!(!evaluator.is_active(&tooltips));
    assert!(evaluator.selections()["filter"].clauses.is_empty());

    // A mode of a group stays on until another of its group turns on.
    evaluator.set_mode("box", false);
    assert_eq!(evaluator.modes(), ["box"]);
    evaluator.set_mode("pan", true);
    assert_eq!(evaluator.modes(), ["pan"]);
    // A mode that the chart does not declare is off.
    evaluator.set_mode("lasso", true);
    assert_eq!(evaluator.modes(), ["pan"]);
}

/// The selection `filter`, which the widgets of the leaves write.
fn filter() -> [SelectionBuilder; 1] {
    [Selection::new("filter", SelectionResolution::Intersect)]
}

/// A slider of the weights of the cars, with a readout.
fn weight_slider() -> WidgetBuilder {
    Widget::slider(
        SliderWidget::new(
            SelectionTarget::new("filter", "weight"),
            WidgetDomain::explicit(vec![1500.0, 5000.0]),
        )
        .comparison(SliderComparison::AtLeast)
        .step(100.0)
        .readout(Labels::builder().format(",.0f")),
    )
    .id("weight")
    .title("Weight at least")
}

/// A range slider of the years of the cars, from a summary of two years.
fn year_slider() -> WidgetBuilder {
    Widget::range_slider(
        RangeSliderWidget::new(
            SelectionTarget::new("filter", "year"),
            WidgetDomain::summary(WidgetSummaryDomain::new(vec![1970.0, 1982.0])),
        )
        .step(1.0)
        .readout(Labels::builder().format("d")),
    )
    .id("year")
    .title("Years")
}

/// A check box list of three origins.
fn origin_boxes() -> WidgetBuilder {
    Widget::checkboxes(CheckboxesWidget::new(
        SelectionTarget::new("filter", "origin"),
        WidgetDomain::explicit(vec!["Europe", "Japan", "USA"]),
    ))
    .id("origin")
    .title("Origin")
}

/// The cars as symbols, in a plot without widgets.
fn cars_plot() -> PlotBuilder {
    Plot::cartesian([CartesianLayer::symbol(
        cars_dataset(),
        SymbolMark::builder().x("weight").y("mpg"),
    )])
}

/// Evaluates `chart` at its natural size, renders it, and compares it with the baseline `name`.
fn render_natural(chart: &Chart, name: &str) -> EvaluatedChart {
    let evaluated = (evaluator(chart).evaluate(&HostInputs::default())).unwrap();
    assert!(evaluated.warnings.is_empty(), "{:#?}", evaluated.warnings);
    assert_image(&evaluated, name);
    evaluated
}

/// The rectangle of the widget `key`, which draws in the cell of a leaf.
#[track_caller]
fn leaf_rect(evaluated: &EvaluatedChart, key: &str) -> [f32; 4] {
    let widget = (evaluated.widgets.iter())
        .find(|widget| widget.id == key && widget.leaf.is_some())
        .unwrap_or_else(|| panic!("a leaf of `{key}`"));
    widget.rect
}

#[test]
fn hiding_a_layout_hides_its_widget_and_positioned_label() {
    use avenger_chart::proto::{Layout, LayoutItem, TextBox};
    let base = NodeBuilder::from(WidgetNode::new(weight_slider()));
    let badge =
        NodeBuilder::from(TextBox::new("Badge")).item(LayoutItem::builder().position("absolute"));
    let chart = Chart::builder(Layout::builder().children([base, badge]))
        .number_format_syntax("d3")
        .selections(filter())
        .build()
        .unwrap();
    let mut eval = ChartEvaluator::new(
        chart,
        cascade_with("@container (width < 400px) { layout { display:none } }"),
        engine(),
        Registry::new(),
    )
    .unwrap();
    for width in [520., 300., 520.] {
        let result = eval.evaluate(&host([width, 200.])).unwrap();
        assert_eq!(result.widgets.len(), usize::from(width > 400.));
        assert_eq!(
            scene_texts(&result.scene.marks)
                .iter()
                .any(|t| t == "Badge"),
            width > 400.
        );
    }
}

#[test]
fn a_leaf_alone_is_a_chart_of_the_size_of_its_widget() {
    let chart = (Chart::builder(WidgetNode::new(weight_slider())).number_format_syntax("d3"))
        .selections(filter())
        .build()
        .unwrap();
    let evaluated = render_natural(&chart, "widget-leaf");
    let [widget] = &evaluated.widgets[..] else {
        panic!("one widget: {:#?}", evaluated.widgets);
    };
    assert_eq!(widget.leaf.as_deref(), Some("root.widget"));
    // The chart is as large as its widget, inside the chart's padding.
    let [x, y, width, height] = leaf_rect(&evaluated, "weight");
    let scene = &evaluated.scene;
    assert!(width > 160.0 && height > 20.0, "{width} {height}");
    assert!((scene.width - (width + 2.0 * x)).abs() < 0.01, "{scene:?}");
    assert!(
        (scene.height - (height + 2.0 * y)).abs() < 0.01,
        "{scene:?}"
    );
    let mut own = evaluator(&chart);
    let natural = own.content_size(&HostInputs::default()).unwrap();
    assert_eq!(natural, Some([scene.width, scene.height]));

    // In a larger box, the leaf fills the width, and keeps the height of its content at the top.
    let wide = evaluate(&chart, [480.0, 200.0]);
    let filled = leaf_rect(&wide, "weight");
    assert!((filled[2] - (480.0 - 2.0 * x)).abs() < 0.01, "{filled:?}");
    assert_eq!([filled[1], filled[3]], [y, height]);
    // The size of the content at the width of the box does not follow the height of the box.
    let content = own.content_size(&host([480.0, 200.0])).unwrap();
    assert_eq!(content, Some([480.0, scene.height]));
}

#[test]
fn a_column_of_leaves_gives_them_one_width() {
    let column = Concat::new(Direction::Column).children([
        NodeBuilder::from(WidgetNode::new(weight_slider())),
        WidgetNode::new(year_slider()).into(),
        WidgetNode::new(origin_boxes()).into(),
    ]);
    let chart = (Chart::builder(column).number_format_syntax("d3"))
        .selections(filter())
        .build()
        .unwrap();
    let evaluated = render_natural(&chart, "widget-leaf-column");
    let rects = ["weight", "year", "origin"].map(|key| leaf_rect(&evaluated, key));
    // The leaves have the left edge and the width of the column, and stand one below another.
    for rect in &rects[1..] {
        assert_eq!([rect[0], rect[2]], [rects[0][0], rects[0][2]], "{rects:?}");
    }
    assert!(rects[1][1] >= rects[0][1] + rects[0][3], "{rects:?}");
    assert!(rects[2][1] >= rects[1][1] + rects[1][3], "{rects:?}");
    // The summary of the years gives the extent of the range slider.
    let years = (evaluated.widgets.iter()).find(|widget| widget.id == "year");
    let WidgetSpec::RangeSlider { domain, .. } = &years.unwrap().spec else {
        panic!("a range slider");
    };
    assert_eq!(*domain, [1970.0, 1982.0]);

    // In a larger box, the leaves fill the width, and keep their heights from the top.
    let large = evaluate(&chart, [400.0, 400.0]);
    let filled = ["weight", "year", "origin"].map(|key| leaf_rect(&large, key));
    for (filled, rect) in filled.iter().zip(&rects) {
        assert!(
            (filled[2] - (400.0 - 2.0 * rect[0])).abs() < 0.01,
            "{filled:?}"
        );
        assert_eq!([filled[1], filled[3]], [rect[1], rect[3]]);
    }
    // In a narrow box, the check box list places its items in a column.
    let narrow = evaluate(&chart, [120.0, 400.0]);
    assert!(leaf_rect(&narrow, "origin")[3] > rects[2][3] + 20.0);
}

#[test]
fn a_leaf_beside_a_plot_takes_the_width_of_its_content() {
    let row = Concat::new(Direction::Row).children([
        NodeBuilder::from(WidgetNode::new(origin_boxes())),
        cars_plot().into(),
    ]);
    let chart = Chart::builder(row).selections(filter()).build().unwrap();
    let evaluated = render(&chart, [480.0, 300.0], "widget-leaf-row");
    assert!(evaluated.warnings.is_empty(), "{:#?}", evaluated.warnings);
    let leaf = leaf_rect(&evaluated, "origin");
    let plot = plot_rect(&evaluated);
    // The leaf has the width of its content, and the plot takes the rest of the row.
    let natural = evaluator(&chart).evaluate(&HostInputs::default()).unwrap();
    assert_eq!(leaf[2], leaf_rect(&natural, "origin")[2]);
    assert!(leaf[0] + leaf[2] <= plot[0], "{leaf:?} {plot:?}");
    assert!(plot[2] > 200.0, "{plot:?}");
    // A stylesheet selects the widget of the leaf by its id and sets its width.
    let styled = ChartEvaluator::new(
        chart.clone(),
        cascade_with("#origin { width: 200px }"),
        engine(),
        Registry::new(),
    );
    let styled = styled.unwrap().evaluate(&host([480.0, 300.0])).unwrap();
    assert_eq!(leaf_rect(&styled, "origin")[2], 200.0);
}

/// A track of the concat sets the width of a leaf's column, in place of the width of its content,
/// and a wrap of leaves takes the heights of its rows from its widgets.
#[test]
fn a_track_sizes_the_cell_of_a_leaf_and_a_wrap_of_leaves_has_a_natural_size() {
    let row = Concat::new(Direction::Row)
        .children([
            NodeBuilder::from(WidgetNode::new(origin_boxes())),
            cars_plot().into(),
        ])
        .tracks([Track::length(250.0), Track::fr(1.0)]);
    let chart = Chart::builder(row).selections(filter()).build().unwrap();
    let evaluated = evaluate(&chart, [600.0, 300.0]);
    assert_eq!(leaf_rect(&evaluated, "origin")[2], 250.0);

    let leaves = [weight_slider(), year_slider(), origin_boxes()]
        .map(|widget| NodeBuilder::from(WidgetNode::new(widget)));
    let wrap = Wrap::builder().children(leaves).max_columns(2);
    let chart = (Chart::builder(wrap).number_format_syntax("d3"))
        .selections(filter())
        .build()
        .unwrap();
    let evaluated = evaluate(&chart, [520.0, 400.0]);
    assert!(evaluated.warnings.is_empty(), "{:#?}", evaluated.warnings);
    let rects = ["weight", "year", "origin"].map(|key| leaf_rect(&evaluated, key));
    // Two columns of one width, and the third leaf below the first, in rows of the heights of
    // their widgets, from the top of the box.
    assert_eq!(rects[0][2], rects[1][2], "{rects:?}");
    assert_eq!(rects[0][1], rects[1][1], "{rects:?}");
    assert_eq!(rects[2][0], rects[0][0], "{rects:?}");
    let below = rects[2][1] - (rects[0][1] + rects[0][3]);
    assert!((0.0..40.0).contains(&below), "{rects:?}");
    let content = evaluator(&chart)
        .content_size(&host([520.0, 400.0]))
        .unwrap();
    let [_, height] = content.expect("a chart of widgets alone");
    assert!(height < 200.0, "{height}");
}

#[test]
fn a_column_of_leaves_beside_a_plot_keeps_the_sizes_of_its_widgets() {
    let panel = Concat::new(Direction::Column).children([
        NodeBuilder::from(WidgetNode::new(weight_slider())),
        WidgetNode::new(year_slider()).into(),
        WidgetNode::new(origin_boxes()).into(),
    ]);
    let row = Concat::new(Direction::Row).children([NodeBuilder::from(panel), cars_plot().into()]);
    let chart = (Chart::builder(row).number_format_syntax("d3"))
        .selections(filter())
        .build()
        .unwrap();
    let evaluated = render(&chart, [640.0, 360.0], "widget-leaf-panel");
    assert!(evaluated.warnings.is_empty(), "{:#?}", evaluated.warnings);
    let rects = ["weight", "year", "origin"].map(|key| leaf_rect(&evaluated, key));
    let plot = plot_rect(&evaluated);
    // The panel has the width of its widest widget, and its widgets stand at its top, each at
    // the height of its content, and not apart over the height of the plot.
    for rect in &rects {
        assert_eq!([rect[0], rect[2]], [rects[0][0], rects[0][2]], "{rects:?}");
        assert!(rect[0] + rect[2] <= plot[0], "{rect:?} {plot:?}");
    }
    assert!(rects[0][2] < 260.0, "{rects:?}");
    let bottom = rects[2][1] + rects[2][3];
    assert!(bottom < 160.0, "{rects:?}");
    assert!(plot[3] > 250.0, "{plot:?}");
}

/// A plot beside a column of widgets stands in one row of its table, so it fixes its height, and
/// the column keeps the heights of its widgets from its top.
#[test]
fn a_plot_with_a_height_stands_beside_a_column_of_leaves() {
    let panel = Concat::new(Direction::Column).children([
        NodeBuilder::from(WidgetNode::new(weight_slider())),
        WidgetNode::new(origin_boxes()).into(),
    ]);
    let row = Concat::new(Direction::Row).children([
        NodeBuilder::from(panel),
        cars_plot().width(320.0).height(220.0).into(),
    ]);
    let chart = (Chart::builder(row).number_format_syntax("d3"))
        .selections(filter())
        .build()
        .unwrap();
    let evaluated = render_natural(&chart, "widget-leaf-panel-height");
    let plot = plot_rect(&evaluated);
    assert_eq!([plot[2], plot[3]], [320.0, 220.0]);
    let (weight, origin) = (
        leaf_rect(&evaluated, "weight"),
        leaf_rect(&evaluated, "origin"),
    );
    // The widgets have one width, stand left of the plot, and stack from the top of the row.
    assert_eq!([weight[0], weight[2]], [origin[0], origin[2]]);
    assert!(weight[0] + weight[2] <= plot[0], "{weight:?} {plot:?}");
    assert_eq!(weight[1], plot[1]);
    let below = origin[1] - (weight[1] + weight[3]);
    assert!((0.0..40.0).contains(&below), "{weight:?} {origin:?}");
    assert!(origin[1] + origin[3] < plot[1] + 120.0, "{origin:?}");
    // The same chart in a larger box: the plot keeps its size and the panel its width, and the
    // width that they leave stays after them.
    let boxed = evaluate(&chart, [700.0, 400.0]);
    assert_eq!(plot_rect(&boxed), plot);
    assert_eq!(leaf_rect(&boxed, "weight"), weight);
}

/// A panel of widgets beside a plot keeps the sizes of its widgets where it runs along the concat
/// that holds it, and where a plot below the two spans its column.
#[test]
fn a_panel_keeps_its_sizes_in_the_tables_of_the_concats_around_it() {
    let leaf = |widget: WidgetBuilder| NodeBuilder::from(WidgetNode::new(widget));
    let build = |root: ConcatBuilder| {
        (Chart::builder(root).number_format_syntax("d3"))
            .selections(filter())
            .build()
            .unwrap()
    };
    let natural = |key: &str| {
        let chart = build(
            Concat::new(Direction::Row).children([leaf(weight_slider()), leaf(origin_boxes())]),
        );
        let evaluated = (evaluator(&chart).evaluate(&HostInputs::default())).unwrap();
        leaf_rect(&evaluated, key)
    };

    // A row of two leaves in a row with a plot: the leaves keep the widths of their contents.
    let toolbar =
        Concat::new(Direction::Row).children([leaf(weight_slider()), leaf(origin_boxes())]);
    let chart = build(
        Concat::new(Direction::Row).children([NodeBuilder::from(toolbar), cars_plot().into()]),
    );
    let evaluated = evaluate(&chart, [900.0, 300.0]);
    assert!(evaluated.warnings.is_empty(), "{:#?}", evaluated.warnings);
    let (weight, origin) = (
        leaf_rect(&evaluated, "weight"),
        leaf_rect(&evaluated, "origin"),
    );
    let plot = plot_rect(&evaluated);
    assert_eq!(weight[2], natural("weight")[2]);
    assert_eq!(origin[2], natural("origin")[2]);
    assert!(weight[0] + weight[2] <= origin[0], "{weight:?} {origin:?}");
    assert!(origin[0] + origin[2] <= plot[0], "{origin:?} {plot:?}");
    assert!(plot[2] > 300.0, "{plot:?}");

    // A column of leaves beside a plot, above a plot that spans both: the column of the leaves
    // keeps the width of its widest widget, and the plots take the rest.
    let panel =
        Concat::new(Direction::Column).children([leaf(weight_slider()), leaf(origin_boxes())]);
    let top = Concat::new(Direction::Row).children([NodeBuilder::from(panel), cars_plot().into()]);
    let chart = build(
        Concat::new(Direction::Column).children([NodeBuilder::from(top), cars_plot().into()]),
    );
    let evaluated = render(&chart, [900.0, 600.0], "widget-leaf-dashboard");
    assert!(evaluated.warnings.is_empty(), "{:#?}", evaluated.warnings);
    let (weight, origin) = (
        leaf_rect(&evaluated, "weight"),
        leaf_rect(&evaluated, "origin"),
    );
    let [beside, below] = [evaluated.plots[0].rect, evaluated.plots[1].rect];
    assert_eq!([weight[0], weight[2]], [origin[0], origin[2]]);
    assert!(weight[2] < 300.0, "{weight:?}");
    assert!(beside[2] > 500.0, "{beside:?}");
    assert!(below[2] > 800.0, "{below:?}");
}

#[test]
fn a_widget_of_a_plot_draws_in_its_guide_area_at_its_width() {
    let plot = cars_plot().widgets([weight_slider().width(240.0), origin_boxes()]);
    let chart = (Chart::builder(plot).number_format_syntax("d3"))
        .selections(filter())
        .build()
        .unwrap();
    let evaluated = render(&chart, [480.0, 320.0], "widget-plot-width");
    assert!(evaluated.warnings.is_empty(), "{:#?}", evaluated.warnings);
    let [slider, boxes] = &evaluated.widgets[..] else {
        panic!("two widgets: {:#?}", evaluated.widgets);
    };
    assert_eq!((&slider.leaf, &boxes.leaf), (&None, &None));
    // Both stand above the plot, the slider at its width and the list at the width of its items.
    let plot = plot_rect(&evaluated);
    for widget in [slider, boxes] {
        let rect = widget.rect;
        assert!(rect[1] + rect[3] <= plot[1], "{rect:?} {plot:?}");
    }
    assert_eq!(slider.rect[2], 240.0);
    assert!(boxes.rect[2] < 240.0, "{:?}", boxes.rect);
    // The widget writes the clause of its id, which no layer declares.
    let mut evaluator = evaluator(&chart);
    evaluator.write_widget(slider, &WidgetValue::Number(3000.0));
    let clauses = &evaluator.selections()["filter"].clauses;
    assert_eq!(clauses.len(), 1);
    assert_eq!(clauses[0].owner, slider.id);
}

/// The style tree holds one `widget` for each widget, with its id: the widget of a leaf under the
/// node that holds the leaf, and the widget of plots under the node that holds them.
#[test]
fn the_style_tree_holds_a_widget_for_each_widget() {
    let row = Concat::new(Direction::Row).children([
        NodeBuilder::from(WidgetNode::new(origin_boxes().classes(["panel"]))),
        cars_plot().widgets([weight_slider()]).into(),
    ]);
    let chart = (Chart::builder(row).number_format_syntax("d3"))
        .selections(filter())
        .build()
        .unwrap();
    let evaluator = evaluator(&chart);
    let tree = evaluator.style_tree();
    let described: Vec<_> = (tree.nodes())
        .map(|node| {
            (
                tree.node(node),
                tree.parent(node).map(|parent| tree.node(parent)),
            )
        })
        .filter(|(node, _)| node.element == Element::Widget)
        .map(|(node, parent)| {
            (
                node.id.as_deref(),
                node.attribute_str("type"),
                parent.map(|parent| parent.element),
            )
        })
        .collect();
    // The leaf stands under the row, and the widget of the plot under its plot, in the order of
    // the chart's widgets.
    assert_eq!(
        described,
        [
            (Some("origin"), Some("checkboxes"), Some(Element::HConcat)),
            (Some("weight"), Some("slider"), Some(Element::Plot)),
        ]
    );

    // The widget of a chart whose root is a leaf stands under the root `chart`.
    let chart = Chart::builder(WidgetNode::new(origin_boxes()))
        .selections(filter())
        .build()
        .unwrap();
    let evaluator = self::evaluator(&chart);
    let tree = evaluator.style_tree();
    let widget = (tree.nodes()).find(|node| tree.node(*node).element == Element::Widget);
    assert_eq!(tree.parent(widget.unwrap()), Some(tree.root()));
}

/// The variables of a chart start from their initial values, and a widget of a variable draws the
/// value and sets it.
#[test]
fn widgets_of_variables_draw_and_set_the_values_of_their_variables() {
    use arrow::array::{AsArray, BooleanArray, Int64Array, ListArray, StringArray, StructArray};
    use arrow::datatypes::{DataType, Field, Int32Type, Int64Type};
    use std::sync::Arc;

    let years = StructArray::from(vec![
        (
            Arc::new(Field::new("low", DataType::Int32, true)),
            Arc::new(arrow::array::Int32Array::from(vec![1972])) as arrow::array::ArrayRef,
        ),
        (
            Arc::new(Field::new("high", DataType::Int32, true)),
            Arc::new(arrow::array::Int32Array::from(vec![1978])) as arrow::array::ArrayRef,
        ),
    ]);
    let held = StringArray::from(vec!["Japan", "Mars"]);
    let held = ListArray::new(
        Arc::new(Field::new_list_field(DataType::Utf8, true)),
        arrow::buffer::OffsetBuffer::from_lengths([2]),
        Arc::new(held),
        None,
    );
    let items = || WidgetDomain::explicit(vec!["Europe", "Japan", "USA"]);
    let widgets = [
        Widget::slider(
            SliderWidget::new(
                WidgetTarget::variable("bins"),
                WidgetDomain::explicit(vec![5_i64, 50]),
            )
            .step(5_i64),
        ),
        Widget::range_slider(RangeSliderWidget::new(
            WidgetTarget::variable("years"),
            WidgetDomain::explicit(vec![1970, 1982]),
        )),
        Widget::radio(
            RadioWidget::new(WidgetTarget::variable("origin"), items()).clear_label("All"),
        ),
        Widget::checkboxes(CheckboxesWidget::new(
            WidgetTarget::variable("origins"),
            items(),
        )),
        Widget::checkbox(CheckboxWidget::new(WidgetTarget::variable("trend"))),
    ];
    let column = Concat::new(Direction::Column)
        .children(widgets.map(|widget| NodeBuilder::from(WidgetNode::new(widget))));
    let chart = Chart::builder(column)
        .variables([
            Variable::new("bins", 20_i64),
            Variable::new("years", Value::scalar(Arc::new(years))),
            Variable::new("origin", "Japan"),
            Variable::new("origins", Value::scalar(Arc::new(held))),
            Variable::new("trend", true),
        ])
        .build()
        .unwrap();
    let evaluated = render_natural(&chart, "widget-variables");
    let mut evaluator = evaluator(&chart);
    let [bins, years, origin, origins, trend] = &evaluated.widgets[..] else {
        panic!("five widgets: {:#?}", evaluated.widgets);
    };
    // A widget of a variable takes the name of its variable as its title.
    assert_eq!(bins.title, Text::plain("bins"));
    assert_eq!(bins.variable(), Some("bins"));
    // Each widget shows the first value of its variable. The check box list checks the items of
    // its domain that the list holds.
    let shown = [bins, years, origin, origins, trend].map(|widget| evaluator.widget_value(widget));
    assert_eq!(
        shown,
        [
            WidgetValue::Number(20.0),
            WidgetValue::Range([1972.0, 1978.0]),
            WidgetValue::Item(Some(1)),
            WidgetValue::Items(vec![1]),
            WidgetValue::Checked(true),
        ]
    );

    // Each widget sets a value of the type of its variable. A thumb at an end of the domain sets
    // the value of that end, and the item that clears a radio group sets a null.
    let written = evaluator.write_widget(bins, &WidgetValue::Number(50.0));
    assert_eq!(written, Some(Written::Variables(vec!["bins".to_string()])));
    evaluator.write_widget(years, &WidgetValue::Range([1970.0, 1975.0]));
    evaluator.write_widget(origin, &WidgetValue::Item(None));
    evaluator.write_widget(origins, &WidgetValue::Items(vec![2, 0]));
    evaluator.write_widget(trend, &WidgetValue::Checked(false));
    let variables = evaluator.variables();
    assert_eq!(
        variables["bins"].as_primitive::<Int64Type>().values(),
        &[50]
    );
    let ends = variables["years"].as_struct();
    let end = |name: &str| {
        let column = ends.column_by_name(name).unwrap();
        column.as_primitive::<Int32Type>().value(0)
    };
    assert_eq!([end("low"), end("high")], [1970, 1975]);
    assert_eq!(variables["origin"].data_type(), &DataType::Utf8);
    assert!(variables["origin"].is_null(0));
    let checked = variables["origins"].as_list::<i32>().value(0);
    let checked: Vec<_> = checked.as_string::<i32>().iter().flatten().collect();
    assert_eq!(checked, ["Europe", "USA"]);
    assert_eq!(
        variables["trend"].as_boolean(),
        &BooleanArray::from(vec![false])
    );
    assert_eq!(evaluator.widget_value(origin), WidgetValue::Item(None));

    // A host sets a value of the type of the variable, and no other.
    assert!(evaluator.set_variable("bins", Arc::new(Int64Array::from(vec![35]))));
    assert_eq!(evaluator.widget_value(bins), WidgetValue::Number(35.0));
    assert!(!evaluator.set_variable("bins", Arc::new(StringArray::from(vec!["35"]))));
    assert!(!evaluator.set_variable("other", Arc::new(Int64Array::from(vec![35]))));
}

/// A first value outside the domain of a widget, and a null: a slider extends its extent to hold
/// the value, a radio group draws no chosen item, and a null draws at the start of a slider, at
/// the ends of a range slider, without a checked item, and unchecked.
#[test]
fn first_values_outside_a_domain_and_nulls_draw_without_a_value() {
    use arrow::array::{new_null_array, Float64Array};
    use arrow::datatypes::{DataType, Field};
    use std::sync::Arc;

    let numbers = || WidgetDomain::explicit(vec![5.0, 50.0]);
    let items = || WidgetDomain::explicit(vec!["Europe", "Japan", "USA"]);
    let leaves = |widgets: Vec<WidgetBuilder>| {
        Concat::new(Direction::Column).children(
            widgets
                .into_iter()
                .map(|widget| NodeBuilder::from(WidgetNode::new(widget))),
        )
    };
    let slider = || Widget::slider(SliderWidget::new(WidgetTarget::variable("bins"), numbers()));
    let radio = |clear: &str| {
        Widget::radio(
            RadioWidget::new(WidgetTarget::variable("origin"), items()).clear_label(clear),
        )
    };

    // A slider holds a first value past its domain, and a radio group of a value that is no item
    // draws no chosen item, with or without an item that clears.
    for clear in ["", "All"] {
        let chart = Chart::builder(leaves(vec![slider(), radio(clear)]))
            .variables([Variable::new("bins", 80.0), Variable::new("origin", "Mars")])
            .build()
            .unwrap();
        let evaluated = evaluate(&chart, [300.0, 200.0]);
        let [bins, origin] = &evaluated.widgets[..] else {
            panic!("two widgets: {:#?}", evaluated.widgets);
        };
        let WidgetSpec::Slider { domain, .. } = &bins.spec else {
            panic!("a slider");
        };
        assert_eq!(*domain, [5.0, 80.0]);
        let mut evaluator = evaluator(&chart);
        assert_eq!(evaluator.widget_value(bins), WidgetValue::Number(80.0));
        assert_eq!(evaluator.widget_value(origin), WidgetValue::Item(Some(3)));
        // The extent keeps the first value while the thumb moves.
        evaluator.write_widget(bins, &WidgetValue::Number(10.0));
        let again = evaluator.evaluate(&host([300.0, 200.0])).unwrap();
        let WidgetSpec::Slider { domain, .. } = &again.widgets[0].spec else {
            panic!("a slider");
        };
        assert_eq!(*domain, [5.0, 80.0]);
        // The variable keeps the value that is no item until the reader picks one.
        assert_eq!(
            evaluator.variables()["origin"].as_ref(),
            &arrow::array::StringArray::from(vec!["Mars"]) as &dyn Array
        );
    }

    // Nulls of each type.
    let ends = DataType::Struct(
        vec![
            Field::new("low", DataType::Float64, true),
            Field::new("high", DataType::Float64, true),
        ]
        .into(),
    );
    let list = DataType::List(Arc::new(Field::new_list_field(DataType::Utf8, true)));
    let null = |data_type: &DataType| Value::scalar(new_null_array(data_type, 1));
    let widgets = vec![
        slider(),
        Widget::range_slider(RangeSliderWidget::new(
            WidgetTarget::variable("years"),
            numbers(),
        )),
        radio("All"),
        Widget::checkboxes(CheckboxesWidget::new(
            WidgetTarget::variable("origins"),
            items(),
        )),
        Widget::checkbox(CheckboxWidget::new(WidgetTarget::variable("trend"))),
    ];
    let chart = Chart::builder(leaves(widgets))
        .variables([
            Variable::new("bins", null(&DataType::Float64)),
            Variable::new("years", null(&ends)),
            Variable::new("origin", null(&DataType::Utf8)),
            Variable::new("origins", null(&list)),
            Variable::new("trend", null(&DataType::Boolean)),
        ])
        .build()
        .unwrap();
    let evaluated = evaluate(&chart, [300.0, 300.0]);
    assert!(evaluated.warnings.is_empty(), "{:#?}", evaluated.warnings);
    let mut evaluator = evaluator(&chart);
    let shown: Vec<_> = (evaluated.widgets.iter())
        .map(|widget| evaluator.widget_value(widget))
        .collect();
    assert_eq!(
        shown,
        [
            WidgetValue::Number(5.0),
            WidgetValue::Range([5.0, 50.0]),
            WidgetValue::Item(None),
            WidgetValue::Items(Vec::new()),
            WidgetValue::Checked(false),
        ]
    );
    // The variables stay null until the reader moves a widget.
    assert!(evaluator.variables().values().all(|value| value.is_null(0)));
    evaluator.write_widget(&evaluated.widgets[0], &WidgetValue::Number(5.0));
    assert_eq!(
        evaluator.variables()["bins"].as_ref(),
        &Float64Array::from(vec![5.0]) as &dyn Array
    );
}

/// A new chart keeps the value of each variable that it declares with the same type, and takes
/// its own initial value for a variable of another type and for a new variable.
#[test]
fn a_new_chart_keeps_the_values_of_the_variables_that_it_still_declares() {
    use arrow::array::{Float64Array, Int64Array};
    use avenger_chart_eval::{PreparedChart, UpdateOptions};

    let chart = |variables: Vec<VariableBuilder>, names: &[&str]| {
        let leaves = names.iter().map(|name| {
            let domain = WidgetDomain::explicit(vec![0.0, 100.0]);
            let slider = SliderWidget::new(WidgetTarget::variable(*name), domain);
            NodeBuilder::from(WidgetNode::new(Widget::slider(slider)))
        });
        Chart::builder(Concat::new(Direction::Column).children(leaves))
            .variables(variables)
            .build()
            .unwrap()
    };
    let first = chart(
        vec![Variable::new("a", 10.0), Variable::new("b", 20.0)],
        &["a", "b"],
    );
    let mut evaluator = evaluator(&first);
    let evaluated = evaluator.evaluate(&host([300.0, 200.0])).unwrap();
    evaluator.write_widget(&evaluated.widgets[0], &WidgetValue::Number(60.0));
    evaluator.write_widget(&evaluated.widgets[1], &WidgetValue::Number(70.0));

    let second = Chart::builder(
        Concat::new(Direction::Column).children([
            NodeBuilder::from(WidgetNode::new(Widget::slider(SliderWidget::new(
                WidgetTarget::variable("a"),
                WidgetDomain::explicit(vec![0.0, 100.0]),
            )))),
            WidgetNode::new(Widget::slider(SliderWidget::new(
                WidgetTarget::variable("b"),
                WidgetDomain::explicit(vec![0_i64, 100]),
            )))
            .into(),
            WidgetNode::new(Widget::slider(SliderWidget::new(
                WidgetTarget::variable("c"),
                WidgetDomain::explicit(vec![0.0, 100.0]),
            )))
            .into(),
        ]),
    )
    .variables([
        Variable::new("a", 15.0),
        Variable::new("b", 25_i64),
        Variable::new("c", 35.0),
    ])
    .build()
    .unwrap();
    let prepared = PreparedChart::new(second, &engine(), &Registry::new()).unwrap();
    evaluator
        .install(prepared, &UpdateOptions::default())
        .unwrap();
    let variables = evaluator.variables();
    assert_eq!(
        variables["a"].as_ref(),
        &Float64Array::from(vec![60.0]) as &dyn Array
    );
    assert_eq!(
        variables["b"].as_ref(),
        &Int64Array::from(vec![25]) as &dyn Array
    );
    assert_eq!(
        variables["c"].as_ref(),
        &Float64Array::from(vec![35.0]) as &dyn Array
    );
}

/// A slider of a variable of dates or of timestamps runs over the whole numbers that hold them,
/// and sets a value of the type of its variable.
#[test]
fn a_slider_of_a_variable_runs_over_dates_and_timestamps() {
    use arrow::array::{ArrayRef, Date32Array, TimestampMicrosecondArray};
    use std::sync::Arc;

    let slider = |domain: ArrayRef, first: ArrayRef| {
        let slider = SliderWidget::new(
            WidgetTarget::variable("at"),
            WidgetDomain::explicit(Value::list(domain)),
        );
        Chart::builder(WidgetNode::new(Widget::slider(slider)))
            .variables([Variable::new("at", Value::scalar(first))])
            .build()
            .unwrap()
    };
    let days = slider(
        Arc::new(Date32Array::from(vec![18000, 19000])),
        Arc::new(Date32Array::from(vec![18500])),
    );
    let mut evaluator = evaluator(&days);
    let evaluated = evaluator.evaluate(&host([300.0, 100.0])).unwrap();
    assert!(evaluated.warnings.is_empty(), "{:#?}", evaluated.warnings);
    let [widget] = &evaluated.widgets[..] else {
        panic!("one widget");
    };
    let WidgetSpec::Slider { domain, .. } = &widget.spec else {
        panic!("a slider");
    };
    assert_eq!(*domain, [18000.0, 19000.0]);
    assert_eq!(evaluator.widget_value(widget), WidgetValue::Number(18500.0));
    // The thumb sets the nearest day.
    evaluator.write_widget(widget, &WidgetValue::Number(18700.4));
    assert_eq!(
        evaluator.variables()["at"].as_ref(),
        &Date32Array::from(vec![18700]) as &dyn Array
    );

    let hour = 3_600_000_000;
    let stamps = slider(
        Arc::new(TimestampMicrosecondArray::from(vec![0, 24 * hour])),
        Arc::new(TimestampMicrosecondArray::from(vec![hour])),
    );
    let mut evaluator = self::evaluator(&stamps);
    let evaluated = evaluator.evaluate(&host([300.0, 100.0])).unwrap();
    let widget = &evaluated.widgets[0];
    assert_eq!(
        evaluator.widget_value(widget),
        WidgetValue::Number(hour as f64)
    );
    evaluator.write_widget(widget, &WidgetValue::Number((2 * hour) as f64));
    assert_eq!(
        evaluator.variables()["at"].as_ref(),
        &TimestampMicrosecondArray::from(vec![2 * hour]) as &dyn Array
    );
}

#[test]
fn layout_preserves_widget_order_and_separate_item_and_area_bounds() {
    use avenger_chart::proto::{Layout, LayoutItem};
    use avenger_style::Property;
    let row = Layout::builder().classes(["tools"]).children([
        Node::widget(WidgetNode::new(origin_boxes())),
        Node::plot(cars_plot().title("Efficiency")).item(LayoutItem::builder().min_width(300.)),
        NodeBuilder::from(Empty::builder())
            .item(LayoutItem::builder().flex_basis(10.).flex_shrink(0.)),
        Node::layout(Layout::builder().padding(3.)),
    ]);
    let chart = Chart::builder(row).selections(filter()).build().unwrap();
    let sheet = cascade_with(
        ".tools > widget + plot { min-width:1px; background:red }
        .tools > :nth-child(2 of plot, widget, empty) > plot-area {min-width:240px !important}
        .tools > empty + layout { flex-grow:2 }",
    );
    let mut eval = ChartEvaluator::new(chart, sheet, engine(), Registry::new()).unwrap();
    let tree = eval.style_tree();
    let parent = tree.children(tree.root())[0];
    let ids = tree.children(parent).to_vec();
    assert_eq!(
        ids.iter()
            .map(|&id| tree.node(id).element)
            .collect::<Vec<_>>(),
        [
            Element::Widget,
            Element::Plot,
            Element::Empty,
            Element::Layout
        ]
    );
    assert!(tree
        .children(ids[1])
        .iter()
        .any(|&id| tree.node(id).element == Element::Title));
    let area = *tree
        .children(ids[1])
        .iter()
        .find(|&&id| tree.node(id).element == Element::PlotArea)
        .unwrap();
    let size = host([850., 400.]);
    let styles = eval.styles(&size);
    assert_eq!(styles[ids[1]].number(Property::MinWidth), Some(300.));
    assert_eq!(styles[area].number(Property::MinWidth), Some(240.));
    assert_eq!(styles[ids[3]].number(Property::FlexGrow), Some(2.));
    let out = eval.evaluate(&size).unwrap();
    assert_eq!(out.widgets.len(), 1);
    assert!(out.plots[0].rect[2] >= 240.);
    assert!(out.scene.marks.iter().any(|m|matches!(m,avenger_scenegraph::marks::mark::SceneMark::Rect(r) if r.name.ends_with("/item") && r.interactive==Some(false))));
}

#[test]
fn layout_hidden_subtrees_drop_targets_and_reappear_on_resize() {
    use avenger_chart::proto::{Layout, LayoutItem, TextBox};
    let children = [
        Node::widget(WidgetNode::new(origin_boxes())),
        Node::plot(cars_plot()),
        NodeBuilder::from(TextBox::new("Edit")),
    ];
    let hidden = Layout::builder()
        .id("edit")
        .interactive(true)
        .children(children);
    let row = Layout::builder().id("tools").gap(8.).children([
        Node::layout(hidden).item(
            LayoutItem::builder()
                .reserve(true)
                .flex_basis(400.)
                .flex_shrink(0.),
        ),
        Node::layout(Layout::builder().id("next").interactive(true).padding(8.)),
    ]);
    let chart = Chart::builder(row)
        .selections(filter())
        .padding_left(0.)
        .build()
        .unwrap();
    let sheet = cascade_with(
        "@container (width < 800px) {#edit {display:none}}
        @container (width < 500px) {#tools {display:none}}",
    );
    let mut eval = ChartEvaluator::new(chart, sheet, engine(), Registry::new()).unwrap();
    for w in [900., 700., 400., 900.] {
        let out = eval.evaluate(&host([w, 400.])).unwrap();
        assert_eq!(out.widgets.len(), usize::from(w >= 800.));
        assert_eq!(out.plots[0].input_bounds().is_some(), w >= 800.);
        assert_eq!(
            out.boxes.len(),
            usize::from(w >= 800.) + usize::from(w >= 500.)
        );
        if w >= 500. {
            assert_eq!(out.boxes.last().unwrap().rect[0], 408.);
        }
        assert_eq!(
            scene_texts(&out.scene.marks).contains(&"Edit".to_string()),
            w >= 800.
        );
    }
}

#[test]
fn dashboard_reflows_with_the_same_filter_and_style_nodes() {
    use avenger_chart::proto::{Layout, LayoutItem};
    let layout = Layout::builder().classes(["dashboard"]).children([
        Node::widget(WidgetNode::new(origin_boxes())),
        Node::plot(cars_plot().title("Fuel economy")),
        NodeBuilder::from(Empty::builder())
            .item(LayoutItem::builder().reserve(true).classes(["blank"])),
    ]);
    let chart = Chart::builder(layout)
        .selections(filter())
        .padding_left(0.)
        .padding_right(0.)
        .padding_top(0.)
        .padding_bottom(0.)
        .build()
        .unwrap();
    let sheet=cascade_with(concat!(include_str!("../../../examples/canvas/styles/main.css"),
        ".dashboard > empty {grid-column:1;grid-row:2;} .dashboard > plot { grid-row:1 / span 2;grid-column:2; }"));
    let mut eval = ChartEvaluator::new(chart, sheet, engine(), Registry::new()).unwrap();
    let tree = eval.style_tree();
    let parent = tree.children(tree.root())[0];
    let ids = tree.children(parent).to_vec();
    let first = eval.evaluate(&host([600., 400.])).unwrap();
    let selected = WidgetValue::Items(vec![1]);
    eval.write_widget(&first.widgets[0], &selected);
    for width in [599., 320., 600.] {
        let out = eval.evaluate(&host([width, 400.])).unwrap();
        assert_eq!(eval.style_tree().children(parent), ids);
        assert_eq!(out.widgets.len(), 1);
        assert_eq!(eval.widget_value(&out.widgets[0]), selected);
        assert!(out.boxes.is_empty());
        let [x, y, _, _] = out.plots[0].rect;
        let [left, top, w, h] = out.widgets[0].rect;
        if width == 600. {
            assert!(x >= 264. && left + w <= 248.);
            assert_eq!(first.plots[0].rect, out.plots[0].rect);
        } else {
            assert!(y >= top + h + 16.);
        }
        if width == 599. {
            continue;
        }
        assert_image(
            &out,
            if width == 600. {
                "dashboard-grid"
            } else {
                "dashboard-column"
            },
        );
    }
}

#[test]
fn native_widget_paints_above_a_positioned_chart_anchored_to_it() {
    use avenger_chart::proto::{Layout, LayoutItem};
    use avenger_scenegraph::marks::mark::SceneMark;
    let layout = Layout::builder().children([
        Node::widget(WidgetNode::new(origin_boxes()))
            .item(LayoutItem::builder().anchor_name("--widget")),
        Node::plot(cars_plot()).item(
            LayoutItem::builder()
                .position("absolute")
                .position_anchor("--widget")
                .width(200.)
                .height(100.),
        ),
    ]);
    let chart = Chart::builder(layout).selections(filter()).build().unwrap();
    let out = evaluate(&chart, [400., 300.]);
    assert!(out.plots[0].order > 0);
    assert!(!warns(&out, "--widget"));
    let (widgets, other): (Vec<_>, Vec<_>) = out
        .scene
        .marks
        .iter()
        .partition(|m| matches!(m, SceneMark::Group(g) if g.name.starts_with("widget ")));
    assert_eq!(widgets.len(), 1);
    assert!(other.iter().all(|m| m.zindex() < widgets[0].zindex()));
}

#[test]
fn outer_widget_width_is_the_flex_basis_and_obeys_absolute_bounds() {
    use avenger_chart::proto::{Layout, LayoutItem};
    let widget = Node::widget(WidgetNode::new(weight_slider().width(240.)))
        .item(LayoutItem::builder().width(180.).classes(["knob"]));
    let chart = Chart::builder(Layout::builder().children([widget]))
        .number_format_syntax("d3")
        .selections(filter())
        .build()
        .unwrap();
    let mut eval = ChartEvaluator::new(
        chart,
        cascade_with(
            "@container (width < 400px) { .knob { position:absolute; max-width:150px } }
         @container (width > 500px) { .knob { flex-grow:1 } }",
        ),
        engine(),
        Registry::new(),
    )
    .unwrap();
    for (w, size) in [(450., 180.), (380., 150.), (600., 590.)] {
        let out = eval.evaluate(&host([w, 200.])).unwrap();
        assert_eq!(out.widgets[0].rect[2], size);
    }
}

#[test]
fn a_component_and_checkbox_keep_their_order_on_each_side() {
    use avenger_chart::proto::{Layout, ScopeKind, TextBox};
    for side in [Side::Left, Side::Right, Side::Top, Side::Bottom] {
        let vertical = matches!(side, Side::Left | Side::Right);
        let item = |id: &str| {
            Chart::builder(
                Layout::builder()
                    .flex_direction(if vertical {
                        avenger_chart::proto::FlexDirection::Column
                    } else {
                        avenger_chart::proto::FlexDirection::Row
                    })
                    .padding(3.)
                    .children([TextBox::new(id)]),
            )
            .build()
            .unwrap()
            .with_scope(id, ScopeKind::Component)
            .focusable()
            .as_guide(side)
            .unwrap()
        };
        let check = Widget::checkbox(
            CheckboxWidget::new(SelectionTarget::new("filter", "cylinders")).value(8_i64),
        )
        .id("eight")
        .title("Eight")
        .orient(side);
        let base = Plot::cartesian([CartesianLayer::symbol(
            cars_dataset(),
            SymbolMark::builder().x("weight").y("mpg"),
        )]);
        let chart = Chart::builder(base.overlay([
            NodeBuilder::from(item("start")),
            WidgetNode::new(check).into(),
            item("end").into(),
        ]))
        .selections([Selection::new("filter", SelectionResolution::Intersect)])
        .build()
        .unwrap();
        let mut eval = evaluator(&chart);
        for len in [500., if vertical { 70. } else { 120. }, 500.] {
            let size = if vertical { [410., len] } else { [len, 410.] };
            let out = eval.evaluate(&host(size)).unwrap();
            let [first, last] = out.boxes.as_slice() else {
                panic!()
            };
            let rect = out.widgets[0].rect;
            let axis = usize::from(vertical);
            let cross = 1 - axis;
            if len > 120. {
                assert!(
                    first.rect[axis] < rect[axis] && rect[axis] < last.rect[axis],
                    "{side:?}: {:?} {rect:?} {:?}",
                    first.rect,
                    last.rect
                );
            } else {
                assert_ne!(
                    first.rect[cross], last.rect[cross],
                    "{side:?}: {:?} {rect:?} {:?}",
                    first.rect, last.rect
                );
            }
        }
    }
}

#[test]
fn an_inline_group_charges_one_offset_and_keeps_its_widget_in_the_slot() {
    use avenger_chart::proto::{Layout, LayoutItem, TextBox};
    let toolbar = Chart::builder(
        Layout::builder().children([
            NodeBuilder::from(TextBox::new("Minimum")),
            NodeBuilder::from(WidgetNode::new(weight_slider()))
                .item(LayoutItem::builder().flex_grow(1.)),
        ]),
    )
    .number_format_syntax("d3")
    .selections(filter())
    .build()
    .unwrap()
    .as_guide(Side::Bottom)
    .unwrap();
    let measure = |toolbar: Chart, css: &str| {
        let chart = Chart::builder(cars_plot().overlay([toolbar]))
            .build()
            .unwrap();
        let mut eval =
            ChartEvaluator::new(chart.clone(), cascade_with(css), engine(), Registry::new())
                .unwrap();
        [420., 680.].map(|w| {
            let out = eval.evaluate(&host([w, 320.])).unwrap();
            assert!(out.boxes.is_empty());
            let [widget] = out.widgets.as_slice() else {
                panic!()
            };
            assert!(matches!(widget.id.as_str(), "weight" | "toolbar.weight"));
            (out.plots[0].rect[3], widget.rect)
        })
    };
    let css = "layout[guide=bottom] {offset:0} text-box[guide] {offset:100px}";
    let plain = measure(toolbar.clone(), "");
    let zero = measure(toolbar.clone(), css);
    let scoped = toolbar.with_scope("toolbar", avenger_chart::proto::ScopeKind::Component);
    assert_eq!(measure(scoped.clone(), css), zero);
    assert_eq!(
        measure(
            scoped,
            &format!("{css} component#toolbar {{ offset: 12px }}")
        ),
        plain
    );
    for ((h, r), (no_gap, _)) in plain.into_iter().zip(zero) {
        assert!((no_gap - h - 12.).abs() < 0.1, "{no_gap} {h}");
        assert!(r[1] > h);
    }
    assert!(plain[1].1[2] > plain[0].1[2]);
}

#[test]
fn a_floating_widget_uses_its_box_and_a_shared_widget_needs_a_unique_anchor() {
    let plot = || cars_plot().widgets([weight_slider()]);
    let evaluate = |root: NodeBuilder, css: &str| {
        let chart = Chart::builder(root)
            .number_format_syntax("d3")
            .selections(filter())
            .build()
            .unwrap();
        let mut eval =
            ChartEvaluator::new(chart, cascade_with(css), engine(), Registry::new()).unwrap();
        eval.evaluate(&host([640., 320.])).unwrap()
    };
    let normal = evaluate(plot().into(), "");
    let shifted = evaluate(
        plot().into(),
        "widget {position:relative;left:8px;top:-4px}",
    );
    let [x, y, w, h] = normal.widgets[0].rect;
    assert_eq!(shifted.widgets[0].rect, [x + 8., y - 4., w, h]);
    assert_eq!(shifted.plots[0].rect, normal.plots[0].rect);
    let css = "widget {position:absolute;left:10px;right:10px;top:5px;height:36px}";
    let out = evaluate(plot().into(), css);
    assert_eq!(out.widgets[0].rect, [10., 5., 620., 36.]);
    let pair = || {
        Concat::new(Direction::Row)
            .children([plot().classes(["first"]), plot()])
            .into()
    };
    let fallback = evaluate(pair(), "widget {position:absolute;right:10px}");
    let unwrapped = evaluate(pair(), "");
    assert_eq!(fallback.widgets[0].rect, unwrapped.widgets[0].rect);
    assert_eq!(fallback.plots[0].rect, unwrapped.plots[0].rect);
    let shared = evaluate(pair(), css);
    assert_eq!(shared.widgets.len(), 1);
    assert!(shared
        .warnings
        .iter()
        .any(|w| matches!(w, avenger_chart_eval::EvalWarning::Anchor { .. })));
    assert_eq!(
        shared.widgets[0].rect,
        evaluate(pair(), "widget {height:36px}").widgets[0].rect
    );
    let named = evaluate(
        pair(),
        &format!(
            "{css} .first > plot-area {{anchor-name:--first}} widget {{position-anchor:--first}}"
        ),
    );
    assert_eq!(named.widgets.len(), 1);
    let [x, y, w, _] = named.plots[0].rect;
    assert_eq!(named.widgets[0].rect, [x + 10., y + 5., w - 20., 36.]);
    assert!(named.widgets[0].clip.is_some());
}
