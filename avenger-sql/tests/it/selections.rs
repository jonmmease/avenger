//! Selections: `DECLARE name SELECTION`, its options, its reads as tests of rows, and their
//! states, which a run binds.

use crate::pass;

use std::sync::Arc;

use avenger_selection::{Clause, Condition, Resolution, SelectionState};
use avenger_sql::analysis::{Analysis, Overrides};
use datafusion::arrow::array::StringArray;

mod imported {
    use super::pass;
    use avenger_sql::analysis::Analysis;

    const IMPORTS: &str = "IMPORT MODULE avenger.tools.*;\n";

    pub fn with_imports(text: &str) -> String {
        use avenger_sql_syntax::ast::{self, AstNode};
        if text.contains("IMPORT MODULE") {
            return text.to_string();
        }
        let parse = avenger_sql_syntax::parse(text);
        let mut last_decl = None;
        for stmt in parse.syntax().children().filter_map(ast::Stmt::cast) {
            if let ast::Stmt::DeclareStmt(decl) = stmt {
                last_decl = Some(decl.syntax().clone());
            } else {
                break;
            }
        }
        let Some(decl) = last_decl else {
            return format!("{IMPORTS}{text}");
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
        format!("{}\n{IMPORTS}{}", &text[..end], &text[end..])
    }

    pub fn analysis(text: &str) -> Analysis {
        pass::analysis(&with_imports(text))
    }

    pub fn errors(text: &str) -> Vec<(String, String)> {
        pass::errors(&with_imports(text))
    }

    pub async fn charts(text: &str) -> Vec<avenger_chart::Chart> {
        pass::charts(&with_imports(text)).await
    }

    pub async fn run(text: &str) -> Result<Vec<arrow::record_batch::RecordBatch>, Vec<String>> {
        pass::run(&with_imports(text)).await
    }
}

/// The analysis of `text`, which has no errors.
fn analysis(text: &str) -> Analysis {
    let analysis = imported::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{text}: {:?}",
        analysis.diagnostics
    );
    analysis
}

#[test]
fn a_script_declares_selections_of_each_resolution() {
    let analysis = pass::analysis(
        "DECLARE brush SELECTION;
DECLARE picks SELECTION OPTIONS (resolution = 'union');
DECLARE one SELECTION OPTIONS (resolution = 'GLOBAL');
FROM penguins",
    );
    let declared: Vec<(&str, Resolution)> = (analysis.selections.iter())
        .map(|selection| (selection.name.as_str(), selection.resolution))
        .collect();
    assert_eq!(
        declared,
        [
            ("brush", Resolution::Intersect),
            ("picks", Resolution::Union),
            ("one", Resolution::Global),
        ]
    );
    // A selection plans nothing: the script's one statement is its query.
    assert_eq!(analysis.statements.len(), 1);
}

#[test]
fn a_misuse_of_a_selection_is_an_error_at_its_place() {
    let cases = [
        (
            "DECLARE b SELECTION DEFAULT 1;\nFROM penguins",
            "a SELECTION takes no DEFAULT",
            "1",
        ),
        (
            "DECLARE b SELECTION OPTIONS (color = 'red');\nFROM penguins",
            "Unknown option color",
            "color",
        ),
        (
            "DECLARE b SELECTION OPTIONS (resolution = 'all');\nFROM penguins",
            "Unknown resolution 'all'",
            "'all'",
        ),
        (
            "DECLARE n INT64 OPTIONS (resolution = 'union');\nFROM penguins",
            "resolution is an option of a DECLARE ... SELECTION",
            "resolution",
        ),
        (
            "DECLARE b SELECTION;\nDECLARE b INT64 DEFAULT 1;\nFROM penguins",
            "Variable 'b' redeclaration",
            "b",
        ),
        (
            "DECLARE b SELECTION;\nSET b = 1;\nFROM penguins",
            "SET of a selection requires a supported predicate",
            "1",
        ),
        (
            "DECLARE b SELECTION;\nDECLARE n BOOL DEFAULT b;\nFROM penguins",
            "`b` is a selection, which tests rows, not a value",
            "b",
        ),
        (
            "DECLARE b SELECTION;\nFROM penguins |> WHERE b = TRUE",
            "a selection tests rows, so it combines with AND, OR, and NOT",
            "b = TRUE",
        ),
        (
            "FROM penguins |> WHERE selected(species)",
            "`species` is not a selection of the script",
            "species",
        ),
        (
            "DECLARE b SELECTION;\nFROM penguins |> WHERE selected(b, empty => 'some')",
            "`empty` is 'all' or 'none'",
            "empty => 'some'",
        ),
        (
            "DECLARE b SELECTION;\nFROM penguins |> WHERE selected(b, exclude => 3)",
            "`exclude` takes the id of a mark",
            "exclude => 3",
        ),
    ];
    for (text, message, at) in cases {
        let errors = imported::errors(text);
        assert!(
            (errors.iter()).any(|(found, range)| found.contains(message) && range == at),
            "{text}: {errors:?}"
        );
    }
}

/// A state of `resolution` whose clause of `owner` selects the penguins of `species`.
fn species(owner: &str, species: &str) -> SelectionState {
    let condition = Condition::values("species", None, Arc::new(StringArray::from(vec![species])));
    SelectionState::new(
        Resolution::Global,
        vec![Clause::new(owner).condition(condition)],
    )
}

/// The value of the one row of the last query of `text`, with the states `states` of its
/// selections, as a string.
async fn value(text: &str, states: &[(&str, SelectionState)]) -> String {
    let ctx = pass::session();
    let analysis = analysis(text);
    let mut query = analysis
        .planned_query(&Default::default(), &ctx, &Overrides::new())
        .await
        .unwrap();
    for (name, state) in states {
        assert!(
            query.selections.contains_key(*name),
            "{text} declares {name}"
        );
        query.selections.insert(name.to_string(), state.clone());
    }
    let batches = query
        .dataframe(&ctx)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    let column = batches[0].column(0);
    datafusion::arrow::util::display::array_value_to_string(column, 0).unwrap()
}

