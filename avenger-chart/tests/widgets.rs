//! Shared widget declarations, placement and identity.

mod support;

use std::sync::Arc;

use arrow::array::{ArrayRef, Float64Array};
use avenger_chart::{
    list_value,
    proto::{self, CartesianLayer, Node, ValueRef},
    resolve::{WidgetGroup, WidgetSite},
    Chart,
};
use support::*;

/// A slider with the explicit domain at the given index.
fn explicit_slider(index: u32) -> proto::Widget {
    proto::Widget {
        id: "magnitude".to_string(),
        kind: Some(proto::widget::Kind::Slider(proto::SliderWidget {
            variable: "filters".into(),
            domain: Some(proto::WidgetDomain {
                domain: Some(proto::widget_domain::Domain::Explicit(ValueRef { index })),
            }),
            ..Default::default()
        })),
        ..Default::default()
    }
}

/// A slider with the id `magnitude` over the column `a`, whose domain fits the summary
/// `summary`.
fn summary_slider(summary: proto::WidgetSummaryDomain) -> proto::Widget {
    let mut widget = explicit_slider(0);
    if let Some(proto::widget::Kind::Slider(slider)) = widget.kind.as_mut() {
        slider.domain = Some(proto::WidgetDomain {
            domain: Some(proto::widget_domain::Domain::Summary(summary)),
        });
    }
    widget
}

/// A summary of value `index`, with the fit of the widget's kind.
fn summary(index: u32) -> proto::WidgetSummaryDomain {
    proto::WidgetSummaryDomain {
        values: Some(ValueRef { index }),
        ..Default::default()
    }
}

fn ends(low: f64, high: f64) -> ArrayRef {
    list_value(Arc::new(Float64Array::from(vec![low, high])))
}

/// A plot of symbols with `id` and `partition` that declares `widget`.
fn declaring_with(id: &str, partition: Vec<proto::PartitionValue>, widget: proto::Widget) -> Node {
    let mut node = plot_with(id, partition, vec![symbols(0)]);
    plot_mut(&mut node).controls = vec![leaf(widget)];
    node
}

/// A plot of symbols that declares `widget`.
fn declaring(widget: proto::Widget) -> Node {
    declaring_with("", vec![], widget)
}

fn with_filters(root: Node, values: Vec<ArrayRef>) -> Parts {
    let mut parts = parts(root, values);
    let i = parts.2.len() as u32;
    parts.2.push(Arc::new(Float64Array::from(vec![2.0])));
    parts.0.variables = vec![variable("filters", i)];
    parts
}

/// The id and the count of the copies of each widget.
fn groups(chart: &Chart) -> Vec<(String, usize)> {
    (chart.resolve().widgets.iter())
        .map(|group: &WidgetGroup| (group.id.clone(), group.members.len()))
        .collect()
}

/// The declarations of one id in the plots of a concat and in the facets of a facet grid are one
/// widget, which the innermost node that holds them all draws.
#[test]
fn the_declarations_of_plots_are_one_widget() {
    let row = concat(
        proto::Direction::Row,
        vec![declaring(explicit_slider(0)), declaring(explicit_slider(0))],
    );
    let chart = read(with_filters(row, vec![ends(0.0, 5.0)])).unwrap();
    assert_eq!(groups(&chart), [("magnitude".to_string(), 2)]);
    assert_eq!(chart.resolve().widgets[0].owner, "root.concat");
    let mut grid = concat(
        proto::Direction::Row,
        vec![
            declaring_with("panel", vec![value("species", 0)], explicit_slider(2)),
            declaring_with("panel", vec![value("species", 1)], explicit_slider(2)),
        ],
    );
    concat_mut(&mut grid).facet = Some(proto::Facet {
        column: "species".to_string(),
        ..Default::default()
    });
    let mut values = strings(&["Adelie", "Gentoo"]);
    values.push(ends(0.0, 5.0));
    let chart = read(with_filters(grid, values)).unwrap();
    assert_eq!(groups(&chart), [("magnitude".to_string(), 2)]);
    // A concat inside a concat holds copies of the id too.
    let inner = concat(
        proto::Direction::Column,
        vec![declaring(explicit_slider(0)), declaring(explicit_slider(0))],
    );
    let outer = concat(
        proto::Direction::Row,
        vec![inner, declaring(explicit_slider(0))],
    );
    let chart = read(with_filters(outer, vec![ends(0.0, 5.0)])).unwrap();
    assert_eq!(groups(&chart), [("magnitude".to_string(), 3)]);
}

