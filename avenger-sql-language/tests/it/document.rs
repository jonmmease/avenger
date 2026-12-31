//! The document's diagnostics and highlights, and its outline, folding, and selection ranges.

use crate::common;

use avenger_sql_language::{Highlight, Source, SymbolKind};
use avenger_sql_syntax::{FunctionRole, NameRole};
use common::{at, document, find};

#[test]
fn diagnostics_leave_out_the_analysis_of_a_broken_statement() {
    let text = "FROM penguins |> WHERE nope = ;\nFROM penguins |> SELECT missing;\nFROM penguins |> SELECT 5abc";
    let document = document(text);
    let diagnostics: Vec<(Source, &str)> = (document.diagnostics().iter())
        .map(|diagnostic| (diagnostic.source, at(&document, diagnostic.range)))
        .collect();
    // The first statement's syntax error, with no error of the analysis for `nope`, the second
    // statement's analysis error, and the third's syntax error.
    assert_eq!(
        diagnostics
            .iter()
            .map(|(source, _)| *source)
            .collect::<Vec<_>>(),
        [Source::Syntax, Source::Analysis, Source::Syntax],
        "{:?}",
        document.diagnostics()
    );
    assert_eq!(diagnostics[1].1, "missing");
    // The lexer's fix of a name that starts with a digit comes through.
    let last = document.diagnostics().pop().unwrap();
    assert_eq!(last.fixes.len(), 1);
    assert_eq!(last.fixes[0].edits[0].replacement, "`5abc`");
}

#[test]
fn highlights_take_the_roles_that_the_analysis_resolved() {
    let text = "DECLARE lo INT64 DEFAULT 1;\nFROM penguins |> WHERE body_mass_g > lo |> AGGREGATE mark_bar(x => species) AS chart";
    let document = document(text);
    let highlights = document.highlights();
    let class = |needle: &str, n: usize| {
        let start = find(&document, needle, n);
        (highlights.iter())
            .find(|range| range.range.start() == start)
            .map(|range| range.highlight)
    };
    assert_eq!(class("lo", 1), Some(Highlight::Name(NameRole::Variable)));
    assert_eq!(
        class("body_mass_g", 0),
        Some(Highlight::Name(NameRole::Column))
    );
    assert_eq!(
        class("mark_bar", 0),
        Some(Highlight::Name(NameRole::Function(FunctionRole::Mark)))
    );
}

#[test]
fn the_outline_holds_the_statements_and_the_operators_of_each_query() {
    let text = "DECLARE lo INT64;
CREATE FUNCTION twice(v INT64) AS (v * 2);
FROM penguins
|> WITH heavy AS (FROM penguins |> WHERE body_mass_g > 4000)
|> WHERE body_mass_g > lo
|> AGGREGATE COUNT(*) AS n GROUP BY species";
    let document = document(text);
    let outline: Vec<(SymbolKind, String, Option<String>, Vec<String>)> =
        (document.symbols().iter())
            .map(|symbol| {
                let children = (symbol.children.iter())
                    .map(|child| {
                        let grandchildren: Vec<&str> =
                            child.children.iter().map(|g| g.name.as_str()).collect();
                        match grandchildren.is_empty() {
                            true => format!(
                                "{} [{}]",
                                child.name,
                                child.detail.clone().unwrap_or_default()
                            ),
                            false => format!("{} {grandchildren:?}", child.name),
                        }
                    })
                    .collect();
                (
                    symbol.kind,
                    symbol.name.clone(),
                    symbol.detail.clone(),
                    children,
                )
            })
            .collect();
    assert_eq!(
        outline,
        [
            (
                SymbolKind::Variable,
                "lo".into(),
                Some("INT64".into()),
                vec![]
            ),
            (
                SymbolKind::Function,
                "twice".into(),
                Some("(v INT64)".into()),
                vec![]
            ),
            (
                SymbolKind::Query,
                "FROM penguins".into(),
                None,
                vec![
                    "|> WITH [\"heavy\"]".to_string(),
                    "|> WHERE [species, island, bill_length_mm, body_mass_g]".to_string(),
                    "|> AGGREGATE [species, n]".to_string(),
                ]
            ),
        ]
    );
    // Each name is inside its symbol's range.
    for symbol in document.symbols() {
        assert!(symbol.range.contains_range(symbol.name_range), "{symbol:?}");
        assert_eq!(
            at(&document, symbol.name_range).trim(),
            symbol.name.trim_end_matches('…')
        );
    }
}

