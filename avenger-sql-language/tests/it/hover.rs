//! Hover on names, calls, and the values of sets.

use crate::common;

use avenger_sql_language::Document;
use common::{at, document, find};

const TEXT: &str = "DECLARE lo INT64 DEFAULT 1;
CREATE FUNCTION twice(v INT64) AS (v * 2);
FROM penguins AS p
|> WITH heavy AS (FROM penguins |> SELECT species, body_mass_g)
|> EXTEND twice(p.body_mass_g) AS doubled, SUBSTR(species, 1, 3) AS short
|> WHERE doubled > lo AND species IN (FROM heavy |> SELECT species)
|> EXTEND stack(body_mass_g, offset => 'normalize') OVER (PARTITION BY island ORDER BY species) AS share
|> AGGREGATE mark_bar(x => species, y => share.end) AS chart";

/// The hover at the `n`th `needle`, with the text of its range.
fn hover(document: &Document, needle: &str, n: usize) -> Option<(String, String)> {
    let hover = document.hover(find(document, needle, n))?;
    Some((at(document, hover.range).to_string(), hover.markdown))
}

#[test]
fn hover_describes_the_built_in_table_of_one_row() {
    let document = document("FROM one_row |> AGGREGATE COUNT(*) AS n");
    assert!(
        document.diagnostics().is_empty(),
        "{:?}",
        document.diagnostics()
    );
    let (range, markdown) = hover(&document, "one_row", 0).unwrap();
    assert_eq!(range, "one_row");
    assert_eq!(
        markdown,
        "```googlesql\nTABLE one_row\n```\n\nThe built-in table of one row and no columns, for a \
         query that needs a row and no data. A table of the same name takes its place."
    );
}

#[test]
fn hover_shows_names_with_their_types_and_definitions() {
    let document = document(TEXT);
    assert!(
        document.diagnostics().is_empty(),
        "{:?}",
        document.diagnostics()
    );
    let (range, markdown) = hover(&document, "doubled", 1).unwrap();
    assert_eq!(range, "doubled");
    assert_eq!(
        markdown,
        "```googlesql\ndoubled: INT64\n```\n\nDefined by `doubled`"
    );
    let (_, markdown) = hover(&document, "island", 0).unwrap();
    assert_eq!(
        markdown,
        "```googlesql\nisland: STRING\n```\n\nDefined by `penguins`"
    );
    let (range, markdown) = hover(&document, "p.body", 0).unwrap();
    assert_eq!(range, "p");
    assert!(
        markdown.starts_with(
            "```googlesql\np\n```\n\nA range variable of the columns:\n\n- `species`: STRING"
        ),
        "{markdown}"
    );
    let (_, markdown) = hover(&document, "lo", 1).unwrap();
    assert_eq!(markdown, "```googlesql\nDECLARE lo INT64\n```");
    let (_, markdown) = hover(&document, "penguins", 0).unwrap();
    assert_eq!(
        markdown,
        "```googlesql\nTABLE penguins\n```\n\n- `species`: STRING\n- `island`: STRING\n- `bill_length_mm`: FLOAT64\n- `body_mass_g`: INT64"
    );
    let (_, markdown) = hover(&document, "heavy", 1).unwrap();
    assert_eq!(
        markdown,
        "```googlesql\nheavy\n```\n\nA query of the columns:\n\n- `species`: STRING\n- `body_mass_g`: INT64"
    );
}

#[test]
fn hover_shows_functions_with_their_resolved_forms() {
    let document = document(TEXT);
    let (range, markdown) = hover(&document, "SUBSTR", 0).unwrap();
    assert_eq!(range, "SUBSTR");
    // The forms of a function and its summary, without the parameters and the examples of the
    // reference.
    assert!(
        markdown.starts_with("```googlesql\nSUBSTR(value: STRING, position: INT64"),
        "{markdown}"
    );
    assert!(!markdown.contains("Resolved as"), "{markdown}");
    assert!(!markdown.contains("**Parameters**"), "{markdown}");
    // A function with several forms names the form of the call.
    let several = common::document("FROM penguins |> AGGREGATE AVG(body_mass_g) AS m");
    let (_, markdown) = hover(&several, "AVG", 0).unwrap();
    assert!(
        markdown.contains("```\n\nResolved as `AVG(value: INT64) -> FLOAT64`\n\nReturns the mean"),
        "{markdown}"
    );
    // A mark's form, with its every channel, is longer than a hover writes.
    let (_, markdown) = hover(&document, "mark_bar", 0).unwrap();
    assert!(
        markdown.starts_with("```googlesql\nmark_bar(...) -> CHART\n```\n\nA rectangle"),
        "{markdown}"
    );
    let (_, markdown) = hover(&document, "twice", 1).unwrap();
    assert_eq!(markdown, "```googlesql\ntwice(v: INT64) -> INT64\n```");
}

