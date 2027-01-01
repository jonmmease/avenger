//! Completion of the names that the grammar, the analysis, and the catalog know at a cursor.

use crate::common;

use avenger_sql_language::{CompletionItem, CompletionKind, Completions};
use avenger_sql_syntax::FunctionRole;
use common::{at, at_cursor};

/// The completions of `text` at its cursor marker, and the text that they replace.
fn complete(text: &str) -> (Completions, String) {
    let (document, offset) = at_cursor(text);
    let completions = document.completions(offset);
    let replaced = at(&document, completions.range).to_string();
    (completions, replaced)
}

/// The labels of the items of `kind`.
fn labels(completions: &Completions, kind: CompletionKind) -> Vec<&str> {
    (completions.items.iter())
        .filter(|item| item.kind == kind)
        .map(|item| item.label.as_str())
        .collect()
}

fn item<'a>(completions: &'a Completions, label: &str) -> Option<&'a CompletionItem> {
    completions.items.iter().find(|item| item.label == label)
}

#[test]
fn a_table_completes_from_the_catalog_and_the_script() {
    let (completions, _) = complete("CREATE TABLE big AS FROM penguins;\nFROM $0");
    let tables = labels(&completions, CompletionKind::Table);
    assert!(
        tables.contains(&"penguins") && tables.contains(&"islands"),
        "{tables:?}"
    );
    assert!(labels(&completions, CompletionKind::Query).contains(&"big"));
    let (completions, _) = complete("FROM penguins |> CALL $0");
    let functions = labels(
        &completions,
        CompletionKind::Function(FunctionRole::Transform),
    );
    assert!(functions.contains(&"impute"), "{:?}", completions.items);
}

#[test]
fn a_table_completes_the_built_in_table_of_one_row() {
    let (completions, _) = complete("FROM $0");
    let one_row = item(&completions, "one_row").expect("the built-in table");
    assert_eq!(one_row.kind, CompletionKind::Table);
    // A table of the script of that name takes its place.
    let (completions, _) = complete("CREATE TABLE one_row AS FROM penguins;\nFROM $0");
    assert!(!labels(&completions, CompletionKind::Table).contains(&"one_row"));
    assert!(labels(&completions, CompletionKind::Query).contains(&"one_row"));
}

#[test]
fn an_expression_completes_the_columns_of_its_input() {
    let (completions, replaced) = complete("FROM penguins |> WHERE bod$0");
    assert_eq!(replaced, "bod");
    let mass = item(&completions, "body_mass_g").unwrap();
    assert_eq!(mass.kind, CompletionKind::Column);
    assert_eq!(mass.detail.as_deref(), Some("INT64"));
    let (completions, replaced) = complete("FROM penguins |> WHERE $0");
    assert_eq!(replaced, "");
    assert_eq!(
        labels(&completions, CompletionKind::Column),
        ["bill_length_mm", "body_mass_g", "island", "species"]
    );
    // Columns come first. A `WHERE` takes a window, as `COUNT(*) OVER ()`, and no mark.
    assert_eq!(completions.items[0].kind, CompletionKind::Column);
    assert!(item(&completions, "ABS").is_some());
    assert!(item(&completions, "COUNT").is_some());
    assert!(item(&completions, "MIN_BY").is_none());
    assert!(item(&completions, "bar").is_none());
    // A `GROUP BY` takes no aggregate.
    let (completions, _) = complete("FROM penguins |> AGGREGATE COUNT(*) AS n GROUP BY $0");
    assert!(item(&completions, "COUNT").is_none());
}

#[test]
fn an_aggregate_completes_marks_and_a_mark_its_parameters() {
    let (completions, _) = complete("FROM penguins |> AGGREGATE $0");
    for name in ["COUNT", "MIN_BY", "MAX_BY"] {
        assert!(item(&completions, name).is_some(), "{name}");
    }
    let bar = item(&completions, "mark_bar").unwrap();
    assert_eq!(bar.kind, CompletionKind::Function(FunctionRole::Mark));
    assert!(bar
        .documentation
        .as_deref()
        .unwrap()
        .contains("## `mark_bar`"));
    // Every mark shares the prefix `mark_`, so the prefix completes the marks alone.
    let (completions, _) = complete("FROM penguins |> AGGREGATE mark_$0");
    let marks = labels(&completions, CompletionKind::Function(FunctionRole::Mark));
    assert!(
        marks.contains(&"mark_bar")
            && marks.contains(&"mark_polar_bar")
            && marks.contains(&"mark_canvas_rect"),
        "{marks:?}"
    );
    assert!(
        marks.iter().all(|mark| mark.starts_with("mark_")),
        "{marks:?}"
    );
    // After a named argument, an argument takes only a name.
    let (completions, _) =
        complete("FROM penguins |> AGGREGATE mark_bar(x => species, $0) AS chart");
    let parameters = labels(&completions, CompletionKind::Parameter);
    assert!(parameters.contains(&"y"), "{parameters:?}");
    assert!(!parameters.contains(&"x"), "{parameters:?}");
    assert_eq!(item(&completions, "y").unwrap().insert, "y => ");
    assert!(completions
        .items
        .iter()
        .all(|item| item.kind == CompletionKind::Parameter));
    // The value of a mark's argument, where the constructors come first among the functions.
    let (completions, _) =
        complete("FROM penguins |> AGGREGATE mark_bar(x => species, y => $0) AS chart");
    let constructors = labels(
        &completions,
        CompletionKind::Function(FunctionRole::Constructor),
    );
    assert!(
        constructors.contains(&"datum") && constructors.contains(&"value"),
        "{constructors:?}"
    );
    // The channel's own function comes first, and no other channel's.
    assert_eq!(completions.items[0].label, "y");
    assert_eq!(completions.items[0].detail.as_deref(), Some("builds `y`"));
    assert!(!constructors.contains(&"x"), "{constructors:?}");
    // A mark in an item of a pipe AGGREGATE takes aggregates in its channels.
    assert!(item(&completions, "COUNT").is_some());
}

#[test]
fn a_dot_completes_the_columns_of_a_range_variable_and_the_fields_of_a_struct() {
    let (completions, _) = complete("FROM penguins AS p |> WHERE p.$0");
    assert_eq!(
        labels(&completions, CompletionKind::Column),
        ["bill_length_mm", "body_mass_g", "island", "species"]
    );
    assert_eq!(completions.items.len(), 4);
    let (completions, _) = complete("FROM islands |> WHERE location.l$0");
    assert_eq!(labels(&completions, CompletionKind::Field), ["lat", "lon"]);
}

#[test]
fn an_argument_completes_the_values_of_its_set() {
    let text =
        "FROM penguins |> EXTEND stack(body_mass_g, offset => $0) OVER (ORDER BY species) AS s";
    let (completions, _) = complete(text);
    let values = labels(&completions, CompletionKind::EnumValue);
    assert!(
        values.contains(&"'normalize'") && values.contains(&"'zero'"),
        "{values:?}"
    );
    // In the string literal, the item replaces the literal.
    let text = "FROM penguins |> EXTEND stack(body_mass_g, offset => 'nor$0') OVER (ORDER BY species) AS s";
    let (completions, replaced) = complete(text);
    assert_eq!(replaced, "'nor'");
    assert!(labels(&completions, CompletionKind::EnumValue).contains(&"'normalize'"));
}

#[test]
fn an_argument_completes_the_constructors_of_its_parameter_first() {
    let (canvas, _) =
        complete("FROM penguins |> AGGREGATE mark_canvas_symbol(coord => $0) AS chart");
    assert_eq!(canvas.items[0].label, "canvas");
    let text = "FROM penguins |> AGGREGATE mark_bar(x => species, y => y(COUNT(*), \
                scale => scale(pin => $0))) AS chart";
    let (completions, _) = complete(text);
    let first = &completions.items[0];
    assert_eq!(first.label, "pin");
    assert_eq!(first.detail.as_deref(), Some("builds `pin`"));
    // The constructor named after the parameter, then the constructors one level down, named
    // after the parameters of `scale`, then the strings of the set.
    let text =
        "FROM penguins |> AGGREGATE mark_bar(x => species, y => y(COUNT(*), scale => $0)) AS chart";
    let (completions, _) = complete(text);
    let first: Vec<&str> = (completions.items.iter().take(20))
        .map(|item| item.label.as_str())
        .collect();
    assert_eq!(first[..4], ["scale", "type", "domain", "nice"], "{first:?}");
    let band = first.iter().position(|label| *label == "'band'").unwrap();
    assert!(
        first[..band].iter().all(|label| !label.starts_with('\'')),
        "{first:?}"
    );
    let detail = item(&completions, "type").and_then(|item| item.detail.as_deref());
    assert_eq!(detail, Some("builds the `type` of `scale`"));
    // After `type =>`, the scale types: the constructor of the type, then each type's.
    let text = "FROM penguins |> AGGREGATE mark_bar(x => species, y => y(COUNT(*), \
                scale => scale(type => $0))) AS chart";
    let (completions, _) = complete(text);
    let first: Vec<&str> = (completions.items.iter().take(4))
        .map(|item| item.label.as_str())
        .collect();
    assert_eq!(first, ["type", "linear", "log", "pow"]);
    let log = item(&completions, "log").unwrap();
    assert_eq!(log.insert, "log");
    assert!(
        (log.documentation.as_deref()).is_some_and(|doc| doc.contains("log(")),
        "{log:?}"
    );
    // In the string, every value of the set.
    let text =
        "FROM penguins |> AGGREGATE mark_bar(x => species, y => y(COUNT(*), scale => 'l$0')) AS chart";
    let (completions, replaced) = complete(text);
    assert_eq!(replaced, "'l'");
    let values = labels(&completions, CompletionKind::EnumValue);
    assert!(
        values.contains(&"'linear'") && values.contains(&"'log'") && values.len() > 3,
        "{values:?}"
    );
    // A parameter that takes no constructor has none first.
    let text = "FROM penguins |> AGGREGATE mark_bar(x => species, y => y(COUNT(*), \
                scale => scale(zero => $0))) AS chart";
    let (completions, _) = complete(text);
    let detail = completions.items[0].detail.as_deref().unwrap_or_default();
    assert!(!detail.starts_with("builds"), "{detail}");
}

#[test]
fn an_argument_of_a_sql_function_completes_the_options_of_its_channel_function() {
    let text = "CREATE AGGREGATE FUNCTION f(v FLOAT64) AS ((
  FROM GROUP ROWS |> AGGREGATE mark_symbol(y => v)
));
FROM penguins |> AGGREGATE f(y(body_mass_g, scale => $0)) AS chart";
    let (completions, _) = complete(text);
    assert_eq!(completions.items[0].label, "scale");
    let detail = item(&completions, "type").and_then(|item| item.detail.as_deref());
    assert_eq!(detail, Some("builds the `type` of `scale`"));
}

#[test]
fn an_option_of_a_column_completes_as_the_option_of_a_channel_function() {
    let table = |options: &str| {
        format!(
            "CREATE TABLE p (v FLOAT64 OPTIONS ({options})) AS (FROM penguins |> SELECT body_mass_g)"
        )
    };
    // Its constructor first, then the fields that its shorthand builds.
    let (completions, _) = complete(&table("scale = $0"));
    assert_eq!(completions.items[0].label, "scale");
    let detail = item(&completions, "type").and_then(|item| item.detail.as_deref());
    assert_eq!(detail, Some("builds the `type` of `scale`"));
    // The values of a shorthand's string.
    let (completions, _) = complete(&table("scale = 'l$0'"));
    let values = labels(&completions, CompletionKind::EnumValue);
    assert!(values.contains(&"'log'"), "{values:?}");
}

#[test]
fn keywords_complete_operators_and_statements() {
    let (completions, _) = complete("FROM penguins |> $0");
    let keywords = labels(&completions, CompletionKind::Keyword);
    assert!(
        keywords.contains(&"AGGREGATE") && keywords.contains(&"ORDER BY"),
        "{keywords:?}"
    );
    let (completions, _) = complete("$0");
    let keywords = labels(&completions, CompletionKind::Keyword);
    assert!(
        keywords.contains(&"FROM") && keywords.contains(&"SELECT") && keywords.contains(&"DECLARE"),
        "{keywords:?}"
    );
    // Bare SELECT completes scalar expressions, optional-row controls, and built-in marks, not required-row components or facet aggregates.
    let (completions, _) = complete(
        "CREATE COMPONENT fitted(col INT64) BEGIN FROM GROUP ROWS |> AGGREGATE mark_symbol(x => col) AS chart; END;\nSELECT $0",
    );
    assert!(
        item(&completions, "fitted").is_none(),
        "{:?}",
        completions.items
    );
    assert!(
        item(&completions, "facet_column").is_none(),
        "{:?}",
        completions.items
    );
    assert!(
        item(&completions, "mark_rule").is_some(),
        "{:?}",
        completions.items
    );
    assert!(
        item(&completions, "ABS").is_some(),
        "{:?}",
        completions.items
    );
}

