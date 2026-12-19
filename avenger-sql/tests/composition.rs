//! The composition aggregates `layer_agg`, `hconcat_agg`, `vconcat_agg`, `facet_row`,
//! `facet_column`, and `facet_wrap` over a column of charts, and the scalar compositions `layer`,
//! `hconcat`, and `vconcat` over the charts of a row.

use common::mounted;
mod common;

use avenger_chart::{proto, Chart};
use common::{charts, charts_in, session, session_with};
use datafusion::prelude::SessionConfig;

/// The penguins that have measurements.
const PENGUINS: &str = "FROM penguins |> WHERE body_mass_g IS NOT NULL";

/// The scatter plot of the penguins of each group of `keys`.
fn scatter(keys: &str) -> String {
    format!(
        "{PENGUINS} |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm) AS chart \
         GROUP BY {keys}"
    )
}

/// The one chart of `query`.
async fn chart(query: &str) -> Chart {
    let mut charts = charts(query).await;
    assert_eq!(charts.len(), 1, "{query}");
    charts.remove(0)
}

/// The error of running `query`, at planning or at execution.
async fn error(query: &str) -> String {
    let ctx = session();
    let result = async {
        let frame = mounted::sql(&ctx, query).await?;
        frame.collect().await
    }
    .await;
    match result {
        Ok(_) => panic!("`{query}` runs"),
        Err(error) => error.to_string(),
    }
}

/// The member and the children of a node.
fn children(node: &proto::Node) -> (&'static str, &[proto::Node]) {
    match &node.node {
        Some(proto::node::Node::Concat(concat)) => ("concat", &concat.children),
        Some(proto::node::Node::Wrap(wrap)) => ("wrap", &wrap.children),
        Some(proto::node::Node::Component(c)) => ("component", &c.children),
        Some(proto::node::Node::Layout(p)) => ("layout", &p.children),
        Some(proto::node::Node::Text(_)) => ("text", &[]),
        Some(proto::node::Node::Plot(_)) => ("plot", &[]),
        Some(proto::node::Node::Empty(_)) => ("empty", &[]),
        Some(proto::node::Node::Widget(_)) => ("widget", &[]),
        None => ("none", &[]),
    }
}

/// The facet of a concat or a wrap.
fn facet(node: &proto::Node) -> &proto::Facet {
    match &node.node {
        Some(proto::node::Node::Concat(concat)) => concat.facet.as_ref().unwrap(),
        Some(proto::node::Node::Wrap(wrap)) => wrap.facet.as_ref().unwrap(),
        _ => panic!("a facet"),
    }
}

/// Whether each layer of the plot at the root of `chart` sets its fill.
fn fills(chart: &Chart) -> Vec<bool> {
    let Some(proto::node::Node::Plot(plot)) = &chart.root().node else {
        panic!("a plot");
    };
    let Some(proto::plot::Coord::Cartesian(cartesian)) = &plot.coord else {
        panic!("a Cartesian plot");
    };
    (cartesian.layers.iter())
        .map(|layer| match &layer.mark {
            Some(proto::cartesian_layer::Mark::Symbol(symbol)) => symbol.fill.is_some(),
            _ => panic!("a symbol"),
        })
        .collect()
}

#[tokio::test]
async fn facet_column_lays_out_the_charts_of_a_key() {
    let chart = chart(&format!(
        "{} |> AGGREGATE facet_column(chart, island) AS chart",
        scatter("island")
    ))
    .await;
    let (member, children) = children(chart.root());
    assert_eq!(member, "concat");
    assert_eq!(children.len(), 3);
    assert_eq!(facet(chart.root()).column, "island");
}

#[tokio::test]
async fn a_facet_row_of_facet_column_charts_is_a_grid() {
    let chart = chart(&format!(
        "{} |> AGGREGATE facet_column(chart, island) AS chart GROUP BY sex \
         |> AGGREGATE facet_row(chart, sex) AS chart",
        scatter("sex, island")
    ))
    .await;
    let (_, rows) = children(chart.root());
    // FEMALE, MALE, and NULL, each with a cell for every island.
    assert_eq!(rows.len(), 3);
    for row in rows {
        assert_eq!(children(row).1.len(), 3, "{row:?}");
    }
    assert_eq!(facet(chart.root()).column, "sex");
}

