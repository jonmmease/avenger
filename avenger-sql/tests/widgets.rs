//! Widgets: `slider`, `range_slider`, `radio`, `checkboxes`, and `checkbox`, aggregates that
//! build the chart of a widget that writes a selection.

mod pass;

use arrow::{
    array::{Array, ArrayRef},
    util::display::array_value_to_string,
};
use avenger_chart::{
    proto::{self, node::Node, widget, widget_domain, widget_summary_domain},
    Chart,
};

/// The one chart of the column `chart` of `query`.
async fn chart(query: &str) -> Chart {
    let mut charts = pass::charts(query).await;
    assert_eq!(charts.len(), 1, "{query}: one chart");
    charts.remove(0)
}

/// The planning error of `query`, which the analysis accepts.
async fn planning_error(query: &str) -> String {
    let result = avenger_sql::sql(&pass::session(), query).await;
    let result = match result {
        Ok(frame) => frame.into_optimized_plan().map(|_| ()),
        Err(error) => Err(error),
    };
    result.expect_err("the query fails to plan").to_string()
}

/// The error of the run of `query`, which plans.
async fn run_error(query: &str) -> String {
    let frame = avenger_sql::sql(&pass::session(), query).await.unwrap();
    frame.collect().await.unwrap_err().to_string()
}

/// The widget of the leaf at the root of `chart`, which has no id of its own.
fn leaf(chart: &Chart) -> &proto::Widget {
    let Some(Node::Widget(leaf)) = &chart.root().node else {
        panic!("the root is a widget leaf, not {:?}", chart.root().node)
    };
    assert_eq!(leaf.id, "");
    leaf.widget.as_ref().expect("a widget")
}

/// The widgets of the plot at the root of `chart`.
fn plot_widgets(chart: &Chart) -> &[proto::Widget] {
    let Some(Node::Plot(plot)) = &chart.root().node else {
        panic!("the root is a plot, not {:?}", chart.root().node)
    };
    &plot.widgets
}

/// The domain of `widget`.
fn domain(widget: &proto::Widget) -> &widget_domain::Domain {
    let domain = match widget.kind.as_ref().expect("a kind") {
        widget::Kind::Slider(slider) => slider.domain.as_ref(),
        widget::Kind::RangeSlider(slider) => slider.domain.as_ref(),
        widget::Kind::Radio(radio) => radio.domain.as_ref(),
        widget::Kind::Checkboxes(checkboxes) => checkboxes.domain.as_ref(),
        other => panic!("a kind with a domain, not {other:?}"),
    };
    domain.and_then(|domain| domain.domain.as_ref()).unwrap()
}

/// The summary of the domain of `widget`, which fits it.
fn summary(widget: &proto::Widget) -> &proto::WidgetSummaryDomain {
    match domain(widget) {
        widget_domain::Domain::Summary(summary) => summary,
        other => panic!("a summary domain, not {other:?}"),
    }
}

/// The values of `values` as text.
fn texts(values: &ArrayRef) -> Vec<String> {
    (0..values.len())
        .map(|row| array_value_to_string(values, row).unwrap())
        .collect()
}

/// The values of the summary of the domain of `widget` in `chart`, as text.
fn summary_values(chart: &Chart, widget: &proto::Widget) -> Vec<String> {
    texts(&chart.list_elements(summary(widget).values.as_ref().unwrap()))
}

/// The explicit values of the domain of `widget` in `chart`, as text.
fn explicit_values(chart: &Chart, widget: &proto::Widget) -> Vec<String> {
    match domain(widget) {
        widget_domain::Domain::Explicit(values) => texts(&chart.list_elements(values)),
        other => panic!("an explicit domain, not {other:?}"),
    }
}

/// The selection and the column of the target of `widget`.
fn target(widget: &proto::Widget) -> (&str, &str) {
    let target = widget.selection_target().expect("a selection target");
    (&target.selection, &target.column)
}

