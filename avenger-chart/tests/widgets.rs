//! The widgets that layers, plots, and leaves declare: the copies of a key that sharing joins into
//! one widget, the identity of each widget, the agreement of copies, the initial clauses of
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

/// A range slider with the key `magnitude` over the column `a`, fit to the data.
fn range_slider() -> proto::Widget {
    proto::Widget {
        key: "magnitude".to_string(),
        kind: Some(proto::widget::Kind::RangeSlider(proto::RangeSliderWidget {
            target: selection_target("filters", "a"),
            domain: Some(proto::WidgetDomain {
                domain: Some(proto::widget_domain::Domain::Data(
                    proto::WidgetDataDomain::default(),
                )),
            }),
            ..Default::default()
        })),
        ..Default::default()
    }
}

/// Symbols that declare `widget`.
fn declaring(widget: proto::Widget) -> CartesianLayer {
    CartesianLayer {
        widgets: vec![widget],
        ..symbols(0)
    }
}

fn with_filters(root: Node, values: Vec<ArrayRef>) -> Parts {
    let mut parts = parts(root, values);
    parts.0.selections = vec![filters()];
    parts
}

fn groups(chart: &Chart) -> Vec<(String, Option<String>, usize)> {
    (chart.resolve().widgets.iter())
        .map(|group: &WidgetGroup| {
            (
                group.key.clone(),
                group.anchor.as_ref().map(|anchor| anchor.name()),
                group.members.len(),
            )
        })
        .collect()
}

/// Makes the widgets of the key `magnitude` independent below `node`.
fn set_independent(node: &mut Node) {
    let rule = Some(proto::Resolve {
        independent_widgets: vec!["magnitude".to_string()],
        ..Default::default()
    });
    match node.node.as_mut() {
        Some(proto::node::Node::Plot(plot)) => plot.resolve = rule,
        Some(proto::node::Node::Concat(concat)) => concat.resolve = rule,
        _ => panic!("a plot or a concat"),
    }
}

/// The copies of a key in an overlay, in a concat, and in the facets of a facet grid are shared by
/// default, so each chart has one widget, which anchors at the root.
#[test]
fn copies_of_a_key_share_one_widget_by_default() {
    let shared = |root: Node, values| {
        let chart = read(with_filters(root, values)).unwrap();
        assert_eq!(groups(&chart), [("magnitude".to_string(), None, 2)]);
        chart
    };
    let overlay = plot(vec![declaring(range_slider()), declaring(range_slider())]);
    shared(overlay, vec![]);
    let row = concat(
        proto::Direction::Row,
        vec![
            plot(vec![declaring(range_slider())]),
            plot(vec![declaring(range_slider())]),
        ],
    );
    let chart = shared(row, vec![]);
    assert_eq!(chart.resolve().widgets[0].owner, "root.concat");
    let mut grid = concat(
        proto::Direction::Row,
        vec![
            plot_with(
                "panel",
                vec![value("species", 0)],
                vec![declaring(range_slider())],
            ),
            plot_with(
                "panel",
                vec![value("species", 1)],
                vec![declaring(range_slider())],
            ),
        ],
    );
    concat_mut(&mut grid).facet = Some(proto::Facet {
        column: "species".to_string(),
        ..Default::default()
    });
    shared(grid, strings(&["Adelie", "Gentoo"]));
}