#[tokio::test]
async fn facet_wrap_takes_the_options_of_a_wrap() {
    let shared = chart(&format!(
        "{} |> AGGREGATE facet_wrap(\
           chart, \
           species, \
           max_columns => 2, \
           row_height => row_height(fr => 1, max => 300), \
         ) AS chart",
        scatter("species")
    ))
    .await;
    let Some(proto::node::Node::Wrap(wrap)) = &shared.root().node else {
        panic!("a wrap");
    };
    assert_eq!(wrap.max_columns, Some(2));
    let row = wrap.row_height.as_ref().unwrap();
    assert_eq!(row.size, Some(proto::track::Size::Fr(1.0)));
    assert_eq!(row.max, Some(300.0));
    assert_eq!(wrap.children.len(), 3);
    // A number is the length of the row.
    let fixed = chart(&format!(
        "{} |> AGGREGATE facet_wrap(chart, species, row_height => 220) AS chart",
        scatter("species")
    ))
    .await;
    let Some(proto::node::Node::Wrap(wrap)) = &fixed.root().node else {
        panic!("a wrap");
    };
    let row = wrap.row_height.as_ref().unwrap();
    assert_eq!(row.size, Some(proto::track::Size::Length(220.0)));
}

/// A facet grid whose rows each make `y` independent has a `y` scale for each row, and the cells
/// of a row share it.
#[tokio::test]
async fn a_facet_grid_with_an_independent_y_has_a_y_scale_for_each_row() {
    let grid = |options: &str| {
        format!(
            "{} |> AGGREGATE facet_column(chart, island) AS chart GROUP BY sex \
             |> AGGREGATE facet_row(chart, sex{options}) AS chart",
            scatter("sex, island")
        )
    };
    let scales = |chart: &Chart| {
        (chart.resolve().scales.iter())
            .filter(|group| group.channel == proto::Channel::Y)
            .count()
    };
    assert_eq!(scales(&chart(&grid("")).await), 1);
    let independent = chart(&grid(", resolve => resolve(y => 'independent')")).await;
    // FEMALE, MALE, and NULL.
    assert_eq!(scales(&independent), 3);
    let Some(proto::node::Node::Concat(concat)) = &independent.root().node else {
        panic!("a concat");
    };
    let resolve = concat.resolve.as_ref().unwrap();
    assert_eq!(resolve.y, proto::Sharing::Independent as i32);
}

/// The tracks of a concat take numbers, which are their lengths, or a constructor for each track,
/// which can take a share.
#[tokio::test]
async fn the_tracks_of_a_concat_take_lengths_or_tracks() {
    use proto::track::Size;
    let sizes = |chart: &Chart| -> Vec<(Option<Size>, Option<f32>)> {
        let Some(proto::node::Node::Concat(concat)) = &chart.root().node else {
            panic!("a concat");
        };
        (concat.tracks.iter())
            .map(|track| (track.size, track.max))
            .collect()
    };
    let lengths = chart(&format!(
        "FROM ({}) |> SELECT hconcat(a, b, gap => 16, tracks => [200, 400]) AS chart",
        three()
    ))
    .await;
    assert_eq!(
        sizes(&lengths),
        [
            (Some(Size::Length(200.0)), None),
            (Some(Size::Length(400.0)), None)
        ]
    );
    let removed = error(&format!(
        "FROM ({}) |> SELECT hconcat(a, b, tracks => [track(share => 1), track(400)]) AS chart",
        three()
    ))
    .await;
    assert!(removed.contains("share"), "{removed}");
    let mixed = chart(&format!(
        "FROM ({}) |> SELECT hconcat(\
           a, \
           b, \
           tracks => [track(200), track(fr => 2, max => 600)], \
         ) AS chart",
        three()
    ))
    .await;
    assert_eq!(
        sizes(&mixed),
        [
            (Some(Size::Length(200.0)), None),
            (Some(Size::Fr(2.0)), Some(600.0))
        ]
    );
    let message = error(&format!(
        "FROM ({}) |> SELECT hconcat(a, b, tracks => [track(200, fr => 2), track(400)]) \
         AS chart",
        three()
    ))
    .await;
    assert!(
        message.contains("`fr` sets the same choice as `length`"),
        "{message}"
    );
}

/// The part rules of a concat take a rule for each part by name.
#[tokio::test]
async fn the_parts_of_a_concat_take_a_rule_for_each_part() {
    let chart = chart(&format!(
        "FROM ({}) |> SELECT hconcat(a, b, parts => parts(legend => 'keep')) AS chart",
        three()
    ))
    .await;
    let Some(proto::node::Node::Concat(concat)) = &chart.root().node else {
        panic!("a concat");
    };
    let parts = concat.parts.as_ref().unwrap();
    assert_eq!(parts.legend, proto::PartRuleKind::Keep as i32);
    assert_eq!(parts.axis_title, proto::PartRuleKind::Unspecified as i32);
}

