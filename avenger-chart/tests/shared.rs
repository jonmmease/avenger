//! The rules that span the messages of a chart: identities and partitions, facets, selections and
//! their clauses, shared scales and projections, and tables of tracks.

mod support;

use std::sync::Arc;

use arrow::{
    array::{ArrayRef, Float64Array, Int64Array, StringArray},
    record_batch::RecordBatch,
};
use avenger_chart::{
    proto::{self, node, plot, scale, track, CartesianLayer, Encoding, Node, Plot, ValueRef},
    resolve::{Id, Identity},
    Chart,
};
use support::*;

#[test]
fn nodes_with_one_id_have_different_partitions() {
    let row = |a: u32, b: u32| {
        concat(
            proto::Direction::Row,
            vec![
                plot_with("panel", vec![value("sex", a)], vec![symbols(0)]),
                plot_with("panel", vec![value("sex", b)], vec![symbols(0)]),
            ],
        )
    };
    read(parts(row(0, 1), strings(&["female", "male"]))).unwrap();
    invalid(
        parts(row(0, 1), strings(&["female", "female"])),
        "root.concat.children[1].plot",
        "one id and one partition",
    );
}

#[test]
fn the_id_of_a_layer_of_a_component_is_qualified_by_the_component() {
    let row = |first: &str, second: &str| {
        let layer = |component: &str| proto::CartesianLayer {
            id: "button".to_string(),
            scopes: match component.is_empty() {
                true => vec![],
                false => vec![proto::Scope {
                    id: component.to_string(),
                    kind: proto::ScopeKind::Component as i32,
                    ..Default::default()
                }],
            },
            ..symbols(0)
        };
        concat(
            proto::Direction::Row,
            vec![plot(vec![layer(first)]), plot(vec![layer(second)])],
        )
    };
    let chart = read(parts(row("first", "second"), vec![])).unwrap();
    let resolved = chart.resolve();
    let layers: Vec<String> = (resolved.tree.layers.iter())
        .map(|layer| layer.identity.name())
        .collect();
    assert_eq!(layers, ["first.button", "second.button"]);
    for (first, second) in [("", ""), ("first", "first")] {
        invalid(
            parts(row(first, second), vec![]),
            "root.concat.children[1].plot.cartesian.layers[0]",
            "one id and one partition",
        );
    }
    for bad_id in ["", "a.b", "a b"] {
        let bad = proto::CartesianLayer {
            scopes: vec![proto::Scope {
                id: bad_id.to_string(),
                kind: proto::ScopeKind::Tool as i32,
                ..Default::default()
            }],
            ..symbols(0)
        };
        invalid(
            parts(plot(vec![bad]), vec![]),
            "root.plot.cartesian.layers[0].scopes[0].id",
            "scope id",
        );
    }
    for (module, classes, field) in [
        (Some(String::new()), vec![], "module"),
        (None, vec!["two words".into()], "classes[0]"),
    ] {
        let layer = proto::CartesianLayer {
            scopes: vec![proto::Scope {
                id: "test".into(),
                module,
                classes,
                ..Default::default()
            }],
            ..symbols(0)
        };
        invalid(
            parts(plot(vec![layer]), vec![]),
            &format!("root.plot.cartesian.layers[0].scopes[0].{field}"),
            if field == "module" {
                "defining module"
            } else {
                "class"
            },
        );
    }
    let bad_kind = proto::CartesianLayer {
        scopes: vec![proto::Scope {
            id: "mean".to_string(),
            kind: 99,
            ..Default::default()
        }],
        ..symbols(0)
    };
    invalid(
        parts(plot(vec![bad_kind]), vec![]),
        "root.plot.cartesian.layers[0].scopes[0].kind",
        "is not a value of `ScopeKind`",
    );
}

#[test]
fn a_plot_or_a_layer_without_an_id_is_identified_by_its_path() {
    let row = concat(
        proto::Direction::Row,
        vec![
            plot_with("", vec![value("sex", 0)], vec![symbols(0)]),
            plot_with("", vec![value("sex", 1)], vec![symbols(0)]),
        ],
    );
    let chart = read(parts(row, strings(&["female", "male"]))).unwrap();
    let resolved = chart.resolve();
    let plots: Vec<String> = (resolved.tree.plots.iter())
        .map(|plot| plot.identity.name())
        .collect();
    assert_eq!(
        plots,
        [
            "root.concat.children[0].plot[sex=female]",
            "root.concat.children[1].plot[sex=male]",
        ]
    );
    let first = &resolved.tree.plots[0].identity;
    assert_eq!(
        first.id,
        Id::Path("root.concat.children[0].plot".to_string())
    );
    assert_eq!(first.given_id(), None);
    let layer = &resolved.tree.layers[0].identity;
    assert_eq!(
        layer.id,
        Id::Path("root.concat.children[0].plot.cartesian.layers[0]".to_string())
    );
    // An id that equals a path is a different identity.
    assert_ne!(
        Identity::given("root.concat.children[0].plot", first.partition.clone()),
        *first
    );
}

#[test]
fn the_cells_of_a_facet_keep_their_identities_when_the_facet_changes() {
    // The cells of a facet take `children[*]` in their paths, so a cell keeps its identity when
    // a cell before it leaves.
    let facet = |values: &[u32]| {
        let mut row = concat(
            proto::Direction::Row,
            (values.iter())
                .map(|index| plot_with("", vec![value("sex", *index)], vec![symbols(0)]))
                .collect(),
        );
        concat_mut(&mut row).facet = Some(proto::Facet {
            column: "sex".to_string(),
            ..Default::default()
        });
        row
    };
    let both = read(parts(facet(&[0, 1]), strings(&["female", "male"]))).unwrap();
    let male = read(parts(facet(&[0]), strings(&["male"]))).unwrap();
    let (both, male) = (both.resolve(), male.resolve());
    assert_eq!(
        both.tree.plots[1].identity.name(),
        "root.concat.children[*].plot[sex=male]"
    );
    assert_eq!(both.tree.plots[1].identity, male.tree.plots[0].identity);
    assert_ne!(both.tree.plots[0].identity, male.tree.plots[0].identity);
    // The path of a cell in an error keeps its index.
    assert_eq!(both.tree.plots[1].path, "root.concat.children[1].plot");
}