/// An independent rule splits the copies below its node: one widget for each facet, anchored at
/// each facet's plot, one for each child of a concat with an id, and one for each layer of a plot.
#[test]
fn an_independent_rule_splits_a_key_into_widgets_with_anchors() {
    let mut grid = concat(
        proto::Direction::Row,
        vec![
            plot_with(
                "panel",
                vec![value("species", 0)],
                vec![declaring(range_slider())],
            ),
            plot_with(
                "panel",
                vec![value("species", 1)],
                vec![declaring(range_slider())],
            ),
        ],
    );
    concat_mut(&mut grid).facet = Some(proto::Facet {
        column: "species".to_string(),
        ..Default::default()
    });
    set_independent(&mut grid);
    let chart = read(with_filters(grid, strings(&["Adelie", "Gentoo"]))).unwrap();
    assert_eq!(
        groups(&chart),
        [
            (
                "magnitude".to_string(),
                Some("panel[species=Adelie]".to_string()),
                1
            ),
            (
                "magnitude".to_string(),
                Some("panel[species=Gentoo]".to_string()),
                1
            ),
        ]
    );

    let row = |left: &str, right: &str| {
        let mut row = concat(
            proto::Direction::Row,
            vec![
                plot_with(left, vec![], vec![declaring(range_slider())]),
                plot_with(right, vec![], vec![declaring(range_slider())]),
            ],
        );
        set_independent(&mut row);
        with_filters(row, vec![])
    };
    let chart = read(row("quakes", "plates")).unwrap();
    assert_eq!(
        groups(&chart),
        [
            ("magnitude".to_string(), Some("quakes".to_string()), 1),
            ("magnitude".to_string(), Some("plates".to_string()), 1),
        ]
    );
    invalid(
        row("quakes", ""),
        "root.concat.children[1].plot",
        "anchors one of its widgets and has an id",
    );

    let mut layered = plot(vec![
        CartesianLayer {
            id: "points".to_string(),
            ..declaring(range_slider())
        },
        CartesianLayer {
            id: "means".to_string(),
            ..declaring(range_slider())
        },
    ]);
    set_independent(&mut layered);
    let chart = read(with_filters(layered, vec![])).unwrap();
    assert_eq!(
        groups(&chart),
        [
            ("magnitude".to_string(), Some("points".to_string()), 1),
            ("magnitude".to_string(), Some("means".to_string()), 1),
        ]
    );
}

/// An inner shared rule below an outer independent rule keeps one widget for each child.
#[test]
fn an_inner_rule_wins_over_an_outer_rule() {
    let mut inner = concat(
        proto::Direction::Column,
        vec![
            plot(vec![declaring(range_slider())]),
            plot(vec![declaring(range_slider())]),
        ],
    );
    concat_mut(&mut inner).id = "left".to_string();
    let mut outer = concat(
        proto::Direction::Row,
        vec![
            inner,
            plot_with("right", vec![], vec![declaring(range_slider())]),
        ],
    );
    set_independent(&mut outer);
    let chart = read(with_filters(outer, vec![])).unwrap();
    assert_eq!(
        groups(&chart),
        [
            ("magnitude".to_string(), Some("left".to_string()), 2),
            ("magnitude".to_string(), Some("right".to_string()), 1),
        ]
    );
}

/// Copies that share one widget agree: one selection, one kind, equal explicit domains, and
/// columns of one type, while the fits of their summary and data domains merge.
#[test]
fn the_copies_of_one_widget_agree() {
    let pair = |a: proto::Widget, b: proto::Widget, values: Vec<ArrayRef>| {
        with_filters(plot(vec![declaring(a), declaring(b)]), values)
    };
    let second = "root.plot.cartesian.layers[1].widgets[0]";
    let mut other_selection = range_slider();
    *target_of(&mut other_selection).0 = "brush".to_string();
    let mut both = pair(range_slider(), other_selection, vec![]);
    both.0.selections.push(proto::Selection {
        name: "brush".to_string(),
        resolution: proto::SelectionResolution::Global as i32,
        ..Default::default()
    });
    invalid(both, second, "have different targets");

    let mut slider = range_slider();
    slider.kind = Some(proto::widget::Kind::Slider(proto::SliderWidget {
        target: selection_target("filters", "a"),
        domain: Some(proto::WidgetDomain {
            domain: Some(proto::widget_domain::Domain::Data(
                proto::WidgetDataDomain::default(),
            )),
        }),
        comparison: proto::SliderComparison::AtLeast as i32,
        ..Default::default()
    }));
    invalid(
        pair(range_slider(), slider.clone(), vec![]),
        second,
        "are of two kinds",
    );
    // Without keys, both take the name of their selection, so they are copies of one widget.
    let mut keyless_range = range_slider();
    keyless_range.key.clear();
    let mut keyless_slider = slider;
    keyless_slider.key.clear();
    let error = read(pair(keyless_range, keyless_slider, vec![]))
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

    let explicit = |index: u32| {
        let mut widget = range_slider();
        if let Some(proto::widget::Kind::RangeSlider(slider)) = widget.kind.as_mut() {
            slider.domain = Some(proto::WidgetDomain {
                domain: Some(proto::widget_domain::Domain::Explicit(ValueRef { index })),
            });
        }
        widget
    };
    let ends = |low: f64, high: f64| list_value(Arc::new(Float64Array::from(vec![low, high])));
    read(pair(
        explicit(0),
        explicit(1),
        vec![ends(0.0, 5.0), ends(0.0, 5.0)],
    ))
    .unwrap();
    invalid(
        pair(
            explicit(0),
            explicit(1),
            vec![ends(0.0, 5.0), ends(0.0, 6.0)],
        ),
        second,
        "set `domain` to different values",
    );
    invalid(
        pair(explicit(0), range_slider(), vec![ends(0.0, 5.0)]),
        second,
        "an explicit domain and a summary or a data domain",
    );

    // The fit fields of data domains merge field by field.
    let nice = |count: Option<f64>, zero: Option<bool>| {
        let mut widget = range_slider();
        if let Some(proto::widget::Kind::RangeSlider(slider)) = widget.kind.as_mut() {
            slider.domain = Some(proto::WidgetDomain {
                domain: Some(proto::widget_domain::Domain::Data(
                    proto::WidgetDataDomain {
                        nice: count.map(proto::widget_data_domain::Nice::NiceCount),
                        zero,
                        ..Default::default()
                    },
                )),
            });
        }
        widget
    };
    let chart = read(pair(nice(Some(6.0), None), nice(None, Some(true)), vec![])).unwrap();
    let merged = &chart.resolve().widgets[0].widget;
    let Some(proto::widget::Kind::RangeSlider(slider)) = &merged.kind else {
        panic!("a range slider");
    };
    let Some(proto::widget_domain::Domain::Data(data)) = slider
        .domain
        .as_ref()
        .and_then(|domain| domain.domain.as_ref())
    else {
        panic!("a data domain");
    };
    assert_eq!(
        *data,
        proto::WidgetDataDomain {
            nice: Some(proto::widget_data_domain::Nice::NiceCount(6.0)),
            zero: Some(true),
            ..Default::default()
        }
    );
    invalid(
        pair(nice(Some(6.0), None), nice(Some(4.0), None), vec![]),
        second,
        "different values",
    );
}