#[tokio::test]
async fn the_order_by_of_a_layer_orders_its_charts() {
    // On 8 partitions, the rows of the union reach the aggregate in no defined order.
    let ctx = session_with(SessionConfig::new().with_target_partitions(8));
    let union = format!(
        "FROM ({PENGUINS} |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm, \
         fill => 'black') AS chart |> EXTEND 2 AS k) \
         |> UNION ALL ({PENGUINS} |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm) \
         AS chart |> EXTEND 1 AS k)"
    );
    for (order, expected) in [("k", [false, true]), ("k DESC", [true, false])] {
        let query = format!("{union} |> AGGREGATE layer_agg(chart ORDER BY {order}) AS chart");
        let charts = charts_in(&ctx, &query).await;
        assert_eq!(fills(&charts[0]), expected, "{query}");
    }
}

#[tokio::test]
async fn a_concat_composes_the_charts_of_each_group() {
    let charts = charts(&format!(
        "{} |> AGGREGATE hconcat_agg(chart ORDER BY sex) AS chart GROUP BY island",
        scatter("island, sex")
    ))
    .await;
    assert_eq!(charts.len(), 3);
    for chart in &charts {
        let Some(proto::node::Node::Concat(concat)) = &chart.root().node else {
            panic!("a concat");
        };
        assert_eq!(concat.direction, proto::Direction::Row as i32);
    }
    let chart = chart(&format!(
        "{} |> AGGREGATE vconcat_agg(chart, id => 'islands' ORDER BY island DESC) AS chart",
        scatter("island")
    ))
    .await;
    let Some(proto::node::Node::Concat(concat)) = &chart.root().node else {
        panic!("a concat");
    };
    assert_eq!(concat.direction, proto::Direction::Column as i32);
    assert_eq!(concat.id, "islands");
}

#[tokio::test]
async fn a_composition_of_no_rows_is_an_empty_chart() {
    let chart = chart(&format!(
        "{} |> WHERE island = 'none' |> AGGREGATE facet_column(chart, island) AS chart",
        scatter("island")
    ))
    .await;
    assert_eq!(children(chart.root()).0, "empty");
}

#[tokio::test]
async fn the_errors_of_a_composition() {
    for (query, expected) in [
        (
            format!("{PENGUINS} |> AGGREGATE layer_agg(species) AS chart"),
            "layer_agg() takes a column of charts, and `species` is not one",
        ),
        (
            format!(
                "{} |> AGGREGATE facet_column(chart, island, id => island) AS chart",
                scatter("island")
            ),
            "facet_column() needs a plan-time constant for `id`",
        ),
        (
            format!(
                "{} |> AGGREGATE facet_column(chart, island, facet => facet(column => 'sex')) AS chart",
                scatter("island")
            ),
            "facet has no parameter named `column`",
        ),
        (
            format!(
                "{} |> AGGREGATE facet_column(chart, 'one') AS chart",
                scatter("island")
            ),
            "two rows have the key value one",
        ),
        (
            format!(
                "{} |> AGGREGATE hconcat_agg(chart) AS chart |> AGGREGATE layer_agg(chart) AS chart",
                scatter("island")
            ),
            "has a concat at its root",
        ),
    ] {
        let message = error(&query).await;
        assert!(message.contains(expected), "{query}: {message}");
    }
}

/// Two scatter plots of the penguins, `a` and `b`, and a bar chart, `c`, as the columns of one row.
fn three() -> String {
    format!(
        "{PENGUINS} |> AGGREGATE \
         mark_symbol(x => bill_length_mm, y => bill_depth_mm) AS a, \
         mark_symbol(x => flipper_length_mm, y => body_mass_g) AS b, \
         mark_bar(x => species, y => body_mass_g) AS c"
    )
}

/// The charts of the columns `names` of [`three`] as rows of a union, with their places in `k`.
fn rows(names: &[&str]) -> String {
    let branch = |(k, name): (usize, &&str)| {
        format!("FROM ({}) |> SELECT {name} AS chart, {k} AS k", three())
    };
    let mut branches = names.iter().enumerate().map(branch);
    let first = branches.next().unwrap();
    let rest: Vec<String> = branches
        .map(|branch| format!("|> UNION ALL ({branch})"))
        .collect();
    format!("{first} {}", rest.join(" "))
}