#[test]
fn a_leaf_gets_one_value_of_each_partition_column() {
    let mut root = concat(
        proto::Direction::Row,
        vec![plot_with("", vec![value("sex", 1)], vec![symbols(0)])],
    );
    concat_mut(&mut root).partition = vec![value("sex", 0)];
    read(parts(root.clone(), strings(&["female", "female"]))).unwrap();
    invalid(
        parts(root, strings(&["female", "male"])),
        "root.concat.children[0].plot.partition",
        "two different values",
    );
}

#[test]
fn partition_values_on_a_node_or_on_its_children_give_one_partition() {
    let mut hoisted = concat(
        proto::Direction::Row,
        vec![plot(vec![symbols(0)]), plot(vec![symbols(0)])],
    );
    concat_mut(&mut hoisted).partition = vec![value("species", 0)];
    let spread = concat(
        proto::Direction::Row,
        vec![
            plot_with("", vec![value("species", 0)], vec![symbols(0)]),
            plot_with("", vec![value("species", 0)], vec![symbols(0)]),
        ],
    );
    for root in [hoisted, spread] {
        let chart = read(parts(root, strings(&["Adelie"]))).unwrap();
        let resolved = chart.resolve();
        let partition = &resolved.tree.partitions["root.concat"];
        assert_eq!(partition.keys().collect::<Vec<_>>(), ["species"]);
        // The two plots stand in the two column tracks of one table.
        let place = |index: usize| {
            let path = format!("root.concat.children[{index}]");
            resolved.tables.place(&path).unwrap().clone()
        };
        assert_eq!((place(0).table, place(0).tracks[0].clone()), (0, 0..1));
        assert_eq!((place(1).table, place(1).tracks[0].clone()), (0, 1..2));
    }
}

#[test]
fn the_children_of_a_facet_hold_its_column_and_share_alike() {
    let facet = |children: Vec<Node>| {
        let mut root = concat(proto::Direction::Row, children);
        concat_mut(&mut root).facet = Some(proto::Facet {
            column: "species".to_string(),
            ..Default::default()
        });
        root
    };
    let child = |index| plot_with("", vec![value("species", index)], vec![symbols(0)]);
    read(parts(
        facet(vec![child(0), child(1)]),
        strings(&["Adelie", "Gentoo"]),
    ))
    .unwrap();
    invalid(
        parts(
            facet(vec![child(0), plot(vec![symbols(0)])]),
            strings(&["Adelie"]),
        ),
        "root.concat.children[1]",
        "has the facet's column `species`",
    );
    let mut values = strings(&["Adelie"]);
    values.push(Arc::new(Int64Array::from(vec![2])));
    invalid(
        parts(facet(vec![child(0), child(1)]), values),
        "root.concat.children[1]",
        "one Arrow type",
    );
    let mut independent = child(1);
    plot_mut(&mut independent).resolve = Some(proto::Resolve {
        y: proto::Sharing::Independent as i32,
        ..Default::default()
    });
    invalid(
        parts(
            facet(vec![child(0), independent]),
            strings(&["Adelie", "Gentoo"]),
        ),
        "root.concat.children[1]",
        "share each channel alike",
    );
}

#[test]
fn selections_with_one_name_join_with_equal_resolutions() {
    let mut chart_parts = parts(selecting(), vec![]);
    chart_parts.0.selections = vec![
        brush(proto::SelectionResolution::Global),
        brush(proto::SelectionResolution::Global),
    ];
    read(chart_parts.clone()).unwrap();
    chart_parts.0.selections[1].resolution = proto::SelectionResolution::Union as i32;
    invalid(
        chart_parts,
        "selections[1].resolution",
        "their resolutions differ",
    );
}

#[test]
fn an_initial_clause_names_a_plot_that_selects_its_selection() {
    let clause = |owner: &str, high: u32| proto::Clause {
        owner: owner.to_string(),
        conditions: vec![proto::Condition {
            kind: Some(proto::condition::Kind::Range(proto::ValueRange {
                column: "a".to_string(),
                low: Some(ValueRef { index: 0 }),
                high: Some(ValueRef { index: high }),
                ..Default::default()
            })),
        }],
        partition: vec![],
    };
    let values: Vec<ArrayRef> = vec![
        Arc::new(Float64Array::from(vec![1.0])),
        Arc::new(Float64Array::from(vec![2.0])),
        Arc::new(Float64Array::from(vec![3.0])),
    ];
    let mut chart_parts = parts(selecting(), values);
    let mut selection = brush(proto::SelectionResolution::Global);
    selection.initial = vec![clause("scatter", 1), clause("scatter", 1)];
    chart_parts.0.selections = vec![selection];
    read(chart_parts.clone()).unwrap();
    chart_parts.0.selections[0].initial[1] = clause("scatter", 2);
    invalid(
        chart_parts.clone(),
        "selections[0].initial[1]",
        "differ, which is a conflict",
    );
    let mut external = chart_parts.clone();
    external.0.selections[0].initial = vec![clause("z", 1), clause("scatter", 1), clause("a", 1)];
    let mut other = brush(proto::SelectionResolution::Global);
    other.external_owners = vec!["z".into(), "a".into(), "z".into()];
    other.initial = vec![clause("a", 1)];
    external.0.selections.push(other);
    let joined = read(external.clone()).unwrap();
    let selection = &joined.selections()[0];
    assert_eq!(selection.external_owners, ["a", "z"]);
    assert_eq!(
        selection
            .initial
            .iter()
            .map(|c| c.owner.as_str())
            .collect::<Vec<_>>(),
        ["scatter", "a", "z"]
    );
    let mut partitioned = external.clone();
    partitioned.0.selections[0].initial[0].partition = vec![value("panel", 0)];
    let mut sibling = partitioned.0.selections[0].initial[0].clone();
    sibling.partition = vec![value("panel", 1)];
    partitioned.0.selections[0].initial.push(sibling);
    let joined = read(partitioned).unwrap();
    assert_eq!(
        joined.selections()[0]
            .initial
            .iter()
            .filter(|c| c.owner == "z")
            .count(),
        2
    );
    external.0.selections[1].initial[0] = clause("a", 2);
    invalid(
        external.clone(),
        "selections[1].initial[0]",
        "differ, which is a conflict",
    );
    external.0.selections[1].external_owners[0] = "scatter".into();
    invalid(
        external,
        "selections[1].external_owners[0]",
        "conflicts with a local",
    );
    chart_parts.0.selections[0].initial = vec![clause("missing", 1)];
    invalid(
        chart_parts,
        "selections[0].initial[0]",
        "no plot or layer with the identity `missing`",
    );
}

