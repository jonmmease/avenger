//! Widgets: `slider`, `range_slider`, `radio`, `checkboxes`, and `checkbox`, aggregates that
//! build the chart of a widget that writes a selection or sets a variable.

use pass::common::mounted;
mod pass;

use arrow::{
    array::{Array, ArrayRef},
    util::display::array_value_to_string,
};
use avenger_chart::{
    proto::{self, node::Node, widget, widget_domain, widget_summary_domain},
    Chart,
};

const IMPORTS: &str = "IMPORT MODULE avenger.controls.*;\nIMPORT MODULE avenger.tools.*;\n";

fn with_imports(query: &str) -> String {
    use avenger_sql_syntax::ast::{self, AstNode};
    if query.contains("IMPORT MODULE") {
        return query.to_string();
    }
    let parse = avenger_sql_syntax::parse(query);
    let mut last_decl = None;
    for stmt in parse.syntax().children().filter_map(ast::Stmt::cast) {
        if let ast::Stmt::DeclareStmt(decl) = stmt {
            last_decl = Some(decl.syntax().clone());
        } else {
            break;
        }
    }
    let Some(decl) = last_decl else {
        return format!("{IMPORTS}{query}");
    };
    let mut end: usize = decl.text_range().end().into();
    let mut cursor = decl.next_sibling_or_token();
    while let Some(elem) = cursor {
        match elem.kind() {
            avenger_sql_syntax::SyntaxKind::WHITESPACE
            | avenger_sql_syntax::SyntaxKind::COMMENT => cursor = elem.next_sibling_or_token(),
            avenger_sql_syntax::SyntaxKind::SEMICOLON => {
                end = elem.text_range().end().into();
                break;
            }
            _ => break,
        }
    }
    format!("{}\n{IMPORTS}{}", &query[..end], &query[end..])
}

/// The one chart of the column `chart` of `query`.
async fn chart(query: &str) -> Chart {
    let mut charts = pass::charts(&with_imports(query)).await;
    assert_eq!(charts.len(), 1, "{query}: one chart");
    charts.remove(0)
}

/// The planning error of `query`, which the analysis accepts.
async fn planning_error(query: &str) -> String {
    let query = with_imports(query);
    let result = mounted::sql(&pass::session(), &query).await;
    let result = match result {
        Ok(frame) => frame.into_optimized_plan().map(|_| ()),
        Err(error) => Err(error),
    };
    result.expect_err("the query fails to plan").to_string()
}

/// The error of the run of `query`, which plans.
async fn run_error(query: &str) -> String {
    let query = with_imports(query);
    let frame = mounted::sql(&pass::session(), &query).await.unwrap();
    frame.collect().await.unwrap_err().to_string()
}

/// The widget of the leaf at the root of `chart`.
fn leaf(chart: &Chart) -> &proto::Widget {
    let Some(Node::Widget(leaf)) = &chart.root().node else {
        panic!("the root is a widget leaf, not {:?}", chart.root().node)
    };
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
|> AGGREGATE slider(&f, body_mass_g, comparison => 'at_least', id => 'mass') AS chart",
    )
    .await;
    let widget = leaf(&chart);
    assert_eq!(widget.id, "mass");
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
    &f,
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
        "DECLARE f SELECTION;\n{ROWS}\n|> AGGREGATE slider(&f, year) AS chart"
    ))
    .await;
    let slider = slider_of(&chart);
    assert_eq!(slider.comparison, 0);
    assert_eq!(texts(chart.value(slider.step.as_ref().unwrap())), ["1"]);
    assert_eq!(target(leaf(&chart)), ("f", "year"));
    assert_eq!(summary_values(&chart, leaf(&chart)), ["2700", "6300"]);

    // The fit options of a scale stand beside the step.
    let chart = self::chart(&format!(
        "DECLARE f SELECTION;\n{ROWS}\n|> AGGREGATE slider(&f, year, nice => TRUE, zero => FALSE) \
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
        "DECLARE f SELECTION;\n{ROWS}\n|> AGGREGATE slider(&f, year, domain => [1970, 1982]) AS \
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
        "DECLARE f SELECTION;\n{ROWS}\n|> AGGREGATE checkboxes(&f, origin) AS chart"
    ))
    .await;
    assert_eq!(target(leaf(&chart)), ("f", "origin"));
    assert_eq!(
        summary_values(&chart, leaf(&chart)),
        ["Biscoe", "Dream", "Torgersen"]
    );

    // Over dates, the step is a day.
    let chart = self::chart(&format!(
        "DECLARE f SELECTION;\n{ROWS}\n|> AGGREGATE slider(&f, day) AS chart"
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

    let supplied = self::chart(&format!("DECLARE f SELECTION;\n{ROWS}\n|> AGGREGATE slider(&f, day, step => INTERVAL 48 HOUR) AS chart")).await;
    let step = supplied.value(slider_of(&supplied).step.as_ref().unwrap());
    assert_eq!(
        step.as_any()
            .downcast_ref::<arrow::array::DurationMillisecondArray>()
            .unwrap()
            .value(0),
        172_800_000
    );

    // A given step and another comparison stay as the call gives them.
    let chart = self::chart(&format!(
        "DECLARE f SELECTION;\n{ROWS}\n|> AGGREGATE slider(&f, year, comparison => 'at_most') AS \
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
    &f,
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
    assert_eq!(widget.id, "range_slider_1");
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
FROM penguins |> AGGREGATE range_slider(&f, body_mass_g, nice => {nice}) AS chart"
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
|> AGGREGATE range_slider(&f, body_mass_g, domain => [2000, 7000]) AS chart",
    )
    .await;
    // The integers of the list are numbers of the column's type.
    assert_eq!(explicit_values(&chart, leaf(&chart)), ["2000.0", "7000.0"]);

    // A summary of constants fits as the summary of the column does.
    let chart = self::chart(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE range_slider(
    &f,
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
|> AGGREGATE checkboxes(&f, species, domain => ['Gentoo', 'Adelie']) AS chart",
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
    &f,
    species,
    sort => 'descending',
    clear_label => 'All species',
    labels => labels(font_size => 12),
   ) AS chart",
    )
    .await;
    let widget = leaf(&chart);
    assert_eq!(widget.id, "radio_1");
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
|> AGGREGATE checkboxes(&f, sex, sort => ['MALE'], id => 'sexes') AS chart",
    )
    .await;
    let widget = leaf(&chart);
    assert_eq!(widget.id, "sexes");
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
|> AGGREGATE checkbox(&f, island, value => 'Dream', title => 'Dream only') AS chart",
    )
    .await;
    let widget = leaf(&chart);
    assert_eq!(widget.id, "checkbox_1");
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
|> AGGREGATE range_slider(&f, body_mass_g / 1000, selection_field => 'kg') AS chart",
    )
    .await;
    let widget = leaf(&chart);
    assert_eq!(target(widget), ("f", "kg"));
    assert_eq!(summary_values(&chart, widget), ["2.7", "6.3"]);
    // A selection field renames a column too.
    let chart = self::chart(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE checkboxes(&f, species, selection_field => 'kind') AS chart",
    )
    .await;
    assert_eq!(target(leaf(&chart)), ("f", "kind"));
}

#[tokio::test]
async fn a_widget_of_each_group_fits_the_rows_of_its_group() {
    let charts = pass::charts(&with_imports(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE range_slider(&f, body_mass_g, id => 'mass') AS chart GROUP BY species
|> ORDER BY species",
    ))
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
|> AGGREGATE range_slider(&f, body_mass_g) AS chart",
    )
    .await;
    assert!(summary_values(&chart, leaf(&chart)).is_empty());
}

#[tokio::test]
async fn generated_ids_count_the_marks_and_the_widgets_of_the_script() {
    // A mark with a select tool, a widget, a widget with an id, which takes no number, and a
    // widget.
    let text = "DECLARE f SELECTION;
CREATE TABLE a AS (
  FROM penguins
  |> AGGREGATE mark_symbol(
      x => bill_length_mm,
      y => bill_depth_mm,
      tools => [select(&f)],
     ) AS chart
);
CREATE TABLE b AS (
  FROM penguins |> AGGREGATE range_slider(&f, body_mass_g) AS chart
);
CREATE TABLE c AS (
  FROM penguins |> AGGREGATE checkboxes(&f, species, id => 'kinds') AS chart
);
FROM penguins |> AGGREGATE radio(&f, island) AS chart";
    let radio = chart(text).await;
    assert_eq!(leaf(&radio).id, "radio_3");
    let slider = chart(&format!("{text};\nFROM b")).await;
    assert_eq!(leaf(&slider).id, "range_slider_2");
    let symbols = chart(&format!("{text};\nFROM a")).await;
    let Some(Node::Plot(plot)) = &symbols.root().node else {
        panic!("a plot")
    };
    let Some(proto::plot::Coord::Cartesian(cartesian)) = &plot.coord else {
        panic!("a cartesian plot")
    };
    assert_eq!(cartesian.layers[0].id, "mark_symbol_1");
    // The generated id of a widget is an id that `exclude` names.
    let analysis = pass::analysis(&with_imports(&format!(
        "{text};\nFROM penguins |> WHERE selected(f, exclude => ['radio_3', 'kinds'])"
    )));
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
}