#[tokio::test]
async fn a_scalar_composition_composes_the_charts_of_a_row() {
    for (scalar, aggregate) in [
        ("layer", "layer_agg"),
        ("hconcat", "hconcat_agg"),
        ("vconcat", "vconcat_agg"),
    ] {
        assert_eq!(
            chart(&format!(
                "FROM ({}) |> SELECT {scalar}(a, b) AS chart",
                three()
            ))
            .await,
            chart(&format!(
                "{} |> AGGREGATE {aggregate}(chart ORDER BY k) AS chart",
                rows(&["a", "b"])
            ))
            .await,
            "{scalar}"
        );
    }
    // The children take the order of the arguments.
    let ba = chart(&format!(
        "FROM ({}) |> SELECT hconcat(b, a) AS chart",
        three()
    ))
    .await;
    assert_ne!(
        ba,
        chart(&format!(
            "FROM ({}) |> SELECT hconcat(a, b) AS chart",
            three()
        ))
        .await
    );
    assert_eq!(
        ba,
        chart(&format!(
            "{} |> AGGREGATE hconcat_agg(chart ORDER BY k) AS chart",
            rows(&["b", "a"])
        ))
        .await
    );
    // Any number of charts, nested.
    assert_eq!(
        chart(&format!(
            "FROM ({}) |> SELECT vconcat(c, hconcat(a, b, a)) AS chart",
            three()
        ))
        .await,
        chart(&format!(
            "FROM ({0}) |> SELECT c AS chart, 0 AS k \
             |> UNION ALL (FROM ({0}) |> SELECT hconcat(a, b, a) AS chart, 1 AS k) \
             |> AGGREGATE vconcat_agg(chart ORDER BY k) AS chart",
            three()
        ))
        .await
    );
}

#[tokio::test]
async fn a_scalar_composition_composes_the_chart_of_a_scalar_subquery() {
    let a =
        format!("({PENGUINS} |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm))");
    for scalar in ["layer", "hconcat", "vconcat"] {
        assert_eq!(
            chart(&format!(
                "FROM ({}) |> SELECT {scalar}({a}, b) AS chart",
                three()
            ))
            .await,
            chart(&format!(
                "FROM ({}) |> SELECT {scalar}(a, b) AS chart",
                three()
            ))
            .await,
            "{scalar}"
        );
    }
    // A subquery that gives no row is a NULL chart, which is no child.
    let none = format!("({PENGUINS} |> WHERE FALSE |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm) AS chart GROUP BY species |> SELECT chart)");
    assert_eq!(
        chart(&format!(
            "FROM ({}) |> SELECT hconcat(a, {none}, b) AS chart",
            three()
        ))
        .await,
        chart(&format!(
            "FROM ({}) |> SELECT hconcat(a, b) AS chart",
            three()
        ))
        .await,
    );
}

#[tokio::test]
async fn a_null_chart_is_no_child_of_a_scalar_composition() {
    assert_eq!(
        chart(&format!(
            "FROM ({}) |> SELECT hconcat(a, NULL, b) AS chart",
            three()
        ))
        .await,
        chart(&format!(
            "FROM ({}) |> SELECT hconcat(a, b) AS chart",
            three()
        ))
        .await
    );
    let empty = chart(&format!(
        "FROM ({}) |> SELECT layer(NULL, NULL) AS chart",
        three()
    ))
    .await;
    assert_eq!(children(empty.root()).0, "empty");
}

#[tokio::test]
async fn a_scalar_composition_takes_the_options_of_its_composition() {
    assert_eq!(
        chart(&format!(
            "FROM ({}) |> SELECT hconcat(a, b, gap => 24) AS chart",
            three()
        ))
        .await,
        chart(&format!(
            "{} |> AGGREGATE hconcat_agg(chart, gap => 24 ORDER BY k) AS chart",
            rows(&["a", "b"])
        ))
        .await
    );
}

#[tokio::test]
async fn a_scalar_composition_of_mark_aggregates_composes_each_group() {
    let query = format!(
        "{PENGUINS} |> AGGREGATE layer(\
           mark_symbol(x => bill_length_mm, y => bill_depth_mm), \
           mark_symbol(x => flipper_length_mm, y => body_mass_g, size => 20)) AS chart \
         GROUP BY island"
    );
    assert_eq!(charts(&query).await.len(), 3, "one chart of each island");
    // The result is a column of charts, which an aggregate composes.
    let faceted = chart(&format!(
        "{query} |> AGGREGATE facet_column(chart, island) AS chart"
    ))
    .await;
    assert_eq!(children(faceted.root()).1.len(), 3);
}

#[tokio::test]
async fn the_errors_of_a_scalar_composition() {
    for (query, expected) in [
        (
            format!("FROM ({}) |> SELECT layer(a, 1) AS chart", three()),
            "layer() composes charts, and its argument 2 is not a chart",
        ),
        (
            format!(
                "FROM ({}) |> SELECT hconcat(a, b, gap => a) AS chart",
                three()
            ),
            "hconcat() needs a plan-time constant for `gap`",
        ),
        // A facet has no scalar form, and a layer's options go by name.
        (
            format!("FROM ({}) |> SELECT facet_column(a, b) AS chart", three()),
            "Aggregate function facet_column not allowed in pipe SELECT",
        ),
        (
            format!("FROM ({}) |> SELECT layer(id => 'l') AS chart", three()),
            "layer() takes at least one chart",
        ),
        (
            format!(
                "FROM ({}) |> SELECT hconcat(a, b, gap => 24, c) AS chart",
                three()
            ),
            "positional argument",
        ),
    ] {
        let message = error(&query).await;
        assert!(message.contains(expected), "{query}: {message}");
    }
}