/// The columns of copies can differ by name, but not by type, and copies in different widgets
/// need not agree.
#[test]
fn copies_match_by_their_own_columns() {
    let mut renamed = range_slider();
    *target_of(&mut renamed).1 = "b".to_string();
    let chart = read(with_filters(
        plot(vec![declaring(range_slider()), declaring(renamed)]),
        vec![],
    ))
    .unwrap();
    let resolved = chart.resolve();
    let members: Vec<&str> = (resolved.widgets[0].members.iter())
        .map(|member| member.column.as_str())
        .collect();
    assert_eq!(members, ["a", "b"]);

    // A partition column of strings against a column of numbers.
    let mut by_species = range_slider();
    by_species.kind = Some(proto::widget::Kind::Checkboxes(proto::CheckboxesWidget {
        target: selection_target("filters", "species"),
        domain: Some(proto::WidgetDomain {
            domain: Some(proto::widget_domain::Domain::Data(
                proto::WidgetDataDomain::default(),
            )),
        }),
        ..Default::default()
    }));
    let mut numbers = by_species.clone();
    *target_of(&mut numbers).1 = "a".to_string();
    invalid(
        with_filters(
            plot(vec![
                CartesianLayer {
                    partition: vec![value("species", 0)],
                    ..declaring(by_species)
                },
                declaring(numbers),
            ]),
            strings(&["Adelie"]),
        ),
        "root.plot.cartesian.layers[1].widgets[0]",
        "their columns hold different types",
    );

    // Independent copies may disagree.
    let mut other_selection = range_slider();
    *target_of(&mut other_selection).0 = "brush".to_string();
    let mut row = concat(
        proto::Direction::Row,
        vec![
            plot_with("quakes", vec![], vec![declaring(range_slider())]),
            plot_with("plates", vec![], vec![declaring(other_selection)]),
        ],
    );
    set_independent(&mut row);
    let mut parts = with_filters(row, vec![]);
    parts.0.selections.push(proto::Selection {
        name: "brush".to_string(),
        resolution: proto::SelectionResolution::Global as i32,
        ..Default::default()
    });
    read(parts).unwrap();
}