/// A widget draws in one place of its chart: the plots that declare its id hold it together, and
/// a widget leaf holds it alone. Two leaves of one id, and a leaf and a plot of one id, would
/// draw one widget twice.
#[test]
fn a_widget_draws_in_one_place() {
    let reason = "a widget draws in one place of its chart";
    let mut leaves = with_filters(
        concat(
            proto::Direction::Column,
            vec![leaf(explicit_slider(0)), leaf(explicit_slider(0))],
        ),
        vec![ends(0.0, 5.0)],
    );
    leaves.1.clear();
    invalid(leaves, "root.concat.children[1].widget.widget", reason);
    let row = concat(
        proto::Direction::Row,
        vec![leaf(explicit_slider(0)), declaring(explicit_slider(0))],
    );
    invalid(
        with_filters(row, vec![ends(0.0, 5.0)]),
        "root.concat.children[1].plot.controls[0]",
        reason,
    );
    let row = concat(
        proto::Direction::Row,
        vec![declaring(explicit_slider(0)), leaf(explicit_slider(0))],
    );
    let error = read(with_filters(row, vec![ends(0.0, 5.0)]))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("root.concat.children[1].widget.widget")
            && error
                .contains("the widget `magnitude` at `root.concat.children[0].plot.controls[0]`")
            && error.contains(reason),
        "{error}"
    );
}

/// The copies of one widget agree: one variable, one kind, equal explicit domains, and values of
/// one type, while the fits of their summary domains merge.
#[test]
fn the_copies_of_one_widget_agree() {
    let pair = |a: proto::Widget, b: proto::Widget, values: Vec<ArrayRef>| {
        let row = concat(proto::Direction::Row, vec![declaring(a), declaring(b)]);
        with_filters(row, values)
    };
    let second = "root.concat.children[1].plot.controls[0]";
    let mut other_variable = explicit_slider(0);
    *target_mut(&mut other_variable) = "brush".to_string();
    let mut both = pair(explicit_slider(0), other_variable, vec![ends(0.0, 5.0)]);
    both.0.variables.push(variable("brush", 1));
    invalid(both, second, "have different targets");

    let mut slider = explicit_slider(0);
    slider.kind = Some(proto::widget::Kind::Radio(proto::RadioWidget {
        variable: "filters".into(),
        domain: Some(proto::WidgetDomain {
            domain: Some(proto::widget_domain::Domain::Explicit(ValueRef {
                index: 0,
            })),
        }),
        ..Default::default()
    }));
    invalid(
        pair(explicit_slider(0), slider.clone(), vec![ends(0.0, 5.0)]),
        second,
        "are of two kinds",
    );
    // Without keys, both take the name of their variable, so they are copies of one widget.
    let mut keyless_range = explicit_slider(0);
    keyless_range.id.clear();
    let mut keyless_slider = slider;
    keyless_slider.id.clear();
    let error = read(pair(keyless_range, keyless_slider, vec![ends(0.0, 5.0)]))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(second)
            && error.contains("the copies of the widget `filters`")
            && error.contains("are of two kinds")
            && error.contains("`filters` is the default id of a widget of the variable `filters`")
            && error.contains("give each widget an explicit `id`"),
        "{error}"
    );

    read(pair(
        explicit_slider(0),
        explicit_slider(1),
        vec![ends(0.0, 5.0), ends(0.0, 5.0)],
    ))
    .unwrap();
    invalid(
        pair(
            explicit_slider(0),
            explicit_slider(1),
            vec![ends(0.0, 5.0), ends(0.0, 6.0)],
        ),
        second,
        "set `domain` to different values",
    );
    invalid(
        pair(
            explicit_slider(0),
            summary_slider(summary(0)),
            vec![ends(0.0, 5.0)],
        ),
        second,
        "an explicit domain and a summary",
    );

    // The fit fields of summary domains merge field by field, and each copy keeps its values.
    let nice = |index: u32, count: Option<f64>, zero: Option<bool>| {
        summary_slider(proto::WidgetSummaryDomain {
            nice: count.map(proto::widget_summary_domain::Nice::NiceCount),
            zero,
            ..summary(index)
        })
    };
    let values = vec![ends(0.0, 5.0), ends(2.0, 9.0)];
    let chart = read(pair(
        nice(0, Some(6.0), None),
        nice(1, None, Some(true)),
        values.clone(),
    ))
    .unwrap();
    let group = &chart.resolve().widgets[0];
    let Some(proto::widget_domain::Domain::Summary(merged)) = group.widget.domain() else {
        panic!("a summary domain");
    };
    assert_eq!(
        *merged,
        proto::WidgetSummaryDomain {
            nice: Some(proto::widget_summary_domain::Nice::NiceCount(6.0)),
            zero: Some(true),
            ..summary(0)
        }
    );
    let summaries: Vec<Option<ValueRef>> =
        group.members.iter().map(|member| member.summary).collect();
    assert_eq!(
        summaries,
        [Some(ValueRef { index: 0 }), Some(ValueRef { index: 1 })]
    );
    invalid(
        pair(nice(0, Some(6.0), None), nice(1, Some(4.0), None), values),
        second,
        "different values",
    );
}