/// The role of the node at the root of `chart`.
fn root_role(chart: &Chart) -> &str {
    match &chart.root().node {
        Some(proto::node::Node::Plot(plot)) => &plot.role,
        Some(proto::node::Node::Concat(concat)) => &concat.role,
        Some(proto::node::Node::Wrap(wrap)) => &wrap.role,
        _ => panic!("a plot, a concat, or a wrap"),
    }
}

#[tokio::test]
async fn each_composition_takes_a_role() {
    let scalar = |function: &str| {
        format!(
            "FROM ({}) |> SELECT {function}(a, b, role => 'panels') AS chart",
            three()
        )
    };
    let aggregate = |function: &str| {
        format!(
            "{} |> AGGREGATE {function}(chart, role => 'panels' ORDER BY k) AS chart",
            rows(&["a", "b"])
        )
    };
    let facet = |function: &str| {
        format!(
            "{} |> AGGREGATE {function}(chart, island, role => 'panels') AS chart",
            scatter("island")
        )
    };
    let queries = (["layer", "hconcat", "vconcat"].map(scalar))
        .into_iter()
        .chain(["layer_agg", "hconcat_agg", "vconcat_agg"].map(aggregate))
        .chain(["facet_row", "facet_column", "facet_wrap"].map(facet));
    for query in queries {
        assert_eq!(root_role(&chart(&query).await), "panels", "{query}");
    }
}

#[tokio::test]
async fn a_role_that_is_empty_or_holds_a_dot_is_an_error_of_its_call() {
    let queries = [
        (
            "box.plot",
            format!(
                "FROM ({}) |> SELECT layer(a, b, role => 'box.plot') AS chart",
                three()
            ),
        ),
        (
            "",
            format!(
                "{} |> AGGREGATE facet_wrap(chart, island, role => '') AS chart",
                scatter("island")
            ),
        ),
        (
            "box plot",
            format!(
                "{PENGUINS} |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm, \
                 role => 'box plot') AS chart"
            ),
        ),
    ];
    for (role, query) in queries {
        let message = error(&query).await;
        assert!(
            message.contains(&format!(
                "`role` takes a role that is not empty and holds no whitespace and no dot, not '{role}'"
            )),
            "{query}: {message}"
        );
    }
}

#[tokio::test]
async fn a_mark_call_that_is_not_interactive_sets_its_layers_flag() {
    for (option, interactive) in [
        ("", None),
        (", interactive => TRUE", Some(true)),
        (", interactive => FALSE", Some(false)),
    ] {
        let query = format!(
            "{PENGUINS} |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm{option}) \
             AS chart"
        );
        let chart = chart(&query).await;
        let Some(proto::node::Node::Plot(plot)) = &chart.root().node else {
            panic!("a plot");
        };
        let Some(proto::plot::Coord::Cartesian(cartesian)) = &plot.coord else {
            panic!("a Cartesian plot");
        };
        assert_eq!(cartesian.layers[0].interactive, interactive, "{query}");
    }
}