#[test]
fn hover_shows_the_parameter_of_a_value_of_a_set() {
    let document = document(TEXT);
    let (range, markdown) = hover(&document, "normalize", 0).unwrap();
    assert_eq!(range, "'normalize'");
    assert!(
        markdown.starts_with("```googlesql\n'normalize'\n```\n\nA value of `offset`: "),
        "{markdown}"
    );
    assert!(markdown.contains("\n\nValues: 'center', "), "{markdown}");
}

/// A name in the expression of an option of a schedule has the hover of the name in the value
/// of a `SET`.
#[test]
fn hover_shows_a_name_in_an_option_of_a_schedule() {
    let document = document(
        "DECLARE pace INT64 DEFAULT 500;
DECLARE falling BOOL DEFAULT TRUE;
DECLARE falls INT64 DEFAULT 0;
CREATE FUNCTION slower(v INT64) AS (v * 2);
SET falls = avenger.previous.falls + 1 OPTIONS (every = slower(pace), enabled = falling AND avenger.previous.falls < 9);
FROM one_row |> SELECT falls",
    );
    assert!(
        document.diagnostics().is_empty(),
        "{:?}",
        document.diagnostics()
    );
    let (range, markdown) = hover(&document, "pace", 1).unwrap();
    assert_eq!(range, "pace");
    assert_eq!(markdown, "```googlesql\nDECLARE pace INT64\n```");
    let (range, markdown) = hover(&document, "falling", 1).unwrap();
    assert_eq!(range, "falling");
    assert_eq!(markdown, "```googlesql\nDECLARE falling BOOL\n```");
    let (_, markdown) = hover(&document, "falls", 3).unwrap();
    assert_eq!(markdown, "```googlesql\nDECLARE falls INT64\n```");
    let (range, markdown) = hover(&document, "slower", 1).unwrap();
    assert_eq!(range, "slower");
    assert_eq!(markdown, "```googlesql\nslower(v: INT64) -> INT64\n```");
}

#[test]
fn hover_shows_the_parameter_of_an_argument_name() {
    let document = document(TEXT);
    let (range, markdown) = hover(&document, "offset =>", 0).unwrap();
    assert_eq!(range, "offset");
    assert!(markdown.starts_with("```googlesql\noffset: "), "{markdown}");
    assert!(
        markdown.contains("```\n\nA parameter of `stack`: "),
        "{markdown}"
    );
    let (range, markdown) = hover(&document, "x =>", 0).unwrap();
    assert_eq!(range, "x");
    assert!(
        markdown.starts_with("```googlesql\nx => ANY\nx => x("),
        "{markdown}"
    );
    assert!(
        markdown.contains("```\n\nA parameter of `mark_bar`: "),
        "{markdown}"
    );
    // At the start of the name of an argument of a call in the value of another argument.
    let nested =
        common::document("FROM penguins |> AGGREGATE mark_bar(x => x(species, title => 'S'))");
    let start = nested.text().find("title").unwrap() as u32;
    let found = nested.hover(start.into()).unwrap();
    assert_eq!(at(&nested, found.range), "title");
    assert!(
        found.markdown.contains("A parameter of `x`"),
        "{}",
        found.markdown
    );
    // The value of an argument has the hover of its expression.
    let (range, _) = hover(&document, "species, y => share", 0).unwrap();
    assert_eq!(range, "species");
}