#[tokio::test]
async fn a_read_of_a_selection_tests_each_row_by_its_state() {
    let count = "DECLARE brush SELECTION;\nFROM penguins |> WHERE brush |> AGGREGATE COUNT(*) AS n";
    // An empty selection selects every row.
    assert_eq!(value(count, &[]).await, "344");
    let adelie = species("scatter", "Adelie");
    assert_eq!(value(count, &[("brush", adelie.clone())]).await, "152");
    // A selection reads as a boolean anywhere that rows are in scope.
    let countif = "DECLARE brush SELECTION;\nFROM penguins |> AGGREGATE COUNTIF(brush) AS n";
    assert_eq!(value(countif, &[("brush", adelie.clone())]).await, "152");
    let not = "DECLARE brush SELECTION;\nFROM penguins |> WHERE NOT brush AND island = 'Dream' |> AGGREGATE COUNT(*) AS n";
    assert_eq!(value(not, &[("brush", adelie.clone())]).await, "68");
    // `empty => 'none'` selects no row while the selection is empty.
    let none = "DECLARE brush SELECTION;\nFROM penguins |> WHERE selected(brush, empty => 'none') |> AGGREGATE COUNT(*) AS n";
    assert_eq!(value(none, &[]).await, "0");
    // `exclude` skips the clauses of the marks that it names.
    let exclude = "DECLARE brush SELECTION;\nFROM penguins |> WHERE selected(brush, exclude => 'scatter') |> AGGREGATE COUNT(*) AS n";
    assert_eq!(value(exclude, &[("brush", adelie.clone())]).await, "344");
    let others = "DECLARE brush SELECTION;\nFROM penguins |> WHERE selected(brush, exclude => ['bars', 'map']) |> AGGREGATE COUNT(*) AS n";
    assert_eq!(value(others, &[("brush", adelie)]).await, "152");
}

#[tokio::test]
async fn exclude_skips_the_clauses_of_the_tools_of_an_instance_by_its_id() {
    // The owner of the clause of a mark of an instance is its id qualified by the instance, as
    // the renderer writes it (both explicit `mass.bars` and generated `mass.mark_bar_1`).
    let mass = |owner: &str, low: f64, high: f64| {
        let ends = Arc::new(datafusion::arrow::array::Float64Array::from(vec![
            low, high,
        ]));
        SelectionState::new(
            Resolution::Global,
            vec![Clause::new(owner).condition(Condition::Range {
                column: "body_mass_g".into(),
                channel: None,
                ends,
                exclude_start: false,
                exclude_end: false,
                cells: None,
            })],
        )
    };
    let script = |filter: &str| {
        format!(
            "DECLARE f SELECTION;
CREATE COMPONENT brush_histogram(INOUT sel SELECTION, v FLOAT64)
BEGIN
  FROM GROUP ROWS
  |> AGGREGATE mark_bar(x => bin(v), y => COUNT(*),
       tools => [select(&sel, type => interval(channels => ['x']))], id => 'bars') AS chart;
END;
CREATE TABLE controls AS (
  FROM penguins |> AGGREGATE brush_histogram(&f, body_mass_g, id => 'mass') AS chart
);
FROM penguins |> WHERE {filter} |> AGGREGATE COUNT(*) AS n"
        )
    };
    assert_eq!(
        value(&script("f"), &[("f", mass("mass.bars", 3000.0, 4000.0))]).await,
        "161"
    );
    for exclude in ["'mass'", "'mass.bars'"] {
        let skipped = script(&format!("selected(f, exclude => {exclude})"));
        assert_eq!(
            value(&skipped, &[("f", mass("mass.bars", 3000.0, 4000.0))]).await,
            "344",
            "{exclude}"
        );
    }
    // Anonymous mark with generated id inside component instance is also excluded by instance id.
    let anon = |filter: &str| {
        format!(
            "DECLARE f SELECTION;
CREATE COMPONENT brush_histogram(INOUT sel SELECTION, v FLOAT64)
BEGIN
  FROM GROUP ROWS
  |> AGGREGATE mark_bar(x => bin(v), y => COUNT(*),
       tools => [select(&sel, type => interval(channels => ['x']))]) AS chart;
END;
CREATE TABLE controls AS (
  FROM penguins |> AGGREGATE brush_histogram(&f, body_mass_g, id => 'mass') AS chart
);
FROM penguins |> WHERE {filter} |> AGGREGATE COUNT(*) AS n"
        )
    };
    assert_eq!(
        value(
            &anon("selected(f, exclude => 'mass')"),
            &[("f", mass("mass.mark_bar_1", 3000.0, 4000.0))]
        )
        .await,
        "344"
    );
}

#[tokio::test]
async fn a_select_tool_writes_a_selection_that_every_chart_declares() {
    use avenger_chart::proto::{layer_tool::Kind, SelectionResolution};
    let script = |item: &str| {
        format!(
            "DECLARE brush SELECTION;
DECLARE picks SELECTION OPTIONS (resolution = 'union');
DECLARE one SELECTION OPTIONS (resolution = 'global');
FROM penguins |> AGGREGATE {item} AS chart"
        )
    };
    let scatter = imported::charts(&script(
        "mark_symbol(x => bill_length_mm, y => body_mass_g, id => 'scatter', \
         tools => [select(&brush, type => interval(channels => ['x']))])",
    ))
    .await;
    let bars = imported::charts(&script("mark_bar(x => species, y => COUNT(*))")).await;
    for chart in [&scatter[0], &bars[0]] {
        let declared: Vec<(&str, SelectionResolution)> = (chart.selections().iter())
            .map(|selection| (selection.name.as_str(), selection.resolution()))
            .collect();
        assert_eq!(
            declared,
            [
                ("brush", SelectionResolution::Intersect),
                ("one", SelectionResolution::Global),
                ("picks", SelectionResolution::Union),
            ]
        );
    }
    let Some(avenger_chart::proto::node::Node::Plot(plot)) = &scatter[0].root().node else {
        panic!("a plot");
    };
    let Some(avenger_chart::proto::plot::Coord::Cartesian(cartesian)) = &plot.coord else {
        panic!("a Cartesian plot");
    };
    let layer = &cartesian.layers[0];
    assert_eq!(layer.id, "scatter");
    let Some(Kind::Select(select)) = &layer.tools[0].kind else {
        panic!("a select tool");
    };
    assert_eq!(select.selection, "brush");
}