#[tokio::test]
async fn layout_slots_keep_empty_charts_and_drop_null_children() {
    let empty = chart(
        "FROM UNNEST([1]) AS n |> SELECT text_box(NULL, measure_over => ['888 FPS']) AS chart",
    )
    .await;
    let typed =
        chart("FROM UNNEST([1]) AS n |> SELECT text_box(CAST(NULL AS STRING), measure_over => ['888 FPS']) AS chart").await;
    assert_eq!(empty.to_bytes().unwrap(), typed.to_bytes().unwrap());
    let c = chart(
        "FROM UNNEST([1]) AS n |> SELECT layout(
        text_box('A'), item(NULL, flex_basis => 22),
        item(text_box(2.5, measure_over => [0,100]), flex_grow => 1, min_width => 20, flex_basis => 60),
        text_box('B'), item(layer(NULL, NULL), flex_basis => 14, flex_shrink => 0)) AS chart",
    )
    .await;
    let Some(proto::node::Node::Layout(p)) = &c.root().node else {
        panic!("expected a layout")
    };
    assert_eq!(p.children.len(), 4);
    assert_eq!(
        p.children[3].item.as_ref().unwrap().basis,
        Some(proto::layout_item::Basis::FlexBasis(14.))
    );
    assert!(p.children[0].item.is_none() && p.children[2].item.is_none());
    assert_eq!(
        p.children[1].item.as_ref().unwrap().basis,
        Some(proto::layout_item::Basis::FlexBasis(60.))
    );
    assert_eq!((p.flex_direction, p.flex_wrap), (0, 0));
    for (query, reason) in [
        ("layout(text_box('A'),interactive=>TRUE)", "id"),
        ("text_box(1,measure_over=>['hello'])", "measure_over"),
        ("text_box(1,measure_over=>[1.5])", "measure_over"),
        ("text_box(1,min_width=>n)", "constant"),
        ("text_box(1, border_radius => -1)", "border_radius"),
        ("layout(border_width => -1)", "border_width"),
        (
            "layout(text_box(1), grid_template_rows=>[])",
            "grid_template_rows",
        ),
        ("layout(text_box(1), columns=>2)", "columns"),
        (
            "layout(text_box(1), grid_template_columns=>[track(fr=>1,max=>2)])",
            "max",
        ),
        (
            "layout(text_box(1), grid_template_columns=>'240px 1fr')",
            "grid_template_columns",
        ),
        (
            "layout(text_box(1), grid_template_columns=>[NULL])",
            "grid_template_columns",
        ),
        ("layout(item(text_box(1),row=>-1,column=>1))", "positive"),
        ("layout(item(text_box(1),column_span=>-2))", "positive"),
        ("layout(item(text_box(1),row=>1))", "column"),
        ("layout(item(text_box(1),column_span=>0))", "positive"),
        ("layout(123,text_box('x'))", "chart"),
        ("layout(text_box('x'), tracks => [10])", "tracks"),
        ("layout(item(1, flex_grow => 1))", "chart"),
        ("layout(item(text_box(1), flex_grow => n - 2))", "grow"),
        ("layout(item(text_box(1), length => 4))", "length"),
        ("layout(item(text_box(1), flex_basis => -1))", "basis"),
        ("layout(item(text_box(1), flex_grow => NULL))", "NULL"),
        ("hconcat(item(text_box(1), flex_grow => 1))", "item"),
        ("item(text_box(1))", "item"),
        (
            "layout(item(text_box(1), align_self => 'bad'))",
            "align_self",
        ),
        ("layout(text_box(1),gap=>NULL)", "gap"),
        ("layout(text_box(1),gap=>CAST(NULL AS FLOAT64))", "gap"),
        ("layout(item(NULL,classes=>['bad class']))", "class"),
        ("layout(item(NULL,flex_basis=>TRUE))", "flex_basis"),
        (
            "layout(item(text_box(1), flex_grow => IF(n=1,NULL,n)))",
            "NULL",
        ),
        (
            "layout(text_box('x'),keys=>['n','n'],id=>'box',interactive=>TRUE)",
            "duplicate",
        ),
        (
            "hconcat(text_box(2),tracks=>[track(preferred=>20)])",
            "preferred",
        ),
    ] {
        let msg = error(&format!("FROM UNNEST([1]) AS n |> SELECT {query} AS chart")).await;
        assert!(msg.contains(reason), "{msg}");
    }
}

#[tokio::test]
async fn layout_aggregate_sorts_items_with_their_charts() {
    let c = chart(
        "FROM UNNEST([2, 1, 3]) AS n
        |> SELECT n, text_box(n) AS item
        |> AGGREGATE layout_agg(item(item, flex_grow => n, max_height => 100), flex_direction => 'column' ORDER BY n DESC) AS chart",
    )
    .await;
    let Some(proto::node::Node::Layout(panel)) = &c.root().node else {
        panic!("expected a layout")
    };
    assert_eq!(panel.children.len(), 3);
    for (child, weight) in panel.children.iter().zip([3., 2., 1.]) {
        let item = child.item.as_ref().unwrap();
        assert_eq!(item.flex_grow, Some(weight));
        assert_eq!(item.max_height, Some(100.));
    }
}

#[tokio::test]
async fn layout_keys_identify_each_item_in_a_group() {
    let query = "FROM UNNEST([1,2]) AS i |> SELECT 9 AS k, i
       |> SELECT layout(text_box(i),id=>'choice',keys=>['k'],interactive=>TRUE) AS item
       |> AGGREGATE layout_agg(item) AS chart";
    let msg = error(query).await;
    assert!(msg.contains("conflict"), "{msg}");
    let msg = error(&query.replace("9 AS k", "CAST(NULL AS INT64) AS k")).await;
    assert!(msg.contains("non-null"), "{msg}");
    let msg = error(
        "FROM UNNEST([1]) AS i |> SELECT text_box(i) AS item,i
        |> AGGREGATE layout_agg(item,id=>'bad',interactive=>TRUE,keys=>['i']) AS chart",
    )
    .await;
    assert!(msg.contains("scalar layout"), "{msg}");
}