#[tokio::test]
async fn a_slider_writes_its_selection_over_its_column() {
    let chart = chart(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE slider(f, body_mass_g, comparison => 'at_least', id => 'mass') AS chart",
    )
    .await;
    let widget = leaf(&chart);
    assert_eq!(widget.key, "mass");
    assert_eq!(target(widget), ("f", "body_mass_g"));
    let Some(widget::Kind::Slider(slider)) = &widget.kind else {
        panic!("a slider")
    };
    assert_eq!(slider.comparison, proto::SliderComparison::AtLeast as i32);
    assert!(slider.step.is_none() && slider.readout.is_none());
    // The domain fits the least and the greatest body mass, without the rows that have none.
    assert_eq!(summary_values(&chart, widget), ["2700.0", "6300.0"]);
    let fit = summary(widget);
    assert!(fit.zero.is_none() && fit.nice.is_none() && fit.pin.is_none());
    // The chart declares the script's selections, and holds no table.
    let selections: Vec<&str> = (chart.selections().iter())
        .map(|selection| selection.name.as_str())
        .collect();
    assert_eq!(selections, ["f"]);
    assert_eq!(
        chart.selections()[0].resolution,
        proto::SelectionResolution::Intersect as i32
    );
    assert!(chart.tables().is_empty());

    // An equal slider, the default, selects the bin of its step.
    let chart = self::chart(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE slider(
    f,
    body_mass_g,
    step => 100,
    readout => readout(format => '%.0f g', font_size => 11),
    title => 'Body mass',
    width => 240,
    orient => 'bottom',
    classes => ['filter', 'mass'],
   ) AS chart",
    )
    .await;
    let widget = leaf(&chart);
    let Some(widget::Kind::Slider(slider)) = &widget.kind else {
        panic!("a slider")
    };
    assert_eq!(slider.comparison, 0);
    assert_eq!(texts(chart.value(slider.step.as_ref().unwrap())), ["100"]);
    let readout = slider.readout.as_ref().unwrap();
    assert_eq!(readout.format, "%.0f g");
    assert_eq!(widget.title.as_ref().unwrap().text, "Body mass");
    assert_eq!(widget.width, Some(240.0));
    assert_eq!(widget.orient, proto::Side::Bottom as i32);
    assert_eq!(widget.classes, ["filter", "mass"]);
}