/// The id of a widget is in the one namespace of ids: it is the id of no plot, layer, concat, or
/// axis of its chart, whatever the partition of the part, since an id names one part.
#[test]
fn the_id_of_a_widget_is_the_id_of_no_other_part() {
    invalid(
        with_filters(
            declaring_with("magnitude", vec![], explicit_slider(0)),
            vec![ends(0.0, 5.0)],
        ),
        "root.plot.controls[0].id",
        "the id `magnitude` of the widget is the id of `root.plot`, and an id names one part",
    );
    let layer = CartesianLayer {
        id: "magnitude".to_string(),
        ..symbols(0)
    };
    let row = concat(
        proto::Direction::Row,
        vec![leaf(explicit_slider(0)), plot(vec![layer])],
    );
    invalid(
        with_filters(row, vec![ends(0.0, 5.0)]),
        "root.concat.children[0].widget.widget.id",
        "is the id of `root.concat.children[1].plot.cartesian.layers[0]`",
    );
    // A concat that holds the widget, and a plot of a facet with a partition.
    let mut row = concat(
        proto::Direction::Row,
        vec![leaf(explicit_slider(0)), plot(vec![symbols(0)])],
    );
    concat_mut(&mut row).id = "magnitude".to_string();
    invalid(
        with_filters(row, vec![ends(0.0, 5.0)]),
        "root.concat.children[0].widget.widget.id",
        "is the id of `root.concat`",
    );
    let mut grid = concat(
        proto::Direction::Row,
        vec![
            declaring_with("magnitude", vec![value("species", 0)], explicit_slider(2)),
            declaring_with("magnitude", vec![value("species", 1)], explicit_slider(2)),
        ],
    );
    concat_mut(&mut grid).facet = Some(proto::Facet {
        column: "species".to_string(),
        ..Default::default()
    });
    let mut values = strings(&["Adelie", "Gentoo"]);
    values.push(ends(0.0, 5.0));
    invalid(
        with_filters(grid, values),
        "root.concat.children[0].plot.controls[0].id",
        "is the id of `root.concat.children[0].plot`",
    );
    // An axis.
    let mut layer = symbols(0);
    encoding_of(&mut layer, false).axis = Some(proto::Axis {
        id: "magnitude".to_string(),
        ..Default::default()
    });
    let mut scatter = plot(vec![layer]);
    plot_mut(&mut scatter).controls = vec![leaf(explicit_slider(0))];
    invalid(
        with_filters(scatter, vec![ends(0.0, 5.0)]),
        "root.plot.controls[0].id",
        "is the id of `root.plot.cartesian.layers[0].symbol.x.axis`",
    );
    // A widget without an id takes the name of its variable, which the error says.
    let mut unnamed = explicit_slider(0);
    unnamed.id.clear();
    let error = read(with_filters(
        declaring_with("filters", vec![], unnamed),
        vec![ends(0.0, 5.0)],
    ))
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("the id `filters` of the widget is the id of `root.plot`")
            && error.contains("`filters` is the default id of a widget of the variable `filters`")
            && error.contains("give each widget an explicit `id`"),
        "{error}"
    );
}