#[test]
fn hover_shows_the_forms_of_a_parameter_that_takes_constructors() {
    let document = common::document(
        "FROM penguins |> AGGREGATE mark_bar(x => species, y => y(COUNT(*), \
         scale => scale(pin => pin(0, position => 'low')))) AS chart",
    );
    assert!(
        document.diagnostics().is_empty(),
        "{:?}",
        document.diagnostics()
    );
    let (range, markdown) = hover(&document, "pin =>", 0).unwrap();
    assert_eq!(range, "pin");
    assert!(
        markdown.starts_with(
            "```googlesql\npin => pin(value: ANY, position => 'high' | 'low' | 'mid')\n```\n\n\
             A parameter of `scale`: "
        ),
        "{markdown}"
    );
    // A constructor's hover names the place that it fills.
    let (range, markdown) = hover(&document, "pin(0", 0).unwrap();
    assert_eq!(range, "pin");
    assert!(
        markdown.starts_with(
            "```googlesql\npin(value: ANY, position => 'high' | 'low' | 'mid') -> BYTES\n```\n\n\
             Builds the `pin` of the `scale` of the `y` of `mark_bar(...)`."
        ),
        "{markdown}"
    );
    // Three strings of the set, the parameter's own constructor, then the constructors one level
    // down.
    let (_, markdown) = hover(&document, "scale =>", 0).unwrap();
    assert!(
        markdown.starts_with(
            "```googlesql\nscale => 'linear' | 'log' | 'pow' | …\nscale => scale(...)\n```\n\n\
             A parameter of `y`: "
        ),
        "{markdown}"
    );
    assert!(
        markdown.contains("\n- One level down: `type(...)`, `domain(...)`"),
        "{markdown}"
    );
    assert!(!markdown.contains("BYTES"), "{markdown}");
}

#[test]
fn hover_shows_a_channel_function_and_the_channel_that_takes_it() {
    let document = common::document(
        "FROM penguins |> AGGREGATE mark_bar(x => species, y => y(COUNT(*), title => 'N')) AS chart",
    );
    assert!(
        document.diagnostics().is_empty(),
        "{:?}",
        document.diagnostics()
    );
    // The channel function names the channel that it sets, with its options.
    let (range, markdown) = hover(&document, "y(COUNT", 0).unwrap();
    assert_eq!(range, "y");
    assert!(
        markdown.contains("Builds the `y` of `mark_bar(...)`."),
        "{markdown}"
    );
    assert!(markdown.contains("Sets the channel `y`"), "{markdown}");
    // The channel's parameter takes any value and its channel function.
    let (range, markdown) = hover(&document, "y =>", 0).unwrap();
    assert_eq!(range, "y");
    assert!(
        markdown.starts_with("```googlesql\ny => ANY\ny => y("),
        "{markdown}"
    );
}

#[test]
fn hover_shows_a_channel_function_in_an_argument_of_a_sql_function() {
    let document = common::document(
        "CREATE AGGREGATE FUNCTION f(v FLOAT64) AS ((
  FROM GROUP ROWS |> AGGREGATE mark_symbol(y => v)
));
FROM penguins |> AGGREGATE f(y(body_mass_g, title => 'Body mass')) AS chart",
    );
    assert!(
        document.diagnostics().is_empty(),
        "{:?}",
        document.diagnostics()
    );
    let (range, markdown) = hover(&document, "y(body", 0).unwrap();
    assert_eq!(range, "y");
    assert!(
        markdown.contains("Builds an argument of `f(...)`."),
        "{markdown}"
    );
    assert!(markdown.contains("Sets the channel `y`"), "{markdown}");
}

#[test]
fn a_keyword_has_no_hover() {
    let document = document(TEXT);
    assert_eq!(hover(&document, "WHERE", 0), None);
}

#[test]
fn hover_shows_a_column_inside_an_aggregate_of_a_mark() {
    let document = document(
        "FROM penguins |> AGGREGATE mark_bar(x => species, y => AVG(body_mass_g)) AS chart",
    );
    assert!(
        document.diagnostics().is_empty(),
        "{:?}",
        document.diagnostics()
    );
    let (range, markdown) = hover(&document, "body_mass_g", 0).unwrap();
    assert_eq!(range, "body_mass_g");
    assert!(
        markdown.starts_with("```googlesql\nbody_mass_g: INT64"),
        "{markdown}"
    );
}