/// A mark whose channels aggregate, with two widgets attached as controls.
const LIFTED: &str = "DECLARE f SELECTION;
IMPORT MODULE avenger.controls.*;
FROM penguins
|> AGGREGATE layer(
    mark_bar(x => species, y => COUNT(*)),
    controls => [
        range_slider(&f, body_mass_g),
        checkboxes(&f, island),
    ],
   ) AS chart";

#[tokio::test]
async fn layer_moves_a_widget_into_its_plot() {
    let mark = "mark_symbol(x => bill_length_mm, y => bill_depth_mm)";
    let slider = "range_slider(&f, body_mass_g, domain => [2000, 7000], id => 'mass')";
    for query in [
        format!(
            "DECLARE f SELECTION;
FROM penguins
|> WHERE f
|> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm, controls => [{slider}]) AS chart"
        ),
        format!(
            "DECLARE f SELECTION;
FROM penguins
|> WHERE f
|> AGGREGATE layer({mark}, controls => [{slider}]) AS chart"
        ),
    ] {
        let chart = chart(&query).await;
        let widgets = plot_widgets(&chart);
        assert_eq!(widgets.len(), 1);
        assert_eq!(widgets[0].id, "mass");
        assert_eq!(target(&widgets[0]), ("f", "body_mass_g"));
        assert_eq!(explicit_values(&chart, &widgets[0]), ["2000.0", "7000.0"]);
        assert_eq!(chart.selections().len(), 1);
    }
    // A mark whose channels aggregate plans as a branch, beside the widgets of its controls, which
    // summarize the rows of the operator's input.
    let chart = chart(LIFTED).await;
    let widgets = plot_widgets(&chart);
    let keys: Vec<&str> = widgets.iter().map(|widget| widget.id.as_str()).collect();
    assert_eq!(keys, ["range_slider_1", "checkboxes_2"]);
    assert_eq!(summary_values(&chart, &widgets[0]), ["2700.0", "6300.0"]);
    assert_eq!(
        summary_values(&chart, &widgets[1]),
        ["Biscoe", "Dream", "Torgersen"]
    );
    // Also works when `controls => [...]` is written directly on a lifted mark, including lift().
    let lifted_on_mark_sql = "DECLARE f SELECTION;
IMPORT MODULE avenger.controls.*;
FROM penguins
|> AGGREGATE mark_bar(
    x => species,
    y => COUNT(*),
    controls => [
        range_slider(&f, body_mass_g),
        checkboxes(&f, island),
    ],
   ) AS chart";
    let lifted_on_mark = self::chart(lifted_on_mark_sql).await;
    assert_eq!(plot_widgets(&lifted_on_mark), widgets);
    let lifted_on_mark_printed = mounted::lift(&pass::session(), lifted_on_mark_sql)
        .await
        .unwrap();
    let reprinted = self::chart(&lifted_on_mark_printed.text).await;
    assert_eq!(plot_widgets(&reprinted), widgets);
    // The script that the branch plans holds the widgets as items of its `AGGREGATE`, and builds
    // the same widgets.
    let lifted = mounted::lift(&pass::session(), LIFTED).await.unwrap();
    assert!(
        lifted.text.contains(
            "|> AGGREGATE range_slider(&f, body_mass_g) AS __item_0_0, checkboxes(&f, island) AS \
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
IMPORT MODULE avenger.controls.*;
FROM penguins
|> AGGREGATE layer(range_slider(&f, body_mass_g), checkboxes(&f, species)) AS chart";
    let errors = pass::errors(text);
    assert_eq!(
        errors,
        [
            (
                "`range_slider(...)` is a control, not a layer of a plot, so it does not go as a positional argument of `layer`".to_string(),
                "range_slider(&f, body_mass_g)".to_string(),
            ),
            (
                "`checkboxes(...)` is a control, not a layer of a plot, so it does not go as a positional argument of `layer`".to_string(),
                "checkboxes(&f, species)".to_string(),
            ),
        ]
    );
    let text = "DECLARE f SELECTION;
IMPORT MODULE avenger.controls.*;
FROM penguins
|> AGGREGATE layer(controls => [range_slider(&f, body_mass_g), checkboxes(&f, species)]) AS chart";
    let errors = pass::errors(text);
    assert!(
        errors.iter().any(|(message, at)| message
            .contains("a `layer` with only `tools` or `controls` has no plot that holds them")
            && at == "layer(controls => [range_slider(&f, body_mass_g), checkboxes(&f, species)])"),
        "{errors:?}"
    );
    // Duplicate `controls => [...]` is rejected.
    let dup = "DECLARE f SELECTION;
IMPORT MODULE avenger.controls.*;
FROM penguins
|> AGGREGATE mark_symbol(
    x => bill_length_mm,
    y => bill_depth_mm,
    controls => [range_slider(&f, body_mass_g, id => 'a')],
    controls => [checkboxes(&f, species, id => 'b')],
   ) AS chart";
    let errors = pass::errors(dup);
    assert!(
        errors
            .iter()
            .any(|(message, _)| message.contains("Duplicate named argument: controls")),
        "{errors:?}"
    );
    // The aggregate of charts that are only widgets fails where it composes them.
    let error = run_error(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE range_slider(&f, body_mass_g) AS chart GROUP BY species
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
|> AGGREGATE mark_symbol(
    x => bill_length_mm,
    y => bill_depth_mm,
    controls => [
        range_slider(&f, body_mass_g, id => 'mass'),
        range_slider(&f, body_mass_g, id => 'mass'),
    ],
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
    controls => [range_slider(&f, body_mass_g)],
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
    range_slider(&f, body_mass_g, id => 'mass'),
    checkboxes(&f, species, id => 'kinds'),
   ) AS chart",
    )
    .await;
    let Some(Node::Concat(concat)) = &chart.root().node else {
        panic!("a concat")
    };
    assert_eq!(concat.direction, proto::Direction::Column as i32);
    let keys: Vec<&str> = (concat.children.iter())
        .map(|child| match &child.node {
            Some(Node::Widget(leaf)) => leaf.widget.as_ref().unwrap().id.as_str(),
            other => panic!("a widget leaf, not {other:?}"),
        })
        .collect();
    assert_eq!(keys, ["mass", "kinds"]);
    assert_eq!(chart.resolve().widgets.len(), 2);

    // A widget stands beside a plot.
    let chart = self::chart(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE hconcat(
    checkboxes(&f, species),
    mark_symbol(x => bill_length_mm, y => bill_depth_mm),
   ) AS chart",
    )
    .await;
    let Some(Node::Concat(concat)) = &chart.root().node else {
        panic!("a concat")
    };
    assert!(matches!(concat.children[0].node, Some(Node::Widget(_))));
    assert!(matches!(concat.children[1].node, Some(Node::Plot(_))));
}

/// A widget draws in one place of its chart. The calls of one `id` on the plots of a facet or of
/// a concat are one widget, and a call in a cell of its own stands alone: one `id` in a cell and
/// again in a plot, or in the cells of the charts of several groups, is the chart's error.
#[tokio::test]
async fn a_widget_draws_in_one_place_of_its_chart() {
    let twice = "a widget draws in one place of its chart";
    // A widget in a panel and again in the guide area of a plot.
    let error = run_error(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE hconcat(
    range_slider(&f, body_mass_g, domain => [2000, 7000], id => 'mass'),
    mark_symbol(
        x => bill_length_mm,
        y => bill_depth_mm,
        controls => [range_slider(&f, body_mass_g, domain => [2000, 7000], id => 'mass')],
    ),
   ) AS chart",
    )
    .await;
    assert!(
        error.contains("hconcat()") && error.contains("the widget `mass`") && error.contains(twice),
        "{error}"
    );
    // The charts of the groups each hold the widget in a cell.
    let error = run_error(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE checkboxes(&f, island, id => 'islands') AS chart GROUP BY species
|> AGGREGATE vconcat_agg(chart ORDER BY species) AS chart",
    )
    .await;
    assert!(
        error.contains("vconcat_agg()")
            && error.contains("the widget `islands`")
            && error.contains(twice),
        "{error}"
    );
    // The plots of two layers hold one widget together, and their copies agree.
    let pair = |second: &str| {
        format!(
            "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE hconcat(
    mark_symbol(
        x => bill_length_mm,
        y => bill_depth_mm,
        controls => [range_slider(&f, body_mass_g, domain => [2000, 7000], id => 'mass')],
    ),
    mark_symbol(
        x => bill_length_mm,
        y => flipper_length_mm,
        controls => [range_slider(&f, body_mass_g, domain => {second}, id => 'mass')],
    ),
   ) AS chart"
        )
    };
    let chart = chart(&pair("[2000, 7000]")).await;
    let groups = &chart.resolve().widgets;
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].id, "mass");
    assert_eq!(groups[0].members.len(), 2);
    let error = run_error(&pair("[0, 7000]")).await;
    assert!(error.contains("mass"), "{error}");
}