/// A leaf beside a plot holds its widget in a cell of its own, and the plot holds the widget
/// that it declares.
#[test]
fn a_leaf_stands_beside_a_plot_with_a_widget_of_its_own() {
    let mut depth = explicit_slider(0);
    depth.id = "depth".into();
    *target_mut(&mut depth) = "depth".into();
    let row = concat(
        proto::Direction::Row,
        vec![leaf(explicit_slider(0)), declaring(depth)],
    );
    let mut both = with_filters(row, vec![ends(0.0, 5.0)]);
    both.0.variables.push(variable("depth", 1));
    let chart = read(both).unwrap();
    let resolved = chart.resolve();
    assert_eq!(
        groups(&chart),
        [("magnitude".to_string(), 1), ("depth".to_string(), 1)]
    );
    let sites: Vec<(WidgetSite, String, &str)> = (resolved.widgets.iter())
        .map(|group| {
            let member = &group.members[0];
            let path = resolved.tree.widget_path(member.site, member.index);
            (member.site, path, group.owner.as_str())
        })
        .collect();
    assert_eq!(
        sites,
        [
            (
                WidgetSite::Leaf(0),
                "root.concat.children[0].widget.widget".to_string(),
                "root.concat.children[0].widget"
            ),
            (
                WidgetSite::Plot(0),
                "root.concat.children[1].plot.controls[0]".to_string(),
                "root.concat.children[1].plot"
            ),
        ]
    );
    // The leaf takes a track of the row, as the plot beside it does.
    let place = |path: &str| resolved.tables.place(path).unwrap().tracks.clone();
    assert_eq!(place("root.concat.children[0]"), [0..1, 0..1]);
    assert_eq!(place("root.concat.children[1]"), [1..2, 0..1]);

    // The widget of a plot alone, and of a leaf alone at the root.
    let chart = read(with_filters(
        declaring(explicit_slider(0)),
        vec![ends(0.0, 5.0)],
    ))
    .unwrap();
    assert_eq!(groups(&chart), [("magnitude".to_string(), 1)]);
    assert_eq!(chart.resolve().widgets[0].owner, "root.plot");
    let mut parts = with_filters(leaf(explicit_slider(0)), vec![ends(0.0, 5.0)]);
    parts.1.clear();
    let chart = read(parts).unwrap();
    assert_eq!(groups(&chart), [("magnitude".to_string(), 1)]);
    assert_eq!(chart.resolve().widgets[0].owner, "root.widget");
}

/// The copies of a widget take the type of their values from their domains, and the types of the
/// copies are equal.
#[test]
fn the_copies_agree_on_domain_kind_and_width() {
    // An explicit domain and a summary domain are of two kinds.
    let row = concat(
        proto::Direction::Row,
        vec![
            declaring(explicit_slider(0)),
            declaring(summary_slider(summary(0))),
        ],
    );
    invalid(
        with_filters(row, vec![ends(0.0, 5.0)]),
        "root.concat.children[1].plot.controls[0]",
        "an explicit domain and a summary",
    );
    // The width of one copy is the width of the widget, and two widths are equal.
    let wide = |width: f64| {
        let mut widget = explicit_slider(0);
        widget.width = Some(width);
        widget
    };
    let pair = |a: proto::Widget, b: proto::Widget| {
        let row = concat(proto::Direction::Column, vec![declaring(a), declaring(b)]);
        with_filters(row, vec![ends(0.0, 5.0)])
    };
    let chart = read(pair(explicit_slider(0), wide(200.0))).unwrap();
    assert_eq!(chart.resolve().widgets[0].widget.width, Some(200.0));
    invalid(
        pair(wide(240.0), wide(200.0)),
        "root.concat.children[1].plot.controls[0]",
        "set `widget.width` to different values",
    );
}

/// A leaf is not a child of a facet, whose children each hold a value of the facet's column.
#[test]
fn a_leaf_is_not_a_child_of_a_facet() {
    let mut grid = concat(
        proto::Direction::Row,
        vec![
            plot_with("panel", vec![value("species", 1)], vec![symbols(0)]),
            leaf(explicit_slider(0)),
        ],
    );
    concat_mut(&mut grid).facet = Some(proto::Facet {
        column: "species".to_string(),
        ..Default::default()
    });
    let mut values = vec![ends(0.0, 5.0)];
    values.extend(strings(&["Adelie"]));
    invalid(
        with_filters(grid, values),
        "root.concat.children[1]",
        "has the facet's column `species`",
    );
}

/// A slider that sets the variable `level`, with `id` and the explicit domain of value 0.
fn level_slider(id: &str) -> proto::Widget {
    proto::Widget {
        id: id.to_string(),
        kind: Some(proto::widget::Kind::Slider(proto::SliderWidget {
            variable: "level".into(),
            domain: Some(proto::WidgetDomain {
                domain: Some(proto::widget_domain::Domain::Explicit(ValueRef {
                    index: 0,
                })),
            }),
            ..Default::default()
        })),
        ..Default::default()
    }
}