#[test]
fn hover_says_that_the_strings_of_a_parameter_are_typst_markup() {
    let document = common::document(
        "FROM penguins |> AGGREGATE mark_bar(x => species, title => title('Mass', subtitle => 'kg')) AS chart",
    );
    for (needle, markup) in [("title =>", true), ("subtitle =>", true), ("x =>", false)] {
        let (_, markdown) = hover(&document, needle, 0).unwrap();
        assert_eq!(
            markdown.contains("Its strings are Typst markup."),
            markup,
            "{needle}: {markdown}"
        );
    }
}

#[test]
fn hover_shows_a_selection_with_its_resolution() {
    let document = document(
        "DECLARE picks SELECTION OPTIONS (resolution = 'union');\nFROM penguins |> WHERE picks",
    );
    assert!(
        document.diagnostics().is_empty(),
        "{:?}",
        document.diagnostics()
    );
    let (range, markdown) = hover(&document, "picks", 1).unwrap();
    assert_eq!(range, "picks");
    assert!(
        markdown.starts_with(
            "```googlesql\nDECLARE picks SELECTION OPTIONS (resolution = 'union')\n```"
        ),
        "{markdown}"
    );
}

#[test]
fn hover_shows_a_widget_its_target_and_its_options() {
    let document = document(
        "DECLARE f STRING DEFAULT '' WITH STREAM;\nIMPORT MODULE avenger.controls.text_input;\nFROM one_row |> SELECT text_input(f, &f, \
         placeholder => 'Search', id => 'search') AS chart",
    );
    assert!(
        document.diagnostics().is_empty(),
        "{:?}",
        document.diagnostics()
    );
    // The variable read and stream target both hover cleanly.
    let variable = self::document(
        "DECLARE bins INT64 DEFAULT 20 WITH STREAM;\nIMPORT MODULE avenger.controls.*;\nFROM one_row |> SELECT slider(bins, &bins, domain => [5, \
         50]) AS chart",
    );
    assert!(
        variable.diagnostics().is_empty(),
        "{:?}",
        variable.diagnostics()
    );
    let (range, markdown) = hover(&variable, "bins,", 0).unwrap();
    assert_eq!(range, "bins");
    assert!(
        markdown.contains("bins") && markdown.contains("INT64"),
        "{markdown}"
    );
    let (range, markdown) = hover(&variable, "bins, domain", 0).unwrap();
    assert_eq!(range, "bins");
    assert!(
        markdown.contains("STREAM bins") && markdown.contains("writable stream"),
        "{markdown}"
    );
}

#[test]
fn hover_shows_the_common_type_of_a_column_of_an_if() {
    let text = "FROM penguins
|> CASE WHEN TRUE THEN (|> SELECT 1 AS mass) ELSE (|> SELECT 1.5 AS mass) END
|> SELECT mass";
    let document = document(text);
    assert!(
        document.diagnostics().is_empty(),
        "{:?}",
        document.diagnostics()
    );
    let (range, markdown) = hover(&document, "mass", 2).unwrap();
    assert_eq!(range, "mass");
    assert!(
        markdown.starts_with("```googlesql\nmass: FLOAT64\n```"),
        "{markdown}"
    );
}

#[test]
fn hover_shows_the_alias_of_a_recursion_and_its_depth() {
    let text = "FROM penguins
|> SELECT body_mass_g AS n
|> RECURSIVE UNION ALL WITH DEPTH AS level MAX 3 (FROM r |> SELECT n + 1000) AS r
|> SELECT r.n, level";
    let document = document(text);
    assert!(
        document.diagnostics().is_empty(),
        "{:?}",
        document.diagnostics()
    );
    let (range, markdown) = hover(&document, "r", 0).unwrap();
    assert_eq!(range, "r");
    assert_eq!(
        markdown,
        "```googlesql\nr\n```\n\nA query of the columns:\n\n- `n`: INT64"
    );
    let (_, markdown) = hover(&document, "level", 1).unwrap();
    assert_eq!(
        markdown,
        "```googlesql\nlevel: INT64\n```\n\nDefined by `level`"
    );
}