#[test]
fn group_rows_completes_where_a_subquery_reads_the_rows_of_a_group() {
    let keywords = |text: &str| {
        let (completions, _) = complete(text);
        let keywords = labels(&completions, CompletionKind::Keyword);
        let group: Vec<String> = (keywords.iter())
            .filter(|keyword| keyword.starts_with("GROUP"))
            .map(|keyword| keyword.to_string())
            .collect();
        group
    };
    for text in [
        "FROM penguins |> AGGREGATE (FROM $0) AS n GROUP BY species",
        "FROM penguins |> AGGREGATE ARRAY(FROM $0) AS n GROUP BY species",
        "FROM penguins |> AGGREGATE EXISTS(FROM $0) AS n GROUP BY species",
        "CREATE AGGREGATE FUNCTION f(v INT64) AS ((FROM $0))",
        "CREATE COMPONENT c(v INT64) BEGIN SET n = (FROM $0); FROM one_row; END",
        "CREATE COMPONENT c(v INT64) BEGIN CREATE TABLE xs AS (FROM $0); FROM one_row; END",
        "CREATE TOOL c(v INT64) BEGIN CREATE VIEW xs AS (FROM $0); FROM one_row; END",
        "CREATE TOOL c(v INT64) BEGIN FROM $0; END",
    ] {
        assert_eq!(keywords(text), ["GROUP ROWS"], "{text}");
    }
    // Not the source of a query, of a subquery of another clause, of an argument, of a subquery
    // of the subquery, after a comma or a join, or in the body of a scalar function.
    for text in [
        "FROM $0",
        "FROM penguins |> WHERE EXISTS(FROM $0)",
        "FROM penguins |> AGGREGATE SUM((FROM $0)) AS n GROUP BY species",
        "FROM penguins |> AGGREGATE (FROM t |> WHERE EXISTS(FROM $0)) AS n GROUP BY species",
        "FROM penguins, $0",
        "FROM penguins |> JOIN $0",
        "CREATE FUNCTION f(v INT64) AS ((FROM $0))",
        "CREATE COMPONENT c(v INT64) BEGIN DECLARE n INT64 DEFAULT (FROM $0); FROM one_row; END",
        "CREATE COMPONENT c(v INT64) BEGIN SET n=(FROM $0) OPTIONS(every=10); FROM one_row; END",
        "CREATE TOOL c(v INT64) BEGIN CREATE EVENT STREAM clicks AS (FROM $0); FROM one_row; END",
        "CREATE COMPONENT c(v INT64, INOUT f SELECTION) BEGIN SET f = v=(FROM $0); FROM one_row; END",
        "CREATE COMPONENT c(v INT64 NOT AGGREGATE) BEGIN FROM $0; END",
    ] {
        assert_eq!(keywords(text), Vec::<String>::new(), "{text}");
    }
    // `GROUP BY` still completes in an aggregate.
    assert_eq!(
        keywords("FROM penguins |> AGGREGATE COUNT(*) AS n $0"),
        ["GROUP BY"]
    );
}

#[test]
fn a_variable_completes_after_its_declare() {
    let text = "DECLARE lo INT64 DEFAULT 1;\nFROM penguins |> WHERE body_mass_g > $0;\nDECLARE hi INT64 DEFAULT 2";
    let (completions, _) = complete(text);
    assert_eq!(labels(&completions, CompletionKind::Variable), ["lo"]);
    assert_eq!(
        item(&completions, "lo").unwrap().detail.as_deref(),
        Some("INT64")
    );
}

#[test]
fn a_subquery_completes_its_own_columns_before_those_around_it() {
    let text = "FROM penguins |> WHERE island IN (FROM islands |> WHERE name = $0 |> SELECT name)";
    let (completions, _) = complete(text);
    let columns = labels(&completions, CompletionKind::Column);
    let name = columns.iter().position(|c| *c == "name").unwrap();
    let species = columns.iter().position(|c| *c == "species").unwrap();
    assert!(name < species, "{columns:?}");
}

#[test]
fn a_reserved_name_inserts_in_backticks() {
    let (completions, _) = complete("FROM islands |> WHERE $0");
    assert_eq!(item(&completions, "order").unwrap().insert, "`order`");
}

#[test]
fn over_completes_after_a_window_or_aggregate_function_in_a_select_item() {
    let over = |text: &str| {
        let (completions, _) = complete(text);
        labels(&completions, CompletionKind::Keyword).contains(&"OVER")
    };
    assert!(over("FROM penguins |> EXTEND ROW_NUMBER() $0"));
    assert!(over("FROM penguins |> EXTEND SUM(body_mass_g) $0"));
    assert!(!over("FROM penguins |> EXTEND ABS(body_mass_g) $0"));
    // An `|> AGGREGATE` computes no window.
    assert!(!over("FROM penguins |> AGGREGATE COUNT(*) $0"));
}