#[tokio::test]
async fn an_equal_slider_without_a_step_steps_by_the_values_of_its_column() {
    // The rows of the examples: a year of integers, an origin of strings, and a day of dates.
    const ROWS: &str = "FROM penguins
|> SELECT CAST(body_mass_g AS INT64) AS year, island AS origin, DATE '2020-03-01' AS day";
    let slider_of = |chart: &Chart| {
        let Some(widget::Kind::Slider(slider)) = &leaf(chart).kind else {
            panic!("a slider")
        };
        slider.clone()
    };
    // Over integers, the step is 1, so the slider selects the rows of one value.
    let chart = self::chart(&format!(
        "DECLARE f SELECTION;\n{ROWS}\n|> AGGREGATE slider(f, year) AS chart"
    ))
    .await;
    let slider = slider_of(&chart);
    assert_eq!(slider.comparison, 0);
    assert_eq!(texts(chart.value(slider.step.as_ref().unwrap())), ["1"]);
    assert_eq!(target(leaf(&chart)), ("f", "year"));
    assert_eq!(summary_values(&chart, leaf(&chart)), ["2700", "6300"]);

    // The fit options of a scale stand beside the step.
    let chart = self::chart(&format!(
        "DECLARE f SELECTION;\n{ROWS}\n|> AGGREGATE slider(f, year, nice => TRUE, zero => FALSE) \
         AS chart"
    ))
    .await;
    let fit = summary(leaf(&chart));
    assert_eq!(fit.zero, Some(false));
    assert_eq!(fit.nice, Some(widget_summary_domain::Nice::Enabled(true)));
    assert_eq!(
        texts(chart.value(slider_of(&chart).step.as_ref().unwrap())),
        ["1"]
    );

    // An explicit domain keeps the column, which the clause tests.
    let chart = self::chart(&format!(
        "DECLARE f SELECTION;\n{ROWS}\n|> AGGREGATE slider(f, year, domain => [1970, 1982]) AS \
         chart"
    ))
    .await;
    assert_eq!(target(leaf(&chart)), ("f", "year"));
    assert_eq!(explicit_values(&chart, leaf(&chart)), ["1970", "1982"]);
    assert_eq!(
        texts(chart.value(slider_of(&chart).step.as_ref().unwrap())),
        ["1"]
    );

    // The items of a check box list are the distinct values of its column.
    let chart = self::chart(&format!(
        "DECLARE f SELECTION;\n{ROWS}\n|> AGGREGATE checkboxes(f, origin) AS chart"
    ))
    .await;
    assert_eq!(target(leaf(&chart)), ("f", "origin"));
    assert_eq!(
        summary_values(&chart, leaf(&chart)),
        ["Biscoe", "Dream", "Torgersen"]
    );

    // Over dates, the step is a day.
    let chart = self::chart(&format!(
        "DECLARE f SELECTION;\n{ROWS}\n|> AGGREGATE slider(f, day) AS chart"
    ))
    .await;
    let step = chart
        .value(slider_of(&chart).step.as_ref().unwrap())
        .clone();
    assert_eq!(
        step.data_type(),
        &arrow::datatypes::DataType::Duration(arrow::datatypes::TimeUnit::Millisecond)
    );
    assert_eq!(
        step.as_any()
            .downcast_ref::<arrow::array::DurationMillisecondArray>()
            .unwrap()
            .value(0),
        86_400_000
    );

    // A given step and another comparison stay as the call gives them.
    let chart = self::chart(&format!(
        "DECLARE f SELECTION;\n{ROWS}\n|> AGGREGATE slider(f, year, comparison => 'at_most') AS \
         chart"
    ))
    .await;
    assert!(slider_of(&chart).step.is_none());
}

#[tokio::test]
async fn the_fit_options_of_a_slider_are_those_of_a_scale() {
    let chart = chart(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE range_slider(
    f,
    body_mass_g,
    zero => TRUE,
    nice => 5,
    pin => pin(7000, position => 'high'),
    domain_empty => [0, 1],
    step => 50,
    readout => '%.0f',
   ) AS chart",
    )
    .await;
    let widget = leaf(&chart);
    assert_eq!(widget.key, "range_slider_1");
    let Some(widget::Kind::RangeSlider(slider)) = &widget.kind else {
        panic!("a range slider")
    };
    assert_eq!(slider.readout.as_ref().unwrap().format, "%.0f");
    let fit = summary(widget);
    assert_eq!(fit.zero, Some(true));
    assert_eq!(fit.nice, Some(widget_summary_domain::Nice::NiceCount(5.0)));
    let pin = fit.pin.as_ref().unwrap();
    assert_eq!(pin.position, proto::PinPosition::High as i32);
    // The constants of the fit are values of the column's type.
    assert_eq!(texts(chart.value(pin.value.as_ref().unwrap())), ["7000.0"]);
    let empty = chart.list_elements(fit.domain_empty.as_ref().unwrap());
    assert_eq!(texts(&empty), ["0.0", "1.0"]);
    assert_eq!(summary_values(&chart, widget), ["2700.0", "6300.0"]);

    // `nice => TRUE` means what it means on a scale, and so does its constructor.
    for nice in ["TRUE", "nice(enabled => TRUE)"] {
        let chart = self::chart(&format!(
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE range_slider(f, body_mass_g, nice => {nice}) AS chart"
        ))
        .await;
        assert_eq!(
            summary(leaf(&chart)).nice,
            Some(widget_summary_domain::Nice::Enabled(true)),
            "{nice}"
        );
    }
}