#[test]
fn hover_shows_the_fields_of_a_mark_in_a_struct_column_of_the_events() {
    let document = document(
        "FROM penguins
         |> AGGREGATE mark_symbol(
              x => bill_length_mm, y => island, id => 'dots', keys => ['species']
            ) AS chart;
         CREATE STREAM hits AS (
           FROM avenger.events
           |> SELECT keys.dots.species, inverted.dots.y
         );",
    );
    assert!(
        document.diagnostics().is_empty(),
        "{:?}",
        document.diagnostics()
    );
    let (range, markdown) = hover(&document, "dots.species", 0).unwrap();
    assert_eq!(range, "dots");
    assert!(markdown.contains("STRUCT<species STRING>"), "{markdown}");
    let (range, markdown) = hover(&document, "dots.y", 0).unwrap();
    assert_eq!(range, "dots");
    assert!(
        markdown.contains("STRUCT<x FLOAT64, y STRING>"),
        "{markdown}"
    );
}

/// The document of `text` over the catalog of the tests, whose `penguins` describes its column
/// `species`, with a module `util` of a described function and constant.
fn described(text: &str) -> Document {
    let catalog = common::described_catalog();
    let document = Document::new(
        text,
        avenger_sql_language::Role::Script,
        std::sync::Arc::new(catalog),
        std::sync::Arc::new(avenger_sql::library::Library::new()),
        avenger_sql::analysis::Options::default(),
    );
    assert!(
        document.diagnostics().is_empty(),
        "{:?}",
        document.diagnostics()
    );
    document
}

#[test]
fn hover_shows_the_description_of_a_column_a_variable_and_a_member_of_a_module() {
    let document = described(
        "DECLARE bins INT64 OPTIONS (description = 'The number of bins') DEFAULT 10 WITH STREAM;
IMPORT MODULE avenger.controls.*;
IMPORT MODULE util;
FROM penguins
|> SELECT species AS kind, util.twice(body_mass_g) + util.ten AS mass
|> WHERE kind != '' AND mass > 0
|> SELECT slider(bins, &bins, domain => [2, 40]) AS controls",
    );
    // A renamed column keeps the description of the column of its table.
    let (_, markdown) = hover(&document, "kind", 1).unwrap();
    assert_eq!(
        markdown,
        "```googlesql\nkind: STRING\n```\n\nThe species of the penguin\n\nDefined by `kind`"
    );
    // A computed column has none.
    let (_, markdown) = hover(&document, "mass >", 0).unwrap();
    assert_eq!(
        markdown,
        "```googlesql\nmass: INT64\n```\n\nDefined by `mass`"
    );
    // The variable of a widget.
    let (_, markdown) = hover(&document, "bins,", 0).unwrap();
    assert_eq!(
        markdown,
        "```googlesql\nDECLARE bins INT64\n```\n\nThe number of bins"
    );
    // A function and a constant of a module, and the module.
    let (_, markdown) = hover(&document, "twice", 0).unwrap();
    assert!(markdown.contains("\n```\n\nTwice v\n\n"), "{markdown}");
    let (range, markdown) = hover(&document, "ten", 0).unwrap();
    assert_eq!(range, "util.ten");
    assert_eq!(
        markdown,
        "```googlesql\nutil.ten: INT64\n```\n\nThe number ten\n\nA constant of a module."
    );
    let (_, markdown) = hover(&document, "util;", 0).unwrap();
    assert_eq!(markdown, "```googlesql\nMODULE util\n```\n\nUtilities");
}

#[test]
fn hover_names_the_mark_window_and_the_mark_title_of_a_function() {
    let document = document(
        "CREATE FUNCTION running(v FLOAT64) OVER w
    AS (SUM(v) OVER (w ROWS BETWEEN UNBOUNDED PRECEDING AND CURRENT ROW))
    OPTIONS (mark_window = 'series', mark_title = 'v');
FROM penguins
|> AGGREGATE mark_line(x => species, y => running(COUNT(*)), color => island) AS chart",
    );
    assert!(
        document.diagnostics().is_empty(),
        "{:?}",
        document.diagnostics()
    );
    let (range, markdown) = hover(&document, "running", 1).unwrap();
    assert_eq!(range, "running");
    assert_eq!(
        markdown,
        "```googlesql\nrunning(v: FLOAT64) -> FLOAT64 OVER (...)\n```\n\n In a mark's channel, a call without `OVER` takes `OVER series`. In a mark's \
         channel, its argument for `v` titles a call."
    );
}