#[tokio::test]
async fn a_facet_of_widgets_is_an_error() {
    let error = run_error(
        "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE checkboxes(&f, island) AS chart GROUP BY species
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
        // The target is a selection or a variable that the script declares.
        (
            "FROM penguins |> AGGREGATE checkboxes(&species, island) AS chart",
            "a widget takes a selection or a variable as its target, by the name of its \
             declaration, as `checkboxes(&f, ...)` after `DECLARE f SELECTION`, or \
             `checkboxes(&v, ...)` after `DECLARE v INT64 DEFAULT 0`",
            "species",
        ),
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE checkboxes(&f = TRUE, island) AS chart",
            "a widget takes a selection or a variable as its target",
            "f = TRUE",
        ),
        // The column.
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE checkboxes(&f) AS chart",
            "checkboxes takes the column that its clause tests after its selection",
            "checkboxes",
        ),
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE range_slider(&f, body_mass_g / 1000) AS chart",
            "name the column that the rows of the selection's reads hold with `selection_field`",
            "body_mass_g / 1000",
        ),
        // The domain of a slider.
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE range_slider(&f, species) AS chart",
            "range_slider runs over numbers, dates, or timestamps, and its column is a STRING",
            "species",
        ),
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE range_slider(&f, body_mass_g, domain => ['a', 'b']) AS chart",
            "the domain of range_slider holds its two ends, which are numbers, dates, or \
             timestamps, not STRING values",
            "domain => ['a', 'b']",
        ),
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE range_slider(&f, body_mass_g, domain => [0, 9], nice => TRUE) AS chart",
            "`nice` fits a domain to values, and `domain` gives range_slider an explicit domain",
            "nice => TRUE",
        ),
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE slider(&f, body_mass_g) AS chart",
            "slider over a column that holds neither integers nor dates takes a `step`, as \
             `step => 0.5`, or another `comparison`",
            "body_mass_g",
        ),
        (
            "DECLARE f SELECTION;
FROM penguins
|> EXTEND DATE '2020-03-01' AS day
|> AGGREGATE range_slider(&f, day, nice => TRUE) AS chart",
            "`nice` fits a domain of numbers, and the column of range_slider is a DATE",
            "nice => TRUE",
        ),
        // An option of another kind.
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE range_slider(&f, body_mass_g, comparison => 'at_least') AS chart",
            "range_slider has no parameter named `comparison`, which is an option of `slider`",
            "comparison => 'at_least'",
        ),
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE radio(&f, species, value => 'Adelie') AS chart",
            "radio has no parameter named `value`, which is an option of `checkbox`",
            "value => 'Adelie'",
        ),
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE range_slider(&f, body_mass_g, sort => 'ascending') AS chart",
            "range_slider has no parameter named `sort`, which is an option of `radio` and \
             `checkboxes`",
            "sort => 'ascending'",
        ),
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE checkbox(&f, island, domain => ['Dream']) AS chart",
            "checkbox has no parameter named `domain`",
            "domain => ['Dream']",
        ),
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE checkbox(&f, island) AS chart",
            "checkbox takes `value`",
            "checkbox",
        ),
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE checkboxes(&f, island, throttle => 20) AS chart",
            "checkboxes has no parameter named `throttle`",
            "throttle => 20",
        ),
        // The pattern of a readout formats the values of the column.
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE range_slider(&f, body_mass_g, readout => '%Y-%m') AS chart",
            "`%Y` is not a conversion of a number",
            "'%Y-%m'",
        ),
        // An option is a constant.
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE checkboxes(&f, island, domain => [species]) AS chart",
            "`domain` of checkboxes takes a constant, and its value reads the rows",
            "domain => [species]",
        ),
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE checkboxes(&f, island, title => species) AS chart",
            "`title` of checkboxes takes a constant, and its value reads the rows",
            "title => species",
        ),
        (
            "DECLARE f SELECTION;
FROM penguins |> AGGREGATE slider(&f, body_mass_g, comparison => 'near') AS chart",
            "`comparison` takes one of 'equal', 'at_least', 'at_most'",
            "comparison => 'near'",
        ),
    ];
    for (text, message, at) in cases {
        let errors = pass::errors(&with_imports(text));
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
            "range_slider(&f, body_mass_g, domain => [7000, 2000])",
            "range_slider(): `domain`: a slider's explicit ends are in ascending order",
        ),
        (
            "range_slider(&f, body_mass_g, domain => \
             domain(selection => selection(selection => 'f', channel => 'x')))",
            "range_slider(): `domain` takes a list of values or `domain(summary => ...)` in \
             range_slider(), not the values of a selection",
        ),
        (
            "range_slider(&f, body_mass_g, domain => domain([0, 9]), zero => TRUE)",
            "range_slider(): `zero` fits a domain to values, and `domain` gives range_slider() an \
             explicit domain",
        ),
        (
            "range_slider(&f, body_mass_g, step => INTERVAL 1 MONTH)",
            "range_slider(): `step` takes an interval of days and smaller units",
        ),
        (
            "checkboxes(&f, species, domain => [1, 2])",
            "checkboxes(): `domain` holds values of type Int64, and the widget's column holds",
        ),
        (
            "checkbox(&f, body_mass_g, value => 'heavy')",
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

/// The variables of `chart`, each with its name and its first value as text.
fn variables(chart: &Chart) -> Vec<(String, String)> {
    (chart.variables().iter())
        .map(|variable| {
            let initial = chart.value(variable.initial.as_ref().expect("a first value"));
            (
                variable.name.clone(),
                array_value_to_string(initial, 0).unwrap(),
            )
        })
        .collect()
}

/// The rows of the examples of variables: the cars of the proposal, from the penguins.
const CARS: &str = "FROM penguins
|> SELECT CAST(body_mass_g AS INT64) AS horsepower, island AS origin, species AS name";

#[tokio::test]
async fn a_slider_sets_its_variable_over_an_explicit_domain() {
    let chart = chart(&format!(
        "DECLARE bins INT64 DEFAULT 20;
{CARS}
|> AGGREGATE slider(&bins, domain => [5, 50], step => 5) AS chart"
    ))
    .await;
    let widget = leaf(&chart);
    assert_eq!(widget.id, "slider_1");
    assert_eq!(widget.variable(), Some("bins"));
    assert!(widget.selection_target().is_none());
    assert_eq!(explicit_values(&chart, widget), ["5", "50"]);
    let Some(widget::Kind::Slider(slider)) = &widget.kind else {
        panic!("a slider")
    };
    assert_eq!(slider.comparison, 0);
    assert_eq!(texts(chart.value(slider.step.as_ref().unwrap())), ["5"]);
    // The chart declares the variable with the value that the run binds, and no title, so the
    // widget takes the name of the variable.
    assert_eq!(variables(&chart), [("bins".to_string(), "20".to_string())]);
    assert!(widget.title.is_none());
    assert!(chart.selections().is_empty() && chart.tables().is_empty());
}

#[tokio::test]
async fn a_slider_of_a_variable_fits_the_extent_of_its_column() {
    let chart = chart(&format!(
        "DECLARE min_hp INT64 DEFAULT 4000;
{CARS}
|> AGGREGATE slider(&min_hp, horsepower) AS chart"
    ))
    .await;
    let widget = leaf(&chart);
    assert_eq!(widget.variable(), Some("min_hp"));
    assert_eq!(summary_values(&chart, widget), ["2700", "6300"]);
    // A slider of a variable selects no bin, so it takes no step of its own.
    let Some(widget::Kind::Slider(slider)) = &widget.kind else {
        panic!("a slider")
    };
    assert!(slider.step.is_none());
    assert_eq!(
        variables(&chart),
        [("min_hp".to_string(), "4000".to_string())]
    );
}

#[tokio::test]
async fn a_check_box_of_a_variable_takes_its_target_alone() {
    let chart = chart(&format!(
        "DECLARE show_trend BOOL DEFAULT TRUE;
{CARS}
|> AGGREGATE checkbox(&show_trend) AS chart"
    ))
    .await;
    let widget = leaf(&chart);
    assert_eq!(widget.id, "checkbox_1");
    assert_eq!(widget.variable(), Some("show_trend"));
    let Some(widget::Kind::Checkbox(checkbox)) = &widget.kind else {
        panic!("a check box")
    };
    assert!(checkbox.value.is_none());
    assert_eq!(
        variables(&chart),
        [("show_trend".to_string(), "true".to_string())]
    );
}

#[tokio::test]
async fn each_kind_sets_a_variable_of_the_type_of_its_value() {
    // A range slider sets a struct of the values at its two thumbs.
    let chart = self::chart(&format!(
        "DECLARE power STRUCT<low INT64, high INT64> DEFAULT STRUCT(3000 AS low, 5000 AS high);
{CARS}
|> AGGREGATE range_slider(&power, horsepower, nice => TRUE) AS chart"
    ))
    .await;
    let widget = leaf(&chart);
    assert_eq!(widget.id, "range_slider_1");
    assert_eq!(widget.variable(), Some("power"));
    assert_eq!(summary_values(&chart, widget), ["2700", "6300"]);
    assert_eq!(
        summary(widget).nice,
        Some(widget_summary_domain::Nice::Enabled(true))
    );
    assert_eq!(
        variables(&chart),
        [("power".to_string(), "{low: 3000, high: 5000}".to_string())]
    );

    // A radio group sets its chosen item.
    let chart = self::chart(&format!(
        "DECLARE picked STRING DEFAULT 'Dream';
{CARS}
|> AGGREGATE radio(&picked, origin, sort => 'descending') AS chart"
    ))
    .await;
    let widget = leaf(&chart);
    assert_eq!(widget.variable(), Some("picked"));
    assert_eq!(
        summary_values(&chart, widget),
        ["Biscoe", "Dream", "Torgersen"]
    );
    assert_eq!(
        variables(&chart),
        [("picked".to_string(), "Dream".to_string())]
    );

    // A check box list sets the list of its checked items.
    let chart = self::chart(&format!(
        "DECLARE shown ARRAY<STRING> DEFAULT ['Dream', 'Biscoe'];
{CARS}
|> AGGREGATE checkboxes(&shown, domain => ['Biscoe', 'Dream', 'Torgersen'], id => 'islands') AS chart"
    ))
    .await;
    let widget = leaf(&chart);
    assert_eq!(widget.id, "islands");
    assert_eq!(widget.variable(), Some("shown"));
    assert_eq!(
        explicit_values(&chart, widget),
        ["Biscoe", "Dream", "Torgersen"]
    );
    assert_eq!(
        variables(&chart),
        [("shown".to_string(), "[Dream, Biscoe]".to_string())]
    );

    // A slider runs over dates, and a domain of whole numbers takes the type of a `FLOAT64`
    // variable, as a literal does.
    let chart = self::chart(&format!(
        "DECLARE day DATE DEFAULT DATE '2020-03-01';
{CARS}
|> AGGREGATE slider(&day, domain => [DATE '2020-01-01', DATE '2020-12-31']) AS chart"
    ))
    .await;
    assert_eq!(
        explicit_values(&chart, leaf(&chart)),
        ["2020-01-01", "2020-12-31"]
    );
    assert_eq!(
        variables(&chart),
        [("day".to_string(), "2020-03-01".to_string())]
    );
    let chart = self::chart(&format!(
        "DECLARE share FLOAT64 DEFAULT 0.5;
{CARS}
|> AGGREGATE slider(&share, domain => [0, 1], title => 'Share') AS chart"
    ))
    .await;
    let widget = leaf(&chart);
    assert_eq!(explicit_values(&chart, widget), ["0.0", "1.0"]);
    assert_eq!(widget.title.as_ref().unwrap().text, "Share");
    assert_eq!(
        variables(&chart),
        [("share".to_string(), "0.5".to_string())]
    );
}

#[tokio::test]
async fn a_variable_starts_from_its_default() {
    // A `DEFAULT` that is a query gives the first value of the widget.
    let chart = self::chart(&format!(
        "DECLARE min_hp INT64 DEFAULT (FROM penguins |> AGGREGATE CAST(AVG(body_mass_g) AS INT64));
{CARS}
|> AGGREGATE slider(&min_hp, horsepower) AS chart"
    ))
    .await;
    assert_eq!(
        variables(&chart),
        [("min_hp".to_string(), "4202".to_string())]
    );
    // The variable of a radio group can lack a `DEFAULT`: it starts as `NULL`, no chosen item.
    let chart = self::chart(&format!(
        "DECLARE picked STRING;
{CARS}
|> AGGREGATE radio(&picked, origin, clear_label => 'All') AS chart"
    ))
    .await;
    let variable = &chart.variables()[0];
    let first = chart.value(variable.initial.as_ref().unwrap());
    assert_eq!(variable.name, "picked");
    assert_eq!((first.len(), first.null_count()), (1, 1));
    // A `DEFAULT` whose query gives `NULL` is a first value outside the domain, and no error:
    // the chart declares the variable as `NULL`.
    let chart = self::chart(&format!(
        "DECLARE min_hp INT64 DEFAULT (FROM penguins |> WHERE FALSE |> AGGREGATE CAST(MAX(body_mass_g) AS INT64));
{CARS}
|> AGGREGATE slider(&min_hp, horsepower) AS chart"
    ))
    .await;
    let first = chart.value(chart.variables()[0].initial.as_ref().unwrap());
    assert_eq!((first.len(), first.null_count()), (1, 1));
    assert_eq!(first.data_type(), &arrow::datatypes::DataType::Int64);
    // A `SET` of another variable reads the variable, and the widget keeps the `DEFAULT`.
    let chart = self::chart(&format!(
        "DECLARE bins INT64 DEFAULT 20;
DECLARE twice INT64;
SET twice = bins * 2;
{CARS}
|> AGGREGATE slider(&bins, domain => [5, 50]) AS chart"
    ))
    .await;
    assert_eq!(variables(&chart), [("bins".to_string(), "20".to_string())]);
}

#[tokio::test]
async fn a_widget_of_a_variable_composes_as_a_widget_of_a_selection_does() {
    // A concat holds the widget in a cell, beside a plot, and its chart declares the variable.
    let chart = self::chart(&format!(
        "DECLARE bins INT64 DEFAULT 20;
{CARS}
|> AGGREGATE hconcat(
    slider(&bins, domain => [5, 50], id => 'bins'),
    mark_symbol(x => horsepower, y => horsepower),
   ) AS chart"
    ))
    .await;
    let Some(Node::Concat(concat)) = &chart.root().node else {
        panic!("a concat")
    };
    assert_eq!(concat.children.len(), 2);
    assert_eq!(variables(&chart), [("bins".to_string(), "20".to_string())]);
    // A layer moves the widget into the plot of its mark, whose chart declares the variable.
    let chart = self::chart(&format!(
        "DECLARE show_trend BOOL DEFAULT FALSE;
{CARS}
|> AGGREGATE mark_symbol(x => horsepower, y => horsepower, controls => [checkbox(&show_trend)]) AS chart"
    ))
    .await;
    let [widget] = plot_widgets(&chart) else {
        panic!("one widget of the plot")
    };
    assert_eq!(widget.variable(), Some("show_trend"));
    assert_eq!(
        variables(&chart),
        [("show_trend".to_string(), "false".to_string())]
    );
}

#[test]
fn the_errors_of_a_widget_of_a_variable_are_at_their_arguments() {
    let cases = [
        // The options of a clause.
        (
            "DECLARE v INT64 DEFAULT 0;
FROM penguins |> AGGREGATE slider(&v, domain => [0, 9], comparison => 'at_least') AS chart",
            "`comparison` compares the rows of a clause with the thumb's value, and slider sets \
             the variable `v` and writes no clause: leave out `comparison`",
            "comparison => 'at_least'",
        ),
        (
            "DECLARE v INT64 DEFAULT 0;
FROM penguins |> AGGREGATE slider(&v, domain => [0, 9], selection_field => 'year') AS chart",
            "`selection_field` names the column that a clause tests, and slider sets the \
             variable `v` and writes no clause: leave out `selection_field`",
            "selection_field => 'year'",
        ),
        (
            "DECLARE v BOOL DEFAULT FALSE;
FROM penguins |> AGGREGATE checkbox(&v, value => TRUE) AS chart",
            "`value` is the value of a column that a checked box selects, and checkbox sets \
             the variable `v` and writes no clause: leave out `value`",
            "value => TRUE",
        ),
        // A column or a domain, and not both.
        (
            "DECLARE v FLOAT64 DEFAULT 0;
FROM penguins |> AGGREGATE slider(&v, body_mass_g, domain => [0, 9]) AS chart",
            "`domain` gives slider a domain, and slider fits the domain of the variable `v` to \
             its column: leave out the column, or leave out `domain`",
            "domain => [0, 9]",
        ),
        (
            "DECLARE v FLOAT64 DEFAULT 0;
FROM penguins |> AGGREGATE slider(&v, step => 5) AS chart",
            "slider of the variable `v` takes a column, to whose values it fits its domain, as \
             `slider(&v, year)`, or a `domain`, as `slider(&v, domain => [0, 10])`",
            "slider",
        ),
        (
            "DECLARE v STRING DEFAULT 'a';
FROM penguins |> AGGREGATE radio(&v) AS chart",
            "radio of the variable `v` takes a column, to whose values it fits its domain, as \
             `radio(&v, year)`, or a `domain`, as `radio(&v, domain => ['a', 'b'])`",
            "radio",
        ),
        (
            "DECLARE v BOOL DEFAULT FALSE;
FROM penguins |> AGGREGATE checkbox(&v, sex) AS chart",
            "checkbox sets the variable `v` to whether its box is checked, so it takes its \
             target alone, as `checkbox(&v)`: leave out the column",
            "sex",
        ),
        // The type of the variable is the type of the value of the kind.
        (
            "DECLARE v INT64 DEFAULT 0;
FROM penguins |> AGGREGATE range_slider(&v, body_mass_g) AS chart",
            "range_slider sets its variable to a `STRUCT<low T, high T>` of the values at its \
             two thumbs, and `v` is of type INT64: declare it as `DECLARE v STRUCT<low \
             FLOAT64, high FLOAT64>`",
            "v",
        ),
        (
            "DECLARE v STRING DEFAULT 'a';
FROM penguins |> AGGREGATE checkboxes(&v, island) AS chart",
            "checkboxes sets its variable to an `ARRAY<T>` of its checked items, and `v` is of \
             type STRING: declare it as `DECLARE v ARRAY<STRING>`",
            "v",
        ),
        (
            "DECLARE v INT64 DEFAULT 0;
FROM penguins |> AGGREGATE checkbox(&v) AS chart",
            "checkbox sets its variable to a `BOOL`, whether its box is checked, and `v` is of \
             type INT64: declare it as `DECLARE v BOOL`",
            "v",
        ),
        (
            "DECLARE v INT64 DEFAULT 0;
FROM penguins |> AGGREGATE slider(&v, body_mass_g) AS chart",
            "the variable `v` is of type INT64, and slider over a column of FLOAT64 values \
             sets a value of type FLOAT64: declare `v` as that type, or cast the column",
            "v",
        ),
        (
            "DECLARE v STRUCT<low INT64, high INT64> DEFAULT (0, 1);
FROM penguins |> AGGREGATE range_slider(&v, body_mass_g) AS chart",
            "the variable `v` is of type STRUCT<low INT64, high INT64>, and range_slider over \
             a column of FLOAT64 values sets a value of type STRUCT<low FLOAT64, high \
             FLOAT64>: declare `v` as that type, or cast the column",
            "v",
        ),
        (
            "DECLARE v INT64 DEFAULT 0;
FROM penguins |> AGGREGATE slider(&v, domain => [0.5, 9.5]) AS chart",
            "the variable `v` is of type INT64, and slider over a domain of FLOAT64 values \
             sets a value of type FLOAT64: declare `v` as that type, or write the domain in \
             that type",
            "domain => [0.5, 9.5]",
        ),
        (
            "DECLARE v ARRAY<INT64> DEFAULT [1];
FROM penguins |> AGGREGATE checkboxes(&v, domain => ['a', 'b']) AS chart",
            "the variable `v` is of type ARRAY<INT64>, and checkboxes over a domain of STRING \
             values sets a value of type ARRAY<STRING>: declare `v` as that type, or write \
             the domain in that type",
            "domain => ['a', 'b']",
        ),
        (
            "DECLARE v STRING DEFAULT 'a';
FROM penguins |> AGGREGATE slider(&v, island) AS chart",
            "slider runs over numbers, dates, or timestamps, and it sets `v` to values of type \
             STRING: a radio group or a check box list takes such values as its items",
            "v",
        ),
        // A domain of dates takes no fit of numbers.
        (
            "DECLARE v DATE DEFAULT DATE '2020-03-01';
FROM penguins
|> EXTEND DATE '2020-03-01' AS day
|> AGGREGATE slider(&v, day, nice => TRUE) AS chart",
            "`nice` fits a domain of numbers, and slider sets `v` to values of type DATE: \
             leave out `nice`",
            "nice => TRUE",
        ),
        // An explicit domain takes no fit option, as for a selection.
        (
            "DECLARE v INT64 DEFAULT 0;
FROM penguins |> AGGREGATE slider(&v, domain => [0, 9], zero => TRUE) AS chart",
            "`zero` fits a domain to values, and `domain` gives slider an explicit domain",
            "zero => TRUE",
        ),
    ];
    for (text, message, at) in cases {
        let errors = pass::errors(&with_imports(text));
        assert!(
            (errors.iter()).any(|(found, range)| found.contains(message) && range == at),
            "{text}: {errors:?}"
        );
        assert_eq!(errors.len(), 1, "{text}: {errors:?}");
    }
}

/// The errors of the variables that widgets set, which the analysis reports over the whole
/// script: a widget in one statement checks the `SET`s and the widgets of every other.
#[test]
fn the_errors_of_the_variables_of_widgets_are_of_the_whole_script() {
    let slider = "FROM penguins |> AGGREGATE slider(&bins, domain => [5, 50]) AS chart";
    let cases = [
        // No `SET` assigns the variable of a widget, before the widget or after it.
        (
            format!("DECLARE bins INT64 DEFAULT 20;\nSET bins = 30;\n{slider}"),
            "the widget `slider_1` sets `bins`, so SET can't assign it: give `bins` its first \
             value with the `DEFAULT` of its `DECLARE`, and SET another variable to a value \
             that reads `bins`",
            "bins",
            1,
        ),
        (
            format!("DECLARE bins INT64 DEFAULT 20;\n{slider};\nSET bins = 30;\nFROM penguins"),
            "the widget `slider_1` sets `bins`, so SET can't assign it",
            "bins",
            2,
        ),
        (
            format!(
                "DECLARE bins INT64 DEFAULT 20;\nDECLARE other INT64;\nSET (other, bins) = (1, \
                 2);\n{slider}"
            ),
            "the widget `slider_1` sets `bins`, so SET can't assign it",
            "bins",
            1,
        ),
        // One widget sets a variable: two calls without an `id` are two widgets.
        (
            format!("DECLARE bins INT64 DEFAULT 20;\n{slider};\n{slider}"),
            "the widgets `slider_1` and `slider_2` set `bins`, and one widget sets a variable: \
             give the calls that show one widget one `id`, as `id => 'bins'`, or give this \
             widget a variable of its own",
            "bins",
            2,
        ),
        (
            "DECLARE bins INT64 DEFAULT 20;
FROM penguins
|> AGGREGATE hconcat(
    slider(&bins, domain => [5, 50], id => 'a'),
    slider(&bins, domain => [5, 50], id => 'b'),
   ) AS chart"
                .to_string(),
            "the widgets `a` and `b` set `bins`, and one widget sets a variable",
            "bins",
            2,
        ),
        // The calls of one `id` are copies of one widget, which sets one variable.
        (
            "DECLARE bins INT64 DEFAULT 20;
DECLARE more INT64 DEFAULT 20;
FROM penguins |> AGGREGATE slider(&bins, domain => [5, 50], id => 'a') AS chart;
FROM penguins |> AGGREGATE slider(&more, domain => [5, 50], id => 'a') AS chart"
                .to_string(),
            "the calls of the id `a` are copies of one widget, which sets `bins`, and this \
             call sets `more`: give this widget an `id` of its own, or the variable of its copies",
            "more",
            1,
        ),
        // A variable without a `DEFAULT` is `NULL`, which only a radio group shows.
        (
            format!("DECLARE bins INT64;\n{slider}"),
            "`bins` has no `DEFAULT`, so it starts as `NULL`, which is no value of slider: \
             give its `DECLARE` the first value of the widget with `DEFAULT`",
            "bins",
            1,
        ),
        (
            "DECLARE shown BOOL;\nFROM penguins |> AGGREGATE checkbox(&shown) AS chart".to_string(),
            "`shown` has no `DEFAULT`, so it starts as `NULL`, which is no value of checkbox",
            "shown",
            1,
        ),
    ];
    for (text, message, at, occurrence) in cases {
        let text = with_imports(&text);
        let analysis = pass::analysis(&text);
        let found: Vec<(&str, std::ops::Range<usize>)> = (analysis.diagnostics.iter())
            .map(|diagnostic| (diagnostic.message.as_str(), diagnostic.range.into()))
            .collect();
        // The range of the error is the occurrence of its name in the text, counted from 0.
        let start = (text.match_indices(at).nth(occurrence))
            .map(|(start, _)| start)
            .unwrap_or_else(|| panic!("{text}: `{at}` occurs {occurrence} times"));
        let expected = start..start + at.len();
        assert!(
            (found.iter()).any(|(found, range)| found.contains(message) && *range == expected),
            "{text}: {found:?}"
        );
        assert_eq!(found.len(), 1, "{text}: {found:?}");
    }
    // Calls of one `id` are copies of one widget, a radio group starts without a chosen item,
    // and a `SET` of another variable reads the variable of a widget.
    for text in [
        "DECLARE bins INT64 DEFAULT 20;\nFROM penguins |> AGGREGATE slider(&bins, domain => [5, \
         50], id => 'bins') AS a;\nFROM penguins |> AGGREGATE slider(&bins, domain => [5, 50], \
         id => 'bins') AS b"
            .to_string(),
        "DECLARE picked STRING;\nFROM penguins |> AGGREGATE radio(&picked, island) AS chart"
            .to_string(),
        format!(
            "DECLARE bins INT64 DEFAULT 20;\nDECLARE twice INT64;\nSET twice = bins * 2;\n{slider}"
        ),
    ] {
        assert_eq!(pass::errors(&with_imports(&text)), [], "{text}");
    }
    // A target that the call gives by name is the target of a widget too.
    let named = "DECLARE bins INT64 DEFAULT 20;\nSET bins = 30;\nFROM penguins |> AGGREGATE \
                 slider(domain => [5, 50], target => &bins) AS chart";
    let errors = pass::errors(&with_imports(named));
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].0.contains("so SET can't assign it"), "{errors:?}");
    // The analysis names the variables that widgets set, with their types.
    let analysis = pass::analysis(&with_imports(&format!(
        "DECLARE bins INT64 DEFAULT 20;\nDECLARE other INT64 DEFAULT 1;\n{slider}"
    )));
    let variables: Vec<(&str, &arrow::datatypes::DataType)> = (analysis.widget_variables.iter())
        .map(|variable| (variable.name.as_str(), &variable.data_type))
        .collect();
    assert_eq!(variables, [("bins", &arrow::datatypes::DataType::Int64)]);
}