#[tokio::test]
async fn an_explicit_domain_holds_constants() {
    let chart = chart(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE range_slider(f, body_mass_g, domain => [2000, 7000]) AS chart",
    )
    .await;
    // The integers of the list are numbers of the column's type.
    assert_eq!(explicit_values(&chart, leaf(&chart)), ["2000.0", "7000.0"]);

    // A summary of constants fits as the summary of the column does.
    let chart = self::chart(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE range_slider(
    f,
    body_mass_g,
    domain => domain(summary => [2500, 4000, 6500]),
    nice => TRUE,
   ) AS chart",
    )
    .await;
    let widget = leaf(&chart);
    assert_eq!(
        summary_values(&chart, widget),
        ["2500.0", "4000.0", "6500.0"]
    );
    assert_eq!(
        summary(widget).nice,
        Some(widget_summary_domain::Nice::Enabled(true))
    );

    // The items of an explicit domain keep their order.
    let chart = self::chart(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE checkboxes(f, species, domain => ['Gentoo', 'Adelie']) AS chart",
    )
    .await;
    assert_eq!(explicit_values(&chart, leaf(&chart)), ["Gentoo", "Adelie"]);
}

#[tokio::test]
async fn the_items_of_a_widget_are_the_distinct_values_of_its_column() {
    let chart = chart(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE radio(
    f,
    species,
    sort => 'descending',
    clear_label => 'All species',
    labels => labels(font_size => 12),
   ) AS chart",
    )
    .await;
    let widget = leaf(&chart);
    assert_eq!(widget.key, "radio_1");
    assert_eq!(target(widget), ("f", "species"));
    let Some(widget::Kind::Radio(radio)) = &widget.kind else {
        panic!("a radio group")
    };
    assert_eq!(radio.clear_label, "All species");
    assert_eq!(radio.labels.as_ref().unwrap().font_size, Some(12.0));
    assert_eq!(
        summary(widget).sort,
        Some(widget_summary_domain::Sort::Direction(
            proto::CategorySort::Descending as i32
        ))
    );
    assert_eq!(
        summary_values(&chart, widget),
        ["Adelie", "Chinstrap", "Gentoo"]
    );

    // A list of the items that come first is the preferred order, and the rows without a value
    // give no item.
    let chart = self::chart(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE checkboxes(f, sex, sort => ['MALE'], id => 'sexes') AS chart",
    )
    .await;
    let widget = leaf(&chart);
    assert_eq!(widget.key, "sexes");
    assert!(matches!(widget.kind, Some(widget::Kind::Checkboxes(_))));
    let Some(widget_summary_domain::Sort::Preferred(preferred)) = &summary(widget).sort else {
        panic!("a preferred order")
    };
    assert_eq!(texts(&chart.list_elements(preferred)), ["MALE"]);
    assert_eq!(summary_values(&chart, widget), ["FEMALE", "MALE"]);
}

#[tokio::test]
async fn a_check_box_selects_its_value() {
    let chart = chart(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE checkbox(f, island, value => 'Dream', title => 'Dream only') AS chart",
    )
    .await;
    let widget = leaf(&chart);
    assert_eq!(widget.key, "checkbox_1");
    assert_eq!(target(widget), ("f", "island"));
    assert_eq!(widget.title.as_ref().unwrap().text, "Dream only");
    let Some(widget::Kind::Checkbox(checkbox)) = &widget.kind else {
        panic!("a check box")
    };
    assert_eq!(
        texts(chart.value(checkbox.value.as_ref().unwrap())),
        ["Dream"]
    );
}

#[tokio::test]
async fn a_widget_of_an_expression_names_its_selection_field() {
    let chart = chart(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE range_slider(f, body_mass_g / 1000, selection_field => 'kg') AS chart",
    )
    .await;
    let widget = leaf(&chart);
    assert_eq!(target(widget), ("f", "kg"));
    assert_eq!(summary_values(&chart, widget), ["2.7", "6.3"]);
    // A selection field renames a column too.
    let chart = self::chart(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE checkboxes(f, species, selection_field => 'kind') AS chart",
    )
    .await;
    assert_eq!(target(leaf(&chart)), ("f", "kind"));
}