#[tokio::test]
async fn a_box_selects_cells_of_one_pixel_or_of_its_cell_and_no_cells_with_a_cell_of_0() {
    use avenger_chart::proto::{layer_tool::Kind, select};
    let script = |interval: &str| {
        format!(
            "DECLARE brush SELECTION;
FROM penguins
|> AGGREGATE mark_symbol(x => bill_length_mm, y => body_mass_g,
     tools => [select(&brush, type => {interval})]) AS chart"
        )
    };
    // The cell of the box, as the chart declares it.
    let declared = |chart: &avenger_chart::Chart| -> Option<f64> {
        let Some(avenger_chart::proto::node::Node::Plot(plot)) = &chart.root().node else {
            panic!("a plot");
        };
        let Some(avenger_chart::proto::plot::Coord::Cartesian(cartesian)) = &plot.coord else {
            panic!("a Cartesian plot");
        };
        let Some(Kind::Select(select)) = &cartesian.layers[0].tools[0].kind else {
            panic!("a select tool");
        };
        let Some(select::Type::Interval(interval)) = &select.r#type else {
            panic!("a box");
        };
        interval.cell
    };
    // A box without options leaves its cell to the format, whose default is one pixel, and a
    // cell of 0 is a box of exact ranges.
    let cases = [
        ("interval()", None),
        ("interval(cell => 4)", Some(4.0)),
        ("interval(cell => 0)", Some(0.0)),
    ];
    for (interval, expected) in cases {
        let charts = imported::charts(&script(interval)).await;
        assert_eq!(declared(&charts[0]), expected, "{interval}");
    }
    // A cell is not negative.
    let errors = imported::run(&script("interval(cell => -1)"))
        .await
        .unwrap_err();
    assert!(
        errors.iter().any(|error| error.contains("at least 0")),
        "{errors:?}"
    );
    // Lasso cell option mirrors interval, and is rejected for keyed or channel lassos.
    let declared_lasso = |chart: &avenger_chart::Chart| -> Option<f64> {
        let Some(avenger_chart::proto::node::Node::Plot(plot)) = &chart.root().node else {
            panic!("a plot");
        };
        let Some(avenger_chart::proto::plot::Coord::Cartesian(cartesian)) = &plot.coord else {
            panic!("a Cartesian plot");
        };
        let Some(Kind::Select(select)) = &cartesian.layers[0].tools[0].kind else {
            panic!("a select tool");
        };
        let Some(select::Type::Lasso(lasso)) = &select.r#type else {
            panic!("a lasso");
        };
        lasso.cell
    };
    for (lasso, expected) in [
        ("lasso()", None),
        ("lasso(cell => 4)", Some(4.0)),
        ("lasso(cell => 0)", Some(0.0)),
    ] {
        let charts = imported::charts(&script(lasso)).await;
        assert_eq!(declared_lasso(&charts[0]), expected, "{lasso}");
    }
    for (bad, needle) in [
        ("lasso(cell => -1)", "at least 0"),
        (
            "lasso(channels => ['x'], cell => 2)",
            "only a lasso of rows takes `cell`",
        ),
    ] {
        let errors = imported::run(&script(bad)).await.unwrap_err();
        assert!(
            errors.iter().any(|error| error.contains(needle)),
            "{bad}: {errors:?}"
        );
    }
    let keyed_script = "DECLARE brush SELECTION;
FROM penguins
|> AGGREGATE mark_symbol(x => bill_length_mm, y => body_mass_g, keys => ['species'],
     tools => [select(&brush, type => lasso(keyed => TRUE, cell => 2))]) AS chart";
    let errors = imported::run(keyed_script).await.unwrap_err();
    assert!(
        errors
            .iter()
            .any(|error| error.contains("only a lasso of rows takes `cell`")),
        "keyed lasso cell: {errors:?}"
    );
}

/// The id of the first layer of the plot of `chart`.
fn layer_id(chart: &avenger_chart::Chart) -> String {
    let Some(avenger_chart::proto::node::Node::Plot(plot)) = &chart.root().node else {
        panic!("a plot");
    };
    let Some(avenger_chart::proto::plot::Coord::Cartesian(cartesian)) = &plot.coord else {
        panic!("a Cartesian plot");
    };
    cartesian.layers[0].id.clone()
}

#[tokio::test]
async fn a_mark_with_a_select_tool_and_no_id_takes_a_generated_id() {
    use avenger_chart::{charts_from_arrow, Decode};
    let text = "DECLARE brush SELECTION;
FROM penguins
|> AGGREGATE
     mark_symbol(x => bill_length_mm, y => body_mass_g, tools => [select(&brush)]) AS first,
     mark_bar(x => species, y => COUNT(*), tools => [select(&brush, type => point(channels => ['x']))]) AS second,
     mark_bar(x => species, y => COUNT(*)) AS plain";
    let batches = imported::run(text).await.unwrap();
    let ids: Vec<String> = ["first", "second", "plain"]
        .into_iter()
        .map(|name| {
            let column = batches[0].column_by_name(name).unwrap();
            let chart = charts_from_arrow(column, Decode::Auto)
                .unwrap()
                .remove(0)
                .unwrap();
            layer_id(&chart)
        })
        .collect();
    assert_eq!(ids, ["mark_symbol_1", "mark_bar_2", ""]);
}

/// Two marks that write one selection without a resolution each keep their own clause: their
/// charts declare the selection with the default resolution, which intersects the clauses.
#[tokio::test]
async fn the_marks_that_write_a_selection_without_a_resolution_intersect_their_clauses() {
    use avenger_chart::{charts_from_arrow, proto::SelectionResolution, Decode};
    let text = "DECLARE brush SELECTION;
FROM penguins
|> AGGREGATE
     mark_symbol(x => bill_length_mm, y => body_mass_g, tools => [select(&brush)]) AS first,
     mark_bar(x => species, y => COUNT(*), tools => [select(&brush, type => point(channels => ['x']))]) AS second";
    let batches = imported::run(text).await.unwrap();
    for name in ["first", "second"] {
        let column = batches[0].column_by_name(name).unwrap();
        let chart = charts_from_arrow(column, Decode::Auto)
            .unwrap()
            .remove(0)
            .unwrap();
        let declared: Vec<(&str, SelectionResolution)> = (chart.selections().iter())
            .map(|selection| (selection.name.as_str(), selection.resolution()))
            .collect();
        assert_eq!(declared, [("brush", SelectionResolution::Intersect)]);
    }
}

