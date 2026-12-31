//! The refinement of the syntax highlighter's ranges by the semantic model: the roles of the
//! names that the pass resolved, and the strings that a parameter takes as one value of a set.

use crate::pass;

use std::sync::Arc;

use avenger_sql::analysis::Analysis;
use avenger_sql_syntax::{highlight, parse, FunctionRole, Highlight, NameRole};
use datafusion::datasource::MemTable;

/// The ranges of `text`, refined by `analysis`: their text and class, without the classes of
/// tokens other than names and strings.
fn refined(text: &str, analysis: &Analysis) -> Vec<(String, Highlight)> {
    let mut ranges = highlight(&parse(text).syntax());
    analysis.model.refine_highlights(&mut ranges);
    ranges
        .into_iter()
        .filter(|range| {
            matches!(
                range.highlight,
                Highlight::Name(_) | Highlight::String | Highlight::EnumValue
            )
        })
        .map(|range| (text[range.range].to_string(), range.highlight))
        .collect()
}

/// The class of the `nth` range of `ranges` whose text is `word`, from 0.
fn class(ranges: &[(String, Highlight)], word: &str, nth: usize) -> Highlight {
    (ranges.iter())
        .filter(|(text, _)| text == word)
        .nth(nth)
        .map(|(_, highlight)| *highlight)
        .unwrap_or_else(|| panic!("no range {nth} of `{word}` in {ranges:?}"))
}

fn name(role: NameRole) -> Highlight {
    Highlight::Name(role)
}

fn function(role: FunctionRole) -> Highlight {
    name(NameRole::Function(role))
}

#[test]
fn names_take_the_roles_of_their_definitions() {
    let text = "DECLARE lo FLOAT64 DEFAULT 3000;\n\
                SET lo = avenger.previous.lo + 1;\n\
                CREATE FUNCTION half(v FLOAT64) AS (v / 2);\n\
                CREATE TABLE FUNCTION evens(k INT64) AS (FROM t |> WHERE MOD(x, k) = 0);\n\
                CREATE FUNCTION heavy(v FLOAT64) AS (v > lo);\n\
                FROM penguins AS p\n\
                |> WHERE p.body_mass_g > lo\n\
                |> EXTEND half(p.body_mass_g) AS half_mass, UPPER(island) AS isle,\n\
                   ROW_NUMBER() OVER (ORDER BY body_mass_g) AS place, STRUCT(island AS home) AS info\n\
                |> EXTEND info.home AS home\n\
                |> AGGREGATE COUNT(*) AS n GROUP BY species;\n\
                FROM evens(2);\n\
                FROM t |> MATCH_RECOGNIZE(ORDER BY x MEASURES FIRST(a.s) AS first_s PATTERN (a+) DEFINE a AS x > 0)";
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let ranges = refined(text, &analysis);
    // Variables, where the syntax gives a column.
    assert_eq!(class(&ranges, "lo", 1), name(NameRole::Variable));
    assert_eq!(class(&ranges, "lo", 2), name(NameRole::Variable));
    // In a temporary function's body, then in a WHERE.
    assert_eq!(class(&ranges, "lo", 3), name(NameRole::Variable));
    assert_eq!(class(&ranges, "lo", 4), name(NameRole::Variable));
    // A range variable and its column, where the syntax gives a column and a field.
    assert_eq!(class(&ranges, "p", 1), name(NameRole::RangeVariable));
    assert_eq!(class(&ranges, "body_mass_g", 0), name(NameRole::Column));
    // A field of a struct stays a field, and a definition keeps its class.
    assert_eq!(class(&ranges, "info", 1), name(NameRole::Column));
    assert_eq!(class(&ranges, "home", 1), name(NameRole::Field));
    assert_eq!(class(&ranges, "p", 0), name(NameRole::Alias));
    // A pattern variable that qualifies a column.
    assert_eq!(class(&ranges, "a", 0), name(NameRole::RangeVariable));
    // The roles of functions.
    assert_eq!(class(&ranges, "half", 1), function(FunctionRole::Scalar));
    assert_eq!(class(&ranges, "UPPER", 0), function(FunctionRole::Scalar));
    assert_eq!(
        class(&ranges, "ROW_NUMBER", 0),
        function(FunctionRole::Window)
    );
    assert_eq!(
        class(&ranges, "COUNT", 0),
        function(FunctionRole::Aggregate)
    );
    assert_eq!(class(&ranges, "evens", 1), function(FunctionRole::Table));
    assert_eq!(
        class(&ranges, "FIRST", 0),
        function(FunctionRole::Aggregate)
    );
}

