//! Widgets: `text_input` builds the chart of a native text box that edits a variable.

use pass::common::mounted;
mod pass;

use arrow::{array::ArrayRef, util::display::array_value_to_string};
use avenger_chart::{
    proto::{self, node::Node},
    Chart,
};

const IMPORTS: &str = "IMPORT MODULE avenger.controls.text_input;
IMPORT MODULE avenger.controls.radio;
IMPORT MODULE avenger.controls.checkboxes;
IMPORT MODULE avenger.tools.*;
";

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

/// The widgets inside `node` (walking through component and layout wrappers).
fn collect_widgets<'a>(node: &'a proto::Node, out: &mut Vec<&'a proto::Widget>) {
    match &node.node {
        Some(Node::Widget(w)) => out.extend(w.widget.as_ref()),
        Some(Node::Component(c)) => c.children.iter().for_each(|n| collect_widgets(n, out)),
        Some(Node::Layout(l)) => l.children.iter().for_each(|n| collect_widgets(n, out)),
        _ => {}
    }
}

/// The widgets of the plot at the root of `chart`.
fn plot_widgets(chart: &Chart) -> Vec<&proto::Widget> {
    let Some(Node::Plot(plot)) = &chart.root().node else {
        panic!("the root is a plot, not {:?}", chart.root().node)
    };
    let mut widgets = Vec::new();
    for control in &plot.controls {
        collect_widgets(control, &mut widgets);
    }
    widgets
}

#[tokio::test]
async fn generated_ids_count_the_marks_and_the_widgets_of_the_script() {
    // A mark with a select tool, a widget, a widget with an id (which takes no number), and a
    // widget.
    let text = "DECLARE first STRING DEFAULT ''; DECLARE named STRING DEFAULT ''; DECLARE brush SELECTION; DECLARE place STRING DEFAULT '';
CREATE TABLE a AS (
  FROM penguins
  |> AGGREGATE mark_symbol(
      x => bill_length_mm,
      y => bill_depth_mm,
      tools => [select(&brush)],
     ) AS chart
);
CREATE TABLE b AS (
  FROM one_row |> SELECT text_input(&first) AS chart
);
CREATE TABLE c AS (
  FROM one_row |> SELECT text_input(&named, id => 'named') AS chart
);
FROM one_row |> SELECT text_input(&place) AS chart";
    let input = chart(text).await;
    assert_eq!(input.resolve().widgets[0].occurrence.id, "text_input_3");
    let first = chart(&format!("{text};\nFROM b")).await;
    assert_eq!(first.resolve().widgets[0].occurrence.id, "text_input_2");
    let symbols = chart(&format!("{text};\nFROM a")).await;
    let Some(Node::Plot(plot)) = &symbols.root().node else {
        panic!("a plot")
    };
    let Some(proto::plot::Coord::Cartesian(cartesian)) = &plot.coord else {
        panic!("a cartesian plot")
    };
    assert_eq!(cartesian.layers[0].id, "mark_symbol_1");
}

#[tokio::test]
async fn layer_moves_a_widget_into_its_plot() {
    let mark = "mark_symbol(x => bill_length_mm, y => bill_depth_mm)";
    let input = "text_input(&search, placeholder => 'Species', id => 'search')";
    for query in [
        format!(
            "DECLARE search STRING DEFAULT '';
FROM penguins
|> WHERE search = '' OR species = search
|> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm, controls => [{input}]) AS chart"
        ),
        format!(
            "DECLARE search STRING DEFAULT '';
FROM penguins
|> WHERE search = '' OR species = search
|> AGGREGATE layer({mark}, controls => [{input}]) AS chart"
        ),
    ] {
        let chart = chart(&query).await;
        let widgets = plot_widgets(&chart);
        assert_eq!(widgets.len(), 1);
        assert_eq!(widgets[0].id, "line");
        assert_eq!(widgets[0].variable(), Some("search"));
        assert_eq!(chart.resolve().widgets[0].id, "search.line");
        assert_eq!(chart.variables().len(), 1);
    }
}