/// The encoding of the channel `channel` of the first layer of `chart`, a symbol layer.
fn symbol_encoding(
    chart: &avenger_chart::Chart,
    channel: impl Fn(&avenger_chart::proto::SymbolMark) -> Option<&avenger_chart::proto::Encoding>,
) -> avenger_chart::proto::Encoding {
    let Some(avenger_chart::proto::node::Node::Plot(plot)) = &chart.root().node else {
        panic!("a plot");
    };
    let Some(avenger_chart::proto::plot::Coord::Cartesian(cartesian)) = &plot.coord else {
        panic!("a Cartesian plot");
    };
    let Some(avenger_chart::proto::cartesian_layer::Mark::Symbol(symbol)) =
        &cartesian.layers[0].mark
    else {
        panic!("a symbol layer");
    };
    channel(symbol).cloned().expect("the channel's encoding")
}

#[tokio::test]
async fn a_case_or_an_if_of_selections_restyles_a_channel() {
    use avenger_chart::proto::{
        conditional_value::Kind, encoding, predicate::Predicate, EmptySelection,
    };
    let charts = imported::charts(
        "DECLARE brush SELECTION;
DECLARE picks SELECTION;
FROM penguins
|> AGGREGATE mark_symbol(
     x => bill_length_mm,
     y => body_mass_g,
     fill => CASE WHEN brush THEN species WHEN selected(picks, empty => 'none') THEN 'red' ELSE value('lightgray') END,
     opacity => IF(NOT brush OR picks, value(0.2), value(0.9)),
     tools => [select(&brush)]) AS chart",
    )
    .await;
    let fill = symbol_encoding(&charts[0], |symbol| symbol.fill.as_ref());
    assert!(
        matches!(fill.kind, Some(encoding::Kind::DirectValue(_))),
        "{fill:?}"
    );
    let predicates: Vec<Predicate> = (fill.conditional.iter())
        .map(|value| value.predicate.clone().unwrap().predicate.unwrap())
        .collect();
    let [Predicate::Selected(brush), Predicate::Selected(picks)] = predicates.as_slice() else {
        panic!("two selections, in the order of their WHENs: {predicates:?}");
    };
    assert_eq!(
        (brush.selection.as_str(), brush.empty()),
        ("brush", EmptySelection::All)
    );
    assert_eq!(
        (picks.selection.as_str(), picks.empty()),
        ("picks", EmptySelection::None)
    );
    assert!(matches!(
        fill.conditional[0].kind,
        Some(Kind::ScaledField(_))
    ));
    assert!(matches!(
        fill.conditional[1].kind,
        Some(Kind::DirectValue(_))
    ));
    let opacity = symbol_encoding(&charts[0], |symbol| symbol.opacity.as_ref());
    let Some(Predicate::Any(any)) = &opacity.conditional[0].predicate.as_ref().unwrap().predicate
    else {
        panic!("an OR of selections: {opacity:?}");
    };
    assert!(matches!(
        any.predicates[0].predicate,
        Some(Predicate::Negate(_))
    ));
}

#[test]
fn a_restyle_that_a_conditional_encoding_cannot_hold_is_an_error() {
    let script = |channel: &str| {
        format!(
            "DECLARE brush SELECTION;
FROM penguins |> AGGREGATE mark_symbol(x => bill_length_mm, y => body_mass_g, {channel}) AS chart"
        )
    };
    let cases = [
        (
            "fill => CASE WHEN brush AND island = 'Dream' THEN species ELSE value('gray') END",
            "a restyle's condition combines selections with AND, OR, and NOT",
        ),
        (
            "fill => CASE WHEN brush THEN species END",
            "a CASE of a channel over selections takes an ELSE",
        ),
        (
            "fill => CASE WHEN selected(brush, exclude => 'a') THEN species ELSE value('gray') END",
            "its `selected` takes no `exclude`",
        ),
        (
            "fill => CONCAT(IF(brush, 'a', 'b'), species)",
            "a channel reads a selection through a CASE WHEN or an IF of selections",
        ),
    ];
    for (channel, message) in cases {
        let text = script(channel);
        let errors = imported::errors(&text);
        assert!(
            (errors.iter()).any(|(found, _)| found.contains(message)),
            "{channel}: {errors:?}"
        );
    }
}

#[tokio::test]
async fn a_mark_that_computes_statistics_restyles_by_a_selection() {
    let charts = imported::charts(
        "DECLARE picks SELECTION;
FROM penguins
|> AGGREGATE mark_bar(x => species, y => COUNT(*), fill => IF(picks, value('red'), value('gray')),
     tools => [select(&picks, type => point(channels => ['x']))]) AS chart",
    )
    .await;
    assert_eq!(charts.len(), 1);
    assert_eq!(charts[0].selections()[0].name, "picks");
}

/// The messages of the warnings of `text`, and the text at each.
fn warnings(text: &str) -> Vec<(String, String)> {
    let text = imported::with_imports(text);
    (pass::analysis(&text).warnings.iter())
        .map(|warning| {
            let range = std::ops::Range::<usize>::from(warning.range);
            (warning.message.clone(), text[range].to_string())
        })
        .collect()
}

/// A script whose last statement draws a scatter of penguins whose box writes `brush`, after the
/// statements `before`.
fn with_scatter(before: &str, scatter: &str) -> String {
    format!(
        "DECLARE brush SELECTION;
{before}
FROM penguins |> AGGREGATE mark_symbol({scatter}, tools => [select(&brush)]) AS chart"
    )
}