#[tokio::test]
async fn the_errors_of_the_folded_options_of_a_variable_are_planning_errors() {
    let cases = [
        (
            "slider(&v, domain => domain(summary => ['a', 'b']))",
            "slider(): `domain` holds values of type Utf8, and the widget sets values of type \
             Int64",
        ),
        (
            "slider(&v, domain => [9, 0])",
            "slider(): `domain`: a slider's explicit ends are in ascending order",
        ),
    ];
    for (call, message) in cases {
        let error = planning_error(&format!(
            "DECLARE v INT64 DEFAULT 0;\nFROM penguins |> AGGREGATE {call} AS chart"
        ))
        .await;
        assert!(error.contains(message), "{call}: {error}");
    }
}

#[tokio::test]
async fn a_value_of_the_variable_of_a_widget_reaches_the_rows_through_a_set() {
    use avenger_sql::analysis::Overrides;
    use datafusion::common::ScalarValue;
    let text = format!(
        "DECLARE bins INT64 DEFAULT 20;
DECLARE other INT64 DEFAULT 1;
DECLARE twice INT64;
{IMPORTS}SET twice = bins * 2;
{CARS}
|> AGGREGATE slider(&bins, domain => [5, 50]) AS controls;
FROM penguins |> SELECT twice + other AS n |> LIMIT 1"
    );
    let analysis = pass::analysis(&text);
    assert_eq!(pass::errors(&text), []);
    let ctx = pass::session();
    // The rows of the last query depend on each variable that they read, and on `bins`
    // through the `SET` of `twice`.
    let query = (analysis
        .planned_query(&Default::default(), &ctx, &Overrides::new())
        .await)
        .unwrap();
    let reads: Vec<&str> = query.variable_reads.iter().map(String::as_str).collect();
    assert_eq!(reads, ["bins", "other", "twice"]);
    // A value of the variable takes the place of its `DEFAULT`, and the `SET` reads it.
    let overrides = Overrides::from([("bins".to_string(), ScalarValue::Int64(Some(5)))]);
    let tables = avenger_sql::data::ScriptTables::default();
    let variables = (analysis.variables(&tables, &ctx, &overrides).await).unwrap();
    assert_eq!(
        variables,
        [
            ("bins".to_string(), ScalarValue::Int64(Some(5))),
            ("other".to_string(), ScalarValue::Int64(Some(1))),
            ("twice".to_string(), ScalarValue::Int64(Some(10))),
        ]
    );
    // The query of the widget names its variable and reads no value of it.
    let widget = pass::analysis(&with_imports(&format!(
        "DECLARE bins INT64 DEFAULT 20;\n{CARS}\n|> AGGREGATE slider(&bins, domain => [5, 50]) \
         AS controls"
    )));
    let query = (widget
        .planned_query(&Default::default(), &ctx, &Overrides::new())
        .await)
        .unwrap();
    assert!(
        query.variable_reads.is_empty(),
        "{:?}",
        query.variable_reads
    );
}