/// A widget's initial clause names its key and its anchor: an empty owner for a widget that the
/// whole chart shares.
#[test]
fn an_initial_clause_names_a_widget_by_its_key_and_anchor() {
    let clause = |widget: &str, owner: &str| proto::Clause {
        owner: owner.to_string(),
        widget: widget.to_string(),
        conditions: vec![proto::Condition {
            kind: Some(proto::condition::Kind::Range(proto::ValueRange {
                column: "a".to_string(),
                low: Some(ValueRef { index: 0 }),
                ..Default::default()
            })),
        }],
        ..Default::default()
    };
    let chart = |clauses: Vec<proto::Clause>| {
        let mut parts = with_filters(
            plot(vec![declaring(range_slider())]),
            vec![Arc::new(Float64Array::from(vec![2.0])) as ArrayRef],
        );
        parts.0.selections[0].initial = clauses;
        parts
    };
    read(chart(vec![clause("magnitude", "")])).unwrap();
    invalid(
        chart(vec![clause("depth", "")]),
        "selections[0].initial[0]",
        "no widget `depth`",
    );
    invalid(
        chart(vec![clause("magnitude", "scatter")]),
        "selections[0].initial[0]",
        "with the owner `scatter`",
    );
    // A widget writes only its own selection.
    let mut other = chart(vec![]);
    other.0.selections.push(proto::Selection {
        name: "brush".to_string(),
        resolution: proto::SelectionResolution::Global as i32,
        initial: vec![clause("magnitude", "")],
    });
    invalid(
        other,
        "selections[1].initial[0]",
        "writes the selection `filters`",
    );
}

/// The initial clauses of widgets follow the tree order of their owners, after the tools of their
/// plots.
#[test]
fn widget_clauses_follow_the_tree_order() {
    let range = |widget: &str, owner: &str| proto::Clause {
        owner: owner.to_string(),
        widget: widget.to_string(),
        conditions: vec![proto::Condition {
            kind: Some(proto::condition::Kind::Range(proto::ValueRange {
                column: "a".to_string(),
                low: Some(ValueRef { index: 0 }),
                ..Default::default()
            })),
        }],
        ..Default::default()
    };
    let mut depth = range_slider();
    depth.key = "depth".to_string();
    let mut root = selecting();
    if let Some(proto::node::Node::Plot(plot)) = root.node.as_mut() {
        if let Some(proto::plot::Coord::Cartesian(cartesian)) = plot.coord.as_mut() {
            cartesian.layers[0].widgets = vec![depth, range_slider()];
        }
    }
    let mut parts = with_filters(
        root,
        vec![Arc::new(Float64Array::from(vec![2.0])) as ArrayRef],
    );
    parts.0.selections.push(proto::Selection {
        initial: vec![range("", "scatter")],
        ..brush(proto::SelectionResolution::Global)
    });
    parts.0.selections[0].initial = vec![range("magnitude", ""), range("depth", "")];
    // The tool's clause names no widget.
    parts.0.selections[1].initial[0].widget.clear();
    let chart = read(parts).unwrap();
    let order: Vec<&str> = (chart.selections().iter())
        .find(|selection| selection.name == "filters")
        .unwrap()
        .initial
        .iter()
        .map(|clause| clause.widget.as_str())
        .collect();
    assert_eq!(order, ["depth", "magnitude"]);
}

/// The sharing of a channel and an independent widget on one resolve both apply: a plot that makes
/// a widget independent anchors one widget at each layer, which has an id.
#[test]
fn a_resolve_sets_channels_and_independent_widgets() {
    let layer = CartesianLayer {
        id: "quakes".to_string(),
        ..declaring(range_slider())
    };
    let mut root = plot(vec![layer]);
    if let Some(proto::node::Node::Plot(plot)) = root.node.as_mut() {
        plot.resolve = Some(proto::Resolve {
            color: proto::Sharing::Independent as i32,
            independent_widgets: vec!["magnitude".to_string()],
            ..Default::default()
        });
    }
    let chart = read(with_filters(root, vec![])).unwrap();
    let Some(proto::node::Node::Plot(plot)) = chart.root().node.as_ref() else {
        panic!("a plot");
    };
    let resolve = plot.resolve.as_ref().unwrap();
    assert_eq!(resolve.color, proto::Sharing::Independent as i32);
    assert_eq!(resolve.independent_widgets, ["magnitude"]);
    assert_eq!(
        groups(&chart),
        [("magnitude".to_string(), Some("quakes".to_string()), 1)]
    );
}