#[tokio::test]
async fn lifting_a_mark_keeps_the_inline_layout_and_its_aggregates() {
    let sql = "IMPORT MODULE avenger.controls.range_slider;
        DECLARE f STRUCT<low FLOAT64, high FLOAT64>;
        FROM penguins |> AGGREGATE mark_bar(x => species, y => COUNT(*),
          controls => [layout(range_slider(&f, body_mass_g), text_box(COUNT(*)),
                              mark_symbol(x => bill_length_mm))] ORDER BY species) AS chart";
    let lifted = mounted::lift(&pass::session(), sql).await.unwrap();
    let live = chart(sql).await;
    let staged = chart(&lifted.text).await;
    assert_eq!(live, staged, "{}", lifted.text);
}

#[tokio::test]
async fn a_layer_of_widgets_alone_has_no_plot() {
    let text = "DECLARE a STRING DEFAULT ''; DECLARE b STRING DEFAULT '';
IMPORT MODULE avenger.controls.text_input;
FROM one_row
|> SELECT layer(text_input(&a), text_input(&b)) AS chart";
    let errors = pass::errors(text);
    assert_eq!(
        errors,
        [
            (
                "`text_input(...)` is a control, not a layer of a plot, so it does not go as a positional argument of `layer`".to_string(),
                "text_input(&a)".to_string(),
            ),
            (
                "`text_input(...)` is a control, not a layer of a plot, so it does not go as a positional argument of `layer`".to_string(),
                "text_input(&b)".to_string(),
            ),
        ]
    );
    let text = "DECLARE a STRING DEFAULT ''; DECLARE b STRING DEFAULT '';
IMPORT MODULE avenger.controls.text_input;
FROM one_row
|> SELECT layer(controls => [text_input(&a), text_input(&b)]) AS chart";
    let errors = pass::errors(text);
    assert!(
        errors.iter().any(|(message, at)| message
            .contains("a `layer` with only `tools` or `controls` has no plot that holds them")
            && at == "layer(controls => [text_input(&a), text_input(&b)])"),
        "{errors:?}"
    );
    // Duplicate `controls => [...]` is rejected.
    let dup = "DECLARE a STRING DEFAULT ''; DECLARE b STRING DEFAULT '';
IMPORT MODULE avenger.controls.text_input;
FROM penguins
|> AGGREGATE mark_symbol(
    x => bill_length_mm,
    y => bill_depth_mm,
    controls => [text_input(&a, id => 'a')],
    controls => [text_input(&b, id => 'b')],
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
        "DECLARE a STRING DEFAULT '';
FROM one_row
|> SELECT text_input(&a) AS chart
|> AGGREGATE layer_agg(chart) AS chart",
    )
    .await;
    assert!(error.contains("has a component at its root"), "{error}");
    // A widget does not join a concat through a layer.
    let error = run_error(
        "DECLARE a STRING DEFAULT '';
FROM penguins
|> AGGREGATE layer(
    hconcat(mark_symbol(x => bill_length_mm, y => bill_depth_mm)),
    controls => [text_input(&a)],
   ) AS chart",
    )
    .await;
    assert!(error.contains("has a concat at its root"), "{error}");
}

#[tokio::test]
async fn a_concat_places_each_widget_in_a_cell() {
    let chart = chart(
        "DECLARE first STRING DEFAULT ''; DECLARE second STRING DEFAULT '';
FROM one_row
|> SELECT vconcat(
    text_input(&first, id => 'first'),
    text_input(&second, id => 'second'),
   ) AS chart",
    )
    .await;
    let Some(Node::Concat(concat)) = &chart.root().node else {
        panic!("a concat")
    };
    assert_eq!(concat.direction, proto::Direction::Column as i32);
    let keys: Vec<&str> = (concat.children.iter())
        .map(|child| match &child.node {
            Some(Node::Component(comp)) => comp.scope.as_ref().unwrap().id.as_str(),
            other => panic!("a component node, not {other:?}"),
        })
        .collect();
    assert_eq!(keys, ["first", "second"]);
    assert_eq!(chart.resolve().widgets.len(), 2);

    // A widget stands beside a plot.
    let chart = self::chart(
        "DECLARE query STRING DEFAULT '';
FROM penguins
|> AGGREGATE hconcat(
    text_input(&query),
    mark_symbol(x => bill_length_mm, y => bill_depth_mm),
   ) AS chart",
    )
    .await;
    let Some(Node::Concat(concat)) = &chart.root().node else {
        panic!("a concat")
    };
    assert!(matches!(concat.children[0].node, Some(Node::Component(_))));
    assert!(matches!(concat.children[1].node, Some(Node::Plot(_))));
}