#[test]
fn a_click_and_a_lasso_select_through_channels_or_by_the_keys_of_their_layer() {
    use avenger_chart::prelude::*;
    // A scatter of the points whose layer names `keys`, with the tool `tool` of `pick`.
    let chart = |keys: &[&str], tool: SelectBuilder| {
        let mark = SymbolMark::builder()
            .x("a")
            .y("b")
            .fill(Encoding::direct_value("red"));
        let symbols = CartesianLayer::symbol(points(), mark)
            .id("points")
            .keys(keys.to_vec())
            .tools([tool]);
        Chart::builder(Plot::cartesian([symbols]))
            .selections([Selection::new("pick", SelectionResolution::Union)])
            .build()
    };
    let click =
        |channels: Vec<Channel>| Select::point("pick", PointSelect::builder().channels(channels));
    let lasso = |lasso: LassoSelectBuilder| Select::lasso("pick", lasso);
    let keyed = || LassoSelect::builder().keyed(true);
    chart(&[], click(vec![Channel::X])).unwrap();
    chart(&["a"], click(Vec::new())).unwrap();
    chart(&[], lasso(LassoSelect::builder().channels([Channel::Y]))).unwrap();
    chart(&["a"], lasso(keyed())).unwrap();
    // A tool without channels needs the keys of its layer, which are columns of its table. A
    // channel is a first channel that the layer draws with a column, once.
    let failures = [
        (chart(&[], click(Vec::new())), "give the layer its `keys`"),
        (chart(&[], lasso(keyed())), "give the layer its `keys`"),
        (chart(&["c"], click(Vec::new())), "`c`"),
        (
            chart(&["a"], lasso(keyed().channels([Channel::Y]))),
            "names no `channels`",
        ),
        (
            chart(&[], click(vec![Channel::X2])),
            "the second channel of a pair",
        ),
        (chart(&[], click(vec![Channel::Y, Channel::Y])), "twice"),
        (
            chart(&[], click(vec![Channel::Size])),
            "no layer of the selection draws `size`",
        ),
        (chart(&[], click(vec![Channel::Fill])), "draws a constant"),
    ];
    for (built, reason) in failures {
        let error = built.unwrap_err().to_string();
        assert!(error.contains(reason), "`{error}` says `{reason}`");
    }
}

#[test]
fn a_tool_of_a_plot_selects_through_a_channel_that_its_layers_record_as_one_column() {
    use avenger_chart::prelude::*;
    // Two layers of one plot draw `x` from the columns `a` and `second`.
    let chart = |second: EncodingBuilder, tool: ToolBuilder| {
        let layers = [
            CartesianLayer::symbol(points(), SymbolMark::builder().x("a").y("b")),
            CartesianLayer::symbol(points(), SymbolMark::builder().x(second).y("b")),
        ];
        Chart::builder(Plot::cartesian(layers).id("plot").tools([tool]))
            .selections([Selection::new("brush", SelectionResolution::Union)])
            .build()
    };
    let boxed = || ToolBuilder::from(Select::interval("brush", IntervalSelect::builder()));
    let click = || {
        let points = PointSelect::builder().channels([Channel::X]);
        ToolBuilder::from(Select::point("brush", points))
    };
    for tool in [boxed, click] {
        let error = chart(Encoding::scaled_field("b"), tool()).unwrap_err();
        assert!(
            error.to_string().contains("record `a` and `b` through `x`"),
            "{error}"
        );
        // A selection field gives the two layers one column.
        chart(Encoding::scaled_field("b").selection_field("a"), tool()).unwrap();
    }
}

#[test]
fn an_owner_writes_one_clause_of_a_selection() {
    let mut node = selecting();
    let tool = plot_mut(&mut node).tools[0].clone();
    plot_mut(&mut node).tools.push(tool);
    let mut chart_parts = parts(node, vec![]);
    chart_parts.0.selections = vec![brush(proto::SelectionResolution::Global)];
    invalid(chart_parts, "root.plot", "two `Select` tools of one owner");
}

#[test]
fn the_specs_of_a_shared_scale_agree() {
    let mut log = symbols(0);
    scale_of(&mut log, true).r#type = Some(scale::Type::Log(proto::LogScale::default()));
    invalid(
        parts(plot(vec![symbols(0), log]), vec![]),
        "root.plot.cartesian.layers[1]",
        "set `type` to different values",
    );

    let format = |pattern: &str| {
        let mut layer = symbols(0);
        encoding_of(&mut layer, false).axis = Some(proto::Axis {
            labels: Some(proto::Labels {
                format: pattern.to_string(),
                ..Default::default()
            }),
            ..Default::default()
        });
        layer
    };
    let mut chart_parts = parts(plot(vec![format(",.0f"), format(".1f")]), vec![]);
    chart_parts.0.number_format_syntax = "d3".to_string();
    invalid(
        chart_parts.clone(),
        "root.plot.cartesian.layers[1]",
        "axis.labels.format",
    );
    chart_parts.0.root = Some(plot(vec![format(",.0f"), symbols(0)]));
    let chart = read(chart_parts).unwrap();
    let groups = chart.resolve().scales;
    let x = groups
        .iter()
        .find(|group| group.channel == proto::Channel::X)
        .unwrap();
    assert!(
        x.axis.is_some(),
        "the shared scale takes the axis that one encoding sets"
    );
}