/// A range slider with the key `magnitude` over the name `a`, with the explicit domain of value
/// `index`, as a plot or a leaf declares it.
fn explicit_slider(index: u32) -> proto::Widget {
    let mut widget = range_slider();
    if let Some(proto::widget::Kind::RangeSlider(slider)) = widget.kind.as_mut() {
        slider.domain = Some(proto::WidgetDomain {
            domain: Some(proto::widget_domain::Domain::Explicit(ValueRef { index })),
        });
    }
    widget
}

fn ends(low: f64, high: f64) -> ArrayRef {
    list_value(Arc::new(Float64Array::from(vec![low, high])))
}

/// A leaf, a widget of a plot, and a widget of a layer with one key are copies of one widget,
/// whose owner is the node that holds them all.
#[test]
fn a_leaf_a_plot_and_a_layer_share_the_widget_of_their_key() {
    let mut scatter = plot(vec![declaring(explicit_slider(0))]);
    plot_mut(&mut scatter).widgets = vec![explicit_slider(0)];
    let row = concat(
        proto::Direction::Row,
        vec![leaf("", explicit_slider(0)), scatter],
    );
    let chart = read(with_filters(row, vec![ends(0.0, 5.0)])).unwrap();
    let resolved = chart.resolve();
    assert_eq!(groups(&chart), [("magnitude".to_string(), None, 3)]);
    let group = &resolved.widgets[0];
    assert_eq!(group.owner, "root.concat");
    let sites: Vec<WidgetSite> = group.members.iter().map(|member| member.site).collect();
    assert_eq!(
        sites,
        [
            WidgetSite::Leaf(0),
            WidgetSite::Plot(0),
            WidgetSite::Layer(0)
        ]
    );
    let paths: Vec<String> = (group.members.iter())
        .map(|member| resolved.tree.widget_path(member.site, member.index))
        .collect();
    assert_eq!(
        paths,
        [
            "root.concat.children[0].widget.widget",
            "root.concat.children[1].plot.widgets[0]",
            "root.concat.children[1].plot.cartesian.layers[0].widgets[0]",
        ]
    );
    assert_eq!(group.members[0].layer(), None);
    assert_eq!(group.members[2].layer(), Some(0));
    // The leaf takes a track of the row, as the plot beside it does.
    let place = |path: &str| resolved.tables.place(path).unwrap().tracks.clone();
    assert_eq!(place("root.concat.children[0]"), [0..1, 0..1]);
    assert_eq!(place("root.concat.children[1]"), [1..2, 0..1]);

    // The widget of a plot alone, and of a leaf alone at the root, anchor at the root.
    let mut alone = plot(vec![symbols(0)]);
    plot_mut(&mut alone).widgets = vec![explicit_slider(0)];
    let chart = read(with_filters(alone, vec![ends(0.0, 5.0)])).unwrap();
    assert_eq!(groups(&chart), [("magnitude".to_string(), None, 1)]);
    assert_eq!(chart.resolve().widgets[0].owner, "root.plot");
    let mut parts = with_filters(leaf("", explicit_slider(0)), vec![ends(0.0, 5.0)]);
    parts.1.clear();
    let chart = read(parts).unwrap();
    assert_eq!(groups(&chart), [("magnitude".to_string(), None, 1)]);
    assert_eq!(chart.resolve().widgets[0].owner, "root.widget");
}

