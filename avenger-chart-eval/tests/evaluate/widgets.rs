//! Placement and values of plot widgets and widget leaves.

use arrow::array::StringArray;

use avenger_chart::prelude::*;
use avenger_chart_eval::{ChartEvaluator, EvaluatedChart, Registry, WidgetValue};
use avenger_style::Element;
use avenger_widgets::WidgetStyle;

use crate::support::*;

fn cars_with(
    widgets: Vec<WidgetBuilder>,
    variables: Vec<VariableBuilder>,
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
        .variables(variables)
        .build()
        .unwrap()
}

fn cars_plot() -> PlotBuilder {
    let symbols = CartesianLayer::symbol(
        cars_dataset(),
        SymbolMark::builder().x("weight").y("mpg").color("origin"),
    );
    Plot::cartesian([symbols])
}

fn plot_rect(evaluated: &EvaluatedChart) -> [f32; 4] {
    evaluated.plots[0].rect
}

fn search_field() -> WidgetBuilder {
    Widget::text_input(TextInputWidget::builder().variable("search"))
        .id("search")
        .title("Search")
}

fn panel_variables() -> [VariableBuilder; 2] {
    [Variable::new("search", "Japan"), Variable::new("notes", "")]
}

#[test]
fn widgets_on_a_dark_host_draw_for_a_dark_surface() {
    let chart = cars_with(
        vec![search_field()],
        vec![Variable::new("search", "Japan")],
        Some(Side::Right),
    );
    let mut evaluator =
        ChartEvaluator::new(chart, dark_cascade(), engine(), Registry::new()).unwrap();
    let evaluated = evaluator.evaluate(&dark_host([480.0, 320.0])).unwrap();
    assert!(evaluated.warnings.is_empty(), "{:#?}", evaluated.warnings);
    let [field] = &evaluated.widgets[..] else {
        panic!("one widget: {:#?}", evaluated.widgets);
    };
    assert_eq!(field.style.background, WidgetStyle::dark().background);
}

#[test]
fn widgets_share_a_row_until_their_side_is_full() {
    let chart = cars_with(
        vec![
            Widget::text_input(TextInputWidget::builder().variable("first")).width(140.0),
            Widget::text_input(TextInputWidget::builder().variable("make")).width(140.0),
            Widget::text_input(TextInputWidget::builder().variable("model")).width(140.0),
        ],
        vec![
            Variable::new("first", ""),
            Variable::new("make", ""),
            Variable::new("model", ""),
        ],
        None,
    );
    let rows = |evaluated: &EvaluatedChart| {
        (evaluated.widgets.iter())
            .map(|widget| widget.rect[1])
            .collect::<Vec<_>>()
    };

    let wide = evaluate(&chart, [720.0, 320.0]);
    assert!(wide.warnings.is_empty(), "{:#?}", wide.warnings);
    let [first, second, third] = rows(&wide)[..] else {
        panic!("three widgets: {:#?}", wide.widgets);
    };
    assert!(first == second && second == third, "{:?}", rows(&wide));
    let [a, b, _] = [0, 1, 2].map(|index| wide.widgets[index].rect);
    assert!(b[0] >= a[0] + a[2], "{b:?} {a:?}");

    let narrow = evaluate(&chart, [320.0, 320.0]);
    assert!(narrow.warnings.is_empty(), "{:#?}", narrow.warnings);
    let rows = rows(&narrow);
    let plot = plot_rect(&narrow);
    assert!(rows[0] >= plot[1] + plot[3], "{rows:?} {plot:?}");
    let bottom = rows[0] + narrow.widgets[0].rect[3];
    assert!(rows.iter().any(|&row| row >= bottom), "{rows:?}");
}

#[test]
fn a_wrap_draws_the_widget_of_its_plots_once() {
    let panels = Node::partitions(
        &cars_dataset(),
        "origin",
        PartitionOrder::Ascending,
        |rows| {
            let symbols = CartesianLayer::symbol(rows, SymbolMark::builder().x("weight").y("mpg"));
            Ok(Plot::cartesian([symbols]).widgets([search_field()]))
        },
    )
    .unwrap();
    let chart = Chart::builder(Wrap::builder().facet("origin").children(panels))
        .variables([Variable::new("search", "Japan")])
        .build()
        .unwrap();

    let merged = evaluate(&chart, [560.0, 460.0]);
    let [widget] = &merged.widgets[..] else {
        panic!("one widget: {:#?}", merged.widgets);
    };
    assert_eq!(widget.id, "search");
}