#[tokio::test]
async fn a_widget_of_each_group_fits_the_rows_of_its_group() {
    let charts = pass::charts(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE range_slider(f, body_mass_g, id => 'mass') AS chart GROUP BY species
|> ORDER BY species",
    )
    .await;
    let extents: Vec<Vec<String>> = (charts.iter())
        .map(|chart| summary_values(chart, leaf(chart)))
        .collect();
    assert_eq!(
        extents,
        [
            ["2850.0", "4775.0"],
            ["2700.0", "4800.0"],
            ["3950.0", "6300.0"],
        ]
    );
    // A widget over no rows has an empty summary.
    let chart = chart(
        "DECLARE f SELECTION;
FROM penguins
|> WHERE body_mass_g < 0
|> AGGREGATE range_slider(f, body_mass_g) AS chart",
    )
    .await;
    assert!(summary_values(&chart, leaf(&chart)).is_empty());
}

#[tokio::test]
async fn generated_ids_count_the_marks_and_the_widgets_of_the_script() {
    // A mark with a select tool, a widget, a widget with an id, which takes no number, and a
    // widget.
    let text = "DECLARE f SELECTION;
CREATE TEMP TABLE a AS (
  FROM penguins
  |> AGGREGATE mark_symbol(
      x => bill_length_mm,
      y => bill_depth_mm,
      tools => [select(f)],
     ) AS chart
);
CREATE TEMP TABLE b AS (
  FROM penguins |> AGGREGATE range_slider(f, body_mass_g) AS chart
);
CREATE TEMP TABLE c AS (
  FROM penguins |> AGGREGATE checkboxes(f, species, id => 'kinds') AS chart
);
FROM penguins |> AGGREGATE radio(f, island) AS chart";
    let radio = chart(text).await;
    assert_eq!(leaf(&radio).key, "radio_3");
    let slider = chart(&format!("{text};\nFROM b")).await;
    assert_eq!(leaf(&slider).key, "range_slider_2");
    let symbols = chart(&format!("{text};\nFROM a")).await;
    let Some(Node::Plot(plot)) = &symbols.root().node else {
        panic!("a plot")
    };
    let Some(proto::plot::Coord::Cartesian(cartesian)) = &plot.coord else {
        panic!("a cartesian plot")
    };
    assert_eq!(cartesian.layers[0].id, "mark_symbol_1");
    // The generated id of a widget is an id that `exclude` names.
    let analysis = pass::analysis(&format!(
        "{text};\nFROM penguins |> WHERE selected(f, exclude => ['radio_3', 'kinds'])"
    ));
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
}

/// A layer of a mark whose channels aggregate, between two widgets.
const LIFTED: &str = "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE layer(
    range_slider(f, body_mass_g),
    mark_bar(x => species, y => COUNT(*)),
    checkboxes(f, island),
   ) AS chart";

