//! The widgets that plots and leaves declare: the copies of a key, which are one widget, the
//! agreement of copies, the ids that keys leave to plots and layers, the initial clauses of
//! widgets, and the widgets of variables.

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

/// A selection `filters`, which widgets write.
fn filters() -> proto::Selection {
    proto::Selection {
        name: "filters".to_string(),
        resolution: proto::SelectionResolution::Intersect as i32,
        ..Default::default()
    }
}

/// A range slider with the key `magnitude` over the column `a`, with the explicit domain of value
/// `index`.
fn explicit_slider(index: u32) -> proto::Widget {
    proto::Widget {
        key: "magnitude".to_string(),
        kind: Some(proto::widget::Kind::RangeSlider(proto::RangeSliderWidget {
            target: selection_target("filters", "a"),
            domain: Some(proto::WidgetDomain {
                domain: Some(proto::widget_domain::Domain::Explicit(ValueRef { index })),
            }),
            ..Default::default()
        })),
        ..Default::default()
    }
}

/// A range slider with the key `magnitude` over the column `a`, whose domain fits the summary
/// `summary`.
fn summary_slider(summary: proto::WidgetSummaryDomain) -> proto::Widget {
    let mut widget = explicit_slider(0);
    if let Some(proto::widget::Kind::RangeSlider(slider)) = widget.kind.as_mut() {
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
    plot_mut(&mut node).widgets = vec![widget];
    node
}

/// A plot of symbols that declares `widget`.
fn declaring(widget: proto::Widget) -> Node {
    declaring_with("", vec![], widget)
}

fn with_filters(root: Node, values: Vec<ArrayRef>) -> Parts {
    let mut parts = parts(root, values);
    parts.0.selections = vec![filters()];
    parts
}

/// The key and the count of the copies of each widget.
fn groups(chart: &Chart) -> Vec<(String, usize)> {
    (chart.resolve().widgets.iter())
        .map(|group: &WidgetGroup| (group.key.clone(), group.members.len()))
        .collect()
}

/// The copies of a key in the plots of a concat and in the facets of a facet grid are one widget,
/// which the innermost node that holds them all draws.
#[test]
fn the_copies_of_a_key_are_one_widget() {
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
    // A concat inside a concat holds copies of the key too.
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

/// The copies of one widget agree: one selection, one kind, equal explicit domains, and values of
/// one type, while the fits of their summary domains merge.
#[test]
fn the_copies_of_one_widget_agree() {
    let pair = |a: proto::Widget, b: proto::Widget, values: Vec<ArrayRef>| {
        let row = concat(proto::Direction::Row, vec![declaring(a), declaring(b)]);
        with_filters(row, values)
    };
    let second = "root.concat.children[1].plot.widgets[0]";
    let mut other_selection = explicit_slider(0);
    *target_of(&mut other_selection).0 = "brush".to_string();
    let mut both = pair(explicit_slider(0), other_selection, vec![ends(0.0, 5.0)]);
    both.0.selections.push(proto::Selection {
        name: "brush".to_string(),
        resolution: proto::SelectionResolution::Global as i32,
        ..Default::default()
    });
    invalid(both, second, "have different targets");

    let mut slider = explicit_slider(0);
    slider.kind = Some(proto::widget::Kind::Slider(proto::SliderWidget {
        target: selection_target("filters", "a"),
        domain: Some(proto::WidgetDomain {
            domain: Some(proto::widget_domain::Domain::Explicit(ValueRef {
                index: 0,
            })),
        }),
        comparison: proto::SliderComparison::AtLeast as i32,
        ..Default::default()
    }));
    invalid(
        pair(explicit_slider(0), slider.clone(), vec![ends(0.0, 5.0)]),
        second,
        "are of two kinds",
    );
    // Without keys, both take the name of their selection, so they are copies of one widget.
    let mut keyless_range = explicit_slider(0);
    keyless_range.key.clear();
    let mut keyless_slider = slider;
    keyless_slider.key.clear();
    let error = read(pair(keyless_range, keyless_slider, vec![ends(0.0, 5.0)]))
        .unwrap_err()
        .to_string();
    assert!(
        error.contains(second)
            && error.contains("the copies of the widget `filters`")
            && error.contains("are of two kinds")
            && error
                .contains("`filters` is the default key of a widget of the selection `filters`")
            && error.contains("give each widget an explicit `key`"),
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

/// The columns of copies can differ by name, and the widget tests the column of its first copy.
#[test]
fn the_columns_of_copies_can_differ_by_name() {
    let mut renamed = explicit_slider(0);
    *target_of(&mut renamed).1 = "b".to_string();
    let row = concat(
        proto::Direction::Row,
        vec![declaring(explicit_slider(0)), declaring(renamed)],
    );
    let chart = read(with_filters(row, vec![ends(0.0, 5.0)])).unwrap();
    assert_eq!(groups(&chart), [("magnitude".to_string(), 2)]);
    assert_eq!(chart.resolve().widgets[0].widget.column(), "a");
}

/// The key of a widget is the id of no plot and of no layer, since an id names one thing, and it
/// can be the id of the leaf of the widget.
#[test]
fn a_key_is_the_id_of_no_plot_and_of_no_layer() {
    invalid(
        with_filters(
            declaring_with("magnitude", vec![], explicit_slider(0)),
            vec![ends(0.0, 5.0)],
        ),
        "root.plot.widgets[0].key",
        "the key `magnitude` is the id of `root.plot`, and an id names one thing",
    );
    let layer = CartesianLayer {
        id: "magnitude".to_string(),
        ..symbols(0)
    };
    let row = concat(
        proto::Direction::Row,
        vec![leaf("", explicit_slider(0)), plot(vec![layer])],
    );
    invalid(
        with_filters(row, vec![ends(0.0, 5.0)]),
        "root.concat.children[0].widget.widget.key",
        "the key `magnitude` is the id of `root.concat.children[1].plot.cartesian.layers[0]`",
    );
    // A widget without a key takes the name of its selection, which the error says.
    let mut keyless = explicit_slider(0);
    keyless.key.clear();
    let error = read(with_filters(
        declaring_with("filters", vec![], keyless),
        vec![ends(0.0, 5.0)],
    ))
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("the key `filters` is the id of `root.plot`")
            && error
                .contains("`filters` is the default key of a widget of the selection `filters`")
            && error.contains("give each widget an explicit `key`"),
        "{error}"
    );
    let row = concat(
        proto::Direction::Row,
        vec![
            leaf("magnitude", explicit_slider(0)),
            plot(vec![symbols(0)]),
        ],
    );
    let chart = read(with_filters(row, vec![ends(0.0, 5.0)])).unwrap();
    assert_eq!(groups(&chart), [("magnitude".to_string(), 1)]);
    // The id of a leaf is an identity of the tree.
    let twice = concat(
        proto::Direction::Row,
        vec![
            leaf("quakes", explicit_slider(0)),
            plot_with("quakes", vec![], vec![symbols(0)]),
        ],
    );
    invalid(
        with_filters(twice, vec![ends(0.0, 5.0)]),
        "root.concat.children[0].widget",
        "have one id and one partition",
    );
}

/// A widget's initial clause names its key as its owner, without a partition, since the key alone
/// is the identity of the widget.
#[test]
fn an_initial_clause_names_a_widget_by_its_key() {
    let clause = |owner: &str| proto::Clause {
        owner: owner.to_string(),
        conditions: vec![proto::Condition {
            kind: Some(proto::condition::Kind::Range(proto::ValueRange {
                column: "a".to_string(),
                low: Some(ValueRef { index: 1 }),
                ..Default::default()
            })),
        }],
        ..Default::default()
    };
    let chart = |clauses: Vec<proto::Clause>| {
        let mut values = vec![
            ends(0.0, 5.0),
            Arc::new(Float64Array::from(vec![2.0])) as ArrayRef,
        ];
        values.extend(strings(&["Adelie"]));
        let mut parts = with_filters(declaring(explicit_slider(0)), values);
        parts.0.selections[0].initial = clauses;
        parts
    };
    read(chart(vec![clause("magnitude")])).unwrap();
    invalid(
        chart(vec![clause("depth")]),
        "selections[0].initial[0]",
        "no plot or layer with the identity `depth`, and no widget of that key",
    );
    let mut parted = clause("magnitude");
    parted.partition = vec![value("species", 2)];
    invalid(
        chart(vec![parted]),
        "selections[0].initial[0]",
        "the key of the widget `magnitude` owns its clause, so the clause has no `partition`",
    );
    // A widget writes only its own selection.
    let mut other = chart(vec![]);
    other.0.selections.push(proto::Selection {
        name: "brush".to_string(),
        resolution: proto::SelectionResolution::Global as i32,
        initial: vec![clause("magnitude")],
    });
    invalid(
        other,
        "selections[1].initial[0]",
        "writes the selection `filters`",
    );
}

/// The initial clauses of widgets follow the tree order of their widgets, after the tools of their
/// plots.
#[test]
fn widget_clauses_follow_the_tree_order() {
    let range = |owner: &str| proto::Clause {
        owner: owner.to_string(),
        conditions: vec![proto::Condition {
            kind: Some(proto::condition::Kind::Range(proto::ValueRange {
                column: "a".to_string(),
                low: Some(ValueRef { index: 1 }),
                ..Default::default()
            })),
        }],
        ..Default::default()
    };
    let mut depth = explicit_slider(0);
    depth.key = "depth".to_string();
    let mut root = selecting();
    plot_mut(&mut root).widgets = vec![depth, explicit_slider(0)];
    let mut parts = with_filters(
        root,
        vec![
            ends(0.0, 5.0),
            Arc::new(Float64Array::from(vec![2.0])) as ArrayRef,
        ],
    );
    parts.0.selections.push(proto::Selection {
        initial: vec![range("scatter")],
        ..brush(proto::SelectionResolution::Global)
    });
    parts.0.selections[0].initial = vec![range("magnitude"), range("depth")];
    let chart = read(parts).unwrap();
    let order: Vec<&str> = (chart.selections().iter())
        .find(|selection| selection.name == "filters")
        .unwrap()
        .initial
        .iter()
        .map(|clause| clause.owner.as_str())
        .collect();
    assert_eq!(order, ["depth", "magnitude"]);
}

/// A leaf and a widget of a plot with one key are copies of one widget, which the node that holds
/// them both draws.
#[test]
fn a_leaf_and_a_plot_share_the_widget_of_their_key() {
    let row = concat(
        proto::Direction::Row,
        vec![leaf("", explicit_slider(0)), declaring(explicit_slider(0))],
    );
    let chart = read(with_filters(row, vec![ends(0.0, 5.0)])).unwrap();
    let resolved = chart.resolve();
    assert_eq!(groups(&chart), [("magnitude".to_string(), 2)]);
    let group = &resolved.widgets[0];
    assert_eq!(group.owner, "root.concat");
    let sites: Vec<WidgetSite> = group.members.iter().map(|member| member.site).collect();
    assert_eq!(sites, [WidgetSite::Leaf(0), WidgetSite::Plot(0)]);
    let paths: Vec<String> = (group.members.iter())
        .map(|member| resolved.tree.widget_path(member.site, member.index))
        .collect();
    assert_eq!(
        paths,
        [
            "root.concat.children[0].widget.widget",
            "root.concat.children[1].plot.widgets[0]",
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
    let mut parts = with_filters(leaf("", explicit_slider(0)), vec![ends(0.0, 5.0)]);
    parts.1.clear();
    let chart = read(parts).unwrap();
    assert_eq!(groups(&chart), [("magnitude".to_string(), 1)]);
    assert_eq!(chart.resolve().widgets[0].owner, "root.widget");
}

/// The copies of a widget take the type of their values from their domains, and the types of the
/// copies are equal.
#[test]
fn the_copies_agree_by_the_types_of_their_domains() {
    let texts: ArrayRef = list_value(Arc::new(arrow::array::StringArray::from(vec!["a", "b"])));
    let mut items = explicit_slider(0);
    items.kind = Some(proto::widget::Kind::Checkboxes(proto::CheckboxesWidget {
        target: selection_target("filters", "a"),
        domain: Some(proto::WidgetDomain {
            domain: Some(proto::widget_domain::Domain::Explicit(ValueRef {
                index: 0,
            })),
        }),
        ..Default::default()
    }));
    let mut over_numbers = items.clone();
    if let Some(proto::widget::Kind::Checkboxes(checkboxes)) = over_numbers.kind.as_mut() {
        checkboxes.domain = Some(proto::WidgetDomain {
            domain: Some(proto::widget_domain::Domain::Explicit(ValueRef {
                index: 1,
            })),
        });
    }
    // The leaf's items are strings, and the plot's items are numbers.
    let row = concat(
        proto::Direction::Row,
        vec![leaf("", items), declaring(over_numbers)],
    );
    invalid(
        with_filters(row, vec![texts, ends(0.0, 5.0)]),
        "root.concat.children[1].plot.widgets[0]",
        "their values have different types",
    );
    // An explicit domain of a leaf and a summary domain of a plot are of two kinds.
    let row = concat(
        proto::Direction::Row,
        vec![
            leaf("", explicit_slider(0)),
            declaring(summary_slider(summary(0))),
        ],
    );
    invalid(
        with_filters(row, vec![ends(0.0, 5.0)]),
        "root.concat.children[1].plot.widgets[0]",
        "an explicit domain and a summary",
    );
    // The width of one copy is the width of the widget, and two widths are equal.
    let wide = |width: f64| {
        let mut widget = explicit_slider(0);
        widget.width = Some(width);
        widget
    };
    let pair = |a: proto::Widget, b: proto::Widget| {
        let row = concat(proto::Direction::Column, vec![leaf("", a), leaf("", b)]);
        let mut parts = with_filters(row, vec![ends(0.0, 5.0)]);
        parts.1.clear();
        parts
    };
    let chart = read(pair(explicit_slider(0), wide(200.0))).unwrap();
    assert_eq!(chart.resolve().widgets[0].widget.width, Some(200.0));
    invalid(
        pair(wide(240.0), wide(200.0)),
        "root.concat.children[1].widget.widget",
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
            leaf("", explicit_slider(0)),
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

/// The initial clause of a widget of a leaf names its key, and the clauses follow the tree order
/// of their widgets: a leaf before the plots after it.
#[test]
fn the_clauses_of_leaves_follow_the_tree_order() {
    let range = |owner: &str| proto::Clause {
        owner: owner.to_string(),
        conditions: vec![proto::Condition {
            kind: Some(proto::condition::Kind::Range(proto::ValueRange {
                column: "a".to_string(),
                low: Some(ValueRef { index: 1 }),
                ..Default::default()
            })),
        }],
        ..Default::default()
    };
    let keyed = |key: &str| {
        let mut widget = explicit_slider(0);
        widget.key = key.to_string();
        widget
    };
    let mut scatter = selecting();
    plot_mut(&mut scatter).widgets = vec![keyed("plot")];
    let row = concat(
        proto::Direction::Row,
        vec![leaf("", keyed("before")), scatter, leaf("", keyed("after"))],
    );
    let two: ArrayRef = Arc::new(Float64Array::from(vec![2.0]));
    let mut parts = with_filters(row, vec![ends(0.0, 5.0), two]);
    parts
        .0
        .selections
        .push(brush(proto::SelectionResolution::Global));
    parts.0.selections[0].initial = vec![range("after"), range("plot"), range("before")];
    let chart = read(parts).unwrap();
    let order: Vec<&str> = (chart.selections().iter())
        .find(|selection| selection.name == "filters")
        .unwrap()
        .initial
        .iter()
        .map(|clause| clause.owner.as_str())
        .collect();
    assert_eq!(order, ["before", "plot", "after"]);
}

/// A slider that sets the variable `level`, with the key `key` and the explicit domain of value 0.
fn level_slider(key: &str) -> proto::Widget {
    proto::Widget {
        key: key.to_string(),
        kind: Some(proto::widget::Kind::Slider(proto::SliderWidget {
            target: variable_target("level"),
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

/// The widgets of one variable have one key, so they are copies of one widget, which writes no
/// clause, and a copy of a key writes one selection or sets one variable.
#[test]
fn the_widgets_of_a_variable_are_copies_of_one_widget() {
    let level: ArrayRef = Arc::new(Float64Array::from(vec![2.0]));
    let panel = |a: proto::Widget, b: proto::Widget| {
        let column = concat(proto::Direction::Column, vec![leaf("", a), declaring(b)]);
        let mut parts = with_filters(column, vec![ends(0.0, 5.0), level.clone()]);
        parts.0.variables = vec![variable("level", 1)];
        parts
    };
    let chart = read(panel(level_slider("level"), level_slider("level"))).unwrap();
    assert_eq!(groups(&chart), [("level".to_string(), 2)]);
    assert_eq!(chart.resolve().widgets[0].widget.column(), "");
    // Without keys, both take the name of their variable.
    let chart = read(panel(level_slider(""), level_slider(""))).unwrap();
    assert_eq!(groups(&chart), [("level".to_string(), 2)]);
    invalid(
        panel(level_slider("level"), level_slider("threshold")),
        "root.concat.children[1].plot.widgets[0].key",
        "the widgets of one variable have one key",
    );
    // A copy of the key that writes a selection has another target.
    let mut slider = level_slider("level");
    *target_mut(&mut slider) = selection_target("filters", "a");
    if let Some(proto::widget::Kind::Slider(slider)) = slider.kind.as_mut() {
        slider.comparison = proto::SliderComparison::AtLeast as i32;
    }
    invalid(
        panel(level_slider("level"), slider),
        "root.concat.children[1].plot.widgets[0]",
        "have different targets",
    );
    // A widget of a variable writes no clause.
    let mut parts = panel(level_slider("level"), level_slider("level"));
    parts.0.selections[0].initial = vec![proto::Clause {
        owner: "level".to_string(),
        conditions: vec![proto::Condition {
            kind: Some(proto::condition::Kind::Range(proto::ValueRange {
                column: "a".to_string(),
                low: Some(ValueRef { index: 1 }),
                ..Default::default()
            })),
        }],
        ..Default::default()
    }];
    invalid(
        parts,
        "selections[0].initial[0]",
        "sets the variable `level` and writes no clause",
    );
}

/// A leaf takes a cell of a wrap, which starts a table of tracks of its own, as a plot does.
#[test]
fn a_leaf_takes_a_cell_of_a_wrap() {
    let wrap = Node {
        node: Some(proto::node::Node::Wrap(proto::Wrap {
            children: vec![leaf("", explicit_slider(0)), declaring(explicit_slider(0))],
            ..Default::default()
        })),
    };
    let chart = read(with_filters(wrap, vec![ends(0.0, 5.0)])).unwrap();
    assert_eq!(groups(&chart), [("magnitude".to_string(), 2)]);
    let resolved = chart.resolve();
    assert_eq!(resolved.widgets[0].owner, "root.wrap");
    let cell = |index: usize| {
        let path = format!("root.wrap.children[{index}]");
        resolved.tables.place(&path).unwrap().clone()
    };
    assert_ne!(cell(0).table, cell(1).table);
    assert_eq!(cell(0).tracks, [0..1, 0..1]);
}