#[tokio::test]
async fn a_widget_draws_in_one_place_of_its_chart() {
    // The charts of the groups each hold the widget in a cell.
    let error = run_error(
        "DECLARE query STRING DEFAULT '';
FROM UNNEST(['a', 'b']) AS k
|> SELECT k, text_input(&query, id => 'query') AS chart
|> AGGREGATE vconcat_agg(chart ORDER BY k) AS chart",
    )
    .await;
    assert!(
        error.contains("vconcat_agg()") && error.contains("`query`"),
        "{error}"
    );
    // Even identical declarations inside separate plots conflict.
    let pair = "DECLARE query STRING DEFAULT '';
FROM penguins
|> AGGREGATE hconcat(
    mark_symbol(
        x => bill_length_mm,
        y => bill_depth_mm,
        controls => [text_input(&query, id => 'query')],
    ),
    mark_symbol(
        x => bill_length_mm,
        y => flipper_length_mm,
        controls => [text_input(&query, id => 'query')],
    ),
   ) AS chart";
    let errors = pass::errors(&with_imports(pair));
    assert!(
        errors
            .iter()
            .any(|(m, _)| m.contains("ID `query` is already declared")),
        "{errors:?}"
    );
}

#[tokio::test]
async fn a_facet_of_widgets_is_an_error() {
    let error = run_error(
        "DECLARE query STRING DEFAULT '';
FROM UNNEST(['a', 'b']) AS k
|> SELECT k, text_input(&query) AS chart
|> AGGREGATE facet_column(chart, k) AS chart",
    )
    .await;
    assert!(
        error.contains("facet_column()")
            && error.contains("one instance `text_input_1` of a component"),
        "{error}"
    );
}