#[test]
fn a_band_and_a_point_scale_share_a_band_scale() {
    let categories = RecordBatch::try_from_iter([
        (
            "a",
            Arc::new(StringArray::from(vec!["p", "q", "r"])) as ArrayRef,
        ),
        (
            "b",
            Arc::new(Float64Array::from(vec![4.0, 6.0, 5.0])) as ArrayRef,
        ),
    ])
    .unwrap();
    let layer = |scale_type: scale::Type| {
        let mut layer = symbols(0);
        let scale = scale_of(&mut layer, false);
        scale.r#type = Some(scale_type);
        layer
    };
    let band = || layer(scale::Type::Band(proto::BandScale::default()));
    let point = |padding| {
        layer(scale::Type::Point(proto::PointScale {
            padding,
            ..Default::default()
        }))
    };
    let chart = Chart::from_parts(
        chart(plot(vec![point(None), band()])),
        vec![categories.clone()],
        vec![],
    )
    .unwrap();
    let groups = chart.resolve().scales;
    let x = groups
        .iter()
        .find(|group| group.channel == proto::Channel::X)
        .unwrap();
    assert!(matches!(x.spec.r#type, Some(scale::Type::Band(_))));
    invalid(
        (
            chart_message(vec![point(Some(0.5)), band()]),
            vec![categories],
            vec![],
        ),
        "root.plot.cartesian.layers[1]",
        "`padding` of a point scale",
    );
}

fn chart_message(layers: Vec<CartesianLayer>) -> proto::Chart {
    chart(plot(layers))
}

#[test]
fn explicit_and_data_domains_do_not_share_a_scale() {
    let mut explicit = symbols(0);
    scale_of(&mut explicit, true).domain =
        Some(proto::scale::Domain::Explicit(ValueRef { index: 0 }));
    let values = vec![avenger_chart::list_value(Arc::new(Float64Array::from(
        vec![0.0, 10.0],
    )))];
    invalid(
        parts(plot(vec![symbols(0), explicit.clone()]), values.clone()),
        "root.plot.cartesian.layers[1]",
        "which is a conflict",
    );
    // An independent `y` gives each layer a scale of its own.
    let mut node = plot(vec![symbols(0), explicit]);
    plot_mut(&mut node).resolve = Some(proto::Resolve {
        y: proto::Sharing::Independent as i32,
        ..Default::default()
    });
    read(parts(node, values)).unwrap();
}

#[test]
fn a_plot_has_at_most_two_scales_of_y() {
    let mut node = plot(vec![symbols(0), symbols(0), symbols(0)]);
    plot_mut(&mut node).resolve = Some(proto::Resolve {
        y: proto::Sharing::Independent as i32,
        ..Default::default()
    });
    invalid(
        parts(node, vec![]),
        "root.plot",
        "at most two scales of `y`",
    );
}

#[test]
fn a_family_shares_a_scale_across_independent_plots() {
    let mut a = symbols(0);
    scale_of(&mut a, false).family = "shared".to_string();
    let mut b = symbols(0);
    let scale = scale_of(&mut b, false);
    scale.family = "shared".to_string();
    scale.r#type = Some(scale::Type::Log(proto::LogScale::default()));
    invalid(
        parts(
            concat(proto::Direction::Row, vec![plot(vec![a]), plot(vec![b])]),
            vec![],
        ),
        "root.concat.children[1].plot.cartesian.layers[0]",
        "share a scale",
    );
}

#[test]
fn plots_that_share_x_fix_equal_widths() {
    let sized = |width| {
        let mut node = plot(vec![symbols(0)]);
        plot_mut(&mut node).width = Some(width);
        node
    };
    let mut column = concat(proto::Direction::Column, vec![sized(300.0), sized(400.0)]);
    concat_mut(&mut column).resolve = Some(proto::Resolve {
        x: proto::Sharing::Shared as i32,
        ..Default::default()
    });
    invalid(
        parts(column, vec![]),
        "root.concat.children[1].plot",
        "fix different lengths",
    );
    // Without a shared `x`, the column track takes the largest width.
    read(parts(
        concat(proto::Direction::Column, vec![sized(300.0), sized(400.0)]),
        vec![],
    ))
    .unwrap();
}

#[test]
fn the_shares_of_a_track_are_equal() {
    let share = |weight, max| proto::Track {
        size: Some(track::Size::Fr(weight)),
        max,
    };
    let row = |weight, max| {
        let mut node = concat(proto::Direction::Row, vec![plot(vec![symbols(0)])]);
        concat_mut(&mut node).tracks = vec![share(weight, max)];
        node
    };
    read(parts(
        concat(
            proto::Direction::Column,
            vec![row(2.0, None), row(2.0, None)],
        ),
        vec![],
    ))
    .unwrap();
    invalid(
        parts(
            concat(
                proto::Direction::Column,
                vec![row(2.0, None), row(3.0, None)],
            ),
            vec![],
        ),
        "root.concat.children[1].concat",
        "different fractional sizes",
    );
    // Shares of one weight with different maximums differ.
    invalid(
        parts(
            concat(
                proto::Direction::Column,
                vec![row(2.0, Some(300.0)), row(2.0, Some(400.0))],
            ),
            vec![],
        ),
        "root.concat.children[1].concat",
        "different fractional sizes",
    );
}

#[test]
fn a_plot_that_spans_several_tracks_fixes_no_length_along_them() {
    let mut wide = plot(vec![symbols(0)]);
    plot_mut(&mut wide).width = Some(300.0);
    let row = concat(
        proto::Direction::Row,
        vec![plot(vec![symbols(0)]), plot(vec![symbols(0)])],
    );
    invalid(
        parts(concat(proto::Direction::Column, vec![row, wide]), vec![]),
        "root.concat.children[1].plot",
        "spans 2 columns",
    );
}

#[test]
fn map_plots_that_share_a_projection_agree() {
    let map = |projection: proto::ProjectionType| Node {
        guide: None,
        item: None,
        node: Some(node::Node::Plot(Plot {
            coord: Some(plot::Coord::Geo(proto::GeoPlot {
                options: Some(proto::Geo {
                    projection: Some(proto::Projection {
                        r#type: Some(proto::projection::Type::Builtin(projection as i32)),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                layers: vec![proto::GeoLayer {
                    table: Some(proto::TableRef { index: 0 }),
                    mark: Some(proto::geo_layer::Mark::Symbol(proto::GeoSymbolMark {
                        longitude: Some(Encoding {
                            kind: Some(proto::encoding::Kind::DirectField("a".to_string())),
                            ..Default::default()
                        }),
                        latitude: Some(Encoding {
                            kind: Some(proto::encoding::Kind::DirectField("b".to_string())),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })),
                    ..Default::default()
                }],
            })),
            ..Default::default()
        })),
    };
    let mut row = concat(
        proto::Direction::Row,
        vec![
            map(proto::ProjectionType::Mercator),
            map(proto::ProjectionType::Robinson),
        ],
    );
    read(parts(row.clone(), vec![])).unwrap();
    concat_mut(&mut row).resolve = Some(proto::Resolve {
        projection: proto::Sharing::Shared as i32,
        ..Default::default()
    });
    let mut with_guide = row.clone();
    let children = &mut concat_mut(&mut with_guide).children;
    let mut guide = plot_mut(&mut children[1]).clone();
    guide.guide = Some(proto::Guide::default());
    children[1] = map(proto::ProjectionType::Mercator);
    plot_mut(&mut children[0]).guides.push(guide);
    let chart = read(parts(with_guide, vec![])).unwrap();
    assert_eq!(chart.resolve().projections.len(), 2);
    invalid(
        parts(row, vec![]),
        "root.concat.children[1].plot",
        "their projections differ",
    );
}

/// A row of `children` that shares `x`.
fn shared_row(children: Vec<Node>) -> Node {
    let mut row = concat(proto::Direction::Row, children);
    concat_mut(&mut row).resolve = Some(proto::Resolve {
        x: proto::Sharing::Shared as i32,
        ..Default::default()
    });
    row
}

fn plot_layer_mut(node: &mut Node, index: usize) -> &mut CartesianLayer {
    match plot_mut(node).coord.as_mut() {
        Some(plot::Coord::Cartesian(cartesian)) => &mut cartesian.layers[index],
        _ => panic!("the plot is Cartesian"),
    }
}

#[test]
fn the_clauses_of_joined_selections_agree() {
    let clause = |high: u32| proto::Clause {
        owner: "scatter".to_string(),
        conditions: vec![proto::Condition {
            kind: Some(proto::condition::Kind::Range(proto::ValueRange {
                column: "a".to_string(),
                low: Some(ValueRef { index: 0 }),
                high: Some(ValueRef { index: high }),
                ..Default::default()
            })),
        }],
        partition: vec![],
    };
    let values: Vec<ArrayRef> = (1..=3)
        .map(|value| Arc::new(Float64Array::from(vec![value as f64])) as ArrayRef)
        .collect();
    let mut chart_parts = parts(selecting(), values);
    let with = |high| {
        let mut selection = brush(proto::SelectionResolution::Global);
        selection.initial = vec![clause(high)];
        selection
    };
    chart_parts.0.selections = vec![with(1), with(1)];
    read(chart_parts.clone()).unwrap();
    chart_parts.0.selections = vec![with(1), with(2)];
    invalid(
        chart_parts,
        "selections[1].initial[0]",
        "differ, which is a conflict",
    );
}

#[test]
fn shared_position_scales_require_matching_insets_on_that_axis() {
    let child = |x, y| {
        let mut node = plot(vec![symbols(0)]);
        let Some(plot::Coord::Cartesian(c)) = plot_mut(&mut node).coord.as_mut() else {
            panic!()
        };
        c.options = Some(proto::Cartesian {
            inset_x: x,
            inset_y: y,
            ..Default::default()
        });
        node
    };
    let pair = |x| {
        read(parts(
            shared_row(vec![child(None, None), child(Some(x), Some(4.))]),
            vec![],
        ))
    };
    pair(0.).unwrap();
    assert!(pair(7.).unwrap_err().to_string().contains("inset_x"));
}

#[test]
fn shared_fits_merge_field_by_field() {
    let fitted = |fit: proto::Scale| {
        let mut layer = symbols(0);
        let spec = scale_of(&mut layer, false);
        spec.zero = fit.zero;
        spec.nice = fit.nice;
        spec.pin = fit.pin;
        plot(vec![layer])
    };
    let zero = proto::Scale {
        zero: Some(true),
        ..Default::default()
    };
    let nice = proto::Scale {
        nice: Some(proto::scale::Nice::NiceCount(5.0)),
        ..Default::default()
    };
    let chart = read(parts(
        shared_row(vec![fitted(zero.clone()), fitted(nice.clone())]),
        vec![],
    ))
    .unwrap();
    let groups = chart.resolve().scales;
    let x = groups
        .into_iter()
        .find(|group| group.channel == proto::Channel::X)
        .unwrap();
    assert_eq!(x.members.len(), 2);
    assert_eq!(x.spec.zero, Some(true));
    assert_eq!(x.spec.nice, Some(proto::scale::Nice::NiceCount(5.0)));
    assert_eq!((x.spec.pin, x.spec.domain_empty), (None, None));
    let other_zero = proto::Scale {
        zero: Some(false),
        ..Default::default()
    };
    invalid(
        parts(shared_row(vec![fitted(zero), fitted(other_zero)]), vec![]),
        "root.concat.children[1].plot.cartesian.layers[0]",
        "zero",
    );
    // Fits that pin different places of the domain disagree.
    let value = proto::ValueRef { index: 0 };
    let pinned = |position: proto::PinPosition| proto::Scale {
        pin: Some(proto::DomainPin {
            value: Some(value),
            position: position as i32,
        }),
        ..Default::default()
    };
    let values = || -> Vec<ArrayRef> { vec![Arc::new(Float64Array::from(vec![0.0]))] };
    let low = pinned(proto::PinPosition::Low);
    let mid = pinned(proto::PinPosition::Mid);
    read(parts(
        shared_row(vec![fitted(low.clone()), fitted(nice)]),
        values(),
    ))
    .unwrap();
    invalid(
        parts(shared_row(vec![fitted(low), fitted(mid)]), values()),
        "root.concat.children[1].plot.cartesian.layers[0]",
        "pin",
    );
}

/// A range that one spec sets is the range of both, and a reversed spec reverses the shared
/// scale, so a palette and a reversed spec without a range share a reversed palette.
#[test]
fn a_shared_range_and_its_reverse_merge() {
    let colored = |range: Option<proto::scale::Range>, reverse: bool| {
        let mut layer = symbols(0);
        if let Some(proto::cartesian_layer::Mark::Symbol(mark)) = &mut layer.mark {
            let mut scale = linear_data();
            scale.range = range;
            scale.reverse = reverse;
            mark.color = Some(column("b", scale));
        }
        layer
    };
    let palette = || Some(proto::scale::Range::Scheme("viridis".to_string()));
    let chart = read(parts(
        plot(vec![colored(palette(), false), colored(None, true)]),
        vec![],
    ))
    .unwrap();
    let color = (chart.resolve().scales.into_iter())
        .find(|group| group.channel == proto::Channel::Color)
        .unwrap();
    assert_eq!(color.spec.range, palette());
    assert!(color.spec.reverse);
    let other = Some(proto::scale::Range::Scheme("magma".to_string()));
    invalid(
        parts(
            plot(vec![colored(palette(), false), colored(other, false)]),
            vec![],
        ),
        "root.plot.cartesian.layers[1]",
        "range",
    );
}

#[test]
fn a_partition_column_of_every_layer_is_a_column_of_the_plot() {
    let mut node = selecting();
    plot_mut(&mut node).tools[0] = proto::Tool {
        kind: Some(proto::tool::Kind::Select(proto::Select {
            selection: "brush".to_string(),
            scope: vec!["sex".to_string()],
            r#type: Some(proto::select::Type::Interval(
                proto::IntervalSelect::default(),
            )),
            ..Default::default()
        })),
    };
    if let Some(plot::Coord::Cartesian(cartesian)) = &mut plot_mut(&mut node).coord {
        cartesian.layers.push(symbols(0));
    }
    for index in 0..2 {
        plot_layer_mut(&mut node, index).partition = vec![value("sex", 0)];
    }
    let mut chart_parts = parts(node.clone(), strings(&["female", "male"]));
    chart_parts.0.selections = vec![brush(proto::SelectionResolution::Global)];
    read(chart_parts.clone()).unwrap();
    plot_layer_mut(&mut node, 1).partition = vec![value("sex", 1)];
    chart_parts.0.root = Some(node);
    invalid(
        chart_parts,
        "root.plot.tools[0].select.scope[0]",
        "not a partition column",
    );
}

#[test]
fn a_reader_ignores_the_sizes_of_plots_in_a_wrap() {
    let sized = |width: f32| {
        let mut node = plot(vec![symbols(0)]);
        plot_mut(&mut node).width = Some(width);
        plot_mut(&mut node).height = Some(width);
        if let Some(plot::Coord::Cartesian(cartesian)) = &mut plot_mut(&mut node).coord {
            cartesian.options = Some(proto::Cartesian {
                aspect_ratio: Some(1.5),
                ..Default::default()
            });
        }
        node
    };
    let wrap = Node {
        guide: None,
        item: None,
        node: Some(node::Node::Wrap(proto::Wrap {
            children: vec![sized(100.0), sized(200.0)],
            resolve: Some(proto::Resolve {
                x: proto::Sharing::Shared as i32,
                ..Default::default()
            }),
            ..Default::default()
        })),
    };
    read(parts(wrap, vec![])).unwrap();
}

#[test]
fn tracks_of_one_size_match_in_any_spelling() {
    let tracked = |tracks: Vec<proto::Track>, children: Vec<Node>| {
        let mut row = shared_row(children);
        concat_mut(&mut row).tracks = tracks;
        row
    };
    // A track without a size is 1fr.
    let share = |weight: Option<f32>| proto::Track {
        size: weight.map(track::Size::Fr),
        max: None,
    };
    let length = |length: f32| proto::Track {
        size: Some(track::Size::Length(length)),
        max: None,
    };
    let two = || vec![plot(vec![symbols(0)]), plot(vec![symbols(0)])];
    read(parts(
        tracked(vec![share(Some(1.0)), share(None)], two()),
        vec![],
    ))
    .unwrap();
    invalid(
        parts(tracked(vec![length(100.0), share(None)], two()), vec![]),
        "root.concat",
        "sizes differ",
    );
    // A concat without children holds a track of its own.
    let mut three = two();
    three.insert(0, concat(proto::Direction::Column, vec![]));
    read(parts(
        tracked(vec![length(300.0), length(200.0), length(200.0)], three),
        vec![],
    ))
    .unwrap();
    invalid(
        parts(tracked(vec![share(None)], two()), vec![]),
        "root.concat.tracks",
        "one track for each child",
    );
}

#[test]
fn a_dictionary_column_reads_as_its_values() {
    use arrow::{array::DictionaryArray, datatypes::Int32Type};
    let table = points();
    let labels: DictionaryArray<Int32Type> = vec!["p", "q", "p"].into_iter().collect();
    let mut columns = table.columns().to_vec();
    columns.push(Arc::new(labels));
    let mut fields: Vec<arrow::datatypes::Field> = table
        .schema()
        .fields()
        .iter()
        .map(|field| field.as_ref().clone())
        .collect();
    fields.push(arrow::datatypes::Field::new(
        "label",
        arrow::datatypes::DataType::Dictionary(
            Box::new(arrow::datatypes::DataType::Int32),
            Box::new(arrow::datatypes::DataType::Utf8),
        ),
        false,
    ));
    let table =
        RecordBatch::try_new(Arc::new(arrow::datatypes::Schema::new(fields)), columns).unwrap();
    let chart = read((chart(plot(vec![symbols(0)])), vec![table], vec![])).unwrap();
    assert_eq!(
        chart.tables()[0].column(2).data_type(),
        &arrow::datatypes::DataType::Utf8
    );
    assert_eq!(Chart::from_bytes(chart.to_bytes().unwrap()).unwrap(), chart);
}

#[test]
fn a_child_that_spans_several_tracks_sets_no_size() {
    let sized = |children: Vec<Node>, second: Option<track::Size>| {
        let mut row = concat(proto::Direction::Row, children);
        concat_mut(&mut row).tracks = vec![
            proto::Track::default(),
            proto::Track {
                size: second,
                max: None,
            },
        ];
        row
    };
    let leaf = || plot(vec![symbols(0)]);
    let inner_row = || concat(proto::Direction::Row, vec![leaf(), leaf()]);
    // A row in a row places its two children in two column tracks of the outer row.
    read(parts(sized(vec![leaf(), inner_row()], None), vec![])).unwrap();
    invalid(
        parts(
            sized(vec![leaf(), inner_row()], Some(track::Size::Length(300.0))),
            vec![],
        ),
        "root.concat.tracks[1]",
        "child 1 spans 2 columns",
    );
    // So does a column whose row has two children.
    let column = || concat(proto::Direction::Column, vec![inner_row(), leaf()]);
    invalid(
        parts(
            sized(vec![leaf(), column()], Some(track::Size::Length(300.0))),
            vec![],
        ),
        "root.concat.tracks[1]",
        "child 1 spans 2 columns",
    );
    // A child in one track takes a size.
    read(parts(
        sized(vec![leaf(), leaf()], Some(track::Size::Length(300.0))),
        vec![],
    ))
    .unwrap();
}

#[test]
fn shared_scales_agree_on_their_kind_and_join_the_classes_of_their_guides() {
    let band = |kind: proto::ScaleKind, classes: &[&str]| {
        let mut layer = symbols(0);
        let spec = scale_of(&mut layer, false);
        spec.r#type = Some(scale::Type::Band(proto::BandScale {
            kind: kind as i32,
            ..Default::default()
        }));
        spec.domain = None;
        encoding_of(&mut layer, false).axis = Some(proto::Axis {
            classes: classes.iter().map(|class| class.to_string()).collect(),
            ..Default::default()
        });
        layer
    };
    invalid(
        parts(
            plot(vec![
                band(proto::ScaleKind::Categorical, &[]),
                band(proto::ScaleKind::Ordinal, &[]),
            ]),
            vec![],
        ),
        "root.plot.cartesian.layers[1]",
        "kind",
    );

    let chart = read(parts(
        plot(vec![
            band(proto::ScaleKind::Unspecified, &["a"]),
            band(proto::ScaleKind::Ordinal, &["b", "a"]),
        ]),
        vec![],
    ))
    .unwrap();
    let groups = chart.resolve().scales;
    let x = (groups.iter())
        .find(|group| group.channel == proto::Channel::X)
        .unwrap();
    let Some(scale::Type::Band(band)) = &x.spec.r#type else {
        panic!("the shared scale is a band scale")
    };
    assert_eq!(band.kind, proto::ScaleKind::Ordinal as i32);
    let Some(axis) = x.axis.as_ref() else {
        panic!("the shared scale has an axis")
    };
    assert_eq!(axis.classes, vec!["a".to_string(), "b".to_string()]);
}