#[test]
fn a_stylesheet_colors_and_places_widgets() {
    let chart = cars_with(
        vec![search_field()],
        vec![Variable::new("search", "Japan")],
        None,
    );
    let mut evaluator = ChartEvaluator::new(
        chart,
        cascade_with("#search { accent-color: darkorange; orient: left; }"),
        engine(),
        Registry::new(),
    )
    .unwrap();
    let evaluated = evaluator.evaluate(&host([400.0, 260.0])).unwrap();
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
        let chart = cars_with(
            vec![search_field()],
            vec![Variable::new("search", "Japan")],
            None,
        );
        let mut evaluator =
            ChartEvaluator::new(chart, cascade_with(css), engine(), Registry::new()).unwrap();
        let evaluated = evaluator.evaluate(&host([400.0, 260.0])).unwrap();
        evaluated.widgets[0].style.clone()
    };
    let own = WidgetStyle::default();
    let plain = style("");
    assert_eq!(
        (plain.focus_color, plain.focus_width, plain.focus_offset),
        (own.focus_color, own.focus_width, own.focus_offset)
    );
    let styled = style("widget:focus-visible { outline: 3 solid red; outline-offset: 1; }");
    assert_eq!(styled.focus_color, [1.0, 0.0, 0.0, 1.0]);
    assert_eq!((styled.focus_width, styled.focus_offset), (3.0, 1.0));
    let none = style("#search:focus-visible { outline-style: none; }");
    assert_eq!(none.focus_width, 0.0);
}

#[test]
fn hiding_a_layout_hides_its_widget_and_positioned_label() {
    use avenger_chart::proto::{Layout, LayoutItem, TextBox};
    let hidden = Layout::builder().id("drawer").children([
        Node::widget(WidgetNode::new(search_field())),
        NodeBuilder::from(TextBox::new("Pinned")).item(
            LayoutItem::builder()
                .position("absolute")
                .top("4px")
                .left("4px"),
        ),
    ]);
    let chart = Chart::builder(Layout::builder().children([hidden]))
        .variables(panel_variables())
        .build()
        .unwrap();
    let mut eval = ChartEvaluator::new(
        chart,
        cascade_with("#drawer { display: none; }"),
        engine(),
        Registry::new(),
    )
    .unwrap();
    let out = eval.evaluate(&host([400.0, 300.0])).unwrap();
    assert!(out.widgets.is_empty());
    assert!(!scene_texts(&out.scene.marks).contains(&"Pinned".to_string()));
}

#[test]
fn a_new_chart_keeps_the_values_of_the_variables_that_it_still_declares() {
    let first = Chart::builder(WidgetNode::new(search_field()))
        .variables([Variable::new("search", "Japan")])
        .build()
        .unwrap();
    let mut eval = evaluator(&first);
    let out = eval.evaluate(&host([300.0, 120.0])).unwrap();
    eval.write_widget(&out.widgets[0], &WidgetValue::Text("Europe".into()));
    let next = Chart::builder(Concat::new(Direction::Column).children([
        NodeBuilder::from(WidgetNode::new(search_field())),
        NodeBuilder::from(WidgetNode::new(
            Widget::text_input(TextInputWidget::builder().variable("notes")).id("notes"),
        )),
    ]))
    .variables([
        Variable::new("search", "Japan"),
        Variable::new("notes", "fresh"),
    ])
    .build()
    .unwrap();
    let prepared =
        avenger_chart_eval::PreparedChart::new(next, &engine(), &Registry::new()).unwrap();
    eval.install(prepared, &avenger_chart_eval::UpdateOptions::default())
        .unwrap();
    let out = eval.evaluate(&host([300.0, 200.0])).unwrap();
    assert_eq!(
        eval.widget_value(&out.widgets[0]),
        WidgetValue::Text("Europe".into())
    );
    assert_eq!(
        eval.widget_value(&out.widgets[1]),
        WidgetValue::Text("fresh".into())
    );
    assert_eq!(
        eval.variables()["search"].as_ref(),
        &StringArray::from(vec!["Europe"])
    );
}

#[test]
fn layout_preserves_widget_order_and_separate_item_and_area_bounds() {
    use avenger_chart::proto::{Layout, LayoutItem};
    use avenger_style::Property;
    let row = Layout::builder().classes(["tools"]).children([
        Node::widget(WidgetNode::new(search_field())),
        Node::plot(cars_plot().title("Efficiency")).item(LayoutItem::builder().min_width(300.)),
        NodeBuilder::from(Empty::builder())
            .item(LayoutItem::builder().flex_basis(10.).flex_shrink(0.)),
        Node::layout(Layout::builder().padding(3.)),
    ]);
    let chart = Chart::builder(row)
        .variables(panel_variables())
        .build()
        .unwrap();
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
    assert!(out.scene.marks.iter().any(|m| matches!(m, avenger_scenegraph::marks::mark::SceneMark::Rect(r) if r.name.ends_with("/item") && r.interactive == Some(false))));
}