#[test]
fn a_read_of_a_selection_needs_the_fields_that_its_tools_test() {
    let scatter = "x => body_mass_g, y => bill_length_mm, id => 'scatter'";
    // A query over rows that lack a field of the box.
    let text = with_scatter(
        "CREATE TABLE counts AS (FROM penguins |> AGGREGATE COUNT(*) AS n GROUP BY species);
FROM counts |> WHERE brush;",
        scatter,
    );
    let errors = imported::errors(&text);
    assert!(
        (errors.iter()).any(|(message, at)| at == "brush"
            && message.starts_with("`brush` tests `body_mass_g`, which these rows lack")),
        "{errors:?}"
    );
    // The rows of penguins carry both fields.
    let text = with_scatter("FROM penguins |> WHERE brush;", scatter);
    assert!(
        imported::errors(&text).is_empty(),
        "{:?}",
        imported::errors(&text)
    );
    // A restyle of bars of counts, whose items lack the fields.
    let text = "DECLARE brush SELECTION;
FROM penguins
|> AGGREGATE
     mark_bar(x => species, y => COUNT(*), fill => IF(brush, value('red'), value('gray'))) AS bars,
     mark_symbol(x => body_mass_g, y => bill_length_mm, tools => [select(&brush)]) AS chart";
    let errors = imported::errors(text);
    assert!(
        (errors.iter()).any(|(message, _)| message
            .starts_with("`brush` tests `body_mass_g`, which the items of this mark lack")),
        "{errors:?}"
    );
    // A channel's `selection_field` names the column that the clauses test.
    let text = with_scatter(
        "FROM penguins |> WHERE brush;",
        "x => x(body_mass_g / 1000, selection_field => 'body_mass_g'), y => bill_length_mm",
    );
    assert!(
        imported::errors(&text).is_empty(),
        "{:?}",
        imported::errors(&text)
    );
    let text = with_scatter(
        "FROM penguins |> WHERE brush;",
        "x => body_mass_g / 1000, y => bill_length_mm",
    );
    assert!(!imported::errors(&text).is_empty());
}

#[test]
fn a_tool_of_a_binned_channel_tests_the_column_that_its_bins_divide() {
    // A histogram draws its bins from a column under the name of the column that they divide,
    // so a read of its brush over rows with that column needs no `selection_field`.
    let script = |rows: &str, x: &str| {
        format!(
            "DECLARE brush SELECTION;
{rows} |> WHERE brush |> AGGREGATE COUNT(*) AS n;
{rows}
|> AGGREGATE mark_bar(x => {x}, y => COUNT(*),
     tools => [select(&brush, type => interval(channels => ['x']))]) AS chart"
        )
    };
    let dates = "FROM UNNEST([DATE '2024-01-05', DATE '2024-02-03']) AS d";
    for (rows, x, field) in [
        (
            "FROM penguins",
            "bin(body_mass_g, maxbins => 20)",
            "body_mass_g",
        ),
        (
            "FROM penguins",
            "x(bin(body_mass_g), title => 'Mass')",
            "body_mass_g",
        ),
        (dates, "timeunit(d, unit => 'month')", "d"),
    ] {
        let analysis = analysis(&script(rows, x));
        assert_eq!(
            analysis.selections[0].fields,
            Some(vec![field.to_string()]),
            "{x}"
        );
    }
    // The bins of another expression test a column that the rows lack, under its text.
    let errors = imported::errors(&script("FROM penguins", "bin(body_mass_g / 1000)"));
    assert!(
        (errors.iter()).any(|(message, _)| message
            .starts_with("`brush` tests `body_mass_g / 1000`, which these rows lack")),
        "{errors:?}"
    );
    // A restyle of the bars tests their bins, which a range of the binned column covers, by
    // their own tool and by the tool of another mark.
    for tools in [
        "mark_bar(x => bin(body_mass_g), y => COUNT(*),
     fill => IF(brush, value('red'), value('gray')),
     tools => [select(&brush, type => point(channels => ['x'], toggle => TRUE))]) AS chart",
        "mark_bar(x => bin(body_mass_g), y => COUNT(*),
     fill => IF(brush, value('red'), value('gray'))) AS bars,
     mark_symbol(x => body_mass_g, y => bill_length_mm,
     tools => [select(&brush, type => interval(channels => ['x']))]) AS chart",
    ] {
        let text = format!("DECLARE brush SELECTION;\nFROM penguins\n|> AGGREGATE {tools}");
        assert!(
            imported::errors(&text).is_empty(),
            "{:?}",
            imported::errors(&text)
        );
    }
}

#[tokio::test]
async fn a_binned_channel_draws_a_column_under_the_name_of_the_column_that_its_bins_divide() {
    let charts = imported::charts(
        "DECLARE brush SELECTION;
FROM penguins
|> AGGREGATE mark_bar(x => bin(body_mass_g), y => COUNT(*),
     tools => [select(&brush, type => interval(channels => ['x']))]) AS chart",
    )
    .await;
    let Some(avenger_chart::proto::node::Node::Plot(plot)) = &charts[0].root().node else {
        panic!("a plot");
    };
    let Some(avenger_chart::proto::plot::Coord::Cartesian(cartesian)) = &plot.coord else {
        panic!("a Cartesian plot");
    };
    let Some(avenger_chart::proto::cartesian_layer::Mark::Bar(bar)) = &cartesian.layers[0].mark
    else {
        panic!("a bar");
    };
    // The box tests the column of `x`, since the channel names no selection field.
    let x = bar.x.as_ref().unwrap();
    assert_eq!(
        x.kind,
        Some(avenger_chart::proto::encoding::Kind::ScaledField(
            "body_mass_g".into()
        ))
    );
    assert_eq!(x.selection_field, "");
}

/// The charts of the column `chart` of `batches`.
fn chart_column(
    batches: Vec<datafusion::arrow::record_batch::RecordBatch>,
) -> Vec<avenger_chart::Chart> {
    (batches.iter())
        .flat_map(|batch| {
            let column = batch.column_by_name("chart").expect("a chart column");
            avenger_chart::charts_from_arrow(column, avenger_chart::Decode::Auto).unwrap()
        })
        .map(Option::unwrap)
        .collect()
}