#[test]
fn avengers_functions_and_their_enum_values() {
    let text = "FROM penguins\n\
                |> EXTEND stack(body_mass_g, offset => 'normalize') OVER (PARTITION BY island ORDER BY species) AS share,\n\
                   lump(island, n => 2, null_category => 'drop', other => 'Rest') OVER () AS isle\n\
                |> AGGREGATE mark_bar(x => species, y => y(share.end, title => 'Share'), fill => value('red'), orient => 'vertical') AS chart;\n\
                FROM sales |> CALL impute(isl, [sp], m, method => 'avg')";
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let ranges = refined(text, &analysis);
    assert_eq!(
        class(&ranges, "stack", 0),
        function(FunctionRole::Transform)
    );
    assert_eq!(class(&ranges, "lump", 0), function(FunctionRole::Transform));
    assert_eq!(
        class(&ranges, "impute", 0),
        function(FunctionRole::Transform)
    );
    assert_eq!(class(&ranges, "mark_bar", 0), function(FunctionRole::Mark));
    // The channel function `y` after the parameter `y`, and the marker `value`.
    assert_eq!(class(&ranges, "y", 1), function(FunctionRole::Constructor));
    assert_eq!(
        class(&ranges, "value", 0),
        function(FunctionRole::Constructor)
    );
    // The strings of a set, and the strings of any value.
    for value in ["'normalize'", "'drop'", "'vertical'", "'avg'"] {
        assert_eq!(class(&ranges, value, 0), Highlight::EnumValue, "{value}");
    }
    assert_eq!(class(&ranges, "'Rest'", 0), Highlight::String);
    assert_eq!(class(&ranges, "'Share'", 0), Highlight::String);
}

#[test]
fn a_widget_and_its_target() {
    let text = "DECLARE picks STRING DEFAULT '' WITH STREAM;\n\
                IMPORT MODULE avenger.controls.text_input;\n\
                FROM penguins |> SELECT text_input(picks, &picks, \
                title => 'Mass') AS chart";
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let ranges = refined(text, &analysis);
    assert_eq!(
        class(&ranges, "text_input", 0),
        function(FunctionRole::Component)
    );
    assert_eq!(class(&ranges, "picks", 1), name(NameRole::Variable));
    assert_eq!(class(&ranges, "picks", 2), name(NameRole::Query));
    assert_eq!(class(&ranges, "'Mass'", 0), Highlight::String);
}

#[test]
fn what_the_pass_does_not_resolve_keeps_the_syntax_classes() {
    // An unknown column, and a string that the call rejects.
    let text = "FROM t |> WHERE nope > 0;\n\
                FROM t |> EXTEND stack(x, offset => 'sideways') OVER () AS y";
    let analysis = pass::analysis(text);
    assert_eq!(analysis.diagnostics.len(), 2, "{:?}", analysis.diagnostics);
    let ranges = refined(text, &analysis);
    assert_eq!(class(&ranges, "nope", 0), name(NameRole::Column));
    assert_eq!(class(&ranges, "'sideways'", 0), Highlight::String);
}