#[tokio::test]
async fn layout_keys_must_be_available_after_grouping() {
    let msg=error("FROM penguins |> AGGREGATE layout(
        mark_canvas_symbol(x=>1,y=>2),text_box(species),id=>'choice',keys=>['island'],interactive=>TRUE
        ) AS chart GROUP BY species").await;
    assert!(msg.contains("island"), "{msg}");
}

#[tokio::test]
async fn layout_reserves_only_explicit_blanks_and_keeps_sparse_item_options() {
    use proto::{layout_item::Basis, node::Node};
    let c = chart(
        "FROM UNNEST([1]) AS n |> SELECT layout(
        text_box('Back'), NULL, item(NULL, classes=>['gone']), item(NULL, reserve=>FALSE),
        item(NULL, reserve=>TRUE, flex_basis=>64, flex_shrink=>0, classes=>['slot']),
        item(text_box('Next'), flex_basis=>'auto', flex_shrink=>0, align_self=>'center'),
        gap=>8, column_gap=>0) AS chart",
    )
    .await;
    let Some(Node::Layout(p)) = &c.root().node else {
        panic!()
    };
    assert_eq!((p.gap, p.column_gap, p.row_gap), (Some(8.), Some(0.), None));
    assert_eq!(p.children.len(), 3);
    assert!(matches!(&p.children[1].node, Some(Node::Empty(_))));
    let slot = p.children[1].item.as_ref().unwrap();
    assert_eq!(slot.classes, ["slot"]);
    assert_eq!(slot.basis, Some(Basis::FlexBasis(64.)));
    let next = p.children[2].item.as_ref().unwrap();
    assert_eq!(next.basis, Some(Basis::AutoBasis(true)));
    assert_eq!(next.flex_shrink, Some(0.));
    assert_eq!(next.align_self(), proto::ItemAlignment::Center);
}

#[tokio::test]
async fn layout_agg_keeps_reserved_nulls_in_order() {
    let c=chart("FROM UNNEST([3,1,2]) AS n |> AGGREGATE layout_agg(item(NULL, reserve=>n!=2, flex_basis=>n) ORDER BY n) AS chart").await;
    let Some(proto::node::Node::Layout(p)) = &c.root().node else {
        panic!()
    };
    use proto::layout_item::Basis::FlexBasis;
    let bases = p
        .children
        .iter()
        .map(|n| n.item.as_ref().unwrap().basis.unwrap())
        .collect::<Vec<_>>();
    assert_eq!(bases, [FlexBasis(1.), FlexBasis(3.)]);
}

#[tokio::test]
async fn layout_aggregate_and_text_keep_inline_decoration_and_zero_widths() {
    use proto::node::Node;
    let c = chart(
        "FROM UNNEST([1]) AS n |> AGGREGATE layout_agg(
        text_box(n, background=>'navy', border_color=>'white', border_width=>2, border_radius=>0),
        background=>'white', border_color=>'navy', border_width=>0, border_radius=>8
    ) AS chart",
    )
    .await;
    let Some(Node::Layout(p)) = &c.root().node else {
        panic!()
    };
    assert_eq!(
        (p.background.as_str(), p.border_color.as_str()),
        ("white", "navy")
    );
    assert_eq!((p.border_width, p.border_radius), (Some(0.), Some(8.)));
    let Some(Node::Text(t)) = &p.children[0].node else {
        panic!()
    };
    assert_eq!(
        (t.background.as_str(), t.border_color.as_str()),
        ("navy", "white")
    );
    assert_eq!((t.border_width, t.border_radius), (Some(2.), Some(0.)));
}

#[tokio::test]
async fn layout_without_child_arguments_keeps_a_styleable_box() {
    use proto::node::Node;
    let bare = chart("FROM UNNEST([1]) AS n |> SELECT layout() AS chart").await;
    assert!(matches!(&bare.root().node, Some(Node::Layout(p)) if p.children.is_empty()));

    let swatch =
        chart("FROM UNNEST([1]) AS n |> SELECT layout(classes => ['swatch']) AS chart").await;
    assert!(
        matches!(&swatch.root().node, Some(Node::Layout(p)) if p.children.is_empty() && p.classes == ["swatch"])
    );
    assert!(error("FROM UNNEST([1]) AS n |> SELECT hconcat() AS chart")
        .await
        .contains("at least one chart"));
}

#[tokio::test]
async fn layout_without_retained_children_is_empty() {
    for query in [
        "FROM UNNEST([1]) AS n |> SELECT layout(NULL) AS chart",
        "FROM UNNEST([1]) AS n |> SELECT layout(NULL,item(NULL,reserve=>FALSE)) AS chart",
        "FROM UNNEST([1,2]) AS n |> AGGREGATE layout_agg(NULL) AS chart",
        "FROM UNNEST([1]) AS n |> WHERE FALSE |> AGGREGATE layout_agg(item(text_box(n),flex_grow=>n)) AS chart",
    ]{
        assert!(matches!(chart(query).await.root().node,Some(proto::node::Node::Empty(_))),"{query}");
    }
}