#[test]
fn hover_of_a_temporary_function_documents_its_parameters_options() {
    let document = document(
        "CREATE FUNCTION shift(
    x INT64,
    step 'none' | 'up' DEFAULT 'none' OPTIONS (description = 'How x moves'),
) OPTIONS (description = 'Moves x') AS (x);
FROM penguins |> SELECT shift(1, 'up') AS y",
    );
    assert!(
        document.diagnostics().is_empty(),
        "{:?}",
        document.diagnostics()
    );
    let (_, markdown) = hover(&document, "shift", 1).unwrap();
    assert_eq!(
        markdown,
        "```googlesql\nshift(x: INT64[, step: 'none' | 'up' DEFAULT 'none']) -> INT64\n```\n\nMoves x\n\n+ `step`: How x moves"
    );
}

#[test]
fn hover_on_a_call_of_a_component_shows_its_header_with_the_modes_and_its_description() {
    let document = document(
        "DECLARE clicks INT64;
CREATE COMPONENT tally(OUT n INT64, color STRING NOT AGGREGATE)
OPTIONS (description = 'Counts the clicks')
BEGIN
FROM one_row |> AGGREGATE mark_text(text => color) AS chart;
END;
FROM one_row |> SELECT tally(&clicks, 'red') AS chart",
    );
    let (range, markdown) = hover(&document, "tally", 1).unwrap();
    assert_eq!(range, "tally");
    for part in [
        "tally([&n: INT64], color: STRING NOT AGGREGATE[, id => STRING][, classes => ARRAY<STRING>][, orient => STRING]) -> CHART",
        "CSS classes on this instance",
        "Counts the clicks",
    ] {
        assert!(markdown.contains(part), "{part}: {markdown}");
    }
}

#[test]
fn hover_on_a_call_of_a_tool_describes_it_as_a_tool() {
    let document = document(
        "CREATE TOOL crosshair(spot FLOAT64 NOT AGGREGATE)
OPTIONS (description = 'Draws a guide line')
BEGIN
FROM one_row |> AGGREGATE mark_rule(x => spot) AS chart;
END;
FROM penguins |> AGGREGATE mark_symbol(x => body_mass_g, y => flipper_length_mm, tools => [crosshair(4000)]) AS chart",
    );
    let (range, markdown) = hover(&document, "crosshair", 1).unwrap();
    assert_eq!(range, "crosshair");
    for part in [
        "crosshair(spot: FLOAT64 NOT AGGREGATE[, id => STRING][, classes => ARRAY<STRING>]) -> CHART",
        "Draws a guide line",
    ] {
        assert!(markdown.contains(part), "{part}: {markdown}");
    }
}

#[test]
fn hover_on_a_replacement_path_shows_the_input_field_type() {
    let doc =
        document("FROM penguins |> SELECT REPLACE_FIELDS(STRUCT(1 AS n_items), 2 AS n_items)");
    let (_, field) = hover(&doc, "n_items", 1).unwrap();
    assert!(field.contains("INT64"), "{field}");
    let (_, call) = hover(&doc, "REPLACE_FIELDS", 0).unwrap();
    assert!(call.contains("field.path"), "{call}");
}

#[test]
fn by_functions_explain_which_row_supplies_the_value() {
    for (name, extreme) in [("MIN_BY", "MIN"), ("MAX_BY", "MAX")] {
        let document = document(&format!(
            "FROM penguins |> AGGREGATE {name}(species, body_mass_g) AS picked"
        ));
        let (_, markdown) = hover(&document, name, 0).unwrap();
        assert!(
            markdown.contains(&format!("ANY_VALUE(value HAVING {extreme} key)")),
            "{markdown}"
        );
    }
}