#[test]
fn shared_scales_agree_on_the_ids_of_their_guides() {
    let axis = |id: &str| {
        let mut layer = symbols(0);
        encoding_of(&mut layer, false).axis = Some(proto::Axis {
            id: id.to_string(),
            ..Default::default()
        });
        layer
    };
    invalid(
        parts(plot(vec![axis("time"), axis("date")]), vec![]),
        "root.plot.cartesian.layers[1]",
        "id",
    );

    let chart = read(parts(plot(vec![axis(""), axis("time")]), vec![])).unwrap();
    let groups = chart.resolve().scales;
    let x = (groups.iter())
        .find(|group| group.channel == proto::Channel::X)
        .unwrap();
    let Some(axis) = x.axis.as_ref() else {
        panic!("the shared scale has an axis")
    };
    assert_eq!(axis.id, "time");
}

/// Symbols whose `x` axis, or `y` axis when `y`, has `id`.
fn with_axis(mut layer: CartesianLayer, y: bool, id: &str) -> CartesianLayer {
    encoding_of(&mut layer, y).axis = Some(proto::Axis {
        id: id.to_string(),
        ..Default::default()
    });
    layer
}

#[test]
fn ids_share_one_namespace_across_plots_layers_nodes_guides_and_facets() {
    let x_axis = "root.plot.cartesian.layers[0].symbol.x.axis";
    let y_axis = "root.plot.cartesian.layers[0].symbol.y.axis";
    read(parts(
        plot_with("sales", vec![], vec![with_axis(symbols(0), false, "time")]),
        vec![],
    ))
    .unwrap();

    // A layer and its plot.
    let mut layer = symbols(0);
    layer.id = "sales".to_string();
    invalid(
        parts(plot_with("sales", vec![], vec![layer]), vec![]),
        "root.plot.cartesian.layers[0]",
        "`root.plot` and `root.plot.cartesian.layers[0]` have one id",
    );

    // A guide and its plot, and two guides of one plot.
    invalid(
        parts(
            plot_with("sales", vec![], vec![with_axis(symbols(0), false, "sales")]),
            vec![],
        ),
        x_axis,
        "`root.plot` and",
    );
    let both = with_axis(with_axis(symbols(0), false, "axis"), true, "axis");
    invalid(
        parts(plot_with("", vec![], vec![both]), vec![]),
        y_axis,
        &format!("`{x_axis}` and `{y_axis}` have one id"),
    );

    // A facet and its concat.
    let mut root = concat(
        proto::Direction::Row,
        vec![plot_with("", vec![value("species", 0)], vec![symbols(0)])],
    );
    let node = concat_mut(&mut root);
    node.id = "species".to_string();
    node.facet = Some(proto::Facet {
        column: "species".to_string(),
        id: "species".to_string(),
        ..Default::default()
    });
    invalid(
        parts(root, strings(&["Adelie"])),
        "root.concat.facet",
        "`root.concat` and `root.concat.facet` have one id",
    );
}