#[test]
fn a_window_completes_the_clauses_that_its_function_takes() {
    let keywords = |text: &str| {
        let (completions, _) = complete(text);
        (labels(&completions, CompletionKind::Keyword).into_iter())
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    // `ROW_NUMBER` takes no frame. Nothing after the `)` that the text lacks.
    assert_eq!(
        keywords("FROM penguins |> EXTEND ROW_NUMBER() OVER ($0"),
        ["ORDER BY", "PARTITION BY"]
    );
    let after_key =
        keywords("FROM penguins |> EXTEND SUM(body_mass_g) OVER (PARTITION BY species $0)");
    for keyword in ["ORDER BY", "RANGE", "ROWS"] {
        assert!(
            after_key.iter().any(|k| k == keyword),
            "{keyword}: {after_key:?}"
        );
    }
    assert!(
        !after_key.iter().any(|k| k == "AS" || k == "WINDOW"),
        "{after_key:?}"
    );
    // The window of `PERCENTILE_CONT`, an aggregate, takes only a `PARTITION BY`.
    assert_eq!(
        keywords("FROM penguins |> EXTEND PERCENTILE_CONT(body_mass_g, 0.5) OVER ($0"),
        ["PARTITION BY"]
    );
    // Statements start after a `;`.
    let after_condition = keywords("FROM penguins |> WHERE species = 'Adelie' $0");
    assert!(
        after_condition.iter().any(|k| k == "AND"),
        "{after_condition:?}"
    );
    assert!(
        !after_condition
            .iter()
            .any(|k| k == "DECLARE" || k == "FROM"),
        "{after_condition:?}"
    );
}

#[test]
fn a_window_name_completes_from_the_window_clause() {
    let text = "FROM penguins |> EXTEND RANK() OVER $0 AS r WINDOW w AS (ORDER BY species)";
    let (completions, _) = complete(text);
    assert_eq!(labels(&completions, CompletionKind::Window), ["w"]);
}

#[test]
fn a_window_functions_body_completes_the_window_of_its_call() {
    // The body's `OVER` takes the name of the declaration's, alone or with a frame.
    for text in [
        "CREATE FUNCTION f(v FLOAT64) OVER w AS (LAG(v) OVER $0)",
        "CREATE FUNCTION f(v FLOAT64) OVER w AS (SUM(v) OVER ($0 ROWS UNBOUNDED PRECEDING))",
    ] {
        let (completions, _) = complete(text);
        assert_eq!(
            labels(&completions, CompletionKind::Window),
            ["w"],
            "{text}"
        );
    }
    // The declaration's own `OVER` names the window, and a scalar function's body has none.
    for text in [
        "CREATE FUNCTION f(v FLOAT64) OVER $0 AS (v)",
        "CREATE FUNCTION f(v FLOAT64) AS (LAG(v) OVER $0)",
    ] {
        let (completions, _) = complete(text);
        assert!(
            labels(&completions, CompletionKind::Window).is_empty(),
            "{text}"
        );
    }
}

#[test]
fn a_name_in_the_middle_of_a_word_replaces_the_whole_word() {
    let (document, offset) = at_cursor("FROM penguins |> WHERE bod$0y_mass_g > 1");
    let completions = document.completions(offset);
    assert_eq!(at(&document, completions.range), "bod");
    assert_eq!(at(&document, completions.replace), "body_mass_g");
    assert!(item(&completions, "body_mass_g").is_some());
}

#[test]
fn a_quoted_name_completes_inside_its_backticks() {
    // Without the closing backtick, an item inserts it.
    let (document, offset) = at_cursor("FROM islands |> WHERE `$0");
    let completions = document.completions(offset);
    assert_eq!(item(&completions, "order").unwrap().insert, "order`");
    assert!(labels(&completions, CompletionKind::Keyword).is_empty());
    // With it, an item replaces the name up to the backtick.
    let (document, offset) = at_cursor("FROM islands |> WHERE `or$0de` = 1");
    let completions = document.completions(offset);
    assert_eq!(at(&document, completions.range), "or");
    assert_eq!(at(&document, completions.replace), "orde");
    assert_eq!(item(&completions, "order").unwrap().insert, "order");
    // After a range variable's dot.
    let (completions, replaced) = complete("FROM penguins AS p |> WHERE p.`bo$0");
    assert_eq!(replaced, "bo");
    assert_eq!(
        item(&completions, "body_mass_g").unwrap().insert,
        "body_mass_g`"
    );
}

#[test]
fn a_place_takes_what_the_analysis_accepts_there() {
    // `LIMIT` takes a constant, and no column.
    let (completions, _) = complete("FROM penguins |> LIMIT $0");
    assert!(labels(&completions, CompletionKind::Column).is_empty());
    // A list of columns takes only columns.
    let (completions, _) = complete("FROM islands |> UNION ALL CORRESPONDING BY ($0");
    assert!(labels(&completions, CompletionKind::Column).contains(&"name"));
    assert!(!completions
        .items
        .iter()
        .any(|i| matches!(i.kind, CompletionKind::Function(_))));
    // After a pipe `CALL`, table functions, and no table.
    let (completions, _) = complete("FROM penguins |> CALL $0");
    assert!(labels(&completions, CompletionKind::Table).is_empty());
    // A pipe `CALL` passes its input to a table parameter, which `FROM` needs no input for.
    let functions = "CREATE TABLE FUNCTION numbers(n INT64) AS (FROM UNNEST([n]) AS v);\n\
         CREATE TABLE FUNCTION firsts(src ANY TABLE) AS (FROM src |> LIMIT 1);\n";
    let table = CompletionKind::Function(FunctionRole::Table);
    let (completions, _) = complete(&format!("{functions}FROM penguins |> CALL $0"));
    assert_eq!(labels(&completions, table), ["firsts"]);
    let (completions, _) = complete(&format!("{functions}FROM $0"));
    assert_eq!(labels(&completions, table), ["firsts", "numbers"]);
    // An item of `|> AGGREGATE` takes no column by itself.
    let (completions, _) = complete("FROM penguins |> AGGREGATE $0");
    assert!(labels(&completions, CompletionKind::Column).is_empty());
    // The functions of `MATCH_RECOGNIZE` only in their clauses.
    let (completions, _) = complete("FROM penguins |> EXTEND $0");
    assert!(item(&completions, "MATCH_NUMBER").is_none());
    // A filter takes a `BOOL`, so its `BOOL` columns come first.
    let (completions, _) = complete("FROM islands |> WHERE $0");
    assert_eq!(completions.items[0].label, "coastal");
}

#[test]
fn a_named_argument_at_the_cursor_completes_its_own_name() {
    let (completions, _) = complete("FROM penguins |> AGGREGATE mark_bar($0x => species) AS chart");
    assert!(labels(&completions, CompletionKind::Parameter).contains(&"x"));
}

#[test]
fn a_statement_does_not_complete_its_own_definition() {
    let (completions, _) = complete("CREATE TABLE w AS FROM $0");
    assert!(!labels(&completions, CompletionKind::Query).contains(&"w"));
    let (completions, _) = complete("CREATE TABLE w AS FROM penguins;\nFROM $0");
    assert!(labels(&completions, CompletionKind::Query).contains(&"w"));
    // A `DECLARE` comes before the other statements.
    let (completions, _) = complete("DECLARE a INT64;\n$0");
    assert!(labels(&completions, CompletionKind::Keyword).contains(&"DECLARE"));
    let (completions, _) = complete("FROM penguins;\n$0");
    assert!(!labels(&completions, CompletionKind::Keyword).contains(&"DECLARE"));
}

#[test]
fn a_body_completes_the_parameters_of_its_function() {
    let text = "CREATE FUNCTION twice(v INT64) AS ($0v * 2);\nFROM penguins";
    let (completions, _) = complete(text);
    assert!(labels(&completions, CompletionKind::Column).contains(&"v"));
    let text = "CREATE TABLE FUNCTION tf(src ANY TABLE) AS (FROM $0);\nFROM penguins";
    let (completions, _) = complete(text);
    assert!(labels(&completions, CompletionKind::Table).contains(&"src"));
}

#[test]
fn completion_offers_the_words_that_the_parser_expects() {
    let keywords = |text: &str| {
        let (completions, _) = complete(text);
        (labels(&completions, CompletionKind::Keyword).into_iter())
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    assert!(keywords("FROM penguins |> SELECT INTERVAL 1 $0").contains(&"YEAR".to_string()));
    assert!(keywords("FROM penguins |> TABLESAMPLE $0").contains(&"BERNOULLI".to_string()));
    assert!(keywords("FROM penguins |> UNION ALL $0").contains(&"BY NAME".to_string()));
    assert!(keywords("FROM penguins |> WHERE $0").contains(&"EXISTS".to_string()));
    assert!(keywords("FROM penguins |> WHERE species $0").contains(&"IN".to_string()));
    assert!(keywords("FROM penguins |> $0").contains(&"INNER UNION ALL BY NAME".to_string()));
}

#[test]
fn a_pipe_if_completes_its_keywords() {
    let keywords = |text: &str| {
        let (completions, _) = complete(text);
        (labels(&completions, CompletionKind::Keyword).into_iter())
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    assert!(keywords("FROM penguins |> $0").contains(&"IF".to_string()));
    assert!(keywords("FROM penguins |> IF bill_length_mm > 40 $0").contains(&"THEN".to_string()));
    assert!(keywords("FROM penguins |> $0").contains(&"CASE".into()));
    assert!(keywords("FROM penguins |> CASE $0").contains(&"WHEN".into()));
    let after = keywords("FROM penguins |> CASE WHEN TRUE THEN () $0");
    for word in ["WHEN", "ELSE", "END"] {
        assert!(after.iter().any(|w| w == word), "{after:?}");
    }
    let (known, _) = complete("DECLARE detail BOOL; FROM penguins |> IF $0");
    assert!(labels(&known, CompletionKind::Keyword).contains(&"TRUE"));
    assert!(!known
        .items
        .iter()
        .any(|i| matches!(i.label.as_str(), "detail" | "species" | "RAND")));
    let (params, _) = complete(
        "CREATE TABLE FUNCTION f(src ANY TABLE, flag BOOL) AS (FROM src |> IF $0 THEN ())",
    );
    assert!(params.items.iter().any(|i| i.label == "flag"));
    assert!(!params.items.iter().any(|i| i.label == "src"));
    let (runtime, _) = complete("DECLARE detail BOOL; FROM penguins |> CASE WHEN $0");
    assert!(runtime.items.iter().any(|i| i.label == "species"));
    assert!(runtime.items.iter().any(|i| i.label == "detail"));
    for text in [
        "FROM penguins |> IF bill_length_mm > 40 THEN () $0",
        "FROM penguins |> IF bill_length_mm > 40 THEN () ELSEIF bill_length_mm > 30 THEN () $0",
    ] {
        assert_eq!(keywords(text), ["ELSE", "ELSEIF"], "{text}");
    }
}

#[test]
fn a_dot_after_an_expression_completes_the_fields_of_its_struct() {
    let (completions, _) = complete("FROM penguins |> SELECT STRUCT(species AS a, island AS b).$0");
    assert_eq!(labels(&completions, CompletionKind::Field), ["a", "b"]);
}

#[test]
fn a_window_completes_its_base_window() {
    let text =
        "FROM penguins |> EXTEND RANK() OVER ($0 ORDER BY species) AS r WINDOW w AS (PARTITION BY island)";
    let (completions, _) = complete(text);
    assert_eq!(labels(&completions, CompletionKind::Window), ["w"]);
}

#[test]
fn a_clause_and_a_value_table_complete_the_columns_that_they_read() {
    // A value table's struct fields are its columns.
    let (completions, _) = complete("FROM UNNEST([STRUCT(1 AS a, 'p' AS b)]) |> SELECT $0");
    let columns = labels(&completions, CompletionKind::Column);
    assert!(
        columns.contains(&"a") && columns.contains(&"b"),
        "{columns:?}"
    );
    // A `PIVOT` takes an aggregate, and its arguments the input's columns, without a range
    // variable.
    let (completions, _) = complete("FROM penguins |> PIVOT ($0");
    assert!(item(&completions, "SUM").is_some());
    assert!(labels(&completions, CompletionKind::Keyword).is_empty());
    let (completions, _) = complete("FROM penguins PIVOT (MAX($0");
    assert!(labels(&completions, CompletionKind::Column).contains(&"body_mass_g"));
    assert!(labels(&completions, CompletionKind::RangeVariable).is_empty());
    // A list of columns takes no range variable.
    let (completions, _) = complete("FROM islands AS i |> UNION ALL CORRESPONDING BY ($0");
    assert!(labels(&completions, CompletionKind::RangeVariable).is_empty());
}

#[test]
fn a_table_function_body_and_a_subquery_complete_their_names() {
    let text = "CREATE TABLE FUNCTION tf(n INT64) AS (FROM UNNEST(GENERATE_ARRAY(1, $0)) AS v);";
    let (completions, _) = complete(text);
    assert!(labels(&completions, CompletionKind::Column).contains(&"n"));
    // A pipe `WITH` name in a subquery that the text has not closed.
    let (completions, _) =
        complete("FROM penguins |> WITH w AS (FROM islands) |> WHERE island IN (FROM $0");
    assert!(labels(&completions, CompletionKind::Query).contains(&"w"));
}

#[test]
fn a_correlated_subquery_completes_the_range_variables_of_its_enclosing_query() {
    let text = "FROM islands AS i |> WHERE EXISTS (FROM penguins |> WHERE $0)";
    let (completions, _) = complete(text);
    assert!(labels(&completions, CompletionKind::RangeVariable).contains(&"i"));
    let text = "FROM islands AS i |> WHERE EXISTS (FROM penguins |> WHERE i.$0)";
    let (completions, _) = complete(text);
    assert!(labels(&completions, CompletionKind::Column).contains(&"coastal"));
    // An operand of a set operation reads no other query.
    let text = "FROM islands AS i |> UNION ALL (FROM islands AS j |> WHERE $0)";
    let (completions, _) = complete(text);
    let variables = labels(&completions, CompletionKind::RangeVariable);
    assert_eq!(variables, ["j"]);
}

#[test]
fn a_window_completes_no_aggregate_in_its_keys() {
    let text = "FROM penguins |> EXTEND RANK() OVER w AS r WINDOW w AS (PARTITION BY $0)";
    let (completions, _) = complete(text);
    assert!(labels(&completions, CompletionKind::Column).contains(&"island"));
    assert!(item(&completions, "SUM").is_none());
    assert!(item(&completions, "RANK").is_none());
    let (completions, _) = complete("FROM penguins |> EXTEND RANK() OVER (ORDER BY $0) AS r");
    assert!(item(&completions, "SUM").is_none());
}

#[test]
fn a_trailing_comma_completes_another_item() {
    let (completions, _) = complete("FROM penguins |> WHERE species IN ('Adelie', $0)");
    assert!(labels(&completions, CompletionKind::Column).contains(&"island"));
    let (completions, _) = complete("FROM penguins, $0");
    assert!(labels(&completions, CompletionKind::Table).contains(&"islands"));
}

#[test]
fn a_call_completes_the_clauses_that_its_function_takes() {
    let keywords = |text: &str| -> Vec<String> {
        let (completions, _) = complete(text);
        labels(&completions, CompletionKind::Keyword)
            .into_iter()
            .map(str::to_string)
            .collect()
    };
    let array_agg = keywords("FROM penguins |> AGGREGATE ARRAY_AGG(species $0");
    assert!(array_agg.iter().any(|k| k == "LIMIT"), "{array_agg:?}");
    assert!(
        array_agg.iter().any(|k| k.starts_with("ORDER")),
        "{array_agg:?}"
    );
    let any_value = keywords("FROM penguins |> AGGREGATE ANY_VALUE(species $0");
    for clause in ["LIMIT", "IGNORE", "RESPECT"] {
        assert!(
            !any_value.iter().any(|k| k.starts_with(clause)),
            "{any_value:?}"
        );
    }
}

#[test]
fn a_call_of_a_temporary_function_completes_its_parameters() {
    let create = "CREATE FUNCTION f(alpha FLOAT64 OPTIONS (description = 'The first'), beta FLOAT64) AS (alpha + beta);\n";
    let (completions, _) = complete(&format!("{create}FROM penguins |> EXTEND f($0) AS v"));
    assert_eq!(
        labels(&completions, CompletionKind::Parameter),
        ["alpha", "beta"]
    );
    let alpha = item(&completions, "alpha").unwrap();
    assert_eq!(alpha.insert, "alpha => ");
    assert_eq!(alpha.detail.as_deref(), Some("alpha: FLOAT64"));
    assert_eq!(alpha.documentation.as_deref(), Some("The first"));
    // A parameter that the call names already is not offered again.
    let (completions, _) = complete(&format!(
        "{create}FROM penguins |> EXTEND f(alpha => 1.0, $0) AS v"
    ));
    assert_eq!(labels(&completions, CompletionKind::Parameter), ["beta"]);
}

#[test]
fn an_argument_of_a_sql_aggregate_completes_columns() {
    let create = "CREATE AGGREGATE FUNCTION total(v FLOAT64) AS (SUM(v));\n";
    for query in [
        "FROM penguins |> AGGREGATE total(body$0) AS t",
        "FROM penguins |> AGGREGATE total(v => body$0) AS t",
    ] {
        let (completions, _) = complete(&format!("{create}{query}"));
        let columns = labels(&completions, CompletionKind::Column);
        assert!(columns.contains(&"body_mass_g"), "{query}: {columns:?}");
    }
}

#[test]
fn a_subquery_or_a_window_in_an_argument_completes_as_its_own_place() {
    // The named argument of the call around them doesn't make their lists take only names.
    let (completions, _) = complete(
        "FROM penguins |> EXTEND bin(body_mass_g, maxbins => (FROM penguins |> SELECT species, $0 |> LIMIT 1)) OVER () AS b",
    );
    assert!(labels(&completions, CompletionKind::Column).contains(&"island"));
    assert!(labels(&completions, CompletionKind::Parameter).is_empty());
    let (completions, _) = complete(
        "FROM penguins |> AGGREGATE mark_bar(x => species, y => COUNT(*) OVER (PARTITION BY island, $0)) AS c",
    );
    assert!(labels(&completions, CompletionKind::Column).contains(&"species"));
    assert!(labels(&completions, CompletionKind::Parameter).is_empty());
}

#[test]
fn an_aggregate_completes_compositions_and_their_options_constructors_first() {
    let (completions, _) = complete("FROM penguins |> AGGREGATE $0");
    let facet_column = item(&completions, "facet_column").unwrap();
    assert_eq!(
        facet_column.kind,
        CompletionKind::Function(FunctionRole::Composition)
    );
    let (completions, _) = complete(
        "FROM penguins |> AGGREGATE mark_bar(x => species) AS chart GROUP BY island \
         |> AGGREGATE facet_column(chart, island, resolve => $0) AS chart",
    );
    let first = (completions.items.iter())
        .find(|item| matches!(item.kind, CompletionKind::Function(_)))
        .unwrap();
    assert_eq!(
        first.kind,
        CompletionKind::Function(FunctionRole::Constructor),
        "{}",
        first.label
    );
}

#[test]
fn a_layer_completes_another_chart_or_an_option() {
    let charts =
        "FROM (FROM penguins |> AGGREGATE mark_bar(x => species) AS a, mark_bar(x => island) AS b)";
    let (completions, _) = complete(&format!("{charts} |> SELECT layer(a, $0) AS c"));
    assert!(labels(&completions, CompletionKind::Column).contains(&"b"));
    let parameters = labels(&completions, CompletionKind::Parameter);
    assert!(parameters.contains(&"tools"), "{parameters:?}");
    // After an option, the call takes only names.
    let (completions, _) = complete(&format!(
        "{charts} |> SELECT layer(a, b, id => 'l', $0) AS c"
    ));
    assert!(completions
        .items
        .iter()
        .all(|item| item.kind == CompletionKind::Parameter));
}

#[test]
fn a_mark_outside_an_aggregate_completes_no_aggregates_in_its_channels() {
    let (completions, _) = complete("FROM penguins |> SELECT mark_bar(x => species, y => $0)");
    assert!(item(&completions, "COUNT").is_none());
}

#[test]
fn a_mark_in_an_aggregate_completes_window_functions_in_its_channels() {
    let (completions, _) = complete("FROM penguins |> AGGREGATE mark_bar(x => $0, y => COUNT(*))");
    assert!(item(&completions, "bin").is_some());
    assert!(item(&completions, "NTILE").is_some());
}

#[test]
fn a_window_in_a_mark_channel_completes_the_windows_of_the_call() {
    let (completions, _) = complete(
        "FROM penguins |> AGGREGATE mark_bar(x => bin(body_mass_g) OVER pa$0, y => COUNT(*))",
    );
    assert!(item(&completions, "panel").is_some());
    let (completions, _) =
        complete("FROM penguins |> AGGREGATE mark_bar(x => island, y => stack(COUNT(*)) OVER $0)");
    assert!(item(&completions, "position").is_some() && item(&completions, "series").is_some());
    let (completions, _) = complete("FROM penguins |> EXTEND ROW_NUMBER() OVER pa$0 AS n");
    assert!(item(&completions, "panel").is_none());
}

#[test]
fn an_element_of_an_array_completes_the_constructors_of_its_elements() {
    let labels_of = |text: &str| -> Vec<String> {
        let (completions, _) = complete(text);
        (completions.items.iter())
            .map(|item| item.label.clone())
            .collect()
    };
    // Without importing `avenger.tools`, built-in tools do not complete inside `tools => [...]`.
    let unimported = labels_of(
        "FROM penguins |> AGGREGATE mark_bar(x => species, y => COUNT(*), tools => [$0]) AS chart",
    );
    assert!(
        !unimported
            .iter()
            .any(|label| label == "navigate" || label == "tooltip"),
        "unimported tools should not complete: {unimported:?}"
    );
    // The tools of a mark and of a composition, at the start of the array and after an element,
    // once `avenger.tools` is imported.
    for text in [
        "IMPORT MODULE avenger.tools.*;\nFROM penguins |> AGGREGATE mark_bar(x => species, y => COUNT(*), tools => [$0]) AS chart",
        "IMPORT MODULE avenger.tools.*;\nFROM penguins |> AGGREGATE mark_bar(x => species, y => COUNT(*), tools => [na$0]) AS chart",
        "IMPORT MODULE avenger.tools.*;\nFROM penguins |> AGGREGATE mark_bar(x => species, y => COUNT(*), \
         tools => [navigate(), $0]) AS chart",
        "IMPORT MODULE avenger.tools.*;\nFROM penguins |> AGGREGATE layer(mark_bar(x => species, y => COUNT(*)), \
         title => 'T', tools => [$0]) AS chart",
    ] {
        let labels = labels_of(text);
        assert!(
            labels.iter().any(|label| label == "navigate")
                && labels.iter().any(|label| label == "tooltip"),
            "{text}: {labels:?}"
        );
    }
    // The levels of a nested band axis take `level`.
    let labels = labels_of(
        "FROM penguins |> AGGREGATE mark_bar(x => x(species, axis => axis(levels => [$0])), \
         y => COUNT(*)) AS chart",
    );
    assert!(labels.iter().any(|label| label == "level"), "{labels:?}");
    // A bare element constructor is not the value of the array's argument.
    let labels = labels_of(
        "FROM penguins |> AGGREGATE mark_bar(x => species, y => COUNT(*), tools => $0) AS chart",
    );
    assert!(
        !labels.iter().any(|label| label == "navigate"),
        "bare tools arg should not complete element constructors: {labels:?}"
    );
    // `mark_datashade` declares `tools TOOLS DEFAULT []` in a standard module, so the LSP
    // offers the same tool completions inside `tools => [...]`.
    let datashade = labels_of(
        "IMPORT MODULE avenger.raster.mark_datashade;\n\
         IMPORT MODULE avenger.tools.*;\n\
         CREATE TOOL local_tool() BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;\n\
         FROM penguins |> AGGREGATE mark_datashade(x => bill_length_mm, y => body_mass_g, tools => [$0]) AS chart",
    );
    for want in ["navigate", "tooltip", "select", "local_tool"] {
        assert!(
            datashade.iter().any(|label| label == want),
            "expected `{want}` in mark_datashade tools completion: {datashade:?}"
        );
    }
}

#[test]
fn mark_datashade_scatter_param_and_struct_fields_complete() {
    let (params, _) = complete(
        "IMPORT MODULE avenger.raster.mark_datashade;\n\
         FROM penguins |> AGGREGATE mark_datashade(x => bill_length_mm, y => body_mass_g, $0) AS chart",
    );
    assert!(
        item(&params, "scatter").is_some(),
        "expected `scatter` parameter completion in mark_datashade: {:?}",
        params.items
    );
    let (fields, _) = complete(
        "IMPORT MODULE avenger.raster.DatashadeScatter;\n\
         FROM one_row |> SELECT NEW DatashadeScatter { $0",
    );
    assert_eq!(
        labels(&fields, CompletionKind::Field),
        [
            "filled",
            "opacity",
            "shape",
            "size",
            "stroke",
            "stroke_width"
        ]
    );
    let (splat, _) = complete(
        "IMPORT MODULE avenger.tools.*;\n\
         CREATE MARK m(x FLOAT64, y FLOAT64, tools TOOLS DEFAULT []) BEGIN\n\
             FROM GROUP ROWS\n\
             |> AGGREGATE mark_symbol(x => x, y => y) AS pts\n\
             |> SELECT layer(pts, tools => [navigate(), $0]) AS chart;\n\
         END",
    );
    for want in ["tools", "plot_tools", "layer_tools"] {
        assert!(
            item(&splat, want).is_some(),
            "expected `{want}` in tools splat completion: {:?}",
            splat.items
        );
    }
}

#[test]
fn the_items_of_each_kind_come_together() {
    for text in [
        "FROM penguins |> WHERE $0",
        "FROM penguins AS p |> AGGREGATE $0",
        "FROM penguins |> AGGREGATE mark_bar(x => species, y => y(COUNT(*), scale => $0)) AS chart",
        "FROM penguins |> AGGREGATE mark_bar($0) AS chart",
    ] {
        let (completions, _) = complete(text);
        let mut seen: Vec<CompletionKind> = Vec::new();
        for item in &completions.items {
            if seen.last() != Some(&item.kind) {
                assert!(
                    !seen.contains(&item.kind),
                    "{:?} again in {text}",
                    item.kind
                );
                seen.push(item.kind);
            }
        }
    }
}

#[test]
fn a_selection_completes_its_options_and_the_values_of_its_resolution() {
    let (completions, _) = complete("DECLARE brush SELECTION OPTIONS ($0);\nFROM penguins");
    assert_eq!(
        labels(&completions, CompletionKind::Option),
        ["description", "resolution"]
    );
    // A variable takes the one option `description`, a function its title in a mark's channel
    // too, and a window function its window of a mark call too.
    for (text, options) in [
        (
            "DECLARE n INT64 OPTIONS ($0);\nFROM penguins",
            &["description"][..],
        ),
        (
            "CREATE FUNCTION f(x INT64) OPTIONS ($0) AS (x);\nFROM penguins",
            &["description", "examples", "mark_title"],
        ),
        (
            "CREATE FUNCTION f(x INT64) OVER w OPTIONS ($0) AS (x);\nFROM penguins",
            &[
                "description",
                "examples",
                "mark_title",
                "mark_window",
                "order_by",
            ],
        ),
        (
            "CREATE FUNCTION f(x INT64 OPTIONS ($0)) AS (x);\nFROM penguins",
            &["description"],
        ),
        (
            "CREATE COMPONENT c(x INT64 OPTIONS ($0)) BEGIN FROM one_row |> SELECT layout() AS chart; END;",
            &["description", "excludes"],
        ),
    ] {
        let (completions, _) = complete(text);
        assert_eq!(
            labels(&completions, CompletionKind::Option),
            options,
            "{text}"
        );
    }
    let (completions, _) =
        complete("DECLARE brush SELECTION OPTIONS (resolution = $0);\nFROM penguins");
    assert_eq!(
        labels(&completions, CompletionKind::EnumValue),
        ["'global'", "'intersect'", "'union'"]
    );
}

#[test]
fn an_aggregate_completes_widgets_and_a_widget_its_options() {
    // Without importing `avenger.controls`, widgets do not complete in an aggregate.
    let (unimported, _) = complete("DECLARE f SELECTION;\nFROM penguins |> AGGREGATE $0");
    assert!(item(&unimported, "slider").is_none());

    let mut project = avenger_sql_language::Project::new(
        std::sync::Arc::new(common::catalog()),
        std::sync::Arc::new(avenger_sql::library::Library::new()),
        avenger_sql::analysis::Options::default(),
    );
    let complete_project = |project: &mut avenger_sql_language::Project, text: &str| {
        let pos = text.find("$0").unwrap();
        let clean = text.replacen("$0", "", 1);
        project.add(
            "chart.av.sql",
            avenger_sql_language::FileRole::Chart,
            &clean,
        );
        project.completions(
            "chart.av.sql",
            avenger_sql_language::Offset::from(pos as u32),
        )
    };
    let script = |rest: &str| {
        format!("DECLARE f STRING DEFAULT '' WITH STREAM;\nIMPORT MODULE avenger.controls.slider; IMPORT MODULE avenger.controls.range_slider; IMPORT MODULE avenger.controls.text_input;\nFROM penguins |> SELECT {rest}")
    };
    let completions = complete_project(&mut project, &script("$0"));
    let input = item(&completions, "text_input").unwrap();
    assert_eq!(
        input.kind,
        CompletionKind::Function(FunctionRole::Component)
    );
    // Optional-row controls also complete in SELECT.
    assert!(item(&completions, "slider").is_some());
    assert!(item(&completions, "range_slider").is_some());
    // A component's options complete by name, after its arguments.
    let completions = complete_project(&mut project, &script("text_input(f, &f, $0) AS chart"));
    let parameters = labels(&completions, CompletionKind::Parameter);
    for name in ["placeholder", "update", "clear_on_submit", "title", "id"] {
        assert!(parameters.contains(&name), "{name}: {parameters:?}");
    }
    assert!(!parameters.contains(&"sort"), "{parameters:?}");
    assert_eq!(
        item(&completions, "placeholder").unwrap().insert,
        "placeholder => "
    );
    assert!(!parameters.contains(&"comparison") && !parameters.contains(&"selection_field"));
    // Writable stream targets complete WITH STREAM variables and writable streams.
    let completions = complete_project(
        &mut project,
        "DECLARE f SELECTION; DECLARE query STRING DEFAULT '' WITH STREAM; CREATE STREAM edits (value STRING); IMPORT MODULE avenger.controls.text_input; FROM one_row |> SELECT text_input(query, &$0) AS chart",
    );
    assert!(item(&completions, "query").is_some());
    assert!(item(&completions, "edits").is_some());
}

#[test]
fn a_subpipeline_completes_the_columns_of_the_input() {
    let (completions, _) = complete(
        "FROM penguins |> SELECT species, body_mass_g |> RECURSIVE UNION ALL (|> WHERE $0)",
    );
    assert_eq!(
        labels(&completions, CompletionKind::Column),
        ["body_mass_g", "species"]
    );
    // The alias of a query term is a table of the term.
    let (completions, _) =
        complete("FROM penguins |> SELECT species |> RECURSIVE UNION ALL (FROM $0) AS r");
    assert!(
        labels(&completions, CompletionKind::Query).contains(&"r"),
        "{:?}",
        completions.items
    );
}

/// Two marks with an `id`: dots with a key, and lines without keys.
const EVENT_MARKS: &str = "\
FROM penguins
|> AGGREGATE mark_symbol(
     x => bill_length_mm, y => island, id => 'dots', keys => ['species']
   ) AS chart;
FROM penguins
|> AGGREGATE mark_line(x => bill_length_mm, y => body_mass_g, id => 'lines') AS chart;
";

#[test]
fn a_dot_after_a_struct_column_of_the_events_completes_the_marks_of_the_script() {
    // The marks with keys after `keys.`, each with the struct of its keys.
    let (completions, _) = complete(&format!(
        "{EVENT_MARKS}DECLARE x STRING; SET x = (FROM STREAM_NEW(avenger.events) |> SELECT keys.$0)"
    ));
    assert_eq!(labels(&completions, CompletionKind::Field), ["dots"]);
    let dots = item(&completions, "dots").unwrap();
    assert_eq!(dots.detail.as_deref(), Some("STRUCT<species STRING>"));
    // Every mark with an `id` after `inverted.`, behind a range variable too, and beside a
    // mark that the statement names, whose column holds only that mark.
    let (completions, _) = complete(&format!(
        "{EVENT_MARKS}DECLARE x FLOAT64; SET x = (FROM STREAM_NEW(avenger.events) AS e |> WHERE e.inverted.dots.x > 1 |> SELECT e.inverted.$0)"
    ));
    assert_eq!(
        labels(&completions, CompletionKind::Field),
        ["dots", "lines"]
    );
    let lines = item(&completions, "lines").unwrap();
    assert_eq!(
        lines.detail.as_deref(),
        Some("STRUCT<x FLOAT64, y FLOAT64>")
    );
    // The same after a struct column of the events since the last tick of a statement.
    let (completions, _) = complete(&format!(
        "{EVENT_MARKS}CREATE TABLE picked (species STRING) OPTIONS (every = 'frame') AS (
  FROM STREAM_NEW(avenger.events) |> WHERE event.type = 'click' |> SELECT keys.$0
)"
    ));
    assert_eq!(labels(&completions, CompletionKind::Field), ["dots"]);
    // A script that reads no event completes no mark.
    let (completions, _) = complete(&format!("{EVENT_MARKS}FROM penguins |> SELECT keys.$0"));
    assert!(labels(&completions, CompletionKind::Field).is_empty());
    // The facets with an `id` after `facet.`, each with the struct of its key, also of a
    // statement below the read.
    let (completions, _) = complete(
        "DECLARE x STRING; SET x = (FROM STREAM_NEW(avenger.events) |> SELECT facet.$0);
FROM penguins
|> AGGREGATE mark_symbol(x => bill_length_mm, y => body_mass_g, id => 'dots') AS chart
   GROUP BY island, species
|> AGGREGATE facet_column(chart, island, id => 'by_island') AS chart GROUP BY species
|> AGGREGATE facet_row(chart, species) AS chart",
    );
    assert_eq!(labels(&completions, CompletionKind::Field), ["by_island"]);
    let facet = item(&completions, "by_island").unwrap();
    assert_eq!(facet.detail.as_deref(), Some("STRUCT<island STRING>"));
}

#[test]
fn an_item_documents_the_description_of_its_column_variable_or_function() {
    let (completions, _) = complete(
        "DECLARE k INT64 OPTIONS (description = 'The least mass') DEFAULT 1;
CREATE FUNCTION f(v INT64) OPTIONS (description = 'One more') AS (v + 1);
FROM penguins |> WHERE $0",
    );
    let documentation = |label: &str| {
        item(&completions, label)
            .unwrap_or_else(|| panic!("{label}"))
            .documentation
            .clone()
    };
    assert_eq!(documentation("k").as_deref(), Some("The least mass"));
    assert_eq!(documentation("f").as_deref(), Some("One more"));
    assert_eq!(documentation("species"), None);
}

#[test]
fn an_item_documents_the_description_of_its_table_or_its_column() {
    let catalog = common::described_catalog();
    let complete = |text: &str| {
        let offset = text.find("$0").unwrap();
        let text = text.replacen("$0", "", 1);
        let document = avenger_sql_language::Document::new(
            &text,
            avenger_sql_language::Role::Script,
            std::sync::Arc::new(catalog.clone()),
            std::sync::Arc::new(avenger_sql::library::Library::new()),
            avenger_sql::analysis::Options::default(),
        );
        document.completions(avenger_sql_language::Offset::from(offset as u32))
    };
    let completions = complete("FROM penguins |> WHERE $0");
    assert_eq!(
        item(&completions, "species")
            .unwrap()
            .documentation
            .as_deref(),
        Some("The species of the penguin")
    );
    assert_eq!(item(&completions, "island").unwrap().documentation, None);
    let completions = complete("FROM $0");
    assert_eq!(
        item(&completions, "penguins")
            .unwrap()
            .documentation
            .as_deref(),
        Some("The penguins of the Palmer archipelago")
    );
}

#[test]
fn an_argument_of_a_temporary_function_completes_its_parameters_values() {
    let script = |call: &str| {
        format!(
            "CREATE FUNCTION shift(x INT64, step 'none' | 'up' DEFAULT 'none' OPTIONS (description = 'How x moves')) AS (x);
FROM penguins |> SELECT {call}"
        )
    };
    for call in [
        "shift(1, $0)",
        "shift(1, '$0')",
        "shift(1, step => $0)",
        "shift(1, step => '$0')",
        "shift(x => 1, step => $0)",
    ] {
        let (completions, _) = complete(&script(call));
        assert_eq!(
            labels(&completions, CompletionKind::EnumValue),
            ["'none'", "'up'"],
            "{call}"
        );
        let up = item(&completions, "'up'").unwrap();
        assert_eq!(up.detail.as_deref(), Some("a value of `step`"));
        assert_eq!(up.documentation.as_deref(), Some("How x moves"));
    }
    // Backslashes inside enum literals are escaped in completion inserts.
    let (completions, _) = complete(
        "CREATE FUNCTION sep(c '\\\\' | '/') AS (c);
FROM penguins |> SELECT sep($0)",
    );
    assert_eq!(
        labels(&completions, CompletionKind::EnumValue),
        ["'/'", r"'\\'"]
    );
    // The first parameter takes no values.
    let (completions, _) = complete(&script("shift($0)"));
    assert!(labels(&completions, CompletionKind::EnumValue).is_empty());
    // A pipe `CALL`'s input binds the table parameter, so the first argument is the next one.
    let (completions, _) = complete(
        "CREATE TABLE FUNCTION pick(t ANY TABLE, side 'left' | 'right') AS (FROM t);
FROM penguins |> CALL pick($0)",
    );
    assert_eq!(
        labels(&completions, CompletionKind::EnumValue),
        ["'left'", "'right'"]
    );
    // A type alias to a string-enum union completes its literals too.
    let (completions, _) = complete(
        "CREATE TYPE Side AS 'left' | 'right';
CREATE TABLE FUNCTION pick(t ANY TABLE, side Side) AS (FROM t);
FROM penguins |> CALL pick('$0')",
    );
    assert_eq!(
        labels(&completions, CompletionKind::EnumValue),
        ["'left'", "'right'"]
    );
}

#[test]
fn a_component_completes_where_its_call_can_stand() {
    let create = "DECLARE clicks INT64;\n\
                  CREATE COMPONENT tally(OUT n INT64, color STRING NOT AGGREGATE) BEGIN\n\
                  FROM one_row |> AGGREGATE mark_text(text => color) AS chart;\n\
                  END;\n\
                  CREATE COMPONENT strip(IN v FLOAT64 COLUMN) BEGIN\n\
                  FROM GROUP ROWS |> AGGREGATE mark_tick(x => v) AS chart;\n\
                  END;\n";
    let components = |query: &str| {
        let (completions, _) = complete(&format!("{create}{query}"));
        let kind = CompletionKind::Function(FunctionRole::Component);
        let mut found: Vec<String> = labels(&completions, kind)
            .into_iter()
            .map(String::from)
            .collect();
        found.sort();
        (found, completions)
    };
    // A component whose parameters read no rows stands in any expression, and one with an explicit
    // `IN` row parameter only where an aggregate stands, with no `&` in its detail.
    let (found, completions) = components("FROM penguins |> AGGREGATE t$0 AS chart");
    assert_eq!(found, ["strip", "tally"]);
    let detail = item(&completions, "tally").and_then(|item| item.detail.as_deref());
    assert_eq!(detail, Some("tally(OUT &n INT64, color STRING)"));
    let strip_detail = item(&completions, "strip").and_then(|item| item.detail.as_deref());
    assert_eq!(strip_detail, Some("strip(IN v FLOAT64 COLUMN)"));
    let (found, _) = components("FROM one_row |> SELECT t$0 AS chart");
    assert_eq!(found, ["tally"]);
}

#[test]
fn a_tool_completes_only_in_tools_and_controls_completes_widgets_and_components() {
    let create = "IMPORT MODULE avenger.tools.*;\n\
                  IMPORT MODULE avenger.controls.*;\n\
                  CREATE COMPONENT tally(color STRING NOT AGGREGATE) BEGIN\n\
                  FROM one_row |> AGGREGATE mark_text(text => color) AS chart;\n\
                  END;\n\
                  CREATE TOOL crosshair(spot FLOAT64 NOT AGGREGATE) BEGIN\n\
                  FROM one_row |> AGGREGATE mark_rule(x => spot) AS chart;\n\
                  END;\n";
    let components = |query: &str| {
        let (completions, _) = complete(&format!("{create}{query}"));
        let kind = CompletionKind::Function(FunctionRole::Component);
        let mut found: Vec<String> = labels(&completions, kind)
            .into_iter()
            .map(String::from)
            .collect();
        found.sort();
        (found, completions)
    };
    let (_, options) =
        components("FROM one_row |> SELECT tally('red', ID => 'first', $0) AS chart");
    let names = labels(&options, CompletionKind::Parameter);
    assert!(
        names.contains(&"classes") && names.contains(&"orient") && !names.contains(&"id"),
        "{names:?}"
    );
    let (_, options) =
        components("FROM one_row |> AGGREGATE mark_symbol(tools => [crosshair(1., $0)]) AS chart");
    let names = labels(&options, CompletionKind::Parameter);
    assert!(
        names.contains(&"classes") && names.contains(&"id") && !names.contains(&"orient"),
        "{names:?}"
    );
    // Outside `tools => [...]`, components complete and tools do not.
    let (found, _) = components("FROM penguins |> AGGREGATE $0 AS chart");
    assert_eq!(found, ["tally"]);
    // Inside `tools => [...]`, SQL tools complete alongside built-in tool constructors, and
    // components do not leak.
    let (found, completions) = components(
        "FROM penguins |> AGGREGATE mark_symbol(x => body_mass_g, y => flipper_length_mm, tools => [$0]) AS chart",
    );
    assert_eq!(found, ["crosshair"]);
    assert!(item(&completions, "navigate").is_some());
    // Inside `controls => [...]`, widgets and components complete, and tools do not.
    let (found, completions) = components(
        "FROM penguins |> AGGREGATE mark_symbol(x => body_mass_g, y => flipper_length_mm, controls => [$0]) AS chart",
    );
    assert_eq!(found, ["tally"]);
    assert!(item(&completions, "layout").is_some());
    assert!(item(&completions, "text_box").is_some());
    assert!(item(&completions, "item").is_some());
    let (_, wrapped) = components(
        "FROM penguins |> AGGREGATE mark_symbol(x => body_mass_g, controls => [item($0)]) AS chart",
    );
    for name in ["layout", "text_box", "tally"] {
        assert!(item(&wrapped, name).is_some(), "{name}");
    }
    assert!(item(&wrapped, "mark_symbol").is_none());
    assert!(item(&wrapped, "item").is_none());
    let (_, options) = components("FROM penguins |> AGGREGATE mark_symbol(x => body_mass_g, controls => [item(layout(), $0)]) AS chart");
    assert!(item(&options, "position").is_some());
    assert!(item(&options, "flex_grow").is_none());
    assert!(item(&completions, "mark_symbol").is_none());
    let (_, inside) = components("FROM penguins |> AGGREGATE mark_symbol(x => body_mass_g, controls => [layout($0)]) AS chart");
    assert!(item(&inside, "mark_symbol").is_some());

    // Statement completions include CREATE COMPONENT and CREATE TOOL.
    let (stmt_completions, _) = complete("C$0");
    let keywords = labels(&stmt_completions, CompletionKind::Keyword);
    assert!(keywords.contains(&"CREATE COMPONENT"), "{keywords:?}");
    assert!(keywords.contains(&"CREATE TOOL"), "{keywords:?}");
}

#[test]
fn replace_fields_completes_the_function_and_nested_target() {
    let (names, _) = complete("FROM penguins |> SELECT REPL$0");
    assert!(item(&names, "REPLACE_FIELDS").is_some());
    let (first, _) =
        complete("FROM penguins |> SELECT REPLACE_FIELDS(STRUCT(1 AS quantity), 2 AS $0)");
    assert!(item(&first, "quantity").is_some());
    let (targets, _) = complete("FROM penguins |> SELECT REPLACE_FIELDS(STRUCT(STRUCT(1 AS count) AS info), 2 AS info.co$0)");
    assert!(item(&targets, "count").is_some(), "{targets:?}");
}

#[test]
fn selection_targets_complete_in_assignments_and_calls() {
    for suffix in [
        "SET $0 = x > 0",
        "FROM penguins |> AGGREGATE picker(&$0) AS chart",
    ] {
        let (items, _) = complete(&format!("DECLARE picked SELECTION; {suffix}"));
        assert!(
            labels(&items, CompletionKind::Variable).contains(&"picked"),
            "{suffix}"
        );
    }
}
#[test]
fn text_input_offers_named_outputs_but_no_column() {
    let mut project = avenger_sql_language::Project::new(
        std::sync::Arc::new(common::catalog()),
        std::sync::Arc::new(avenger_sql::library::Library::new()),
        avenger_sql::analysis::Options::default(),
    );
    let complete_project = |project: &mut avenger_sql_language::Project, text: &str| {
        let pos = text.find("$0").unwrap();
        let clean = text.replacen("$0", "", 1);
        project.add(
            "chart.av.sql",
            avenger_sql_language::FileRole::Chart,
            &clean,
        );
        project.completions(
            "chart.av.sql",
            avenger_sql_language::Offset::from(pos as u32),
        )
    };
    let header = "IMPORT MODULE avenger.controls.*;
        CREATE TYPE Phrase AS STRING;
        DECLARE q Phrase DEFAULT '' WITH STREAM;
        CREATE STREAM submits (value STRING);
        FROM one_row |> SELECT text_input(";
    let values = complete_project(
        &mut project,
        &format!("{header}q, on_submit => &$0) AS chart"),
    );
    assert!(item(&values, "submits").is_some());
    let items = complete_project(&mut project, &format!("{header}q, $0) AS chart"));
    assert_eq!(item(&items, "on_submit").unwrap().insert, "on_submit => &");
    let params = labels(&items, CompletionKind::Parameter);
    for name in [
        "on_input",
        "on_submit",
        "update",
        "placeholder",
        "clear_on_submit",
        "initial_text",
        "autofocus",
    ] {
        assert!(params.contains(&name), "{name}: {params:?}");
    }
    assert!(!params.contains(&"column") && !params.contains(&"domain"));
}

#[test]
fn scalar_with_offers_only_preceding_bindings() {
    let (items, _) = complete("FROM penguins |> SELECT WITH(dx AS 1, dy AS $0dx+1, dx+dy) AS v");
    assert_eq!(item(&items, "dx").unwrap().detail.as_deref(), Some("INT64"));
    assert!(item(&items, "dy").is_none());
    let (items, _) = complete("FROM penguins |> SELECT WITH(dx AS 1, dx) + $0");
    assert!(item(&items, "dx").is_none());
}

#[test]
fn scalar_with_respects_aggregate_argument_scope() {
    let (items, _) = complete("FROM penguins |> SELECT WITH(dx AS 1, SUM($0dx) OVER ()) AS v");
    assert!(item(&items, "dx").is_none());
    let (items, _) = complete("FROM penguins |> AGGREGATE SUM(WITH(dx AS 1, $0dx)) AS v");
    assert!(item(&items, "dx").is_some());
}

#[test]
fn lambda_parameters_hide_outer_names() {
    let (items, _) =
        complete("FROM penguins AS P |> SELECT ARRAY_TRANSFORM([STRUCT(1 AS score)], p -> p.$0)");
    assert!(item(&items, "score").is_some(), "{items:?}");
    assert!(item(&items, "species").is_none());
    let (items, _) = complete("FROM penguins AS P |> SELECT ARRAY_TRANSFORM([1], p -> p.$0)");
    assert!(item(&items, "species").is_none());
    let (items, _) = complete("FROM penguins |> SELECT ARRAY_FILTER([1], (Species,idx) -> $0)");
    assert_eq!(
        item(&items, "Species").unwrap().detail.as_deref(),
        Some("INT64")
    );
    assert!(item(&items, "species").is_none());
    assert!(item(&items, "idx").is_some());
    let (items, _) = complete("FROM penguins |> SELECT ARRAY_FILTER([1], i -> TRUE), $0");
    assert!(item(&items, "i").is_none());
}

#[test]
fn lambda_completions_use_the_body_and_nested_field_types() {
    let (items, _) =
        complete("FROM penguins |> SELECT ARRAY_FIND([STRUCT(1 AS seq)], cmd -> cmd.$0)");
    assert!(item(&items, "seq").is_some(), "{items:?}");
    let (items, _) =
        complete("FROM penguins |> SELECT ARRAY_FIND([STRUCT(1 AS seq)], cmd -> cmd.$0, 'L')");
    assert!(item(&items, "seq").is_some(), "{items:?}");
    let (items, _) = complete("FROM penguins |> SELECT ARRAY_FIND([1], cmd -> cmd>0, $0)");
    assert!(item(&items, "cmd").is_none());
    let (items, _) = complete("FROM penguins AS P |> SELECT ARRAY_TRANSFORM([STRUCT(STRUCT(1 AS score) AS p)], p -> p.p.$0)");
    assert!(item(&items, "score").is_some(), "{items:?}");
    assert!(item(&items, "p").is_none());
    assert!(item(&items, "species").is_none());
    for sql in [
        "FROM penguins |> SELECT ARRAY_TRANSFORM([1], x -> $0)",
        "FROM penguins |> SELECT ARRAY_TRANSFORM([1], x -> r$0)",
        "FROM penguins |> AGGREGATE ARRAY_TRANSFORM([1], x -> $0)",
    ] {
        let (items, _) = complete(sql);
        assert!(item(&items, "SUM").is_none(), "{sql}");
        assert!(item(&items, "RANK").is_none(), "{sql}");
    }
}

#[test]
fn zip_labels_and_modes() {
    let (items, _) = complete("FROM penguins |> SELECT ARRAY_ZIP([1],[2],$0)");
    assert!(item(&items, "transformation").is_some());
    let (items, _) =
        complete("FROM penguins |> SELECT ARRAY_ZIP([1],[2],transformation=>(x,y)->x,$0)");
    assert!(item(&items, "transformation").is_none());
    assert!(item(&items, "mode").is_some());
    let (items, _) = complete("FROM penguins |> SELECT ARRAY_ZIP([1],[2],mode=>$0)");
    for label in ["'PAD'", "'STRICT'", "'TRUNCATE'"] {
        assert!(item(&items, label).is_some(), "{label}");
    }
}

#[test]
fn zip_arguments_follow_the_arrays() {
    for args in ["", "[1],"] {
        let (items, _) = complete(&format!("FROM penguins |> SELECT ARRAY_ZIP({args}$0)"));
        for name in ["transformation", "mode"] {
            assert!(item(&items, name).is_none(), "{args} {name}");
        }
    }
    let (items, _) = complete("FROM penguins |> SELECT ARRAY_ZIP([1],[2],(x,y)->x,$0)");
    assert!(item(&items, "mode").is_some());
    assert!(item(&items, "transformation").is_none());
    assert!(item(&items, "ABS").is_none());
}

#[test]
fn reduce_scopes_and_flag() {
    let (items, _) = complete("FROM penguins |> SELECT ARRAY_REDUCE([1],STRUCT(0 AS score),(s,x)->bad_name,total->total.$0)");
    assert!(item(&items, "score").is_some());
    let (items,_) = complete("FROM penguins |> SELECT ARRAY_REDUCE([1],STRUCT(0 AS score),(s,x)->s,final_state->final_state.$0)");
    assert!(item(&items, "score").is_some());
    let (items, _) = complete("FROM penguins |> SELECT ARRAY_REDUCE([1],0,(s,x)->s+x,total->$0)");
    assert!(item(&items, "total").is_some());
    assert!(item(&items, "s").is_none() && item(&items, "x").is_none());
    for (args, expected) in [
        ("[1],", false),
        ("[1],0,", false),
        ("[1],(s,x)->x,", true),
        ("[1],0,(s,x)->s+x,s->s,", true),
        ("[1],(s,x)->x,ignore_nulls=>TRUE,", false),
    ] {
        let (items, _) = complete(&format!("FROM penguins |> SELECT ARRAY_REDUCE({args}$0)"));
        assert_eq!(item(&items, "ignore_nulls").is_some(), expected, "{args}");
    }
}

#[test]
fn chained_calls_complete_after_an_expression_but_not_a_bare_column() {
    let (items, _) = complete("FROM penguins |> SELECT (species).$0");
    assert_eq!(item(&items, "UPPER").unwrap().insert, "UPPER()");
    assert!(item(&items, "SQRT").is_none());
    assert!(item(&items, "REPLACE_FIELDS").is_none());
    assert!(item(&items, "PI").is_none());
    let (items, _) = complete("FROM penguins |> SELECT species.$0");
    assert!(item(&items, "UPPER").is_none());
    let (items, _) = complete(
        "CREATE FUNCTION twice(x INT64) AS (2*x); CREATE FUNCTION zero() AS (0);
         FROM one_row |> SELECT (1).$0",
    );
    assert_eq!(item(&items, "twice").unwrap().insert, "twice()");
    assert!(item(&items, "zero").is_none());
    let (items, _) = complete("FROM penguins |> SELECT (1).(SAFE.$0");
    assert!(item(&items, "SQRT").is_some());
}

#[test]
fn array_sort_local_names_and_flags() {
    for key in ["$0", "player.$0", "points, $0"] {
        let (items, _) = complete(&format!(
            "FROM penguins |> SELECT ARRAY_SORT([STRUCT(1 AS points)] AS player ORDER BY {key})"
        ));
        assert!(item(&items, "points").is_some(), "{key}");
        for flag in ["'ASC'", "'DESC'", "'NULLS_FIRST'", "'NULLS_LAST'"] {
            assert!(item(&items, flag).is_none(), "{key}: {flag}");
        }
        if !key.contains('.') {
            assert!(item(&items, "player").is_some(), "{key}");
        }
    }
    for (flags, both) in [("$0", true), ("'$0'", true), ("'DESC', $0", false)] {
        let (items, _) = complete(&format!(
            "FROM penguins |> SELECT ([1]).ARRAY_SORT({flags})"
        ));
        assert!(item(&items, "'NULLS_FIRST'").is_some(), "{flags}");
        assert_eq!(item(&items, "'ASC'").is_some(), both, "{flags}");
        assert!(item(&items, "sort_order").is_none());
    }
}

#[test]
fn temporal_functions_take_positional_arguments() {
    for (name, param) in [
        ("DATE_BUCKET", "width"),
        ("DATETIME_BUCKET", "width"),
        ("TIMESTAMP_BUCKET", "width"),
        ("GENERATE_DATE_ARRAY", "step"),
        ("GENERATE_TIMESTAMP_ARRAY", "step"),
    ] {
        let (items, _) = complete(&format!("FROM penguins |> SELECT {name}($0)"));
        assert!(
            !items
                .items
                .iter()
                .any(|i| i.insert.starts_with(&format!("{param} =>"))),
            "{name}"
        );
    }
}

#[test]
fn bitwise_mode_follows_only_byte_masks() {
    for (expr, expected) in [
        ("BIT_OR($0)", false),
        ("BIT_AND(1,$0)", false),
        ("BIT_OR(b'a',$0)", true),
        ("(b'a').BIT_OR($0)", true),
        ("BIT_XOR(NULL,$0)", true),
    ] {
        let (items, _) = complete(&format!("FROM penguins |> AGGREGATE {expr} AS x"));
        let params = labels(&items, CompletionKind::Parameter);
        assert_eq!(params.contains(&"mode"), expected, "{expr}");
        assert!(!params.contains(&"value"));
    }
    let (items, _) = complete("FROM penguins |> AGGREGATE BIT_AND(b'a',mode=>$0) AS x");
    for name in ["'PAD'", "'STRICT'"] {
        assert!(item(&items, name).is_some(), "{name}");
    }
}

#[test]
fn byte_column_in_an_incomplete_aggregate() {
    let sql = "FROM UNNEST([b'a']) AS b |> AGGREGATE BIT_OR(b, m$0) AS x";
    let (items, _) = complete(sql);
    assert!(labels(&items, CompletionKind::Parameter).contains(&"mode"));
}

#[test]
fn new_events_is_offered_only_to_statements_that_keep_a_cursor() {
    for (statement, allowed) in [
        ("FROM $0", false),
        ("CREATE STREAM $0", false),
        ("CREATE VIEW v AS (FROM $0)", false),
        ("CREATE TABLE t AS (FROM $0)", true),
        ("CREATE TABLE t (seq INT64) AS (FROM $0)", true),
        ("DECLARE n INT64; SET n = (FROM $0", true),
        (
            "CREATE STREAM out_s (x INT64); INSERT INTO out_s FROM $0",
            true,
        ),
    ] {
        let (items, _) = complete(&format!(
            "CREATE STREAM taps AS (FROM avenger.events); {statement}"
        ));
        for label in ["STREAM_NEW(avenger.events)", "STREAM_NEW(taps)"] {
            assert_eq!(
                item(&items, label).is_some(),
                allowed,
                "{statement}: {label}"
            );
        }
        assert!(item(&items, "avenger.events").is_none(), "{statement}");
    }
}

#[test]
fn event_streams_are_local_to_their_component() {
    let script = "CREATE COMPONENT tally() BEGIN
        CREATE STREAM private_hits AS (FROM avenger.events);
        FROM one_row |> AGGREGATE mark_symbol(x => 1) AS chart;
        END;
        CREATE STREAM hits AS (FROM avenger.events);";
    let (items, _) = complete(&format!("{script} DECLARE n INT64; SET n = (FROM $0);"));
    assert!(item(&items, "STREAM_NEW(hits)").is_some());
    assert!(item(&items, "STREAM_NEW(avenger.events)").is_some());
    assert!(item(&items, "STREAM_NEW(private_hits)").is_none());
    let (items, _) = complete(&format!("{script} CREATE STREAM more AS (FROM $0);"));
    assert!(item(&items, "hits").is_some());
    assert!(item(&items, "private_hits").is_none());
    assert!(item(&items, "STREAM_MERGE").is_some());
    assert!(item(&items, "STREAM_CHANGES").is_some());
    assert!(item(&items, "STREAM_DEBOUNCE").is_some());
    assert!(item(&items, "STREAM_NEW(avenger.events)").is_none());
    let (items, _) = complete(&format!(
        "{script} CREATE TOOL other() BEGIN
        CREATE STREAM local_hits AS (FROM avenger.events);
        CREATE STREAM more AS (FROM $0); END;"
    ));
    assert!(item(&items, "hits").is_some());
    assert!(item(&items, "local_hits").is_some());
    assert!(item(&items, "private_hits").is_none());
}

#[test]
fn component_state_completes_the_projected_row_columns() {
    let (completions, _) = complete(
        "CREATE COMPONENT stats(spec STRING) BEGIN
            DECLARE n INT64;
            SET n=(FROM GROUP ROWS |> WHERE $0 |> AGGREGATE COUNT(*));
            FROM one_row |> AGGREGATE mark_text(text=>CAST(n AS STRING)) AS chart;
        END;
        FROM penguins |> AGGREGATE stats(species) AS chart",
    );
    let columns = labels(&completions, CompletionKind::Column);
    assert_eq!(columns, ["spec"]);
}

#[test]
fn a_selector_source_completes_only_table_parameters() {
    for text in [
        "CREATE TABLE FUNCTION f(src ANY TABLE, k INT64, keep COLUMN OF sr$0",
        "CREATE TABLE FUNCTION f(k INT64, cols COLUMNS<INT64> OF $0src, src ANY TABLE) AS (FROM src)",
        "CREATE TABLE FUNCTION f<T>(src ANY TABLE, keep COLUMN<T> OF $0src) AS (FROM src)",
    ] {
        let (items, _) = complete(text);
        assert_eq!(labels(&items, CompletionKind::Table), ["src"]);
        assert_eq!(items.items.len(), 1);
    }
}

#[test]
fn table_selector_reads_only_compatible_unused_fields() {
    let (items, _) = complete("CREATE TABLE FUNCTION f(src ANY TABLE, keep COLUMN OF src) AS (FROM src |> WHERE $0); FROM penguins |> CALL f(island)");
    let names = labels(&items, CompletionKind::Column);
    assert!(
        names.contains(&"keep") && !names.contains(&"island"),
        "{names:?}"
    );
    let (items,_) = complete("CREATE TABLE FUNCTION f(src ANY TABLE, features COLUMNS<FLOAT64> OF src) AS (FROM src); FROM penguins |> CALL f([body_mass_g, b$0])");
    assert_eq!(labels(&items, CompletionKind::Column), ["bill_length_mm"]);
}

#[test]
fn empty_and_active_selectors_offer_the_current_field() {
    for arg in ["$0", "$0species"] {
        let (items,_) = complete(&format!("CREATE TABLE FUNCTION pick(src ANY TABLE, field COLUMN OF src) AS (FROM src); FROM penguins |> CALL pick({arg})"));
        assert!(labels(&items, CompletionKind::Column).contains(&"species"));
    }
}

#[test]
fn a_selector_source_quotes_the_table_name() {
    let (items, _) =
        complete("CREATE TABLE FUNCTION f<T>(`source table` ANY TABLE, keep COLUMNS<T> OF $0");
    assert_eq!(labels(&items, CompletionKind::Table), ["`source table`"]);
}

#[test]
fn constructor_completion_filters_aliases_and_supplied_fields() {
    let header =
        "CREATE TYPE Point AS STRUCT<x FLOAT64, y FLOAT64>; CREATE TYPE Distance AS FLOAT64;
        CREATE TYPE Unnamed AS STRUCT<INT64>;";
    let (guard, _) = complete(&format!(
        "{header} FROM one_row |> IF CAST(1 AS $0) > 0 THEN ()"
    ));
    let types = labels(&guard, CompletionKind::Type);
    assert!(types.contains(&"Distance"));
    assert!(!types.contains(&"Point"));
    let (types, _) = complete(&format!("{header} FROM one_row |> SELECT NEW $0"));
    assert_eq!(labels(&types, CompletionKind::Type), ["Point"]);
    let (fields, _) = complete(&format!(
        "{header} FROM one_row |> SELECT NEW Point {{x:1, $0}}"
    ));
    assert_eq!(labels(&fields, CompletionKind::Field), ["y"]);
    for expr in [
        "STRUCT<p Point> {p: {x: 1, $0}}",
        "CAST({p: {x: 1, $0}} AS STRUCT<p Point>)",
    ] {
        let (fields, _) = complete(&format!("{header} FROM one_row |> SELECT {expr}"));
        assert_eq!(labels(&fields, CompletionKind::Field), ["y"], "{expr}");
    }
}

#[test]
fn named_parameters_exclude_positional_inputs_and_repeated_values() {
    for (sql,want,used) in [
        ("FROM penguins |> SELECT SUBSTR(species, $0, length => 2)","position","length"),
        ("FROM penguins |> SELECT SUBSTR(species, $0)","position","value"),
        ("CREATE FUNCTION f(x INT64,y INT64) AS (x+y); FROM penguins |> SELECT f(1,$0)","y","x"),
        ("CREATE TABLE FUNCTION f(t ANY TABLE,k COLUMN OF t) AS (FROM t); FROM penguins |> CALL f($0)","k","t"),
    ]{
        let items=complete(sql).0;
        let names=labels(&items,CompletionKind::Parameter);
        assert!(names.contains(&want) && !names.contains(&used),"{sql}: {names:?}");
    }
    let items = complete("FROM penguins |> AGGREGATE mark_bar($0").0;
    assert!(labels(&items, CompletionKind::Parameter).contains(&"x"));
    let items = complete("FROM penguins |> SELECT CONCAT(species,$0)").0;
    assert!(!labels(&items, CompletionKind::Parameter).contains(&"values"));
}

#[test]
fn only_type_parameters_offer_types_after_is() {
    let header = "CREATE TYPE Point AS STRUCT<x FLOAT64>; CREATE FUNCTION f<T>(v T) AS (";
    let (start, _) = complete(&format!("{header}$0)"));
    assert!(item(&start, "T IS").is_some());
    let (default, _) = complete("CREATE FUNCTION f<T>(v T, flag BOOL DEFAULT $0) AS (v)");
    assert!(item(&default, "T IS").is_none());
    for op in ["IS", "IS NOT"] {
        let (generic, _) = complete(&format!("{header}T {op} $0)"));
        let types = labels(&generic, CompletionKind::Type);
        assert!(
            types.contains(&"Point") && types.contains(&"INT64"),
            "{types:?}"
        );
        let (value, _) = complete(&format!("{header}v {op} $0)"));
        assert!(labels(&value, CompletionKind::Type).is_empty());
        for keyword in ["ARRAY", "STRUCT", "INTERVAL"] {
            assert!(item(&value, keyword).is_none(), "{keyword}");
        }
        for keyword in ["NULL", "TRUE", "FALSE", "UNKNOWN", "DISTINCT FROM"] {
            assert!(item(&value, keyword).is_some(), "{keyword}");
        }
    }
}

#[test]
fn body_type_completion_tracks_the_enclosing_declaration() {
    let prefix = "CREATE FUNCTION f<Item, Other>(v Item, w Other) AS (";
    for expr in [
        "Item IS NOT $0",
        "Item IS $0NULL",
        "Item IS ARRAY<$0>",
        "CAST(v AS $0)",
        "ARRAY<$0>[]",
        "STRUCT<x $0>{x:v}",
    ] {
        let (items, _) = complete(&format!("{prefix}{expr})"));
        let types = labels(&items, CompletionKind::Type);
        assert!(
            types.contains(&"Item") && types.contains(&"Other"),
            "{expr}: {types:?}"
        );
    }
    let (items, _) = complete(
        "CREATE TYPE Item AS STRUCT<x INT64>; CREATE FUNCTION f<Item>(v Item) AS (NEW $0 {})",
    );
    assert!(item(&items, "Item").is_none());
    let guard = "CREATE TABLE FUNCTION f<Day: DATE | TIMESTAMP, ValueType>(src ANY TABLE, d Day, x ValueType) AS (FROM src |> IF";
    let (items, _) = complete(&format!(
        "{guard} CAST(Day IS $0 AS STRING) = 'true' THEN ())"
    ));
    assert!(labels(&items, CompletionKind::Type).contains(&"Day"));
    let (items, _) = complete(&format!("{guard} CAST(1 AS $0) IS THEN ())"));
    assert!(!labels(&items, CompletionKind::Type).contains(&"DATE"));
    let (items, _) = complete(&format!("{guard} CAST(1 AS $0) IS NULL THEN ())"));
    let types = labels(&items, CompletionKind::Type);
    assert!(
        types.contains(&"ValueType") && !types.contains(&"Day"),
        "{types:?}"
    );
}

#[test]
fn only_early_types_are_offered_for_private_state() {
    let prefix = "CREATE COMPONENT f<Early,Late>(initial Early NOT AGGREGATE, v Late) BEGIN ";
    for stmt in [
        "DECLARE n $0;",
        "CREATE TABLE t (n $0);",
        "DECLARE n BOOL DEFAULT Early IS $0;",
    ] {
        let (items, _) = complete(&format!("{prefix}{stmt} FROM GROUP ROWS; END;"));
        let types = labels(&items, CompletionKind::Type);
        assert!(
            types.contains(&"Early") && !types.contains(&"Late"),
            "{stmt}: {types:?}"
        );
    }
    let (items, _) = complete(&format!(
        "{prefix} FROM GROUP ROWS |> SELECT CAST(NULL AS $0); END;"
    ));
    assert!(item(&items, "Late").is_some());
}

#[test]
fn alias_arguments_and_braces_have_distinct_completions() {
    let header = "CREATE TYPE Boxed<X> AS STRUCT<value X>; CREATE TYPE Scalar<A> AS INT64;";
    for (expr, want, hidden) in [
        ("CREATE TYPE Pair<P> AS STRUCT<lo Boxed<$0>>;", "P","X"),
        ("CREATE TYPE Pair<P,Q = $0> AS P;", "DATE","P"),
        ("CREATE FUNCTION f<U>(v U) AS (NEW Boxed<$0>{value:v});", "U","X"),
        ("FROM one_row |> SELECT NEW $0", "Boxed","Scalar"),
        ("CREATE COMPONENT c<T,U>(x Scalar<T> NOT AGGREGATE, y T, v U NOT AGGREGATE) BEGIN DECLARE a $0; END;", "U","T"),
    ] {
        let (items,_) = complete(&format!("{header} {expr}"));
        let types = labels(&items,CompletionKind::Type);
        assert!(types.contains(&want) && !types.contains(&hidden),"{expr}: {types:?}");
    }
    let (items, _) = complete(&format!(
        "{header} CREATE FUNCTION f<U>(v U) AS (NEW Boxed<Boxed<U>>{{value:{{$0}}}});"
    ));
    assert_eq!(labels(&items, CompletionKind::Field), ["value"]);
    for fields in ["T, y T", "x T, X INT64"] {
        let (items, _) = complete(&format!(
            "CREATE TYPE Bad<T> AS STRUCT<{fields}>; FROM one_row |> SELECT NEW Bad<INT64> {{ $0"
        ));
        assert!(labels(&items, CompletionKind::Field).is_empty());
    }
}

#[test]
fn argument_title_completes_only_the_enclosing_formals() {
    assert!(item(&complete("FROM penguins |> SELECT $0").0, "ARGUMENT_TITLE").is_none());
    let (inside, _) = complete(
        "CREATE COMPONENT badge(INOUT target BOOL) BEGIN
        FROM one_row |> SELECT $0 AS chart; END;",
    );
    assert!(item(&inside, "ARGUMENT_TITLE").is_some());
    let (choices, _) = complete("CREATE COMPONENT badge(INOUT target BOOL, measure FLOAT64, label STRING NOT AGGREGATE) BEGIN
        FROM penguins |> SELECT text_box(ARGUMENT_TITLE($0)) AS chart; END;");
    assert_eq!(choices.items.len(), 3, "{:?}", choices.items);
    for name in ["target", "measure", "label"] {
        assert!(item(&choices, name).is_some());
    }
}

#[test]
fn struct_expand_aliases_complete_expanded_constructor_fields() {
    let header = "
        CREATE TYPE Body AS STRUCT<x FLOAT64, y FLOAT64, r FLOAT64>;
        CREATE TYPE RockBody AS STRUCT<Body.*, angle FLOAT64>;
        CREATE TYPE Point3D AS STRUCT<Body.* EXCEPT (r), z FLOAT64>;
    ";
    let (items, _) = complete(&format!(
        "{header} FROM one_row |> SELECT NEW RockBody {{ $0"
    ));
    assert_eq!(
        labels(&items, CompletionKind::Field),
        ["angle", "r", "x", "y"]
    );
    let (items, _) = complete(&format!(
        "{header} FROM one_row |> SELECT NEW Point3D {{ $0"
    ));
    assert_eq!(labels(&items, CompletionKind::Field), ["x", "y", "z"]);
    let (items, _) = complete(&format!(
        "{header} FROM one_row |> SELECT STRUCT<Body.* EXCEPT (r), z FLOAT64> {{ $0"
    ));
    assert_eq!(labels(&items, CompletionKind::Field), ["x", "y", "z"]);
    let (items, _) = complete(&format!(
        "{header} FROM one_row |> SELECT STRUCT<Body.x, z FLOAT64> {{ $0"
    ));
    assert_eq!(labels(&items, CompletionKind::Field), ["x", "z"]);
}

#[test]
fn select_offers_builtin_marks_but_not_required_row_marks_or_facets() {
    let (items, _) = complete("FROM penguins |> SELECT $0");
    assert!(item(&items, "mark_rule").is_some());
    assert!(item(&items, "facet_column").is_none());
    let (items, _) =
        complete("IMPORT MODULE avenger.raster.mark_datashade;\nFROM penguins |> SELECT $0");
    assert!(item(&items, "mark_rule").is_some());
    assert!(item(&items, "mark_datashade").is_none());
}

#[test]
fn inline_group_by_keyword_and_key_completions() {
    // Keyword `GROUP BY` is offered inside pipe `AGGREGATE` aggregate calls only.
    let (items, _) =
        complete("FROM penguins |> AGGREGATE AVG(body_mass_g $0) AS a GROUP BY species");
    assert!(item(&items, "GROUP BY").is_some(), "{:?}", items.items);

    let (items, _) = complete("FROM penguins |> SELECT AVG(body_mass_g $0) AS a");
    assert!(item(&items, "GROUP BY").is_none(), "{:?}", items.items);

    let (items, _) =
        complete("FROM penguins |> AGGREGATE ABS(body_mass_g $0) AS a GROUP BY species");
    assert!(item(&items, "GROUP BY").is_none(), "{:?}", items.items);

    let (items, _) = complete("FROM penguins |> EXTEND AVG(body_mass_g $0) OVER () AS a");
    assert!(item(&items, "GROUP BY").is_none(), "{:?}", items.items);

    let (items, _) = complete(
        "FROM penguins |> AGGREGATE rasterize(COUNT(* $0), body_mass_g, 4) AS r GROUP BY species",
    );
    assert!(item(&items, "GROUP BY").is_none(), "{:?}", items.items);

    let (items, _) =
        complete("FROM penguins |> AGGREGATE AVG(body_mass_g $0) AS a GROUP BY ROLLUP(species)");
    assert!(item(&items, "GROUP BY").is_none(), "{:?}", items.items);

    let (items, _) = complete(
        "CREATE AGGREGATE FUNCTION f(m MEASURE<FLOAT64>) RETURNS FLOAT64 AS ((FROM GROUP ROWS |> AGGREGATE AGG(m)));\n\
         FROM penguins |> AGGREGATE f(AVG(body_mass_g $0)) AS a GROUP BY species",
    );
    assert!(item(&items, "GROUP BY").is_none(), "{:?}", items.items);

    // `OVER` is not offered after an inline `GROUP BY` modifier.
    let (items, _) = complete(
        "FROM penguins |> AGGREGATE AVG(body_mass_g GROUP BY ()) $0 AS a GROUP BY species",
    );
    assert!(item(&items, "OVER").is_none(), "{:?}", items.items);

    // `GROUP $0` completes `BY`.
    let (items, _) =
        complete("FROM penguins |> AGGREGATE AVG(body_mass_g GROUP $0) AS a GROUP BY species");
    assert!(item(&items, "BY").is_some(), "{:?}", items.items);

    // `GROUP BY $0` offers `()`, `ALL`, and outer group keys (including aliases), not ungrouped
    // columns or scalar functions.
    let (items, _) = complete(
        "FROM penguins |> AGGREGATE AVG(body_mass_g GROUP BY $0) AS a GROUP BY island, UPPER(species) AS sp",
    );
    assert!(item(&items, "()").is_some(), "{:?}", items.items);
    assert!(item(&items, "ALL").is_some(), "{:?}", items.items);
    assert!(item(&items, "island").is_some(), "{:?}", items.items);
    assert!(item(&items, "sp").is_some(), "{:?}", items.items);
    assert!(item(&items, "body_mass_g").is_none(), "{:?}", items.items);
    assert!(item(&items, "ABS").is_none(), "{:?}", items.items);
    assert!(item(&items, "panel").is_none(), "{:?}", items.items);

    // `GROUP BY ALL $0` offers `EXCEPT`.
    let (items, _) = complete(
        "FROM penguins |> AGGREGATE AVG(body_mass_g GROUP BY ALL $0) AS a GROUP BY island",
    );
    assert!(item(&items, "EXCEPT").is_some(), "{:?}", items.items);

    // `GROUP BY ALL EXCEPT ($0` offers outer keys without `()` or `ALL`.
    let (items, _) = complete(
        "FROM penguins |> AGGREGATE AVG(body_mass_g GROUP BY ALL EXCEPT ($0)) AS a GROUP BY island, species",
    );
    assert!(item(&items, "()").is_none(), "{:?}", items.items);
    assert!(item(&items, "ALL").is_none(), "{:?}", items.items);
    assert!(item(&items, "island").is_some(), "{:?}", items.items);
    assert!(item(&items, "species").is_some(), "{:?}", items.items);

    // `GROUP BY island, $0` excludes already-listed `island` and omits `()`/`ALL`.
    let (items, _) = complete(
        "FROM penguins |> AGGREGATE AVG(body_mass_g GROUP BY island, $0) AS a GROUP BY island, species",
    );
    assert!(item(&items, "()").is_none(), "{:?}", items.items);
    assert!(item(&items, "ALL").is_none(), "{:?}", items.items);
    assert!(item(&items, "island").is_none(), "{:?}", items.items);
    assert!(item(&items, "species").is_some(), "{:?}", items.items);
}

#[test]
fn inline_group_by_mark_channel_and_mark_level_completions() {
    // Inside a mark channel: outer keys + channel keys + mark scopes.
    let (items, _) = complete(
        "FROM penguins |> AGGREGATE mark_bar(x => species, color => bill_length_mm, y => AVG(body_mass_g GROUP BY $0)) AS chart GROUP BY island",
    );
    for expected in [
        "()",
        "ALL",
        "island",
        "species",
        "bill_length_mm",
        "panel",
        "position",
        "series",
    ] {
        assert!(
            item(&items, expected).is_some(),
            "missing {expected}: {:?}",
            items.items
        );
    }
    assert_eq!(
        item(&items, "panel").unwrap().detail.as_deref(),
        Some("panel grain (island)")
    );
    assert_eq!(
        item(&items, "position").unwrap().detail.as_deref(),
        Some("panel + position keys (island, species)")
    );

    // Colliding column named `position` is inserted backtick-quoted, and the unquoted scope is omitted.
    let (items, _) = complete(
        "FROM UNNEST([STRUCT('a' AS position, 's' AS s, 1.0 AS v)]) AS r |> AGGREGATE mark_bar(x => `position`, color => s, y => AVG(v GROUP BY $0)) AS chart",
    );
    let pos_col = items
        .items
        .iter()
        .find(|i| i.kind == CompletionKind::Column && i.label == "position")
        .expect("position column");
    assert_eq!(pos_col.insert, "`position`");
    assert!(
        !items
            .items
            .iter()
            .any(|i| i.kind == CompletionKind::Window && i.label == "position"),
        "{:?}",
        items.items
    );

    // Mark-level `GROUP BY island` matches an aliased outer key `island AS isl` by raw name.
    let (items, _) = complete(
        "FROM penguins |> AGGREGATE mark_bar(x => species, y => AVG(body_mass_g GROUP BY $0) GROUP BY island) AS chart GROUP BY island AS isl, species",
    );
    assert!(item(&items, "isl").is_some(), "{:?}", items.items);
    assert_eq!(
        item(&items, "panel").unwrap().detail.as_deref(),
        Some("panel grain (isl)")
    );

    // Inside a mark channel whose enclosing mark has `GROUP BY ()`: outer `island` is excluded,
    // and `panel` resolves to grand total `()`.
    let (items, _) = complete(
        "FROM penguins |> AGGREGATE mark_bar(x => species, y => AVG(body_mass_g GROUP BY $0) GROUP BY ()) AS chart GROUP BY island",
    );
    assert!(item(&items, "island").is_none(), "{:?}", items.items);
    assert!(item(&items, "species").is_some(), "{:?}", items.items);
    assert_eq!(
        item(&items, "panel").unwrap().detail.as_deref(),
        Some("grand total ()")
    );

    // On the mark call's OWN `GROUP BY`: only outer `PIPE_AGGREGATE` keys, no channel keys, no
    // mark scopes.
    let (items, _) = complete(
        "FROM penguins |> AGGREGATE mark_symbol(x => bill_length_mm, y => body_mass_g GROUP BY $0) AS chart GROUP BY island",
    );
    assert!(item(&items, "()").is_some(), "{:?}", items.items);
    assert!(item(&items, "ALL").is_some(), "{:?}", items.items);
    assert!(item(&items, "island").is_some(), "{:?}", items.items);
    assert!(
        item(&items, "bill_length_mm").is_none(),
        "{:?}",
        items.items
    );
    assert!(item(&items, "body_mass_g").is_none(), "{:?}", items.items);
    assert!(item(&items, "panel").is_none(), "{:?}", items.items);
    assert!(item(&items, "position").is_none(), "{:?}", items.items);
    assert!(item(&items, "series").is_none(), "{:?}", items.items);
}