#[tokio::test]
async fn layer_moves_a_widget_into_its_plot() {
    let mark = "mark_symbol(x => bill_length_mm, y => bill_depth_mm)";
    let slider = "range_slider(f, body_mass_g, domain => [2000, 7000], id => 'mass')";
    for (first, second) in [(mark, slider), (slider, mark)] {
        let chart = chart(&format!(
            "DECLARE f SELECTION;
FROM penguins
|> WHERE f
|> AGGREGATE layer({first}, {second}) AS chart"
        ))
        .await;
        let widgets = plot_widgets(&chart);
        assert_eq!(widgets.len(), 1);
        assert_eq!(widgets[0].key, "mass");
        assert_eq!(target(&widgets[0]), ("f", "body_mass_g"));
        assert_eq!(explicit_values(&chart, &widgets[0]), ["2000.0", "7000.0"]);
        assert_eq!(chart.selections().len(), 1);
    }
    // A mark whose channels aggregate plans as a branch, beside the widgets of its layer, which
    // summarize the rows of the operator's input.
    let chart = chart(LIFTED).await;
    let widgets = plot_widgets(&chart);
    let keys: Vec<&str> = widgets.iter().map(|widget| widget.key.as_str()).collect();
    assert_eq!(keys, ["range_slider_1", "checkboxes_2"]);
    assert_eq!(summary_values(&chart, &widgets[0]), ["2700.0", "6300.0"]);
    assert_eq!(
        summary_values(&chart, &widgets[1]),
        ["Biscoe", "Dream", "Torgersen"]
    );
    // The script that the branch plans holds the widgets as items of its `AGGREGATE`, and builds
    // the same widgets.
    let lifted = avenger_sql::lift(&pass::session(), LIFTED).await.unwrap();
    assert!(
        lifted.text.contains(
            "|> AGGREGATE range_slider(f, body_mass_g) AS __item_0_0, checkboxes(f, island) AS \
             __item_0_1"
        ),
        "{}",
        lifted.text
    );
    let staged = self::chart(&lifted.text).await;
    assert_eq!(plot_widgets(&staged), widgets);
    // The aggregate of the layers of a group moves the widgets too.
    let chart = self::chart(&format!(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE {mark} AS marks, {slider} AS mass
|> UNPIVOT (chart FOR part IN (marks, mass))
|> AGGREGATE layer_agg(chart ORDER BY part DESC) AS chart"
    ))
    .await;
    assert_eq!(plot_widgets(&chart).len(), 1);
}

#[tokio::test]
async fn a_layer_of_widgets_alone_has_no_plot() {
    let text = "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE layer(range_slider(f, body_mass_g), checkboxes(f, species)) AS chart";
    let errors = pass::errors(text);
    assert!(
        errors.iter().any(|(message, at)| message
            .contains("its charts are only widgets, so no plot holds them")
            && at == "layer(range_slider(f, body_mass_g), checkboxes(f, species))"),
        "{errors:?}"
    );
    // The aggregate of charts that are only widgets fails where it composes them.
    let error = run_error(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE range_slider(f, body_mass_g) AS chart GROUP BY species
|> AGGREGATE layer_agg(chart) AS chart",
    )
    .await;
    assert!(
        error.contains("its charts are only widgets, so no plot holds them"),
        "{error}"
    );
    // A plot holds one copy of a widget.
    let error = run_error(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE layer(
    mark_symbol(x => bill_length_mm, y => bill_depth_mm),
    range_slider(f, body_mass_g, id => 'mass'),
    range_slider(f, body_mass_g, id => 'mass'),
   ) AS chart",
    )
    .await;
    assert!(
        error.contains("layer() holds two copies of the widget `mass`"),
        "{error}"
    );
    // A widget does not join a concat through a layer.
    let error = run_error(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE layer(
    hconcat(mark_symbol(x => bill_length_mm, y => bill_depth_mm)),
    range_slider(f, body_mass_g),
   ) AS chart",
    )
    .await;
    assert!(error.contains("has a concat at its root"), "{error}");
}

#[tokio::test]
async fn a_concat_places_each_widget_in_a_cell() {
    let chart = chart(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE vconcat(
    range_slider(f, body_mass_g, id => 'mass'),
    checkboxes(f, species, id => 'kinds'),
   ) AS chart",
    )
    .await;
    let Some(Node::Concat(concat)) = &chart.root().node else {
        panic!("a concat")
    };
    assert_eq!(concat.direction, proto::Direction::Column as i32);
    let keys: Vec<&str> = (concat.children.iter())
        .map(|child| match &child.node {
            Some(Node::Widget(leaf)) => leaf.widget.as_ref().unwrap().key.as_str(),
            other => panic!("a widget leaf, not {other:?}"),
        })
        .collect();
    assert_eq!(keys, ["mass", "kinds"]);
    assert_eq!(chart.resolve().widgets.len(), 2);

    // A widget stands beside a plot, and the aggregate of a concat places the widgets of a group.
    let chart = self::chart(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE hconcat(
    checkboxes(f, species),
    mark_symbol(x => bill_length_mm, y => bill_depth_mm),
   ) AS chart",
    )
    .await;
    let Some(Node::Concat(concat)) = &chart.root().node else {
        panic!("a concat")
    };
    assert!(matches!(concat.children[0].node, Some(Node::Widget(_))));
    assert!(matches!(concat.children[1].node, Some(Node::Plot(_))));
    let chart = self::chart(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE checkboxes(f, island, id => 'islands') AS chart GROUP BY species
|> AGGREGATE vconcat_agg(chart ORDER BY species) AS chart",
    )
    .await;
    let Some(Node::Concat(concat)) = &chart.root().node else {
        panic!("a concat")
    };
    assert_eq!(concat.children.len(), 3);
    // The leaves of one key are copies of one widget, whose summaries the chart holds.
    assert_eq!(chart.resolve().widgets.len(), 1);
    assert_eq!(chart.resolve().widgets[0].members.len(), 3);
}