#[test]
fn each_name_of_a_tables_path_is_a_table() {
    let (_, t) = pass::small();
    let table = Arc::new(MemTable::try_new(t.schema(), vec![vec![t]]).unwrap());
    let catalog = pass::catalog().with_table(&["samples", "t"], table);
    let text = "FROM samples.t AS samples |> SELECT samples.x";
    let analysis = pass::analysis_in(&catalog, text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let ranges = refined(text, &analysis);
    assert_eq!(class(&ranges, "samples", 0), name(NameRole::Table));
    assert_eq!(class(&ranges, "t", 0), name(NameRole::Table));
    assert_eq!(class(&ranges, "samples", 2), name(NameRole::RangeVariable));
    assert_eq!(class(&ranges, "x", 0), name(NameRole::Column));
}

#[test]
fn the_last_name_of_an_import_of_one_item_is_the_item() {
    let catalog = pass::catalog().with_module(
        &["lib", "units"],
        "MODULE lib.units;\nCREATE PUBLIC FUNCTION kg(x FLOAT64) AS (x / 1000);\nCREATE PUBLIC CONSTANT g = 9.8;\n",
    );
    let text =
        "IMPORT MODULE lib.units.kg;\nIMPORT MODULE lib.units.g;\nFROM t |> SELECT kg(x) * g AS w";
    let analysis = pass::analysis_in(&catalog, text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let ranges = refined(text, &analysis);
    assert_eq!(class(&ranges, "lib", 0), name(NameRole::Module));
    assert_eq!(class(&ranges, "units", 0), name(NameRole::Module));
    assert_eq!(class(&ranges, "kg", 0), function(FunctionRole::Scalar));
    assert_eq!(class(&ranges, "g", 0), name(NameRole::Variable));
    assert_eq!(class(&ranges, "kg", 1), function(FunctionRole::Scalar));
}

#[test]
fn the_strings_of_parameters_that_take_markup_hold_typst() {
    let text = "FROM penguins\n\
                |> AGGREGATE mark_bar(x => x(species, axis => axis(labels => labels(markup => '#value g'))), y => body_mass_g, title => title('*Mass*', subtitle => 'by $x$')) AS bars,\n\
                   mark_text(x => species, y => body_mass_g, text => species, syntax => 'plain', title => '_Names_') AS names,\n\
                   mark_symbol(x => species, y => body_mass_g, title => title('Plain *text*', syntax => 'plain', subtitle => subtitle('Also plain'))) AS dots,\n\
                   mark_rule(y => body_mass_g, title => 'Mean', attribution => attribution(credits => ['© *OSM*', 'Me'])) AS rule\n\
                |> SELECT hconcat(bars, names, title => 'Both') AS both";
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let mut markup: Vec<&str> = (analysis.model.markup.iter())
        .map(|range| &text[*range])
        .collect();
    markup.sort();
    // A mark's own `syntax` is that of its text, not its title's, and a title's `syntax` holds
    // for its subtitle.
    assert_eq!(
        markup,
        [
            "'#value g'",
            "'*Mass*'",
            "'Both'",
            "'Me'",
            "'Mean'",
            "'_Names_'",
            "'by $x$'",
            "'© *OSM*'",
        ]
    );
}

#[test]
fn the_strings_of_parameters_that_take_format_patterns_are_formats() {
    let text = "IMPORT MODULE avenger.tools.*;\n\
                FROM penguins\n\
                |> EXTEND DATE '2024-01-01' AS day\n\
                |> AGGREGATE mark_text(x => species, y => body_mass_g, text => body_mass_g, format => '%.1f', title => 'Mass') AS mass,\n\
                   mark_bar(x => x(species, axis => axis(labels => labels(format => '%d'))), y => body_mass_g, tools => [tooltip(fields => [field(column => 'day', format => '%Y-%m')])]) AS bars\n\
                |> SELECT FORMAT_DATE('%b %e', CURRENT_DATE()) AS today, mass, bars";
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let mut formats: Vec<&str> = (analysis.model.formats.iter())
        .map(|range| &text[*range])
        .collect();
    formats.sort();
    assert_eq!(formats, ["'%.1f'", "'%Y-%m'", "'%b %e'", "'%d'"]);
}

#[test]
fn a_component_and_the_target_that_its_call_writes() {
    let text = "DECLARE clicks INT64 DEFAULT 0 WITH STREAM;\n\
                CREATE COMPONENT tally(OUT n STREAM (value INT64)) BEGIN\n\
                INSERT INTO n FROM STREAM_NEW(avenger.events) |> AGGREGATE COUNT(*) AS value;\n\
                FROM one_row |> AGGREGATE mark_text(text => 'tally') AS chart;\n\
                END;\n\
                FROM one_row |> SELECT tally(&clicks) AS chart";
    let analysis = pass::analysis(text);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let ranges = refined(text, &analysis);
    // The name of its `CREATE` and of its call.
    assert_eq!(
        class(&ranges, "tally", 0),
        function(FunctionRole::Component)
    );
    assert_eq!(
        class(&ranges, "tally", 1),
        function(FunctionRole::Component)
    );
    // The target that the call writes takes the modifier of a write.
    let written: Vec<&str> = (highlight(&parse(text).syntax()).into_iter())
        .filter(|range| range.written)
        .map(|range| &text[range.range])
        .collect();
    assert_eq!(written, ["clicks"]);
}