#[test]
fn widgets_accept_only_variables_and_reject_obsolete_options() {
    let text = with_imports("DECLARE f SELECTION; FROM one_row |> SELECT text_input(&f) AS chart");
    let errors = pass::errors(&text);
    assert!(
        errors
            .iter()
            .any(|(message, _)| message.contains("variable")),
        "{text}: {errors:?}"
    );
    let errors = pass::errors(&with_imports(
        "DECLARE v STRING DEFAULT ''; FROM one_row |> SELECT text_input(&v, comparison => 'at_least') AS chart",
    ));
    assert!(
        errors
            .iter()
            .any(|(message, _)| message.contains("no parameter") && message.contains("comparison")),
        "{errors:?}"
    );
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
async fn a_variable_starts_from_its_default() {
    // A `DEFAULT` that is a query gives the first value of the widget.
    let chart = self::chart(
        "DECLARE pick STRING DEFAULT (FROM penguins |> AGGREGATE MIN(species));
FROM one_row |> SELECT text_input(&pick) AS chart",
    )
    .await;
    assert_eq!(
        variables(&chart),
        [("pick".to_string(), "Adelie".to_string())]
    );
    // A `SET` of another variable reads the variable, and the widget keeps the `DEFAULT`.
    let chart = self::chart(
        "DECLARE pick STRING DEFAULT 'Adelie';
DECLARE upper STRING;
SET upper = UPPER(pick);
FROM one_row |> SELECT text_input(&pick) AS chart",
    )
    .await;
    assert_eq!(
        variables(&chart),
        [("pick".to_string(), "Adelie".to_string())]
    );
}

#[tokio::test]
async fn a_variable_widget_composes_with_a_plot() {
    // A concat holds the widget in a cell, beside a plot, and its chart declares the variable.
    let chart = self::chart(&format!(
        "DECLARE query STRING DEFAULT 'Adelie';
{CARS}
|> AGGREGATE hconcat(
    text_input(&query, id => 'query'),
    mark_symbol(x => horsepower, y => horsepower),
   ) AS chart"
    ))
    .await;
    let Some(Node::Concat(concat)) = &chart.root().node else {
        panic!("a concat")
    };
    assert_eq!(concat.children.len(), 2);
    assert_eq!(
        variables(&chart),
        [("query".to_string(), "Adelie".to_string())]
    );
    // A hosted component contributes its editor binding to the plot.
    let chart = self::chart(&format!(
        "DECLARE trend STRING DEFAULT 'flat';
{CARS}
|> AGGREGATE mark_symbol(x => horsepower, y => horsepower, controls => [text_input(&trend)]) AS chart"
    ))
    .await;
    assert_eq!(chart.tree().widgets[0].widget.variable(), Some("trend"));
    assert_eq!(
        variables(&chart),
        [("trend".to_string(), "flat".to_string())]
    );
}

/// The errors of the variables that widgets set, which the analysis reports over the whole
/// script: a widget in one statement checks the `SET`s and the widgets of every other.
#[test]
fn the_errors_of_the_variables_of_widgets_are_of_the_whole_script() {
    let input = "FROM one_row |> SELECT text_input(&query) AS chart";
    let cases = [
        // No `SET` assigns the variable of a widget, before the widget or after it.
        (
            format!("DECLARE query STRING DEFAULT 'a';\nSET query = 'b';\n{input}"),
            "the widget `text_input_1` sets `query`, so SET can't assign it: give `query` its first \
             value with the `DEFAULT` of its `DECLARE`, and SET another variable to a value \
             that reads `query`",
            "query",
            1,
        ),
        (
            format!("DECLARE query STRING DEFAULT 'a';\n{input};\nSET query = 'b';\nFROM penguins"),
            "the widget `text_input_1` sets `query`, so SET can't assign it",
            "query",
            2,
        ),
        (
            format!(
                "DECLARE query STRING DEFAULT 'a';\nDECLARE other STRING;\nSET (other, query) = ('x', \
                 'y');\n{input}"
            ),
            "the widget `text_input_1` sets `query`, so SET can't assign it",
            "query",
            1,
        ),
        // One widget sets a variable: two calls without an `id` are two widgets.
        (
            format!("DECLARE query STRING DEFAULT 'a';\n{input};\n{input}"),
            "the widgets `text_input_1` and `text_input_2` set `query`, and one widget sets a variable. Give this widget a variable of its own",
            "query",
            2,
        ),
        (
            "DECLARE query STRING DEFAULT 'a';
FROM one_row
|> SELECT hconcat(
    text_input(&query, id => 'a'),
    text_input(&query, id => 'b'),
   ) AS chart"
                .to_string(),
            "the widgets `a` and `b` set `query`, and one widget sets a variable",
            "query",
            2,
        ),
        // Case differences do not introduce a second writer.
        (
            "DECLARE query STRING DEFAULT 'x';
FROM one_row |> SELECT text_input(&query, id => 'a') AS chart;
FROM one_row |> SELECT text_input(&query, id => 'A') AS chart"
                .to_string(),
            "component ID `a` is already declared in this scope",
            "'A'",
            0,
        ),
        // Each ID has one defining call, even for different variables.
        (
            "DECLARE query STRING DEFAULT 'x';
DECLARE more STRING DEFAULT 'y';
FROM one_row |> SELECT text_input(&query, id => 'a') AS chart;
FROM one_row |> SELECT text_input(&more, id => 'a') AS chart"
                .to_string(),
            "component ID `a` is already declared in this scope",
            "'a'",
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
    // Other statements and cells can still read the output.
    for text in [
        "DECLARE query STRING DEFAULT 'a'; FROM one_row |> SELECT text_input(&query, id => 'query') AS a; FROM one_row |> SELECT query AS b".to_string(),
        "DECLARE picked STRING;\nFROM penguins |> AGGREGATE radio(&picked, island) AS chart"
            .to_string(),
        format!(
            "DECLARE query STRING DEFAULT 'a';\nDECLARE upper STRING;\nSET upper = UPPER(query);\n{input}"
        ),
    ] {
        assert_eq!(pass::errors(&with_imports(&text)), [], "{text}");
    }
    // A target that the call gives by name is the target of a widget too.
    let named = "DECLARE query STRING DEFAULT 'a';\nSET query = 'b';\nFROM one_row |> SELECT \
                 text_input(placeholder => 'Find', target => &query) AS chart";
    let errors = pass::errors(&with_imports(named));
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].0.contains("so SET can't assign it"), "{errors:?}");
    // The analysis names the variables that widgets set, with their types.
    let analysis = pass::analysis(&with_imports(&format!(
        "DECLARE query STRING DEFAULT 'a';\nDECLARE other INT64 DEFAULT 1;\n{input}"
    )));
    let variables: Vec<(&str, &arrow::datatypes::DataType)> = (analysis.widget_variables.iter())
        .map(|variable| (variable.name.as_str(), &variable.data_type))
        .collect();
    assert_eq!(
        variables,
        [("query", &arrow::datatypes::DataType::Utf8View)]
    );
}

#[tokio::test]
async fn a_value_of_the_variable_of_a_widget_reaches_the_rows_through_a_set() {
    use avenger_sql::analysis::Overrides;
    use datafusion::common::ScalarValue;
    let text = format!(
        "DECLARE query STRING DEFAULT 'a';
DECLARE other STRING DEFAULT 'z';
DECLARE upper STRING;
{IMPORTS}SET upper = UPPER(query);
FROM one_row |> SELECT text_input(&query) AS controls;
FROM penguins |> SELECT CONCAT(upper, other) AS label |> LIMIT 1"
    );
    let analysis = pass::analysis(&text);
    assert_eq!(pass::errors(&text), []);
    let ctx = pass::session();
    // The rows of the last query depend on each variable that they read, and on `query`
    // through the `SET` of `upper`.
    let query = (analysis
        .planned_query(&Default::default(), &ctx, &Overrides::new())
        .await)
        .unwrap();
    let reads: Vec<&str> = query.variable_reads.iter().map(String::as_str).collect();
    assert_eq!(reads, ["other", "query", "upper"]);
    // A value of the variable takes the place of its `DEFAULT`, and the `SET` reads it.
    let overrides = Overrides::from([("query".to_string(), ScalarValue::from("hi"))]);
    let tables = avenger_sql::data::ScriptTables::default();
    let variables = (analysis.variables(&tables, &ctx, &overrides).await).unwrap();
    let values: Vec<(String, String)> = variables
        .into_iter()
        .map(|(k, v)| (k, v.to_string()))
        .collect();
    assert_eq!(
        values,
        [
            ("query".to_string(), "hi".to_string()),
            ("other".to_string(), "z".to_string()),
            ("upper".to_string(), "HI".to_string()),
        ]
    );
    // The query of the widget names its variable and reads no value of it.
    let widget = pass::analysis(&with_imports(
        "DECLARE query STRING DEFAULT 'a';\nFROM one_row |> SELECT text_input(&query) AS controls",
    ));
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
            Some(Node::Plot(plot)) => {
                let mut widgets = Vec::new();
                for control in &plot.controls {
                    collect_widgets(control, &mut widgets);
                }
                plots.push(widgets.into_iter().map(|w| w.id.clone()).collect());
            }
            Some(Node::Concat(concat)) => {
                concat.children.iter().for_each(|child| walk(child, plots))
            }
            Some(Node::Wrap(wrap)) => wrap.children.iter().for_each(|child| walk(child, plots)),
            Some(Node::Component(p)) => p.children.iter().for_each(|child| walk(child, plots)),
            Some(Node::Layout(p)) => p.children.iter().for_each(|child| walk(child, plots)),
            Some(Node::Text(_) | Node::Widget(_) | Node::Empty(_)) | None => {}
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

/// Two widgets of two ids in the two plots of an `hconcat` are two widgets, each in the guide
/// area of its own plot.
#[tokio::test]
async fn the_widgets_of_two_ids_in_two_plots_are_two_widgets() {
    let chart = chart(
        "DECLARE left_q STRING DEFAULT '';
DECLARE right_q STRING DEFAULT '';
FROM penguins
|> AGGREGATE hconcat(
    mark_symbol(x => bill_length_mm, y => bill_depth_mm,
          controls => [text_input(&left_q, id => 'left')]),
    mark_symbol(x => flipper_length_mm, y => bill_depth_mm,
          controls => [text_input(&right_q, id => 'right')]),
   ) AS chart",
    )
    .await;
    assert_eq!(widgets_of_plots(&chart), [["line"], ["line"]]);
    let widgets = drawn(&chart);
    let keys: Vec<&str> = widgets.iter().map(|widget| widget.id.as_str()).collect();
    assert_eq!(keys, ["left.line", "right.line"]);
    for widget in &widgets {
        assert!(
            widget
                .leaf
                .as_deref()
                .is_some_and(|path| path.contains(".plot.controls[0].component.")),
            "{}: {:?}",
            widget.id,
            widget.leaf
        );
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
             tools => [select(&brush)], id => {id}) AS chart"
        )
    };
    let input = "FROM one_row |> SELECT text_input(&f, id => 'depth') AS chart";
    let cases = [
        // A mark, then a widget of its id in another statement.
        (
            format!(
                "DECLARE f STRING DEFAULT ''; DECLARE brush SELECTION;\n{};\n{input}",
                mark("'depth'")
            ),
            "the id `depth` names a mark and this component, and an id names one part of the \
             charts of a script: give this component another `id`",
            "'depth'",
            1,
        ),
        // A widget, then a mark of its id.
        (
            format!(
                "DECLARE f STRING DEFAULT ''; DECLARE brush SELECTION;\n{input};\n{}",
                mark("'depth'")
            ),
            "the id `depth` names a component and this mark, and an id names one part",
            "'depth'",
            1,
        ),
        // A mark that selects nothing has its id too.
        (
            format!(
                "DECLARE f STRING DEFAULT ''; DECLARE brush SELECTION;\nFROM penguins |> AGGREGATE mark_bar(x => species, y => \
                 COUNT(*), id => 'depth') AS chart;\n{input}"
            ),
            "the id `depth` names a mark and this component",
            "'depth'",
            1,
        ),
        // The plot of a layer has the id of the layer, whose call starts before its widget's.
        (
            "DECLARE f STRING DEFAULT ''; DECLARE brush SELECTION;
FROM penguins
|> AGGREGATE layer(
    mark_bar(x => species, y => COUNT(*)),
    controls => [text_input(&f, id => 'depth')],
    id => 'depth'
   ) AS chart"
                .to_string(),
            "the id `depth` names a layer and this component",
            "'depth'",
            0,
        ),
        // A concat has an id too, and its call starts before the call of its widget.
        (
            "DECLARE f STRING DEFAULT ''; DECLARE brush SELECTION;
FROM penguins
|> AGGREGATE hconcat(
    text_input(&f, id => 'depth'),
    mark_bar(x => species, y => COUNT(*)),
    id => 'depth'
   ) AS chart"
                .to_string(),
            "the id `depth` names a composition and this component",
            "'depth'",
            0,
        ),
        // An id that a call writes can be the id that the pass generates for another call.
        (
            format!(
                "DECLARE f STRING DEFAULT ''; DECLARE brush SELECTION;\nFROM one_row |> SELECT text_input(&f) AS \
                 chart;\n{}",
                mark("'text_input_1'")
            ),
            "the id `text_input_1` names a component and this mark",
            "'text_input_1'",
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
        "DECLARE f STRING DEFAULT ''; DECLARE brush SELECTION;\n{IMPORTS}{};\n{input}",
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
    let declare = "DECLARE query STRING DEFAULT '';\nDECLARE brush SELECTION;\nIMPORT MODULE avenger.controls.text_input;\nIMPORT MODULE avenger.tools.*;\n";
    let marked = format!(
        "{declare}FROM penguins |> AGGREGATE vconcat(text_input(&query), \
         mark_symbol(x => bill_length_mm, y => body_mass_g, tools => [select(selection => &brush)])) AS chart"
    );
    assert_eq!(found(&marked), []);
    let text = format!("{declare}FROM one_row |> SELECT text_input(query) AS chart");
    let at = text.find("query)").unwrap();
    assert_eq!(
        found(&text),
        [(
            "`query` is the target that text_input writes, and a call marks what it writes with `&`"
                .to_string(),
            "query".to_string(),
            Some("write `&query`".to_string()),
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
    let text = format!(
        "{declare}FROM one_row |> SELECT text_input(&query, placeholder => &'Find') AS chart"
    );
    let at = text.find("&'Find'").unwrap();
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
async fn text_input_is_a_scalar_and_requires_an_import() {
    let body = "DECLARE q STRING DEFAULT ''; FROM UNNEST([1,2,3]) AS n |> SELECT IF(n > 1, c.text_input(&q), NULL) AS chart";
    assert!(!pass::errors(body).is_empty());
    let sql = format!("IMPORT MODULE avenger.controls AS c; {body}");
    let batches = pass::run(&sql).await.unwrap();
    let values: Vec<_> = batches
        .iter()
        .flat_map(|b| (0..b.num_rows()).map(|i| b.column(0).is_valid(i)))
        .collect();
    assert_eq!(values, [false, true, true]);
    assert!(
        pass::charts(&sql.replace("|> SELECT", "|> WHERE FALSE |> SELECT"))
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn text_input_binds_only_supplied_outputs_in_role_order() {
    let live=chart("DECLARE q STRING DEFAULT 'hi'; FROM one_row |> SELECT text_input(&q, placeholder => 'Find') AS chart").await;
    assert_eq!(
        live.tree().widgets[0]
            .widget
            .variable_names()
            .collect::<Vec<_>>(),
        ["q"]
    );
    let submit=chart("DECLARE q STRING DEFAULT ''; DECLARE n INT64; FROM one_row |> SELECT text_input(&q, update => 'submit', clear_on_submit => TRUE, submissions => &n) AS chart").await;
    assert_eq!(
        submit.tree().widgets[0]
            .widget
            .variable_names()
            .collect::<Vec<_>>(),
        ["q", "n"]
    );
    let count = submit.variables().iter().find(|v| v.name == "n").unwrap();
    assert_eq!(
        array_value_to_string(submit.value(count.initial.as_ref().unwrap()), 0).unwrap(),
        "0"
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
        ("", "id => 'fi' || 'eld'", "string literal"),
        ("", "width => 44", "width"),
        ("", "update => 'blur'", "submit"),
        ("", "update => NULL", "submit"),
        ("", "submissions => &q", "separate"),
        ("DECLARE n INT64;", "&n", "argument"),
        ("", "domain => ['x']", "domain"),
    ] {
        let sql=with_imports(&format!("DECLARE q STRING DEFAULT ''; {declaration} FROM one_row |> SELECT text_input(&q, {option}) AS chart"));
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
FROM one_row |> SELECT text_input(&phrase,submissions => &count_out) AS chart;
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
        FROM one_row |> SELECT text_input(&q, submissions => &attempts) AS chart";
    let analysis = pass::analysis(text);
    assert_eq!(pass::errors(text), []);
    let values = analysis
        .variables(&Default::default(), &pass::session(), &Default::default())
        .await
        .unwrap();
    assert!(values.contains(&("seen".into(), ScalarValue::from(1_i64))));
}

#[test]
fn text_input_rejects_duplicate_ids_and_multiple_writers() {
    let script = |tail: &str| {
        with_imports(&format!(
            "DECLARE q STRING DEFAULT ''; DECLARE n INT64; DECLARE m INT64;
         FROM one_row |> SELECT text_input(&q, id => 'field', submissions => &n,
             update => 'submit', clear_on_submit => TRUE) AS chart; {tail}"
        ))
    };
    let copy = |opts: &str| {
        script(&format!(
            "FROM one_row |> SELECT text_input(&q, id => 'field', {opts}) AS chart"
        ))
    };
    for opts in [
        "submissions => &n, update => 'submit', clear_on_submit => TRUE",
        "submissions => &m",
    ] {
        let errors = pass::errors(&copy(opts));
        assert!(
            errors.iter().any(|(m, _)| m.contains("already declared")),
            "{errors:?}"
        );
    }
    let errors = pass::errors(&script("SET n = 3"));
    assert!(
        errors.iter().any(|(m, _)| m.contains("SET can't assign")),
        "{errors:?}"
    );
}

#[tokio::test]
async fn text_input_rejects_a_null_seed_after_binding() {
    let error = planning_error(
        "DECLARE q STRING DEFAULT 'old';
        DECLARE seed STRING DEFAULT CAST(NULL AS STRING);
        FROM one_row |> SELECT text_input(&q, update => 'submit', initial_text => seed) AS chart",
    )
    .await;
    assert!(error.contains("initial_text must be a non-null"), "{error}");
}

#[tokio::test]
async fn interval_widget_domains_must_be_exact() {
    for (widget, ty) in [("radio", "INTERVAL"), ("checkboxes", "ARRAY<INTERVAL>")] {
        let query=with_imports(&format!("DECLARE f {ty}; FROM UNNEST([INTERVAL 1 MONTH,INTERVAL 1 DAY]) AS d |> AGGREGATE {widget}(&f,d) AS chart"));
        let errors = pass::analysis(&query).diagnostics;
        assert!(
            errors.iter().any(|d| d.message.contains("INTERVAL family")),
            "{errors:?}"
        );
    }
}

#[tokio::test]
async fn a_widget_cannot_take_the_self_name() {
    let sql = "DECLARE enabled STRING;
        FROM one_row |> SELECT text_input(&enabled, id => '.') AS chart";
    let error = pass::run(&with_imports(sql)).await.unwrap_err().join(" ");
    assert!(error.contains("cannot name a widget"), "{error}");
}