/// The widgets of every plot of `chart`, in the order of its tree: the ids of the widgets of
/// each plot.
fn widgets_of_plots(chart: &Chart) -> Vec<Vec<String>> {
    fn walk(node: &proto::Node, plots: &mut Vec<Vec<String>>) {
        match &node.node {
            Some(Node::Plot(plot)) => plots.push(
                plot.widgets
                    .iter()
                    .map(|widget| widget.id.clone())
                    .collect(),
            ),
            Some(Node::Concat(concat)) => {
                concat.children.iter().for_each(|child| walk(child, plots))
            }
            Some(Node::Wrap(wrap)) => wrap.children.iter().for_each(|child| walk(child, plots)),
            Some(Node::Widget(_) | Node::Empty(_)) | None => {}
        }
    }
    let mut plots = Vec::new();
    walk(chart.root(), &mut plots);
    plots
}

/// The widgets that an evaluation of `chart` draws, at 640 by 400.
fn drawn(chart: &Chart) -> Vec<avenger_chart_eval::EvaluatedWidget> {
    use avenger_format_datetime_googlesql::GoogleSqlDateTimeFormatProvider;
    use avenger_format_number_googlesql::GoogleSqlNumberFormatProvider;
    use avenger_typst_label::{EngineOptions, LabelEngine};
    let engine = LabelEngine::new(EngineOptions {
        fonts: avenger_render_fixtures::scene::fonts(),
    })
    .with_number_formatting(std::sync::Arc::new(GoogleSqlNumberFormatProvider::new()))
    .with_datetime_formatting(std::sync::Arc::new(GoogleSqlDateTimeFormatProvider::new()));
    let cascade = avenger_style::chart_cascade("#ffffff", false, []);
    let registry = avenger_chart_eval::Registry::new();
    let mut evaluator =
        avenger_chart_eval::ChartEvaluator::new(chart.clone(), cascade, engine, registry).unwrap();
    let host = avenger_style::HostInputs::sized(640.0, 400.0);
    evaluator.evaluate(&host).unwrap().widgets.clone()
}