#[test]
fn the_guides_of_the_facets_of_independent_scales_differ_by_partition() {
    let facet = |sharing: proto::Sharing| {
        let child = |index| {
            plot_with(
                "",
                vec![value("species", index)],
                vec![with_axis(symbols(0), true, "measure")],
            )
        };
        let mut root = concat(proto::Direction::Row, vec![child(0), child(1)]);
        let node = concat_mut(&mut root);
        node.facet = Some(proto::Facet {
            column: "species".to_string(),
            ..Default::default()
        });
        node.resolve = Some(proto::Resolve {
            y: sharing as i32,
            ..Default::default()
        });
        parts(root, strings(&["Adelie", "Gentoo"]))
    };
    // A shared `y` has one axis, and independent ones an axis for each facet's partition.
    for sharing in [proto::Sharing::Shared, proto::Sharing::Independent] {
        let chart = read(facet(sharing)).unwrap();
        let resolved = chart.resolve();
        let identities: Vec<String> = (resolved.scales.iter())
            .filter_map(|group| group.axis_or_legend_identity(&resolved.tree))
            .map(|identity| identity.name())
            .collect();
        let expected: &[&str] = match sharing {
            proto::Sharing::Shared => &["measure"],
            _ => &["measure[species=Adelie]", "measure[species=Gentoo]"],
        };
        assert_eq!(identities, expected);
    }

    // Plots without partitions and with independent scales give their axes one identity.
    let plain = concat(
        proto::Direction::Row,
        vec![
            plot(vec![with_axis(symbols(0), true, "measure")]),
            plot(vec![with_axis(symbols(0), true, "measure")]),
        ],
    );
    invalid(
        parts(plain, vec![]),
        "root.concat.children[1].plot.cartesian.layers[0].symbol.y.axis",
        "have one id and one partition, `measure`",
    );
}