#[test]
fn folding_ranges_hold_multi_line_statements_calls_and_comments() {
    let text = "-- penguins
-- by species
FROM penguins
|> AGGREGATE mark_bar(
  x => species,
  y => COUNT(*)
) AS chart;
FROM islands";
    let document = document(text);
    let ranges: Vec<(bool, &str)> = (document.folding_ranges().iter())
        .map(|range| (range.comment, at(&document, range.range)))
        .collect();
    assert!(
        ranges.contains(&(true, "-- penguins\n-- by species")),
        "{ranges:?}"
    );
    assert!(
        ranges.contains(&(false, "(\n  x => species,\n  y => COUNT(*)\n)")),
        "{ranges:?}"
    );
    assert!(
        ranges
            .iter()
            .any(|(comment, text)| !comment && text.starts_with("FROM penguins\n")),
        "{ranges:?}"
    );
    // A statement on one line doesn't fold.
    assert!(
        !ranges.iter().any(|(_, text)| *text == "FROM islands"),
        "{ranges:?}"
    );
}

#[test]
fn selection_ranges_grow_from_the_name_at_the_cursor() {
    let text = "FROM penguins |> WHERE ROUND(body_mass_g) > 4000";
    let document = document(text);
    let ranges: Vec<&str> = (document.selection_ranges(find(&document, "mass", 0)).iter())
        .map(|range| at(&document, *range))
        .collect();
    assert_eq!(ranges[0], "body_mass_g");
    assert!(ranges.contains(&"ROUND(body_mass_g)"), "{ranges:?}");
    assert!(ranges.contains(&"ROUND(body_mass_g) > 4000"), "{ranges:?}");
    assert!(
        ranges.contains(&"|> WHERE ROUND(body_mass_g) > 4000"),
        "{ranges:?}"
    );
    assert_eq!(*ranges.last().unwrap(), text);
    // Each range holds the one before it.
    for pair in document
        .selection_ranges(find(&document, "mass", 0))
        .windows(2)
    {
        assert!(pair[1].contains_range(pair[0]) && pair[1] != pair[0]);
    }
}

#[test]
fn a_document_prints_the_stages_of_its_lifted_calls() {
    let document =
        document("FROM penguins |> AGGREGATE mark_bar(x => species, y => COUNT(*)) AS chart");
    let lifted = document.lifted().unwrap();
    assert_eq!(
        lifted.text,
        "FROM penguins |> AGGREGATE COUNT(*) AS `COUNT(*)` GROUP BY species\n|> SELECT `species`, `COUNT(*)`\n|> AGGREGATE mark_bar(x => `species`, y => `COUNT(*)`) AS `chart`"
    );
    assert_eq!(lifted.generated.len(), 1);
}

#[test]
fn formatting_replaces_the_range_that_changes() {
    let text = "FROM penguins |> AGGREGATE mark_bar(x => species, y => COUNT(*), ) AS chart";
    let document = document(text);
    let edits = document.formatting();
    assert_eq!(edits.len(), 1);
    let mut formatted = text.to_string();
    formatted.replace_range(
        usize::from(edits[0].range.start())..usize::from(edits[0].range.end()),
        &edits[0].replacement,
    );
    assert_eq!(
        formatted,
        "FROM penguins\n|> AGGREGATE mark_bar(\n    x => species,\n    y => count(*),\n   ) AS chart"
    );
    // The edit starts where the texts first differ, after `FROM penguins`.
    assert_eq!(at(&document, edits[0].range).chars().next(), Some(' '));
    assert!(common::document(&formatted).formatting().is_empty());
}