/// Each variable has a single widget id.
#[test]
fn the_widgets_of_a_variable_are_copies_of_one_widget() {
    let level: ArrayRef = Arc::new(Float64Array::from(vec![2.0]));
    let panel = |a: proto::Widget, b: proto::Widget| {
        let column = concat(proto::Direction::Column, vec![declaring(a), declaring(b)]);
        let mut parts = with_filters(column, vec![ends(0.0, 5.0), level.clone()]);
        parts.0.variables = vec![variable("level", 1)];
        parts
    };
    let chart = read(panel(level_slider("level"), level_slider("level"))).unwrap();
    assert_eq!(groups(&chart), [("level".to_string(), 2)]);
    // Without keys, both take the name of their variable.
    let chart = read(panel(level_slider(""), level_slider(""))).unwrap();
    assert_eq!(groups(&chart), [("level".to_string(), 2)]);
    invalid(
        panel(level_slider("level"), level_slider("threshold")),
        "root.concat.children[1].plot.controls[0].id",
        "one widget sets a variable",
    );
}

/// A leaf takes a cell of a wrap, which starts a table of tracks of its own, as a plot does.
#[test]
fn a_leaf_takes_a_cell_of_a_wrap() {
    let wrap = Node {
        guide: None,
        item: None,
        node: Some(proto::node::Node::Wrap(proto::Wrap {
            children: vec![leaf(explicit_slider(0)), plot(vec![symbols(0)])],
            ..Default::default()
        })),
    };
    let chart = read(with_filters(wrap, vec![ends(0.0, 5.0)])).unwrap();
    assert_eq!(groups(&chart), [("magnitude".to_string(), 1)]);
    let resolved = chart.resolve();
    assert_eq!(resolved.widgets[0].owner, "root.wrap.children[0].widget");
    let cell = |index: usize| {
        let path = format!("root.wrap.children[{index}]");
        resolved.tables.place(&path).unwrap().clone()
    };
    assert_ne!(cell(0).table, cell(1).table);
    assert_eq!(cell(0).tracks, [0..1, 0..1]);
}

#[test]
fn text_input_copies_agree_on_effective_behavior_and_optional_bindings() {
    use arrow::array::{Int64Array, StringViewArray};
    use proto::TextInputUpdate::{Input, Submit, Unspecified};
    let field = |mode: proto::TextInputUpdate, clear: Option<bool>, count: bool| proto::Widget {
        id: "field".into(),
        kind: Some(proto::widget::Kind::TextInput(proto::TextInputWidget {
            variable: "q".into(),
            submissions: count.then(|| "n".into()),
            update: mode as i32,
            clear_on_submit: clear,
            ..Default::default()
        })),
        ..Default::default()
    };
    let pair = |a, b| {
        let row = concat(proto::Direction::Row, vec![declaring(a), declaring(b)]);
        let mut parts = with_filters(
            row,
            vec![
                Arc::new(StringViewArray::from(vec![""])),
                Arc::new(Int64Array::from(vec![4])),
            ],
        );
        parts.0.variables = vec![variable("q", 0), variable("n", 1)];
        read(parts)
    };
    pair(
        field(Unspecified, None, true),
        field(Input, Some(false), true),
    )
    .unwrap();
    let options = |seed: Option<&str>, focus: Option<bool>| {
        let mut widget = field(Submit, None, true);
        let Some(proto::widget::Kind::TextInput(input)) = &mut widget.kind else {
            unreachable!()
        };
        input.initial_text = seed.map(str::to_owned);
        input.autofocus = focus;
        widget
    };
    pair(options(Some(""), None), options(Some(""), Some(false))).unwrap();
    for (a, b, name) in [
        (options(None, None), options(Some(""), None), "initial_text"),
        (options(None, None), options(None, Some(true)), "autofocus"),
        (
            field(Input, None, true),
            field(Input, None, false),
            "submissions",
        ),
        (
            field(Unspecified, None, true),
            field(Submit, None, true),
            "update",
        ),
        (
            field(Submit, None, true),
            field(Submit, Some(true), true),
            "clear_on_submit",
        ),
    ] {
        let error = pair(a, b).unwrap_err().to_string();
        assert!(error.contains(name), "{error}");
    }
}