/// The tables of tracks of a concat of widget leaves alone, a panel, which takes one cell of the
/// table of the concat around it and is a table of its own for its children.
mod panels {
    use avenger_chart::{prelude::*, proto::track, ChartError};

    use super::support::points;

    /// A check box of the variable `name`, in a leaf.
    fn leaf(name: &str) -> NodeBuilder {
        let widget = Widget::checkbox(CheckboxWidget::new(name));
        NodeBuilder::from(WidgetNode::new(widget))
    }

    /// A concat of two leaves in `direction`.
    fn panel(direction: Direction) -> ConcatBuilder {
        Concat::new(direction).children([leaf("first"), leaf("second")])
    }

    fn symbols() -> PlotBuilder {
        Plot::cartesian([CartesianLayer::symbol(
            points(),
            SymbolMark::builder().x("a").y("b"),
        )])
    }

    fn build(root: ConcatBuilder) -> Result<Chart, ChartError> {
        Chart::builder(root)
            .variables([Variable::new("first", false), Variable::new("second", true)])
            .build()
    }

    /// The table, the column tracks, and the row tracks of the node in the slot `slot`.
    fn place(chart: &Chart, slot: &str) -> (usize, [std::ops::Range<usize>; 2]) {
        let resolved = chart.resolve();
        let place = (resolved.tables.place(slot)).unwrap_or_else(|| panic!("a place of `{slot}`"));
        (place.table, place.tracks.clone())
    }