#[tokio::test]
async fn calls_of_one_id_are_copies_of_one_widget() {
    // A widget in a panel and again in the guide area of a plot.
    let chart = chart(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE hconcat(
    range_slider(f, body_mass_g, domain => [2000, 7000], id => 'mass'),
    layer(
        mark_symbol(x => bill_length_mm, y => bill_depth_mm),
        range_slider(f, body_mass_g, domain => [2000, 7000], id => 'mass'),
    ),
   ) AS chart",
    )
    .await;
    let groups = &chart.resolve().widgets;
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].key, "mass");
    assert_eq!(groups[0].members.len(), 2);
    // Copies agree, by the rule of the format.
    let error = run_error(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE vconcat(
    range_slider(f, body_mass_g, domain => [2000, 7000], id => 'mass'),
    range_slider(f, body_mass_g, domain => [0, 7000], id => 'mass'),
   ) AS chart",
    )
    .await;
    assert!(error.contains("mass"), "{error}");
}

#[tokio::test]
async fn a_facet_of_widgets_is_an_error() {
    let error = run_error(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE checkboxes(f, island) AS chart GROUP BY species
|> AGGREGATE facet_column(chart, species) AS chart",
    )
    .await;
    assert!(
        error.contains("facet_column() lays out the plots of the values of its key")
            && error.contains("is a widget, which is no facet"),
        "{error}"
    );
}