#[test]
fn layout_hidden_subtrees_drop_targets_and_reappear_on_resize() {
    use avenger_chart::proto::{Layout, LayoutItem, TextBox};
    let children = [
        Node::widget(WidgetNode::new(search_field())),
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
        .variables(panel_variables())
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
        Node::widget(WidgetNode::new(search_field())),
        Node::plot(cars_plot().title("Fuel economy")),
        NodeBuilder::from(Empty::builder())
            .item(LayoutItem::builder().reserve(true).classes(["blank"])),
    ]);
    let chart = Chart::builder(layout)
        .variables(panel_variables())
        .padding_left(0.)
        .padding_right(0.)
        .padding_top(0.)
        .padding_bottom(0.)
        .build()
        .unwrap();
    let sheet = cascade_with(concat!(
        include_str!("../../../examples/canvas/styles/main.css"),
        ".dashboard > empty {grid-column:1;grid-row:2;} .dashboard > plot { grid-row:1 / span 2;grid-column:2; }"
    ));
    let mut eval = ChartEvaluator::new(chart, sheet, engine(), Registry::new()).unwrap();
    let tree = eval.style_tree();
    let parent = tree.children(tree.root())[0];
    let ids = tree.children(parent).to_vec();
    let first = eval.evaluate(&host([600., 400.])).unwrap();
    let selected = WidgetValue::Text("Europe".into());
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
    }
}

#[test]
fn native_widget_paints_above_a_positioned_chart_anchored_to_it() {
    use avenger_chart::proto::{Layout, LayoutItem};
    use avenger_scenegraph::marks::mark::SceneMark;
    let layout = Layout::builder().children([
        Node::widget(WidgetNode::new(search_field()))
            .item(LayoutItem::builder().anchor_name("--widget")),
        Node::plot(cars_plot()).item(
            LayoutItem::builder()
                .position("absolute")
                .position_anchor("--widget")
                .width(200.)
                .height(100.),
        ),
    ]);
    let chart = Chart::builder(layout)
        .variables(panel_variables())
        .build()
        .unwrap();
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
    let widget = Node::widget(WidgetNode::new(search_field().width(240.)))
        .item(LayoutItem::builder().width(180.).classes(["knob"]));
    let chart = Chart::builder(Layout::builder().children([widget]))
        .variables(panel_variables())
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
fn a_component_and_text_input_keep_their_order_on_each_side() {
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
        let input = Widget::text_input(TextInputWidget::builder().variable("make"))
            .width(90.0)
            .id("make")
            .title("Make")
            .orient(side);
        let base = Plot::cartesian([CartesianLayer::symbol(
            cars_dataset(),
            SymbolMark::builder().x("weight").y("mpg"),
        )]);
        let chart = Chart::builder(base.overlay([
            NodeBuilder::from(item("start")),
            WidgetNode::new(input).into(),
            item("end").into(),
        ]))
        .variables([Variable::new("make", "")])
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
            NodeBuilder::from(TextBox::new("Filter")),
            NodeBuilder::from(WidgetNode::new(search_field()))
                .item(LayoutItem::builder().flex_grow(1.)),
        ]),
    )
    .variables(panel_variables())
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
            assert!(matches!(widget.id.as_str(), "search" | "toolbar.search"));
            (out.plots[0].rect[3], widget.rect)
        })
    };
    let css = "layout[guide], component[guide] {offset:0} text-box[guide] {offset:100px}";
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
    let plot = || cars_plot().widgets([search_field()]);
    let evaluate = |root: NodeBuilder, css: &str| {
        let chart = Chart::builder(root)
            .variables(panel_variables())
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
    let css = "widget {position:absolute;left:10px;right:10px;top:5px;height:48px}";
    let out = evaluate(plot().into(), css);
    assert_eq!(out.widgets[0].rect, [10., 5., 620., 48.]);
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
        evaluate(pair(), "widget {height:48px}").widgets[0].rect
    );
    let named = evaluate(
        pair(),
        &format!(
            "{css} .first > plot-area {{anchor-name:--first}} widget {{position-anchor:--first}}"
        ),
    );
    assert_eq!(named.widgets.len(), 1);
    let [x, y, w, _] = named.plots[0].rect;
    assert_eq!(named.widgets[0].rect, [x + 10., y + 5., w - 20., 48.]);
    assert!(named.widgets[0].clip.is_some());
}