#[tokio::test]
async fn a_select_tool_over_a_parameter_of_a_function_tests_the_column_of_the_call() {
    let text = "DECLARE f SELECTION;
CREATE AGGREGATE FUNCTION hist(v FLOAT64) AS ((
  FROM GROUP ROWS
  |> AGGREGATE mark_bar(x => bin(v), y => COUNT(*),
       fill => IF(f, value('steelblue'), value('lightgray')),
       tools => [select(&f, type => interval(channels => ['x']))], id => 'bars')
));
FROM penguins |> AGGREGATE hist(body_mass_g) AS controls;
FROM penguins |> WHERE f |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm) AS chart";
    // The brush tests `body_mass_g`, so the read over the rows of `penguins` holds, and so does
    // the restyle of the bars, whose bins divide the column.
    assert!(
        imported::errors(text).is_empty(),
        "{:?}",
        imported::errors(text)
    );
    let analysis = imported::analysis(text);
    assert_eq!(
        analysis.selections[0].fields,
        Some(vec!["body_mass_g".to_string()])
    );
    let drawn = text.replace("AS controls", "AS chart").replace(
        "\nFROM penguins |> WHERE f |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm) AS chart",
        "",
    );
    let charts = chart_column(imported::run(&drawn).await.unwrap());
    let Some(avenger_chart::proto::node::Node::Plot(plot)) = &charts[0].root().node else {
        panic!("a plot");
    };
    let Some(avenger_chart::proto::plot::Coord::Cartesian(cartesian)) = &plot.coord else {
        panic!("a Cartesian plot");
    };
    let Some(avenger_chart::proto::cartesian_layer::Mark::Bar(bar)) = &cartesian.layers[0].mark
    else {
        panic!("a bar");
    };
    // The bars draw the bins of the body's column `v`, and their clauses test the call's column.
    let x = bar.x.as_ref().unwrap();
    assert_eq!(
        x.kind,
        Some(avenger_chart::proto::encoding::Kind::ScaledField(
            "v".into()
        ))
    );
    assert_eq!(x.selection_field, "body_mass_g");
    // A function called over the same column in the script tests it without a selection field.
    let same = (drawn.replace("hist(v FLOAT64)", "hist(body_mass_g FLOAT64)"))
        .replace("bin(v)", "bin(body_mass_g)");
    let charts = chart_column(imported::run(&same).await.unwrap());
    let Some(avenger_chart::proto::node::Node::Plot(plot)) = &charts[0].root().node else {
        panic!("a plot");
    };
    let Some(avenger_chart::proto::plot::Coord::Cartesian(cartesian)) = &plot.coord else {
        panic!("a Cartesian plot");
    };
    let Some(avenger_chart::proto::cartesian_layer::Mark::Bar(bar)) = &cartesian.layers[0].mark
    else {
        panic!("a bar");
    };
    assert_eq!(bar.x.as_ref().unwrap().selection_field, "");
}

#[test]
fn exclude_names_a_mark_that_writes_the_selection() {
    let text = with_scatter(
        "FROM penguins |> WHERE selected(brush, exclude => ['scatter', 'nope']);",
        "x => body_mass_g, y => bill_length_mm, id => 'scatter'",
    );
    let errors = imported::errors(&text);
    assert_eq!(
        errors,
        [(
            "`nope` is not the `id` of a mark whose select tool writes `brush`, which `exclude` names"
                .to_string(),
            "'nope'".to_string()
        )]
    );
}

#[test]
fn a_mark_that_filters_by_its_own_selection_gets_a_warning() {
    let text = "DECLARE brush SELECTION;
FROM penguins
|> WHERE brush
|> AGGREGATE mark_symbol(x => body_mass_g, y => bill_length_mm, id => 'scatter', tools => [select(&brush)]) AS chart";
    let found = warnings(text);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].1, "brush");
    assert!(
        found[0]
            .0
            .ends_with("skip its clauses with `selected(brush, exclude => 'scatter')`"),
        "{found:?}"
    );
    let text = text.replace("WHERE brush", "WHERE selected(brush, exclude => 'scatter')");
    assert!(warnings(&text).is_empty());
    // A filter of another query of the statement, which the mark's rows never pass through.
    let text = "DECLARE brush SELECTION;
FROM penguins
|> AGGREGATE mark_symbol(x => body_mass_g, y => bill_length_mm, id => 'scatter', tools => [select(&brush)]) AS chart
|> CROSS JOIN (FROM penguins |> WHERE brush |> AGGREGATE mark_bar(x => species, y => COUNT(*)) AS bars)";
    assert!(warnings(text).is_empty(), "{:?}", warnings(text));
    assert!(
        imported::errors(text).is_empty(),
        "{:?}",
        imported::errors(text)
    );
}

/// A selection records the columns that the clauses of its tools test: the channels' columns of
/// an interval, the keys of a point selection, none when no tool of the script writes it, and
/// `None` when a tool's columns are unknown.
#[test]
fn a_selection_records_the_columns_of_its_tools() {
    let fields = |text: &str, name: &str| -> Option<Vec<String>> {
        let analysis = imported::analysis(text);
        assert!(
            analysis.diagnostics.is_empty(),
            "{:?}",
            analysis.diagnostics
        );
        let selection = (analysis.selections.iter())
            .find(|selection| selection.name == name)
            .unwrap();
        selection.fields.clone()
    };
    let mark = |tools: &str| {
        format!(
            "DECLARE brush SELECTION;
FROM penguins
|> AGGREGATE mark_symbol(x => body_mass_g, y => flipper_length_mm, tools => [{tools}]) AS chart"
        )
    };
    let interval = mark("select(&brush, type => interval(channels => ['x']))");
    assert_eq!(
        fields(&interval, "brush"),
        Some(vec!["body_mass_g".to_string()])
    );
    // A click without channels and a keyed lasso test the keys of their mark.
    let keyed = |tool: &str| {
        format!(
            "DECLARE brush SELECTION;
FROM penguins
|> AGGREGATE mark_symbol(x => body_mass_g, y => flipper_length_mm, keys => ['species'],
     tools => [select(&brush, type => {tool})]) AS chart"
        )
    };
    for tool in ["point()", "lasso(keyed => TRUE)"] {
        assert_eq!(
            fields(&keyed(tool), "brush"),
            Some(vec!["species".to_string()]),
            "{tool}"
        );
    }
    // A click and a lasso through channels test the columns that the channels record.
    let clicked = mark("select(&brush, type => point(channels => ['y']))");
    assert_eq!(
        fields(&clicked, "brush"),
        Some(vec!["flipper_length_mm".to_string()])
    );
    let lassoed = mark("select(&brush, type => lasso(channels => ['x']))");
    assert_eq!(
        fields(&lassoed, "brush"),
        Some(vec!["body_mass_g".to_string()])
    );
    let path = mark("select(&brush, type => lasso())");
    assert_eq!(
        fields(&path, "brush"),
        Some(vec![
            "body_mass_g".to_string(),
            "flipper_length_mm".to_string()
        ])
    );
    let unwritten = "DECLARE brush SELECTION;\nFROM penguins |> WHERE brush";
    assert_eq!(fields(unwritten, "brush"), Some(Vec::new()));
    // A click without channels on a mark without keys has nothing to select by.
    let unkeyed = mark("select(&brush, type => point())");
    let errors = imported::errors(&unkeyed);
    assert!(
        (errors.iter()).any(|(message, at)| at == "select(&brush, type => point())"
            && message.starts_with(
                "point() selects instances by the `keys` of its mark, which names none"
            )),
        "{errors:?}"
    );
}