#[test]
fn quote_writes_a_name_as_a_script_writes_it() {
    // A plain name stays as it is, in any case, since names are case-insensitive.
    assert_eq!(avenger_sql_language::quote("body_mass_g"), "body_mass_g");
    assert_eq!(
        avenger_sql_language::quote("PetalLengthCm"),
        "PetalLengthCm"
    );
    // Backticks around a name with other characters, a name that starts with a digit, and a
    // reserved word, with a backslash before a backtick or a backslash inside.
    assert_eq!(avenger_sql_language::quote("unit price"), "`unit price`");
    assert_eq!(avenger_sql_language::quote("2024"), "`2024`");
    assert_eq!(avenger_sql_language::quote("order"), "`order`");
    assert_eq!(avenger_sql_language::quote("a`b\\c"), "`a\\`b\\\\c`");
}

#[test]
fn the_outline_holds_the_names_of_a_recursive_with_and_a_recursive_union() {
    let text = "FROM penguins
|> SELECT body_mass_g AS n
|> RECURSIVE UNION ALL (FROM r |> WHERE n < 6000 |> SELECT n + 1000) AS r
|> WITH RECURSIVE t AS (FROM penguins |> SELECT body_mass_g AS n |> UNION ALL (FROM t |> WHERE n < 7000 |> SELECT n + 1))
|> SELECT n";
    let document = document(text);
    let children: Vec<String> = (document.symbols()[0].children.iter())
        .map(|child| {
            let names: Vec<&str> = child.children.iter().map(|g| g.name.as_str()).collect();
            format!("{} {names:?}", child.name)
        })
        .collect();
    assert_eq!(
        children,
        [
            "|> SELECT []",
            "|> RECURSIVE UNION ALL []",
            "|> WITH RECURSIVE [\"t\"]",
            "|> SELECT []"
        ]
    );
}

#[test]
fn an_error_of_the_analysis_keeps_its_help_and_its_fix() {
    let document = document("FROM penguins |> IF bill_length_mm > 40 THEN () |> SELECT species");
    let [diagnostic] = document
        .diagnostics()
        .try_into()
        .unwrap_or_else(|d| panic!("{d:?}"));
    assert_eq!(diagnostic.source, Source::Analysis);
    assert!(diagnostic.message.contains("pipe CASE"));
    assert_eq!(diagnostic.fixes[0].edits[0].replacement, "CASE WHEN");
}

#[test]
fn subquery_and_replacement_errors_select_the_offending_expression() {
    for (sql, span) in [
        ("FROM penguins |> SELECT (FROM UNNEST([body_mass_g]) AS x |> AGGREGATE SUM(x)) AS total",
         "[body_mass_g]"),
        ("FROM penguins |> SELECT SAFE.REPLACE_FIELDS(STRUCT(1 AS a), 2 AS a)", "SAFE."),
        ("FROM penguins AS p |> EXTEND EXISTS(FROM penguins AS q |> WHERE q.body_mass_g < p.body_mass_g) AS lighter",
         "EXISTS(FROM penguins AS q |> WHERE q.body_mass_g < p.body_mass_g)"),
    ] {
        let doc = document(sql);
        let diagnostics = doc.diagnostics();
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert_eq!(at(&doc, diagnostics[0].range), span, "{sql}");
    }
}

#[test]
fn predicate_search_highlights_the_find_mode() {
    let doc = document("FROM penguins |> SELECT ARRAY_FIND([1], x -> TRUE, 'LAST')");
    let at = find(&doc, "'LAST'", 0);
    assert!(doc
        .highlights()
        .iter()
        .any(|r| r.range.start() == at && r.highlight == Highlight::EnumValue));
}

#[test]
fn projected_membership_is_valid_in_a_chain() {
    let doc = document(
        "FROM penguins |> SELECT (species IN (FROM penguins |> SELECT species)).IF(1,0) AS known",
    );
    assert!(doc.diagnostics().is_empty(), "{:?}", doc.diagnostics());
}