#[test]
fn lambda_element_and_index_types() {
    let doc =
        document("FROM penguins |> SELECT ARRAY_FIND([STRUCT(1 AS seq)], cmd -> cmd.seq=1,'LAST')");
    assert!(hover(&doc, "cmd", 1).unwrap().1.contains("seq"));
    let mode = hover(&doc, "'LAST'", 0).unwrap().1;
    assert!(
        mode.contains("find_mode") && mode.contains("'FIRST'"),
        "{mode}"
    );
    let doc =
        document("FROM penguins |> SELECT ARRAY_FIND([STRUCT(1 AS seq)], cmd -> cmd.seq=1,'L')");
    assert!(hover(&doc, "cmd", 1).unwrap().1.contains("seq"));
    let doc =
        document("FROM penguins |> SELECT ARRAY_TRANSFORM(['a'],(value,idx)->IF(idx=0,value,''))");
    assert!(hover(&doc, "value", 1).unwrap().1.contains("STRING"));
    assert!(hover(&doc, "idx", 1).unwrap().1.contains("INT64"));
}

#[test]
fn zip_label_and_body() {
    let doc = document("FROM penguins |> SELECT ARRAY_ZIP([1],['a'],transformation=>(dx,dy)->dy)");
    assert!(hover(&doc, "transformation", 0)
        .unwrap()
        .1
        .contains("one parameter per array"));
    assert!(hover(&doc, "dy", 1).unwrap().1.contains("STRING"));
    let resolved = hover(&doc, "ARRAY_ZIP", 0).unwrap().1;
    assert!(
        resolved.contains("FUNCTION<(INT64, STRING)->STRING>) -> ARRAY<STRING>"),
        "{resolved}"
    );
    let doc = document("FROM penguins |> SELECT ARRAY_ZIP([1],['a'],(dx,dy)->dy,mode=>)");
    assert!(hover(&doc, "dy", 1).unwrap().1.contains("STRING"));
    let doc = document("FROM penguins |> SELECT ARRAY_ZIP([1],['a'],(dx,dy)->dy,mode=>'P')");
    assert!(hover(&doc, "dy", 1).unwrap().1.contains("STRING"));
}

#[test]
fn reduce_fields_follow_the_seed() {
    let doc=document("FROM penguins |> SELECT ARRAY_REDUCE(['a'],0,(acc,txt,idx)->acc+LENGTH(txt)+idx,total->total>0)");
    for (name, ty) in [
        ("acc", "INT64"),
        ("txt", "STRING"),
        ("idx", "INT64"),
        ("total", "INT64"),
    ] {
        assert!(hover(&doc, name, 1).unwrap().1.contains(ty), "{name}");
    }
    let resolved = hover(&doc, "ARRAY_REDUCE", 0).unwrap().1;
    assert!(
        resolved
            .contains("FUNCTION<(INT64, STRING, INT64)->INT64>, FUNCTION<INT64->BOOL>) -> BOOL"),
        "{resolved}"
    );
    assert!(!resolved.contains("T2 | T3 | T1 | T2"));
    let doc = document(
        "FROM penguins |> SELECT ARRAY_REDUCE([1],STRUCT(NULL AS a),(s,v)->STRUCT(v AS a))",
    );
    let resolved = hover(&doc, "ARRAY_REDUCE", 0).unwrap().1;
    assert!(
        resolved.contains("STRUCT<a INT64>") && !resolved.contains("STRUCT<a NULL>"),
        "{resolved}"
    );
}

#[test]
fn apply_lambda_hover_uses_the_receiver_type() {
    let doc = document("FROM penguins |> SELECT (species).APPLY(bird->bird)");
    assert!(hover(&doc, "bird", 1).unwrap().1.contains("STRING"));
}

#[test]
fn array_sort_element_and_flag_types() {
    let doc=document("FROM penguins |> SELECT ARRAY_SORT([STRUCT(1 AS points)] AS player ORDER BY player.points)");
    assert!(hover(&doc, "player", 1).unwrap().1.contains("points"));
    let doc = document("FROM penguins |> SELECT ARRAY_SORT([1], 'NULLS_LAST')");
    assert!(hover(&doc, "'NULLS_LAST'", 0)
        .unwrap()
        .1
        .contains("null_order"));
}

#[test]
fn component_state_resolves_row_parameters() {
    let doc = document(
        "CREATE COMPONENT tally(mass FLOAT64) BEGIN
    DECLARE n INT64;
    SET n=(FROM GROUP ROWS |> WHERE mass > 0 |> AGGREGATE COUNT(*));
    FROM one_row |> AGGREGATE mark_text(text=>CAST(n AS STRING)) AS chart;
END;
FROM penguins |> AGGREGATE tally(body_mass_g) AS chart",
    );
    assert!(hover(&doc, "mass", 1).unwrap().1.contains("mass: FLOAT64"));
}