/// A facet of `layer(mark, widget)` holds the widget of one key in each of its plots, and draws
/// one widget for the facet, whose clause has one owner: the plots of a facet are the cells of
/// one chart, and the calls of one id are copies of one widget. The widget fits its domain to
/// the rows of every cell. A widget of a variable composes so too.
#[tokio::test]
async fn a_facet_of_a_layered_widget_draws_one_widget() {
    let mark = "mark_symbol(x => bill_length_mm, y => bill_depth_mm)";
    let cases = [
        (
            "DECLARE f SELECTION;",
            "range_slider(&f, body_mass_g)",
            "range_slider_1",
        ),
        (
            "DECLARE least FLOAT64 DEFAULT 3000;",
            "slider(&least, body_mass_g)",
            "slider_1",
        ),
    ];
    for (declare, widget, key) in cases {
        let chart = chart(&format!(
            "{declare}
FROM penguins
|> AGGREGATE layer({mark}, controls => [{widget}]) AS chart GROUP BY island
|> AGGREGATE facet_wrap(chart, island) AS chart"
        ))
        .await;
        let plots = widgets_of_plots(&chart);
        assert_eq!(plots, vec![vec![key.to_string()]; 3], "{widget}");
        let widgets = drawn(&chart);
        assert_eq!(widgets.len(), 1, "{widget}: {widgets:#?}");
        assert_eq!(widgets[0].id, key);
        // The extent of the masses of every island.
        let (avenger_chart_eval::WidgetSpec::Slider { domain, .. }
        | avenger_chart_eval::WidgetSpec::RangeSlider { domain, .. }) = &widgets[0].spec
        else {
            panic!("a slider: {:?}", widgets[0].spec)
        };
        assert_eq!(*domain, [2700.0, 6300.0], "{widget}");
    }
}