    #[test]
    fn a_plot_with_a_height_beside_a_column_of_leaves_fixes_its_row() {
        let row = Concat::new(Direction::Row).children([
            NodeBuilder::from(panel(Direction::Column)),
            symbols().height(200.0).into(),
        ]);
        let chart = build(row).unwrap();
        // The panel and the plot stand in one row of the root's table, and the leaves stand in
        // the two rows of the panel's own table.
        assert_eq!(place(&chart, "root.concat.children[0]"), (0, [0..1, 0..1]));
        assert_eq!(place(&chart, "root.concat.children[1]"), (0, [1..2, 0..1]));
        let first = place(&chart, "root.concat.children[0].concat.children[0]");
        let second = place(&chart, "root.concat.children[0].concat.children[1]");
        assert_ne!(first.0, 0);
        assert_eq!((first.0, &first.1), (second.0, &[0..1, 0..1]));
        assert_eq!(second.1, [0..1, 1..2]);
        let resolved = chart.resolve();
        let height = resolved.tables.size(0, 1, 0).and_then(|track| track.size);
        assert_eq!(height, Some(track::Size::Length(200.0)));
    }

    #[test]
    fn plots_beside_a_column_of_leaves_share_y() {
        let shared = || Resolve::builder().y(Sharing::Shared);
        // Two plots in a row beside the panel.
        let row = Concat::new(Direction::Row)
            .children([
                NodeBuilder::from(panel(Direction::Column)),
                symbols().into(),
                symbols().into(),
            ])
            .resolve(shared());
        build(row).unwrap();
        // A plot beside the panel and a plot below the two: each plot stands in one row, so the
        // two rows match their lengths.
        let top = Concat::new(Direction::Row)
            .children([
                NodeBuilder::from(panel(Direction::Column)),
                symbols().into(),
            ])
            .resolve(shared());
        let column = Concat::new(Direction::Column)
            .children([NodeBuilder::from(top), symbols().into()])
            .resolve(shared());
        let chart = build(column).unwrap();
        assert_eq!(
            place(&chart, "root.concat.children[0].concat.children[1]").1[1],
            0..1
        );
        assert_eq!(place(&chart, "root.concat.children[1]").1, [0..2, 1..2]);
    }

    #[test]
    fn the_tracks_of_a_concat_size_the_track_of_a_panel_and_a_panel_sizes_its_own() {
        // A row of leaves in a row takes one column of the outer row, which its track sizes.
        let inner = panel(Direction::Row).tracks([Track::length(80.0), Track::length(120.0)]);
        let row = Concat::new(Direction::Row)
            .children([NodeBuilder::from(inner), symbols().into()])
            .tracks([Track::length(250.0), Track::fr(1.0)]);
        let chart = build(row).unwrap();
        assert_eq!(place(&chart, "root.concat.children[0]"), (0, [0..1, 0..1]));
        assert_eq!(place(&chart, "root.concat.children[1]"), (0, [1..2, 0..1]));
        let resolved = chart.resolve();
        let length = |table, index| {
            let track = resolved.tables.size(table, 0, index);
            track.and_then(|track| track.size)
        };
        assert_eq!(length(0, 0), Some(track::Size::Length(250.0)));
        // The tracks of the panel size the columns of its own table.
        let (own, _) = place(&chart, "root.concat.children[0].concat.children[0]");
        assert_ne!(own, 0);
        assert_eq!(length(own, 0), Some(track::Size::Length(80.0)));
        assert_eq!(length(own, 1), Some(track::Size::Length(120.0)));
    }

    #[test]
    fn a_concat_that_holds_a_plot_keeps_its_tracks_in_the_table_around_it() {
        // A column of a leaf and a plot is no panel, so its rows are rows of the root's table,
        // and the plot beside it spans both.
        let mixed = Concat::new(Direction::Column).children([leaf("first"), symbols().into()]);
        let row = Concat::new(Direction::Row).children([
            NodeBuilder::from(mixed),
            leaf("second"),
            symbols().into(),
        ]);
        let chart = build(row).unwrap();
        assert_eq!(
            place(&chart, "root.concat.children[0].concat.children[0]"),
            (0, [0..1, 0..1])
        );
        assert_eq!(place(&chart, "root.concat.children[2]"), (0, [2..3, 0..2]));
    }
}

#[test]
fn layers_that_fit_no_scale_merge_their_scale_while_no_other_layer_fits_it() {
    let flagged = |log: bool| {
        let mut layer = symbols(0);
        layer.fits_no_scale = true;
        if log {
            scale_of(&mut layer, false).r#type = Some(scale::Type::Log(proto::LogScale::default()));
        }
        layer
    };
    invalid(
        parts(plot(vec![flagged(false), flagged(true)]), vec![]),
        "root.plot.cartesian.layers[1]",
        "share a scale",
    );
}

#[test]
fn a_layer_that_fits_no_scale_leads_no_scale_that_another_layer_fits() {
    let mut first = symbols(0);
    first.fits_no_scale = true;
    let chart = read(parts(plot(vec![first, symbols(0)]), vec![])).unwrap();
    let resolved = chart.resolve();
    assert!(!resolved.scales.is_empty());
    assert!(resolved.scales.iter().all(|group| group.lead().layer == 1));
}

#[test]
fn layers_that_fit_no_scale_take_the_scale_of_a_layer_that_fits_it_after_them() {
    let flagged = |log: bool| {
        let mut layer = symbols(0);
        layer.fits_no_scale = true;
        if log {
            scale_of(&mut layer, false).r#type = Some(scale::Type::Log(proto::LogScale::default()));
        }
        layer
    };
    // The layer that fits the scale gives its spec, whichever its place among the layers.
    for layers in [
        vec![flagged(false), flagged(true), symbols(0)],
        vec![symbols(0), flagged(false), flagged(true)],
    ] {
        read(parts(plot(layers), vec![])).unwrap();
    }
}