#[test]
fn generic_calls_show_a_stable_signature_and_resolved_types() {
    let doc=document("CREATE FUNCTION half<T: FLOAT64 | NUMERIC | BIGNUMERIC>(x T OPTIONS(description='The number.')) RETURNS T OPTIONS(description='Returns half a number.') AS (x/2);
    FROM one_row |> SELECT half(x => 4) AS h");
    let (_, md) = hover(&doc, "half(", 0).unwrap();
    assert!(
        md.contains("half(x: T) -> T where T: FLOAT64 | NUMERIC | BIGNUMERIC"),
        "{md}"
    );
    assert!(md.contains("half(x: FLOAT64) -> FLOAT64"), "{md}");
    assert_eq!(md.matches("Returns half a number.").count(), 1);
    let (_, arg) = hover(&doc, "x =>", 0).unwrap();
    assert!(arg.contains("x: T") && arg.contains("The number."), "{arg}");
}

#[test]
fn hover_keeps_the_declared_bound_in_a_cast_target() {
    let doc=document("CREATE FUNCTION f<ValueType: INT64 | STRING>(x ValueType) AS (CAST(x AS ValueType)); FROM one_row |> SELECT f(1), f('a')");
    let (_, description) = hover(&doc, "ValueType", 2).unwrap();
    assert!(
        description.contains("ValueType: INT64 | STRING"),
        "{description}"
    );
}

#[test]
fn hover_resolves_columns_from_bare_select_views_and_ctes() {
    let view_doc = document("CREATE VIEW v AS (SELECT 1 AS a);\nFROM v |> SELECT a");
    assert!(
        view_doc.diagnostics().is_empty(),
        "{:?}",
        view_doc.diagnostics()
    );
    let (_, md) = hover(&view_doc, "a", 1).unwrap();
    assert!(md.contains("a: INT64"), "{md}");

    let cte_doc =
        document("FROM penguins |> WITH c AS (SELECT 1 AS a) |> JOIN c ON TRUE |> SELECT c.a");
    assert!(
        cte_doc.diagnostics().is_empty(),
        "{:?}",
        cte_doc.diagnostics()
    );
    let (_, md) = hover(&cte_doc, "a", 1).unwrap();
    assert!(md.contains("a: INT64"), "{md}");
}

#[test]
fn hover_describes_lod_mark_scopes_and_outer_group_keys() {
    let doc = document(
        "FROM penguins |> AGGREGATE mark_bar(
           x => species,
           color => bill_length_mm,
           y => AVG(body_mass_g GROUP BY panel) + AVG(body_mass_g GROUP BY position) + AVG(body_mass_g GROUP BY ALL EXCEPT (series))
         ) AS chart GROUP BY island",
    );
    let (range, md) = hover(&doc, "panel", 0).unwrap();
    assert_eq!(range, "panel");
    assert!(md.contains("Evaluates at grain: `island`"), "{md}");

    let (range, md) = hover(&doc, "position", 0).unwrap();
    assert_eq!(range, "position");
    assert!(
        md.contains("Evaluates at grain: `island`, `species`"),
        "{md}"
    );

    let (range, md) = hover(&doc, "series", 0).unwrap();
    assert_eq!(range, "series");
    assert!(
        md.contains("Excludes series keys: `bill_length_mm`"),
        "{md}"
    );

    // Aliased and unaliased outer group keys in inline `GROUP BY`.
    let pipe_doc = document(
        "FROM penguins |> AGGREGATE AVG(body_mass_g GROUP BY sp) + AVG(body_mass_g GROUP BY island) AS v GROUP BY island, UPPER(species) AS sp",
    );
    assert!(
        pipe_doc.diagnostics().is_empty(),
        "{:?}",
        pipe_doc.diagnostics()
    );
    let (range, md) = hover(&pipe_doc, "sp", 0).unwrap();
    assert_eq!(range, "sp");
    assert!(md.contains("sp: STRING"), "{md}");
    let (range, md) = hover(&pipe_doc, "island", 0).unwrap();
    assert_eq!(range, "island");
    assert!(md.contains("island: STRING"), "{md}");
}