#[tokio::test]
async fn a_click_without_channels_selects_by_the_keys_of_its_mark() {
    // The keys of a mark call are the keys of its layer.
    let charts = imported::charts(
        "DECLARE picks SELECTION;
FROM penguins
|> AGGREGATE mark_bar(x => species, y => COUNT(*), keys => ['species'],
     tools => [select(&picks, type => point())]) AS chart",
    )
    .await;
    let Some(avenger_chart::proto::node::Node::Plot(plot)) = &charts[0].root().node else {
        panic!("a plot");
    };
    let Some(avenger_chart::proto::plot::Coord::Cartesian(cartesian)) = &plot.coord else {
        panic!("a Cartesian plot");
    };
    assert_eq!(cartesian.layers[0].keys, ["species"]);
}

#[tokio::test]
async fn a_click_through_bins_selects_their_range() {
    let histogram = |tool: &str| {
        format!(
            "DECLARE picks SELECTION;
FROM penguins
|> AGGREGATE mark_bar(x => bin(body_mass_g), y => COUNT(*),
     tools => [select(&picks, type => {tool})]) AS chart"
        )
    };
    imported::charts(&histogram("point(channels => ['x'], toggle => TRUE)")).await;
    imported::charts(&histogram("point(channels => ['x', 'y'])")).await;
    // With `toggle`, the bins are the one channel of the click, and a lasso selects through no
    // bins.
    for (tool, reason) in [
        (
            "point(channels => ['x', 'y'], toggle => TRUE)",
            "the one channel of a point selection with `toggle`",
        ),
        (
            "lasso(channels => ['x'])",
            "a lasso does not select through",
        ),
    ] {
        let errors = imported::run(&histogram(tool)).await.unwrap_err();
        assert!(
            errors.iter().any(|error| error.contains(reason)),
            "{tool}: {errors:?}"
        );
    }
}

#[tokio::test]
async fn the_keys_of_a_mark_are_columns_of_its_table() {
    let script = |mark: &str| {
        format!(
            "DECLARE picks SELECTION;
FROM penguins
|> AGGREGATE {mark} AS chart"
        )
    };
    // The table of a scatter holds the column of its key, which no channel draws, so a click
    // selects the clicked point by it.
    let charts = imported::charts(&script(
        "mark_symbol(x => bill_length_mm, y => body_mass_g, keys => ['species', 'island'],
     tools => [select(&picks, type => point())])",
    ))
    .await;
    let Some(avenger_chart::proto::node::Node::Plot(plot)) = &charts[0].root().node else {
        panic!("a plot");
    };
    let Some(avenger_chart::proto::plot::Coord::Cartesian(cartesian)) = &plot.coord else {
        panic!("a Cartesian plot");
    };
    let layer = &cartesian.layers[0];
    assert_eq!(layer.keys, ["species", "island"]);
    let table = charts[0].table(layer.table.as_ref().unwrap());
    let columns: Vec<&str> = (table.schema_ref().fields().iter())
        .map(|field| field.name().as_str())
        .collect();
    assert_eq!(
        columns,
        ["bill_length_mm", "body_mass_g", "species", "island"]
    );
    // A key that a channel draws adds no column.
    let charts = imported::charts(&script(
        "mark_symbol(x => bill_length_mm, y => body_mass_g, keys => ['body_mass_g'])",
    ))
    .await;
    assert_eq!(charts[0].tables()[0].num_columns(), 2);
    // A key is a column of the rows that the mark draws. Bars of counts draw one row for each
    // species, so their keys are among their groups.
    imported::charts(&script(
        "mark_bar(x => species, y => COUNT(*), keys => ['species'])",
    ))
    .await;
    // The analysis reports a key that is no column of those rows, at the keys.
    for (mark, at, reason) in [
        (
            "mark_symbol(x => bill_length_mm, y => body_mass_g, keys => ['name'])",
            "['name']",
            "`name` is not a column of the rows of this mark",
        ),
        (
            "mark_bar(x => species, y => COUNT(*), keys => ['island'])",
            "['island']",
            "`island` is not a column of the rows of this mark, which computes statistics",
        ),
        // A key is a plain column. A click reads bins and lumps through their channel.
        (
            "mark_bar(x => bin(body_mass_g), y => COUNT(*), keys => ['body_mass_g'])",
            "['body_mass_g']",
            "`body_mass_g` is a column of bins, which a key does not name",
        ),
        (
            "mark_bar(x => lump(island, n => 2), y => COUNT(*), keys => ['island'])",
            "['island']",
            "`island` is a column of lumps, which a key does not name",
        ),
    ] {
        let errors = imported::errors(&script(mark));
        assert!(
            (errors.iter()).any(|(message, place)| place == at && message.starts_with(reason)),
            "{mark}: {errors:?}"
        );
        assert_eq!(errors.len(), 1, "{mark}: {errors:?}");
    }
}

