//! Shared widget declarations, placement and identity.

mod support;

use std::sync::Arc;

use arrow::array::{ArrayRef, StringArray};
use avenger_chart::{
    proto::{self, CartesianLayer, Node},
    resolve::{WidgetGroup, WidgetSite},
    Chart,
};
use support::*;

/// A text input with the id `magnitude` bound to `filters`.
fn text_field() -> proto::Widget {
    proto::Widget {
        id: "magnitude".to_string(),
        kind: Some(proto::widget::Kind::TextInput(proto::TextInputWidget {
            variable: "filters".into(),
            ..Default::default()
        })),
        ..Default::default()
    }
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
    parts.2.push(Arc::new(StringArray::from(vec!["two"])));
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
        vec![declaring(text_field()), declaring(text_field())],
    );
    let chart = read(with_filters(row, vec![])).unwrap();
    assert_eq!(groups(&chart), [("magnitude".to_string(), 2)]);
    assert_eq!(chart.resolve().widgets[0].owner, "root.concat");
    let mut grid = concat(
        proto::Direction::Row,
        vec![
            declaring_with("panel", vec![value("species", 0)], text_field()),
            declaring_with("panel", vec![value("species", 1)], text_field()),
        ],
    );
    concat_mut(&mut grid).facet = Some(proto::Facet {
        column: "species".to_string(),
        ..Default::default()
    });
    let values = strings(&["Adelie", "Gentoo"]);
    let chart = read(with_filters(grid, values)).unwrap();
    assert_eq!(groups(&chart), [("magnitude".to_string(), 2)]);
    // A concat inside a concat holds copies of the id too.
    let inner = concat(
        proto::Direction::Column,
        vec![declaring(text_field()), declaring(text_field())],
    );
    let outer = concat(proto::Direction::Row, vec![inner, declaring(text_field())]);
    let chart = read(with_filters(outer, vec![])).unwrap();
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
            vec![leaf(text_field()), leaf(text_field())],
        ),
        vec![],
    );
    leaves.1.clear();
    invalid(leaves, "root.concat.children[1].widget.widget", reason);
    let row = concat(
        proto::Direction::Row,
        vec![leaf(text_field()), declaring(text_field())],
    );
    invalid(
        with_filters(row, vec![]),
        "root.concat.children[1].plot.controls[0]",
        reason,
    );
    let row = concat(
        proto::Direction::Row,
        vec![declaring(text_field()), leaf(text_field())],
    );
    let error = read(with_filters(row, vec![])).unwrap_err().to_string();
    assert!(
        error.contains("root.concat.children[1].widget.widget")
            && error
                .contains("the widget `magnitude` at `root.concat.children[0].plot.controls[0]`")
            && error.contains(reason),
        "{error}"
    );
}

/// The copies of one widget agree on target and options.
#[test]
fn the_copies_of_one_widget_agree() {
    let pair = |a: proto::Widget, b: proto::Widget, values: Vec<ArrayRef>| {
        let row = concat(proto::Direction::Row, vec![declaring(a), declaring(b)]);
        with_filters(row, values)
    };
    let second = "root.concat.children[1].plot.controls[0]";
    let mut other_variable = text_field();
    *target_mut(&mut other_variable) = "brush".to_string();
    let mut both = pair(text_field(), other_variable, vec![]);
    both.0.variables.push(variable("brush", 0));
    invalid(both, second, "have different targets");

    // The width of one copy is the width of the widget, and two widths are equal.
    let wide = |width: f64| {
        let mut widget = text_field();
        widget.width = Some(width);
        widget
    };
    let chart = read(pair(text_field(), wide(200.0), vec![])).unwrap();
    assert_eq!(chart.resolve().widgets[0].widget.width, Some(200.0));
    invalid(
        pair(wide(240.0), wide(200.0), vec![]),
        second,
        "set `widget.width` to different values",
    );
}