/// Two widgets of two ids in the two plots of an `hconcat` are two widgets, each in the guide
/// area of its own plot, with a clause owner of its own. No rule draws one of them for the
/// concat, since the two plots do not hold one id.
#[tokio::test]
async fn the_widgets_of_two_ids_in_two_plots_are_two_widgets() {
    let chart = chart(
        "DECLARE fa SELECTION;
DECLARE fb SELECTION;
FROM penguins
|> AGGREGATE hconcat(
    mark_symbol(x => bill_length_mm, y => bill_depth_mm,
          controls => [range_slider(&fa, bill_length_mm, id => 'left')]),
    mark_symbol(x => flipper_length_mm, y => bill_depth_mm,
          controls => [range_slider(&fb, flipper_length_mm, id => 'right')]),
   ) AS chart",
    )
    .await;
    assert_eq!(widgets_of_plots(&chart), [["left"], ["right"]]);
    let widgets = drawn(&chart);
    let keys: Vec<&str> = widgets.iter().map(|widget| widget.id.as_str()).collect();
    assert_eq!(keys, ["left", "right"]);
    for widget in &widgets {
        assert_eq!(widget.leaf, None, "{}", widget.id);
    }
    // The left widget stands over the left plot, and the right one over the right plot.
    let [left, right] = [&widgets[0].rect, &widgets[1].rect];
    assert!(
        left[0] + left[2] <= 320.0 && right[0] >= 320.0,
        "{left:?} {right:?}"
    );
}

/// An id names one part of the charts of a script: a widget whose `id` is the `id` of a mark, of
/// a layer, or of another composition is an error at the later call, over the whole script.
#[test]
fn an_id_names_one_part() {
    let mark = |id: &str| {
        format!(
            "FROM penguins |> AGGREGATE mark_symbol(x => bill_length_mm, y => body_mass_g, \
             tools => [select(&f)], id => {id}) AS chart"
        )
    };
    let boxes = "FROM penguins |> AGGREGATE checkboxes(&f, species, id => 'kinds') AS chart";
    let cases = [
        // A mark, then a widget of its id in another statement.
        (
            format!("DECLARE f SELECTION;\n{};\n{boxes}", mark("'kinds'")),
            "the id `kinds` names a mark and this widget, and an id names one part of the \
             charts of a script: give this widget another `id`",
            "'kinds'",
            1,
        ),
        // A widget, then a mark of its id.
        (
            format!("DECLARE f SELECTION;\n{boxes};\n{}", mark("'kinds'")),
            "the id `kinds` names a widget and this mark, and an id names one part",
            "'kinds'",
            1,
        ),
        // A mark that selects nothing has its id too.
        (
            format!(
                "DECLARE f SELECTION;\nFROM penguins |> AGGREGATE mark_bar(x => species, y => \
                 COUNT(*), id => 'kinds') AS chart;\n{boxes}"
            ),
            "the id `kinds` names a mark and this widget",
            "'kinds'",
            1,
        ),
        // The plot of a layer has the id of the layer, whose call starts before its widget's.
        (
            "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE layer(
    mark_bar(x => species, y => COUNT(*)),
    controls => [checkboxes(&f, island, id => 'kinds')],
    id => 'kinds'
   ) AS chart"
                .to_string(),
            "the id `kinds` names a layer and this widget",
            "'kinds'",
            0,
        ),
        // A concat has an id too, and its call starts before the call of its widget.
        (
            "DECLARE f SELECTION;
FROM penguins
|> AGGREGATE hconcat(
    checkboxes(&f, island, id => 'kinds'),
    mark_bar(x => species, y => COUNT(*)),
    id => 'kinds'
   ) AS chart"
                .to_string(),
            "the id `kinds` names a composition and this widget",
            "'kinds'",
            0,
        ),
        // An id that a call writes can be the id that the pass generates for another call.
        (
            format!(
                "DECLARE f SELECTION;\nFROM penguins |> AGGREGATE radio(&f, island) AS \
                 chart;\n{}",
                mark("'radio_1'")
            ),
            "the id `radio_1` names a widget and this mark",
            "'radio_1'",
            0,
        ),
    ];
    for (text, message, at, occurrence) in cases {
        let text = with_imports(&text);
        let analysis = pass::analysis(&text);
        let found: Vec<(&str, std::ops::Range<usize>)> = (analysis.diagnostics.iter())
            .map(|diagnostic| (diagnostic.message.as_str(), diagnostic.range.into()))
            .collect();
        // The range of the error is the occurrence of its id in the text, counted from 0.
        let start = (text.match_indices(at).nth(occurrence))
            .map(|(start, _)| start)
            .unwrap_or_else(|| panic!("{text}: `{at}` occurs {occurrence} times"));
        let expected = start..start + at.len();
        assert!(
            (found.iter()).any(|(found, range)| found.contains(message) && *range == expected),
            "{text}: {found:?}"
        );
        assert_eq!(found.len(), 1, "{text}: {found:?}");
    }
    // A mark and a widget of two ids.
    let text = format!(
        "DECLARE f SELECTION;\n{IMPORTS}{};\n{boxes}",
        mark("'points'")
    );
    assert_eq!(pass::errors(&text), [], "{text}");
}

/// The change of a chart reports the value that a widget set as an array of one value, which can
/// be null, and a window and a page read it through one function.
#[test]
fn the_value_of_a_widget_is_one_value() {
    use arrow::array::Int64Array;
    use avenger_sql::analysis::widget_value;
    use datafusion::scalar::ScalarValue;
    let values =
        |values: Vec<Option<i64>>| std::sync::Arc::new(Int64Array::from(values)) as ArrayRef;
    assert_eq!(
        widget_value("bins", &values(vec![Some(30)])),
        Ok(ScalarValue::Int64(Some(30)))
    );
    assert_eq!(
        widget_value("bins", &values(vec![None])),
        Ok(ScalarValue::Int64(None))
    );
    assert_eq!(
        widget_value("bins", &values(vec![])),
        Err("the value of the variable `bins`: a widget sets one value, not 0".to_string())
    );
    assert_eq!(
        widget_value("bins", &values(vec![Some(1), Some(2)])),
        Err("the value of the variable `bins`: a widget sets one value, not 2".to_string())
    );
}

/// A call marks the target that it writes with `&`: the target of a widget and the selection of
/// `select`. A target without it is an error with a fix that adds it, and an `&` on another
/// argument is an error with a fix that removes it.
#[test]
fn a_call_marks_the_target_that_it_writes() {
    let found = |text: &str| -> Vec<(String, String, Option<String>, Vec<String>)> {
        (pass::analysis(text).diagnostics.iter())
            .map(|found| {
                let fixes = (found.fixes.iter())
                    .flat_map(|fix| fix.edits.iter())
                    .map(|edit| format!("{:?} {:?}", edit.range, edit.replacement))
                    .collect();
                let at = text[std::ops::Range::from(found.range)].to_string();
                (found.message.clone(), at, found.help.clone(), fixes)
            })
            .collect()
    };
    let declare = "DECLARE least FLOAT64 DEFAULT 3000;\nDECLARE brush SELECTION;\nIMPORT MODULE avenger.controls.*;\nIMPORT MODULE avenger.tools.*;\n";
    let marked = format!(
        "{declare}FROM penguins |> AGGREGATE vconcat(slider(&least, body_mass_g), \
         mark_symbol(x => bill_length_mm, y => body_mass_g, tools => [select(selection => &brush)])) AS chart"
    );
    assert_eq!(found(&marked), []);
    let text = format!("{declare}FROM penguins |> AGGREGATE slider(least, body_mass_g) AS chart");
    let at = text.find("least, body").unwrap();
    assert_eq!(
        found(&text),
        [(
            "`least` is the target that slider writes, and a call marks what it writes with `&`"
                .to_string(),
            "least".to_string(),
            Some("write `&least`".to_string()),
            vec![format!("{at}..{at} \"&\"")],
        )]
    );
    let text = format!(
        "{declare}FROM penguins |> AGGREGATE mark_symbol(x => bill_length_mm, \
         y => body_mass_g, tools => [select(brush)]) AS chart"
    );
    assert_eq!(
        found(&text)[0].0,
        "`brush` is the target that select writes, and a call marks what it writes with `&`"
    );
    let text = format!("{declare}FROM penguins |> AGGREGATE slider(&least, &body_mass_g) AS chart");
    let at = text.find("&body").unwrap();
    assert_eq!(
        found(&text),
        [(
            "`&` marks the variable or the selection that a call writes, as the target of a widget, the selection of `select`, or a target of a component, and this argument is no target"
                .to_string(),
            "&".to_string(),
            Some("remove the `&`".to_string()),
            vec![format!("{at}..{} \"\"", at + 1)],
        )]
    );
    let text = "FROM penguins |> SELECT ABS(&body_mass_g) AS a";
    assert_eq!(found(text)[0].1, "&");
}