/// The copies of a leaf or of a plot take the type of their values from their domains, which
/// agrees with the columns of the copies of layers.
#[test]
fn the_copies_without_a_table_agree_by_the_types_of_their_domains() {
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
            domain: Some(proto::widget_domain::Domain::Data(
                proto::WidgetDataDomain::default(),
            )),
        });
    }
    // The leaf's items are strings, and the layer's column `a` holds numbers.
    let row = concat(
        proto::Direction::Row,
        vec![leaf("", items), plot(vec![declaring(over_numbers)])],
    );
    invalid(
        with_filters(row, vec![texts]),
        "root.concat.children[1].plot.cartesian.layers[0].widgets[0]",
        "their columns hold different types",
    );
    // An explicit domain of a leaf and a data domain of a layer are of two kinds.
    let row = concat(
        proto::Direction::Row,
        vec![
            leaf("", explicit_slider(0)),
            plot(vec![declaring(range_slider())]),
        ],
    );
    invalid(
        with_filters(row, vec![ends(0.0, 5.0)]),
        "root.concat.children[1].plot.cartesian.layers[0].widgets[0]",
        "an explicit domain and a summary or a data domain",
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

/// An independent rule of a concat anchors the widget of a leaf at the leaf, which has an id, and
/// an independent rule of a plot splits its layers and leaves the plot's own widget at the plot.
#[test]
fn an_independent_rule_anchors_a_leaf_and_the_widget_of_a_plot() {
    let row = |id: &str| {
        let mut row = concat(
            proto::Direction::Row,
            vec![
                leaf(id, explicit_slider(0)),
                plot_with("quakes", vec![], vec![declaring(explicit_slider(0))]),
            ],
        );
        set_independent(&mut row);
        with_filters(row, vec![ends(0.0, 5.0)])
    };
    let chart = read(row("controls")).unwrap();
    assert_eq!(
        groups(&chart),
        [
            ("magnitude".to_string(), Some("controls".to_string()), 1),
            ("magnitude".to_string(), Some("quakes".to_string()), 1),
        ]
    );
    invalid(
        row(""),
        "root.concat.children[0].widget",
        "anchors one of its widgets and has an id",
    );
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

    let mut layered = plot(vec![CartesianLayer {
        id: "points".to_string(),
        ..declaring(explicit_slider(0))
    }]);
    plot_mut(&mut layered).widgets = vec![explicit_slider(0)];
    set_independent(&mut layered);
    let chart = read(with_filters(layered, vec![ends(0.0, 5.0)])).unwrap();
    assert_eq!(
        groups(&chart),
        [
            ("magnitude".to_string(), None, 1),
            ("magnitude".to_string(), Some("points".to_string()), 1),
        ]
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

/// The initial clause of a widget of a leaf names its key and its anchor, and the clauses follow
/// the tree order of their owners: a leaf before the plots after it.
#[test]
fn the_clauses_of_leaves_follow_the_tree_order() {
    let range = |widget: &str, owner: &str| proto::Clause {
        owner: owner.to_string(),
        widget: widget.to_string(),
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
    parts.0.selections[0].initial =
        vec![range("after", ""), range("plot", ""), range("before", "")];
    let chart = read(parts).unwrap();
    let order: Vec<&str> = (chart.selections().iter())
        .find(|selection| selection.name == "filters")
        .unwrap()
        .initial
        .iter()
        .map(|clause| clause.widget.as_str())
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
        let column = concat(
            proto::Direction::Column,
            vec![leaf("", a), plot(vec![declaring(b)])],
        );
        let mut parts = with_filters(column, vec![ends(0.0, 5.0), level.clone()]);
        parts.0.variables = vec![variable("level", 1)];
        parts
    };
    let chart = read(panel(level_slider("level"), level_slider("level"))).unwrap();
    assert_eq!(groups(&chart), [("level".to_string(), None, 2)]);
    assert_eq!(chart.resolve().widgets[0].members[0].column, "");
    // Without keys, both take the name of their variable.
    let chart = read(panel(level_slider(""), level_slider(""))).unwrap();
    assert_eq!(groups(&chart), [("level".to_string(), None, 2)]);
    invalid(
        panel(level_slider("level"), level_slider("threshold")),
        "root.concat.children[1].plot.cartesian.layers[0].widgets[0].key",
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
        "root.concat.children[1].plot.cartesian.layers[0].widgets[0]",
        "have different targets",
    );
    // A widget of a variable writes no clause.
    let mut parts = panel(level_slider("level"), level_slider("level"));
    parts.0.selections[0].initial = vec![proto::Clause {
        widget: "level".to_string(),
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
            children: vec![
                leaf("", explicit_slider(0)),
                plot(vec![declaring(explicit_slider(0))]),
            ],
            ..Default::default()
        })),
    };
    let chart = read(with_filters(wrap, vec![ends(0.0, 5.0)])).unwrap();
    assert_eq!(groups(&chart), [("magnitude".to_string(), None, 2)]);
    let resolved = chart.resolve();
    assert_eq!(resolved.widgets[0].owner, "root.wrap");
    let cell = |index: usize| {
        let path = format!("root.wrap.children[{index}]");
        resolved.tables.place(&path).unwrap().clone()
    };
    assert_ne!(cell(0).table, cell(1).table);
    assert_eq!(cell(0).tracks, [0..1, 0..1]);
}