/// The id of a widget is in the one namespace of ids: it is the id of no plot, layer, concat, or
/// axis of its chart, whatever the partition of the part, since an id names one part.
#[test]
fn the_id_of_a_widget_is_the_id_of_no_other_part() {
    invalid(
        with_filters(declaring_with("magnitude", vec![], text_field()), vec![]),
        "root.plot.controls[0].id",
        "the id `magnitude` of the widget is the id of `root.plot`, and an id names one part",
    );
    let layer = CartesianLayer {
        id: "magnitude".to_string(),
        ..symbols(0)
    };
    let row = concat(
        proto::Direction::Row,
        vec![leaf(text_field()), plot(vec![layer])],
    );
    invalid(
        with_filters(row, vec![]),
        "root.concat.children[0].widget.widget.id",
        "is the id of `root.concat.children[1].plot.cartesian.layers[0]`",
    );
    // A concat that holds the widget, and a plot of a facet with a partition.
    let mut row = concat(
        proto::Direction::Row,
        vec![leaf(text_field()), plot(vec![symbols(0)])],
    );
    concat_mut(&mut row).id = "magnitude".to_string();
    invalid(
        with_filters(row, vec![]),
        "root.concat.children[0].widget.widget.id",
        "is the id of `root.concat`",
    );
    let mut grid = concat(
        proto::Direction::Row,
        vec![
            declaring_with("magnitude", vec![value("species", 0)], text_field()),
            declaring_with("magnitude", vec![value("species", 1)], text_field()),
        ],
    );
    concat_mut(&mut grid).facet = Some(proto::Facet {
        column: "species".to_string(),
        ..Default::default()
    });
    let values = strings(&["Adelie", "Gentoo"]);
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
    plot_mut(&mut scatter).controls = vec![leaf(text_field())];
    invalid(
        with_filters(scatter, vec![]),
        "root.plot.controls[0].id",
        "is the id of `root.plot.cartesian.layers[0].symbol.x.axis`",
    );
    // A widget without an id takes the name of its variable, which the error says.
    let mut unnamed = text_field();
    unnamed.id.clear();
    let error = read(with_filters(
        declaring_with("filters", vec![], unnamed),
        vec![],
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
    let mut depth = text_field();
    depth.id = "depth".into();
    *target_mut(&mut depth) = "depth".into();
    let row = concat(
        proto::Direction::Row,
        vec![leaf(text_field()), declaring(depth)],
    );
    let mut both = with_filters(row, vec![]);
    both.0.variables.push(variable("depth", 0));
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
    let chart = read(with_filters(declaring(text_field()), vec![])).unwrap();
    assert_eq!(groups(&chart), [("magnitude".to_string(), 1)]);
    assert_eq!(chart.resolve().widgets[0].owner, "root.plot");
    let mut parts = with_filters(leaf(text_field()), vec![]);
    parts.1.clear();
    let chart = read(parts).unwrap();
    assert_eq!(groups(&chart), [("magnitude".to_string(), 1)]);
    assert_eq!(chart.resolve().widgets[0].owner, "root.widget");
}

/// A leaf is not a child of a facet, whose children each hold a value of the facet's column.
#[test]
fn a_leaf_is_not_a_child_of_a_facet() {
    let mut grid = concat(
        proto::Direction::Row,
        vec![
            plot_with("panel", vec![value("species", 0)], vec![symbols(0)]),
            leaf(text_field()),
        ],
    );
    concat_mut(&mut grid).facet = Some(proto::Facet {
        column: "species".to_string(),
        ..Default::default()
    });
    let values = strings(&["Adelie"]);
    invalid(
        with_filters(grid, values),
        "root.concat.children[1]",
        "has the facet's column `species`",
    );
}

/// A text input that sets the variable `level`, with `id`.
fn level_field(id: &str) -> proto::Widget {
    proto::Widget {
        id: id.to_string(),
        kind: Some(proto::widget::Kind::TextInput(proto::TextInputWidget {
            variable: "level".into(),
            ..Default::default()
        })),
        ..Default::default()
    }
}

/// Each variable has a single widget id.
#[test]
fn the_widgets_of_a_variable_are_copies_of_one_widget() {
    let level: ArrayRef = Arc::new(StringArray::from(vec!["two"]));
    let panel = |a: proto::Widget, b: proto::Widget| {
        let column = concat(proto::Direction::Column, vec![declaring(a), declaring(b)]);
        let mut parts = with_filters(column, vec![level.clone()]);
        parts.0.variables = vec![variable("level", 0)];
        parts
    };
    let chart = read(panel(level_field("level"), level_field("level"))).unwrap();
    assert_eq!(groups(&chart), [("level".to_string(), 2)]);
    // Without keys, both take the name of their variable.
    let chart = read(panel(level_field(""), level_field(""))).unwrap();
    assert_eq!(groups(&chart), [("level".to_string(), 2)]);
    invalid(
        panel(level_field("level"), level_field("threshold")),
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
            children: vec![leaf(text_field()), plot(vec![symbols(0)])],
            ..Default::default()
        })),
    };
    let chart = read(with_filters(wrap, vec![])).unwrap();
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