#[tokio::test]
async fn a_panel_filter_reads_sibling_clauses_even_before_its_writer() {
    let script = |filter: &str| {
        format!(
            "DECLARE picked SELECTION;
         FROM penguins |> WHERE {filter} |> AGGREGATE COUNT(*) AS n;
         FROM penguins |> AGGREGATE mark_symbol(x => body_mass_g, id => 'mass',
           tools => [select(&picked, type => interval(channels => ['x']))]) AS chart GROUP BY island
         |> AGGREGATE facet_wrap(chart, island) AS chart;
         FROM penguins |> WHERE {filter} |> AGGREGATE COUNT(*) AS n"
        )
    };
    let only = |island: &str, mass: f64| {
        Clause::new("mass")
            .partition("island", island)
            .condition(Condition::values(
                "body_mass_g",
                None,
                Arc::new(datafusion::arrow::array::Float64Array::from(vec![mass])),
            ))
    };
    let states = [(
        "picked",
        SelectionState::new(
            Resolution::Intersect,
            vec![only("Biscoe", -1.), only("Dream", -2.)],
        ),
    )];
    let by_partition = script("selected(picked, exclude_partition => ['mass'])");
    assert_eq!(value(&by_partition, &states).await, "0");
    assert_eq!(
        value(&script("selected(picked, exclude => 'mass')"), &states).await,
        "344"
    );
    let one = [(
        "picked",
        SelectionState::new(Resolution::Intersect, vec![only("Dream", -1.)]),
    )];
    assert_eq!(value(&by_partition, &one).await, "124");
    let missing = by_partition.replacen(
        "FROM penguins |> WHERE",
        "FROM penguins |> SELECT body_mass_g |> WHERE",
        1,
    );
    let errors = imported::errors(&missing);
    assert!(
        errors
            .iter()
            .any(|(message, _)| message.contains("panel column") && message.contains("island")),
        "{errors:?}"
    );
}

#[tokio::test]
async fn navigate_selection_analysis_validation_and_warnings() {
    // 1. Cartesian navigate(selection => &vp) and channels => ['x'] infer written_selections,
    //    fields, and generated plot id; plain navigate() does not write or require id.
    let a = analysis(
        "DECLARE vp SELECTION;
         FROM penguins |> AGGREGATE mark_symbol(
             x => body_mass_g, y => bill_length_mm,
             tools => [navigate(selection => &vp)]
         ) AS chart;",
    );
    let q = a
        .planned_query(&Default::default(), &pass::session(), &Overrides::new())
        .await
        .unwrap();
    assert!(q.written_selections.contains("vp"));
    assert_eq!(
        a.selections[0].fields.as_deref(),
        Some(&["body_mass_g".to_string(), "bill_length_mm".to_string()][..])
    );
    let charts = imported::charts(
        "DECLARE vp SELECTION;
         FROM penguins |> AGGREGATE mark_symbol(
             x => body_mass_g, y => bill_length_mm,
             tools => [navigate(selection => &vp, channels => ['x'])]
         ) AS chart;",
    )
    .await;
    let plot = &charts[0].resolve().tree.plots[0].plot;
    assert!(!plot.id.is_empty());

    let plain = analysis(
        "FROM penguins |> AGGREGATE mark_symbol(
             x => body_mass_g, y => bill_length_mm,
             tools => [navigate()]
         ) AS chart;",
    );
    let plain_q = plain
        .planned_query(&Default::default(), &pass::session(), &Overrides::new())
        .await
        .unwrap();
    assert!(plain_q.written_selections.is_empty());

    // 2. Orthogonal geo works; non-orthogonal geo fails validation.
    let geo_ok = imported::charts(
        "DECLARE vp SELECTION;
         FROM penguins |> AGGREGATE mark_geo_symbol(
             longitude => body_mass_g, latitude => bill_length_mm,
             coord => geo(projection => projection(type => 'mercator')),
             tools => [navigate(selection => &vp)]
         ) AS chart;",
    )
    .await;
    assert!(!geo_ok[0].resolve().tree.plots[0].plot.id.is_empty());

    let geo_bad = imported::run(
        "DECLARE vp SELECTION;
         FROM penguins |> AGGREGATE mark_geo_symbol(
             longitude => body_mass_g, latitude => bill_length_mm,
             coord => geo(projection => projection(type => 'equal_earth')),
             tools => [navigate(selection => &vp)]
         ) AS chart;",
    )
    .await;
    let err = format!("{geo_bad:?}");
    assert!(err.contains("unrotated orthogonal projection"), "{err}");

    // 3. Undeclared selection and TOOLS DEFAULT rejection.
    let errs = imported::errors(
        "FROM penguins |> AGGREGATE mark_symbol(
             x => body_mass_g, y => bill_length_mm,
             tools => [navigate(selection => &missing)]
         ) AS chart;",
    );
    assert!(
        errs.iter()
            .any(|(m, _)| m.contains("a navigate tool writes a selection")),
        "{errs:?}"
    );
    let default_errs = imported::errors(
        "DECLARE vp SELECTION;
         CREATE MARK m(x FLOAT64, tools TOOLS DEFAULT [navigate(selection => &vp)]) BEGIN
             FROM GROUP ROWS |> AGGREGATE mark_symbol(x => x, y => x, tools => plot_tools(tools)) AS chart;
         END;
         FROM penguins |> AGGREGATE m(body_mass_g) AS chart;",
    );
    assert!(
        default_errs
            .iter()
            .any(|(m, _)| m.contains("cannot be used in a TOOLS DEFAULT")),
        "{default_errs:?}"
    );

    // 4. Coexisting select(&brush) succeeds on the shared plot id, while select(&vp) in
    //    overlapping modes fails validation.
    let both_ok = imported::charts(
        "DECLARE vp SELECTION;
         DECLARE brush SELECTION;
         FROM penguins |> AGGREGATE mark_symbol(
             x => body_mass_g, y => bill_length_mm,
             tools => [navigate(selection => &vp), select(&brush)]
         ) AS chart;",
    )
    .await;
    assert!(!both_ok[0].resolve().tree.plots[0].plot.id.is_empty());

    let conflict = imported::run(
        "DECLARE vp SELECTION;
         FROM penguins |> AGGREGATE mark_symbol(
             x => body_mass_g, y => bill_length_mm,
             tools => [navigate(selection => &vp), select(&vp)]
         ) AS chart;",
    )
    .await;
    let err = format!("{conflict:?}");
    assert!(
        err.contains("two tools of one owner write the selection `vp`"),
        "{err}"
    );

    // 5. Self-filtering on vp warns.
    let self_filter = imported::analysis(
        "DECLARE vp SELECTION;
         FROM penguins |> WHERE vp |> AGGREGATE mark_symbol(
             x => body_mass_g, y => bill_length_mm,
             tools => [navigate(selection => &vp)]
         ) AS chart;",
    );
    assert!(
        self_filter.warnings.iter().any(|w| w
            .message
            .contains("filters the rows of the mark that writes it")),
        "{:?}",
        self_filter.warnings
    );
}