#[test]
fn the_errors_of_a_widget_call_are_at_their_arguments() {
    let cases = [
        // The target is a selection that the script declares.
        (
            "FROM penguins |> AGGREGATE checkboxes(species, island) AS chart",
            "a widget takes a selection as its target, by the name of its declaration, as \
             `checkboxes(f, ...)` after `DECLARE f SELECTION`",
            "species",
        ),
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE checkboxes(f = TRUE, island) AS chart",
            "a widget takes a selection as its target",
            "f = TRUE",
        ),
        (
            "DECLARE n INT64 DEFAULT 20;
FROM penguins |> AGGREGATE slider(n, body_mass_g, step => 5) AS chart",
            "a widget takes a selection as its target, and `n` is a variable",
            "n",
        ),
        // The column.
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE checkboxes(f) AS chart",
            "checkboxes takes the column that its clause tests after its selection",
            "checkboxes",
        ),
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE range_slider(f, body_mass_g / 1000) AS chart",
            "name the column that the rows of the selection's reads hold with `selection_field`",
            "body_mass_g / 1000",
        ),
        // The domain of a slider.
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE range_slider(f, species) AS chart",
            "range_slider runs over numbers, dates, or timestamps, and its column is a STRING",
            "species",
        ),
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE range_slider(f, body_mass_g, domain => ['a', 'b']) AS chart",
            "the domain of range_slider holds its two ends, which are numbers, dates, or \
             timestamps, not STRING values",
            "domain => ['a', 'b']",
        ),
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE range_slider(f, body_mass_g, domain => [0, 9], nice => TRUE) AS chart",
            "`nice` fits a domain to values, and `domain` gives range_slider an explicit domain",
            "nice => TRUE",
        ),
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE slider(f, body_mass_g) AS chart",
            "slider over a column that holds neither integers nor dates takes a `step`, as \
             `step => 0.5`, or another `comparison`",
            "body_mass_g",
        ),
        (
            "DECLARE f SELECTION;
FROM penguins
|> EXTEND DATE '2020-03-01' AS day
|> AGGREGATE range_slider(f, day, nice => TRUE) AS chart",
            "`nice` fits a domain of numbers, and the column of range_slider is a DATE",
            "nice => TRUE",
        ),
        // An option of another kind.
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE range_slider(f, body_mass_g, comparison => 'at_least') AS chart",
            "range_slider has no parameter named `comparison`, which is an option of `slider`",
            "comparison => 'at_least'",
        ),
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE radio(f, species, value => 'Adelie') AS chart",
            "radio has no parameter named `value`, which is an option of `checkbox`",
            "value => 'Adelie'",
        ),
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE range_slider(f, body_mass_g, sort => 'ascending') AS chart",
            "range_slider has no parameter named `sort`, which is an option of `radio` and \
             `checkboxes`",
            "sort => 'ascending'",
        ),
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE checkbox(f, island, domain => ['Dream']) AS chart",
            "checkbox has no parameter named `domain`",
            "domain => ['Dream']",
        ),
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE checkbox(f, island) AS chart",
            "checkbox takes `value`",
            "checkbox",
        ),
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE checkboxes(f, island, throttle => 20) AS chart",
            "checkboxes has no parameter named `throttle`",
            "throttle => 20",
        ),
        // The pattern of a readout formats the values of the column.
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE range_slider(f, body_mass_g, readout => '%Y-%m') AS chart",
            "`%Y` is not a conversion of a number",
            "'%Y-%m'",
        ),
        // An option is a constant.
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE checkboxes(f, island, domain => [species]) AS chart",
            "`domain` of checkboxes takes a constant, and its value reads the rows",
            "domain => [species]",
        ),
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE checkboxes(f, island, title => species) AS chart",
            "`title` of checkboxes takes a constant, and its value reads the rows",
            "title => species",
        ),
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE slider(f, body_mass_g, comparison => 'near') AS chart",
            "`comparison` takes one of 'equal', 'at_least', 'at_most'",
            "comparison => 'near'",
        ),
    ];
    for (text, message, at) in cases {
        let errors = pass::errors(text);
        assert!(
            (errors.iter()).any(|(found, range)| found.contains(message) && range == at),
            "{text}: {errors:?}"
        );
    }
}

#[tokio::test]
async fn the_errors_of_folded_options_are_planning_errors() {
    let cases = [
        (
            "range_slider(f, body_mass_g, domain => [7000, 2000])",
            "range_slider(): `domain`: a slider's explicit ends are in ascending order",
        ),
        (
            "range_slider(f, body_mass_g, domain => \
             domain(selection => selection(selection => 'f', channel => 'x')))",
            "range_slider(): `domain` takes a list of values or `domain(summary => ...)` in \
             range_slider(), not the values of a selection",
        ),
        (
            "range_slider(f, body_mass_g, domain => domain([0, 9]), zero => TRUE)",
            "range_slider(): `zero` fits a domain to values, and `domain` gives range_slider() an \
             explicit domain",
        ),
        (
            "range_slider(f, body_mass_g, step => INTERVAL 1 MONTH)",
            "range_slider(): `step` takes an interval of days and smaller units",
        ),
        (
            "checkboxes(f, species, domain => [1, 2])",
            "checkboxes(): `domain` holds values of type Int64, and the widget's column holds",
        ),
        (
            "checkbox(f, body_mass_g, value => 'heavy')",
            "checkbox(): `value` holds values of type",
        ),
    ];
    for (call, message) in cases {
        let error = planning_error(&format!(
            "DECLARE f SELECTION;\nFROM penguins |> AGGREGATE {call} AS chart"
        ))
        .await;
        assert!(error.contains(message), "{call}: {error}");
    }
}