#[tokio::test]
async fn layout_aggregate_rejects_a_typed_null_after_folding() {
    let msg = error(
        "FROM UNNEST([1]) AS n
         |> AGGREGATE layout_agg(text_box(n), gap => CAST(NULL AS FLOAT64)) AS chart",
    )
    .await;
    assert!(msg.contains("gap") && msg.contains("NULL"), "{msg}");
}

#[tokio::test]
async fn grid_templates_and_item_placement() {
    let c = chart(
        "FROM UNNEST([1]) AS n |> SELECT layout(
        item(text_box('Tile'), row=>n, column=>1, column_span=>2,justify_self=>'center'),
        display=>'grid', grid_template_columns=>[track(240),track(fr=>1),track()],
        grid_template_rows=>[track()], justify_items=>'end') AS chart",
    )
    .await;
    let Some(proto::node::Node::Layout(p)) = &c.root().node else {
        panic!()
    };
    use proto::track::Size;
    assert_eq!(
        p.grid_template_columns
            .as_ref()
            .unwrap()
            .tracks
            .iter()
            .map(|t| t.size)
            .collect::<Vec<_>>(),
        [Some(Size::Length(240.)), Some(Size::Fr(1.)), None]
    );
    assert_eq!(p.justify_items(), proto::CrossAlignment::End);
    let item = p.children[0].item.as_ref().unwrap();
    assert_eq!(
        (item.row, item.column, item.column_span, item.row_span),
        (Some(1), Some(1), Some(2), None)
    );
    assert_eq!(item.justify_self(), proto::ItemAlignment::Center);
}

#[tokio::test]
async fn positioned_items_keep_omitted_auto_and_zero_edges_distinct() {
    use proto::node::Node;
    let c = chart(
        "FROM one_row |> SELECT layout(
        item(layout(text_box('badge'), position=>'relative', left=> -2, top=>'5%'),
             position=>'absolute', left=>'auto', right=>0, width=>80, height=>24,
             position_anchor=>'--field', position_area=>'center'),
        item(text_box(1),anchor_name=>'--field')
    ) AS chart",
    )
    .await;
    let Some(Node::Layout(root)) = &c.root().node else {
        panic!()
    };
    let badge = &root.children[0];
    let Some(Node::Layout(inner)) = &badge.node else {
        panic!()
    };
    let options = badge.item.as_ref().unwrap();
    assert_eq!(
        (&*inner.position, &*inner.left, &*inner.top),
        ("relative", "-2px", "5%")
    );
    assert_eq!(
        (&*options.left, &*options.right, &*options.top),
        ("auto", "0px", "")
    );
    assert_eq!((options.width, options.height), (Some(80.), Some(24.)));
    assert_eq!(options.position_anchor, "--field");
    assert_eq!(
        root.children[1].item.as_ref().unwrap().anchor_name,
        "--field"
    );
    let msg = error(
        "FROM UNNEST([TRUE]) AS b |> WHERE FALSE
        |> AGGREGATE layout_agg(item(text_box(1), left=>b)) AS chart",
    )
    .await;
    assert!(msg.contains("left"), "{msg}");
    for (option, reason) in [
        ("position=>'fixed'", "position"),
        ("right=>'5s'", "right"),
        ("position_anchor=>'bad'", "position_anchor"),
        ("top=>NULL", "top"),
        ("left=>TRUE", "left"),
    ] {
        for child in [
            format!("layout(text_box(1),{option})"),
            format!("layout(item(text_box(1),{option}))"),
        ] {
            let msg = error(&format!("FROM one_row |> SELECT {child} AS chart")).await;
            assert!(msg.contains(reason), "{msg}");
        }
    }
}

#[tokio::test]
async fn conditional_badges_retain_the_chart_type_and_skip_nulls() {
    for expr in [
        "IF(n=2,text_box(n),NULL)",
        "CASE WHEN n=2 THEN text_box(n) END",
        "COALESCE(NULL,IF(n=2,text_box(n),NULL))",
    ] {
        for n in [1, 2] {
            let c = chart(&format!(
                "FROM UNNEST([{n}]) AS n
                 |> SELECT layout(text_box('base'), item({expr},position=>'absolute')) AS chart"
            ))
            .await;
            let Some(proto::node::Node::Layout(p)) = &c.root().node else {
                panic!()
            };
            assert_eq!(p.children.len(), n, "{expr}");
        }
    }
}