#[tokio::test]
async fn text_input_binds_only_supplied_outputs_in_role_order() {
    let live=chart("DECLARE q STRING DEFAULT 'hi'; FROM penguins |> WHERE FALSE |> AGGREGATE text_input(&q, placeholder => 'Find') AS chart").await;
    assert_eq!(leaf(&live).variable_names().collect::<Vec<_>>(), ["q"]);
    assert_eq!(live.variables().len(), 1);
    let submit=chart("DECLARE q STRING DEFAULT ''; DECLARE n INT64; FROM penguins |> AGGREGATE text_input(&q, update => 'submit', clear_on_submit => TRUE, submissions => &n) AS chart").await;
    assert_eq!(
        leaf(&submit).variable_names().collect::<Vec<_>>(),
        ["q", "n"]
    );
    let count = submit.variables().iter().find(|v| v.name == "n").unwrap();
    assert_eq!(
        array_value_to_string(submit.value(count.initial.as_ref().unwrap()), 0).unwrap(),
        "0"
    );
}

#[tokio::test]
async fn text_input_tracks_writes_by_the_folded_widget_id() {
    let sql = "DECLARE q STRING DEFAULT ''; DECLARE n INT64;
        FROM one_row |> AGGREGATE text_input(&q, id => 'fi' || 'eld', submissions => &n) AS chart";
    let result = chart(sql).await;
    let count = result.variables().iter().find(|v| v.name == "n").unwrap();
    assert_eq!(
        array_value_to_string(result.value(count.initial.as_ref().unwrap()), 0).unwrap(),
        "0"
    );
    let copy = "FROM one_row |> AGGREGATE text_input(&q, id => ('field')) AS chart";
    let errors = pass::errors(&with_imports(&format!("{sql}; {copy}")));
    assert!(
        errors.iter().any(|(m, _)| m.contains("copies of widget")),
        "{errors:?}"
    );
}

#[test]
fn text_input_rejects_invalid_output_bindings_and_modes() {
    for (declaration, option, reason) in [
        (
            "DECLARE n INT64 DEFAULT 1;",
            "submissions => &n",
            "without DEFAULT",
        ),
        ("DECLARE n STRING;", "submissions => &n", "INT64"),
        ("DECLARE n INT64;", "submissions => n", "&"),
        ("DECLARE n INT64;", "submissions => &missing", "variable"),
        ("", "clear_on_submit => TRUE", "submit"),
        ("", "initial_text => 'abc'", "submit"),
        ("", "update => 'submit', initial_text => NULL", "non-null"),
        (
            "",
            "update => 'submit', initial_text => 'two\\nlines'",
            "single-line",
        ),
        ("", "id => q", "constant string id"),
        ("", "update => 'blur'", "submit"),
        ("", "update => NULL", "submit"),
        ("", "submissions => &q", "separate"),
        ("DECLARE n INT64;", "&n", "argument"),
        ("", "domain => ['x']", "domain"),
    ] {
        let sql=with_imports(&format!("DECLARE q STRING DEFAULT ''; {declaration} FROM one_row |> AGGREGATE text_input(&q, {option}) AS chart"));
        let errors = pass::errors(&sql);
        assert!(
            errors.iter().any(|(message, _)| message.contains(reason)),
            "{option}: {errors:?}"
        );
    }
}

#[tokio::test]
async fn text_input_forwards_a_component_output_even_when_the_caller_omits_it() {
    let sql = "DECLARE q STRING DEFAULT ''; DECLARE n INT64;
IMPORT MODULE avenger.controls.*;
CREATE COMPONENT entry(INOUT phrase STRING, OUT count_out INT64) BEGIN
FROM one_row |> AGGREGATE text_input(&phrase,submissions => &count_out) AS chart;
END;
FROM one_row |> SELECT entry(&q, &n) AS chart";
    for query in [sql.to_string(), sql.replace("entry(&q, &n)", "entry(&q)")] {
        let result = chart(&query).await;
        assert!(result.variables().iter().any(|v| array_value_to_string(
            result.value(v.initial.as_ref().unwrap()),
            0
        )
        .unwrap()
            == "0"));
    }
    let errors = pass::errors(&sql.replace(", OUT count_out", ", INOUT count_out"));
    assert!(!errors.is_empty());
}

#[tokio::test]
async fn text_input_initializes_the_count_before_dependent_defaults() {
    use datafusion::common::ScalarValue;
    let text = "DECLARE q STRING DEFAULT ''; DECLARE attempts INT64;
        DECLARE seen INT64 DEFAULT attempts + 1;
        IMPORT MODULE avenger.controls.*;
        FROM one_row |> SELECT seen;
        FROM one_row |> AGGREGATE text_input(&q, submissions => &attempts) AS chart";
    let analysis = pass::analysis(text);
    assert_eq!(pass::errors(text), []);
    let values = analysis
        .variables(&Default::default(), &pass::session(), &Default::default())
        .await
        .unwrap();
    assert!(values.contains(&("seen".into(), ScalarValue::from(1_i64))));
}

#[test]
fn text_input_checks_copy_options_and_one_writer_for_each_output() {
    let script = |tail: &str| {
        with_imports(&format!(
            "DECLARE q STRING DEFAULT ''; DECLARE n INT64; DECLARE m INT64;
         FROM one_row |> AGGREGATE text_input(&q, id => 'field', submissions => &n,
             update => 'submit', clear_on_submit => TRUE) AS chart; {tail}"
        ))
    };
    let copy = |opts: &str| {
        script(&format!(
            "FROM one_row |> AGGREGATE text_input(&q, id => 'field', {opts}) AS chart"
        ))
    };
    let same = copy("submissions => &n, update => 'submit', clear_on_submit => (TRUE)");
    assert_eq!(pass::errors(&same), vec![]);
    for opts in [
        "submissions => &n",
        "submissions => &n, update => 'submit'",
        "submissions => &n, update => 'submit', clear_on_submit => NULL",
        "submissions => &n, update => 'submit', clear_on_submit => TRUE, autofocus => TRUE",
        "submissions => &n, update => 'submit', clear_on_submit => TRUE, initial_text => ''",
        "submissions => &m, update => 'submit', clear_on_submit => TRUE",
        "update => 'submit', clear_on_submit => TRUE",
    ] {
        let errors = pass::errors(&copy(opts));
        assert!(
            errors.iter().any(|(m, _)| m.contains("copies of widget")),
            "{errors:?}"
        );
    }
    let errors = pass::errors(&script("SET n = 3"));
    assert!(
        errors.iter().any(|(m, _)| m.contains("SET can't assign")),
        "{errors:?}"
    );
}

#[test]
fn text_input_checks_later_copies_when_the_first_mode_is_unknown() {
    let sql = with_imports(
        "DECLARE q STRING DEFAULT ''; DECLARE u STRING DEFAULT 'submit';
        FROM one_row |> AGGREGATE text_input(&q, id => 'field', update => u) AS a;
        FROM one_row |> AGGREGATE text_input(&q, id => 'field', update => 'input') AS b;
        FROM one_row |> AGGREGATE text_input(&q, id => 'field', update => 'submit') AS c",
    );
    let errors = pass::errors(&sql);
    assert!(
        errors.iter().any(|(m, _)| m.contains("copies of widget")),
        "{errors:?}"
    );
    assert_eq!(pass::errors(&sql.replace("'input'", "'submit'")), vec![]);
}

#[tokio::test]
async fn text_input_rejects_a_null_seed_after_binding() {
    let error = planning_error("DECLARE q STRING DEFAULT 'old';
        DECLARE seed STRING DEFAULT CAST(NULL AS STRING);
        FROM one_row |> AGGREGATE text_input(&q, update => 'submit', initial_text => seed) AS chart").await;
    assert!(error.contains("initial_text must be a non-null"), "{error}");
}

#[tokio::test]
async fn interval_widget_domains_and_steps_must_be_exact() {
    for widget in ["radio", "checkboxes"] {
        let query=with_imports(&format!("DECLARE f SELECTION; FROM UNNEST([INTERVAL 1 MONTH,INTERVAL 1 DAY]) AS d |> AGGREGATE {widget}(&f,d) AS chart"));
        let errors = pass::analysis(&query).diagnostics;
        assert!(
            errors.iter().any(|d| d.message.contains("INTERVAL family")),
            "{errors:?}"
        );
    }
    for us in [500, 1500] {
        let error = planning_error(&format!(
            "DECLARE f SELECTION; FROM UNNEST([DATE '2025-01-01', DATE '2025-01-02']) AS day |> AGGREGATE slider(&f,day,step => INTERVAL {us} MICROSECOND) AS chart"
        )).await;
        assert!(error.contains("whole number of milliseconds"), "{error}");
    }
}
