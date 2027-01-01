//! Go to definition, references, and rename.

use crate::common;

use avenger_sql_language::{Document, TextEdit};
use common::{at, document, find};

/// The text of the target of the definition of the `n`th `needle`, and its offset.
fn target<'a>(document: &'a Document, needle: &str, n: usize) -> Option<(&'a str, usize)> {
    let link = document.definition(find(document, needle, n))?;
    assert_eq!(at(document, link.origin), needle);
    Some((at(document, link.target), usize::from(link.target.start())))
}

#[test]
fn a_name_goes_to_its_definition() {
    let text = "DECLARE lo INT64 DEFAULT 1;
CREATE TABLE big AS FROM penguins |> WHERE body_mass_g > 4000;
CREATE FUNCTION twice(v INT64) AS (v * 2);
FROM big AS p
|> WITH heavy AS (FROM penguins |> WHERE body_mass_g > 5000)
|> EXTEND twice(p.body_mass_g) AS doubled
|> WHERE doubled > lo AND species IN (FROM heavy |> SELECT species)
|> SELECT species, UPPER(island) AS upper_island";
    let document = document(text);
    let offset = |needle: &str, n: usize| usize::from(find(&document, needle, n));
    assert_eq!(
        target(&document, "doubled", 1),
        Some(("doubled", offset("doubled", 0)))
    );
    let p = document.definition(find(&document, "p.body", 0)).unwrap();
    assert_eq!(
        (at(&document, p.origin), at(&document, p.target)),
        ("p", "p")
    );
    assert_eq!(usize::from(p.target.start()), offset("AS p", 0) + 3);
    assert_eq!(target(&document, "lo", 1), Some(("lo", offset("lo", 0))));
    assert_eq!(target(&document, "big", 1), Some(("big", offset("big", 0))));
    assert_eq!(
        target(&document, "heavy", 1),
        Some(("heavy", offset("heavy", 0)))
    );
    assert_eq!(
        target(&document, "twice", 1),
        Some(("twice", offset("twice", 0)))
    );
    // A column of a table goes to the table that holds it, through the temporary table `big`.
    assert_eq!(
        target(&document, "species", 2),
        Some(("penguins", offset("penguins", 0)))
    );
    // A function of the library has no definition in the text.
    assert_eq!(document.definition(find(&document, "UPPER", 0)), None);
}

/// A read of `avenger.previous.name` is a use of the temporary table `name` with a schedule in
/// a `FROM`, and of the variable `name` with a schedule in an expression.
#[test]
fn a_read_of_the_tick_before_goes_to_its_table_or_its_variable() {
    let text = "DECLARE most INT64 DEFAULT 0;
CREATE TABLE steps (n INT64) OPTIONS (every = 'frame') AS (
  FROM avenger.previous.steps |> SELECT n + 1 AS n
);
SET most = avenger.previous.most + 1 OPTIONS (every = 'frame');
FROM steps |> WHERE n > avenger.previous.most";
    let document = document(text);
    let offset = |needle: &str, n: usize| usize::from(find(&document, needle, n));
    assert_eq!(
        target(&document, "steps", 1),
        Some(("steps", offset("steps", 0)))
    );
    assert_eq!(
        target(&document, "most", 2),
        Some(("most", offset("most", 0)))
    );
    assert_eq!(
        target(&document, "most", 3),
        Some(("most", offset("most", 0)))
    );
    let ranges = |needle: &str| {
        let found = document.references(find(&document, needle, 0));
        (found
            .iter()
            .map(|reference| usize::from(reference.range.start())))
        .collect::<Vec<_>>()
    };
    assert_eq!(
        ranges("steps"),
        (0..3).map(|n| offset("steps", n)).collect::<Vec<_>>()
    );
    assert_eq!(
        ranges("most"),
        (0..4).map(|n| offset("most", n)).collect::<Vec<_>>()
    );
    // A rename of the table edits its reads of the tick before.
    let edits = document
        .rename(find(&document, "steps", 2), "walk")
        .unwrap();
    assert_eq!(edited(&document, &edits), text.replace("steps", "walk"));
    let edits = document.rename(find(&document, "most", 0), "top").unwrap();
    assert_eq!(edited(&document, &edits), text.replace("most", "top"));
}

/// The expression of an option of a schedule reads its names as the value of a `SET` does: a
/// variable, a function, and a table there go to their definitions, are references of them,
/// and take a rename.
#[test]
fn a_name_in_an_option_of_a_schedule_goes_to_its_definition() {
    let text = "DECLARE pace INT64 DEFAULT 500;
DECLARE falling BOOL DEFAULT TRUE;
DECLARE falls INT64 DEFAULT 0;
CREATE FUNCTION slower(v INT64) AS (v * 2);
CREATE TABLE steps (n INT64)
OPTIONS (every = slower(pace), enabled = falling AND (FROM steps |> AGGREGATE COUNT(*)) < 9) AS (
  FROM avenger.previous.steps |> SELECT n + 1 AS n
);
SET falls = falls + 1 OPTIONS (every = slower(pace), enabled = falling AND falls < 9);
FROM steps |> WHERE n > falls";
    let document = document(text);
    let offset = |needle: &str, n: usize| usize::from(find(&document, needle, n));
    for (needle, uses) in [("pace", 2), ("falling", 2), ("slower", 2), ("falls", 4)] {
        for n in 1..=uses {
            assert_eq!(
                target(&document, needle, n),
                Some((needle, offset(needle, 0))),
                "{needle} {n}"
            );
        }
        let found = document.references(find(&document, needle, 0));
        let found = (found.iter())
            .map(|reference| usize::from(reference.range.start()))
            .collect::<Vec<_>>();
        let all = (0..=uses).map(|n| offset(needle, n)).collect::<Vec<_>>();
        assert_eq!(found, all, "{needle}");
        // A rename from a use in an option edits the definition and each use.
        let name = format!("{needle}_2");
        let edits = document.rename(find(&document, needle, 1), &name).unwrap();
        assert_eq!(edited(&document, &edits), text.replace(needle, &name));
    }
    // The plain name of the table of the statement, in an option of the statement.
    assert_eq!(
        target(&document, "steps", 1),
        Some(("steps", offset("steps", 0)))
    );
    let edits = document
        .rename(find(&document, "steps", 1), "walk")
        .unwrap();
    assert_eq!(edited(&document, &edits), text.replace("steps", "walk"));
}

#[test]
fn references_of_a_column_alias_stop_at_a_new_column_of_its_name() {
    let text = "FROM penguins
|> EXTEND body_mass_g / 1000 AS kg
|> WHERE kg > 3
|> AGGREGATE AVG(kg) AS kg GROUP BY species
|> WHERE kg > 4";
    let document = document(text);
    let references = |n: usize| -> Vec<(usize, bool)> {
        (document.references(find(&document, "kg", n)).iter())
            .map(|reference| (usize::from(reference.range.start()), reference.definition))
            .collect()
    };
    let kg = |n: usize| usize::from(find(&document, "kg", n));
    let first = vec![(kg(0), true), (kg(1), false), (kg(2), false)];
    // From the alias and from a use.
    assert_eq!(references(0), first);
    assert_eq!(references(2), first);
    // The aggregate's `kg` is another column.
    assert_eq!(references(4), vec![(kg(3), true), (kg(4), false)]);
}

#[test]
fn references_of_a_column_of_a_table_leave_out_its_other_columns() {
    let text = "FROM penguins |> WHERE species = 'Adelie' |> SELECT species, island";
    let document = document(text);
    let references: Vec<(&str, bool)> = (document.references(find(&document, "species", 1)).iter())
        .map(|reference| (at(&document, reference.range), reference.definition))
        .collect();
    assert_eq!(references, [("species", false), ("species", false)]);
}

/// `document`'s text after `edits`.
fn edited(document: &Document, edits: &[TextEdit]) -> String {
    let mut text = document.text().to_string();
    for edit in edits.iter().rev() {
        text.replace_range(
            std::ops::Range::<usize>::from(edit.range),
            &edit.replacement,
        );
    }
    text
}

#[test]
fn a_rename_edits_the_definition_and_its_uses() {
    let text = "DECLARE lo INT64 DEFAULT 1;
FROM penguins AS p
|> EXTEND p.body_mass_g / 1000 AS kg
|> WHERE kg > lo
|> SELECT p.species, kg";
    let document = document(text);
    let rename = |needle: &str, n: usize, name: &str| {
        edited(
            &document,
            &document.rename(find(&document, needle, n), name).unwrap(),
        )
    };
    let p = find(&document, "AS p", 0) + avenger_sql_language::Offset::from(3);
    assert_eq!(
        rename("lo", 1, "low"),
        text.replace("lo INT64", "low INT64")
            .replace("> lo", "> low")
    );
    assert_eq!(
        edited(&document, &document.rename(p, "pg").unwrap()),
        text.replace("AS p\n", "AS pg\n").replace("p.", "pg.")
    );
    assert_eq!(
        rename("kg", 0, "kilograms"),
        text.replace("kg", "kilograms")
    );
    // A reserved word goes in backticks.
    assert_eq!(rename("kg", 1, "order"), text.replace("kg", "`order`"));
}

#[test]
fn a_rename_that_changes_what_a_name_means_fails() {
    let text = "FROM penguins |> EXTEND body_mass_g AS mass |> SELECT mass, species";
    let document = document(text);
    let error = document
        .rename(find(&document, "mass", 1), "species")
        .unwrap_err();
    assert!(error.starts_with("The rename to `species`"), "{error}");
}

#[test]
fn a_column_of_a_table_has_no_rename() {
    let text = "FROM penguins |> WHERE species = 'Adelie' |> AGGREGATE COUNT(*) AS n";
    let document = document(text);
    assert_eq!(
        document.prepare_rename(find(&document, "species", 0)),
        Err("A column of a table has no rename".to_string())
    );
    assert_eq!(
        document.prepare_rename(find(&document, "penguins", 0)),
        Err("A table of the catalog has no rename".to_string())
    );
    assert_eq!(
        document.prepare_rename(find(&document, "COUNT", 0)),
        Err("A function of the library or of a module has no rename".to_string())
    );
    let n = find(&document, "AS n", 0) + avenger_sql_language::Offset::from(3);
    assert_eq!(
        document.prepare_rename(n).map(|range| at(&document, range)),
        Ok("n")
    );
}

#[test]
fn a_selection_goes_to_its_declare_and_finds_its_reads() {
    let text = "DECLARE brush SELECTION;
FROM penguins |> WHERE brush |> AGGREGATE COUNTIF(selected(brush, empty => 'none')) AS n";
    let document = document(text);
    let offset = |needle: &str, n: usize| usize::from(find(&document, needle, n));
    assert_eq!(
        target(&document, "brush", 1),
        Some(("brush", offset("brush", 0)))
    );
    assert_eq!(
        target(&document, "brush", 2),
        Some(("brush", offset("brush", 0)))
    );
    let references = document.references(find(&document, "brush", 0));
    assert_eq!(references.len(), 3, "{references:?}");
}

#[test]
fn the_target_of_a_widget_is_a_use_of_its_variable() {
    let text = "DECLARE bins INT64 DEFAULT 20 WITH STREAM;
IMPORT MODULE avenger.controls.*;
FROM one_row |> SELECT slider(bins, &bins, domain => [5, 50]) AS controls;
FROM penguins |> AGGREGATE mark_bar(x => bin(body_mass_g, maxbins => bins), y => COUNT(*)) AS chart";
    let document = document(text);
    assert!(
        document.diagnostics().is_empty(),
        "{:?}",
        document.diagnostics()
    );
    let offset = |needle: &str, n: usize| usize::from(find(&document, needle, n));
    // Both the value read and the `&bins` stream target go to `DECLARE bins`.
    assert_eq!(
        target(&document, "bins", 1),
        Some(("bins", offset("bins", 0)))
    );
    assert_eq!(
        target(&document, "bins", 2),
        Some(("bins", offset("bins", 0)))
    );
    let references = document.references(find(&document, "bins", 0));
    assert_eq!(references.len(), 4, "{references:?}");
    // A rename of the variable edits both value reads and `&bins`.
    let edits = document
        .rename(find(&document, "bins", 1), "count")
        .unwrap();
    assert_eq!(
        edited(&document, &edits),
        text.replace("bins", "count").replace("maxcount", "maxbins")
    );
}

/// The alias of a recursive union in its term and after it, and a name of a pipe `WITH
/// RECURSIVE` in its own query.
#[test]
fn the_names_of_a_recursion_go_to_their_definitions() {
    let text = "FROM penguins
|> SELECT body_mass_g AS n
|> RECURSIVE UNION ALL (FROM r |> WHERE n < 6000 |> SELECT n + 1000) AS r
|> WITH RECURSIVE t AS (FROM penguins |> SELECT body_mass_g AS n |> UNION ALL (FROM t |> WHERE n < 7000 |> SELECT n + 1))
|> SELECT r.n";
    let document = document(text);
    assert!(
        document.diagnostics().is_empty(),
        "{:?}",
        document.diagnostics()
    );
    let offset = |needle: &str, n: usize| usize::from(find(&document, needle, n));
    let alias = offset("AS r", 0) + 3;
    let r = |n: usize| {
        document
            .definition(find(&document, "r", n))
            .map(|link| usize::from(link.target.start()))
    };
    // `FROM r` in the term, and `r.n` after the operator.
    assert_eq!(r(0), Some(alias));
    assert_eq!(r(2), Some(alias));
    assert_eq!(target(&document, "t", 1), Some(("t", offset("t AS", 0))));
    let references: Vec<usize> = (document.references(find(&document, "t", 1)).iter())
        .map(|reference| usize::from(reference.range.start()))
        .collect();
    assert_eq!(references, [offset("t AS", 0), offset("FROM t", 0) + 5]);
    let renamed = edited(
        &document,
        &document.rename(find(&document, "t", 1), "chain").unwrap(),
    );
    assert_eq!(
        renamed,
        text.replace("t AS", "chain AS")
            .replace("FROM t", "FROM chain")
    );
}

#[test]
fn a_call_of_a_component_of_the_script_goes_to_its_definition_and_renames_with_it() {
    let text = "DECLARE clicks INT64;
CREATE COMPONENT tally(OUT n INT64) BEGIN
    SET n = (FROM NEW_EVENTS(avenger.events) |> AGGREGATE COUNT(*));
    FROM one_row |> AGGREGATE mark_text(text => CAST(n AS STRING)) AS chart;
END;
FROM one_row |> SELECT tally(&clicks) AS chart";
    let document = document(text);
    let offset = usize::from(find(&document, "tally", 0));
    assert_eq!(target(&document, "tally", 1), Some(("tally", offset)));
    let edits = document
        .rename(find(&document, "tally", 1), "count_clicks")
        .unwrap();
    let renamed: Vec<&str> = (edits.iter())
        .map(|edit| at(&document, edit.range))
        .collect();
    assert_eq!(renamed, ["tally", "tally"]);
}

#[test]
fn a_call_of_a_component_in_the_view_of_a_component_goes_to_its_definition_and_renames_with_it() {
    let text = "DECLARE t INT64;
CREATE COMPONENT knob(OUT v INT64) BEGIN
    SET v = (FROM NEW_EVENTS(avenger.events) |> AGGREGATE COUNT(*));
    FROM one_row |> AGGREGATE mark_text(text => CAST(v AS STRING), id => 'thumb') AS chart;
END;
CREATE COMPONENT panel(OUT total INT64) BEGIN
    FROM one_row |> SELECT knob(&total, id => 'a') AS chart;
END;
FROM one_row |> SELECT panel(&t) AS chart";
    let document = document(text);
    let offset = usize::from(find(&document, "knob", 0));
    assert_eq!(target(&document, "knob", 1), Some(("knob", offset)));
    let edits = document.rename(find(&document, "knob", 1), "dial").unwrap();
    let renamed: Vec<&str> = (edits.iter())
        .map(|edit| at(&document, edit.range))
        .collect();
    assert_eq!(renamed, ["knob", "knob"]);
}

#[test]
fn text_input_output_references_rename_with_the_counter() {
    let text = "DECLARE guess STRING DEFAULT '' WITH STREAM; CREATE STREAM submits (value STRING);
        IMPORT MODULE avenger.controls.*;
        FROM penguins |> SELECT text_input(guess, on_submit => &submits) AS controls;
        DECLARE attempts INT64 DEFAULT 0;
        SET attempts = avenger.previous.attempts + (FROM STREAM_NEW(submits) |> AGGREGATE COUNT(*));
        FROM penguins |> SELECT attempts";
    let doc = document(text);
    assert!(doc.diagnostics().is_empty(), "{:?}", doc.diagnostics());
    assert_eq!(
        target(&doc, "submits", 1),
        Some(("submits", text.find("submits").unwrap()))
    );
    let edits = doc.rename(find(&doc, "submits", 1), "commits").unwrap();
    assert_eq!(edited(&doc, &edits), text.replace("submits", "commits"));
}

#[test]
fn same_name_variable_and_stream_rename_independently() {
    let text = "DECLARE x INT64 DEFAULT 0;
        CREATE STREAM x (v INT64);
        INSERT INTO x VALUES (1);
        SET x = STREAM_REDUCE(x, avenger.previous.x, (s, e) -> s + e.v);
        FROM one_row |> SELECT x";
    let doc = document(text);
    assert!(doc.diagnostics().is_empty(), "{:?}", doc.diagnostics());
    // Renaming the variable `x` leaves `CREATE STREAM x`, `INSERT INTO x`, and `STREAM_REDUCE(x, ...)` intact.
    let var_edits = doc.rename(find(&doc, "x", 0), "total").unwrap();
    let var_renamed = edited(&doc, &var_edits);
    assert!(var_renamed.contains("DECLARE total INT64"), "{var_renamed}");
    assert!(
        var_renamed.contains("CREATE STREAM x (v INT64)"),
        "{var_renamed}"
    );
    assert!(
        var_renamed.contains("INSERT INTO x VALUES (1)"),
        "{var_renamed}"
    );
    assert!(
        var_renamed.contains("SET total = STREAM_REDUCE(x, avenger.previous.total"),
        "{var_renamed}"
    );
    // Renaming the stream `x` leaves `DECLARE x` and `SELECT x` intact.
    let stream_edits = doc
        .rename(
            find(&doc, "CREATE STREAM x", 0) + avenger_sql_language::Offset::from(14),
            "events_in",
        )
        .unwrap();
    let stream_renamed = edited(&doc, &stream_edits);
    assert!(
        stream_renamed.contains("DECLARE x INT64"),
        "{stream_renamed}"
    );
    assert!(
        stream_renamed.contains("CREATE STREAM events_in (v INT64)"),
        "{stream_renamed}"
    );
    assert!(
        stream_renamed.contains("INSERT INTO events_in VALUES (1)"),
        "{stream_renamed}"
    );
    assert!(
        stream_renamed.contains("SET x = STREAM_REDUCE(events_in, avenger.previous.x"),
        "{stream_renamed}"
    );
}

#[test]
fn with_uses_the_nearest_preceding_binding() {
    let doc = document("FROM penguins |> SELECT WITH(dx AS 1, WITH(dx AS dx+1, dx)) AS v");
    for (read, decl) in [(2, 0), (3, 1)] {
        assert_eq!(
            target(&doc, "dx", read),
            Some(("dx", usize::from(find(&doc, "dx", decl))))
        );
    }
}

#[test]
fn a_local_rename_skips_the_shadowing_binding() {
    let doc = document("FROM penguins |> SELECT WITH(dx AS 1, WITH(dx AS dx+1, dx)) AS v");
    let edits = doc.rename(find(&doc, "dx", 0), "distance").unwrap();
    assert_eq!(edits.len(), 2);
    assert!(doc.definition(find(&doc, "dx", 0)).is_none());
}

#[test]
fn lambda_names_are_lexical() {
    let doc = document(
        "FROM penguins |> SELECT ARRAY_TRANSFORM([1], dx -> ARRAY_INCLUDES([dx], dx -> dx=1))",
    );
    for (read, decl) in [(1, 0), (3, 2)] {
        assert_eq!(
            target(&doc, "dx", read),
            Some(("dx", usize::from(find(&doc, "dx", decl))))
        );
        assert_eq!(doc.rename(find(&doc, "dx", decl), "v").unwrap().len(), 2);
    }
}

#[test]
fn zip_parameters_have_separate_definitions() {
    let doc = document("FROM penguins |> SELECT ARRAY_ZIP([1],[2],transformation=>(dx,dy)->dx+dy)");
    for name in ["dx", "dy"] {
        assert_eq!(
            target(&doc, name, 1),
            Some((name, usize::from(find(&doc, name, 0))))
        );
        assert_eq!(doc.rename(find(&doc, name, 0), "v").unwrap().len(), 2);
    }
}

#[test]
fn reduce_lambda_names_have_independent_definitions() {
    let doc = document("FROM penguins |> SELECT ARRAY_REDUCE([1],(acc,v)->acc+v,acc->acc+1)");
    for (read, decl) in [(1, 0), (3, 2)] {
        assert_eq!(
            target(&doc, "acc", read),
            Some(("acc", usize::from(find(&doc, "acc", decl))))
        );
        assert_eq!(
            doc.rename(find(&doc, "acc", decl), "new_acc")
                .unwrap()
                .len(),
            2
        );
    }
}

#[test]
fn apply_lambda_names_shadow_one_another() {
    let doc = document("FROM penguins |> SELECT (1).APPLY(num->(num).APPLY(num->num+1)+num)");
    for (read, decl) in [(1, 0), (3, 2), (4, 0)] {
        assert_eq!(
            target(&doc, "num", read),
            Some(("num", usize::from(find(&doc, "num", decl))))
        );
    }
    assert_eq!(
        doc.rename(find(&doc, "num", 2), "inner_num").unwrap().len(),
        2
    );
}

#[test]
fn array_sort_alias_is_local_to_the_ordering() {
    let doc=document("FROM penguins |> SELECT ARRAY_SORT([STRUCT(1 AS points)] AS player ORDER BY player.points, points)");
    assert_eq!(
        target(&doc, "player", 1),
        Some(("player", usize::from(find(&doc, "player", 0))))
    );
    assert_eq!(
        doc.rename(find(&doc, "player", 1), "row_value")
            .unwrap()
            .len(),
        2
    );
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
    assert_eq!(
        target(&doc, "mass", 1),
        Some(("mass", usize::from(find(&doc, "mass", 0))))
    );
}

#[test]
fn type_parameters_have_a_local_namespace() {
    let doc=document("CREATE FUNCTION echo<Item>(x Item) RETURNS Item AS (x); FROM penguins |> SELECT echo(species)");
    let at = find(&doc, "Item", 1);
    assert_eq!(
        target(&doc, "Item", 1),
        Some(("Item", usize::from(find(&doc, "Item", 0))))
    );
    assert_eq!(doc.rename(at, "ValueType").unwrap().len(), 3);
    assert!(doc.rename(at, "INT64").is_err());
}

#[test]
fn generic_body_references_do_not_depend_on_calls_or_branch_selection() {
    let sql = "CREATE TYPE Point AS STRUCT<x INT64>;
        CREATE TABLE FUNCTION f<Item>(src ANY TABLE, v COLUMN<Item> OF src) AS (
        FROM src |> IF Item IS ARRAY<Item> THEN (|> SELECT NEW Point{x:1} AS p)
        ELSE (|> SELECT STRUCT<x Item>{x: CAST(v AS Item)} AS p, ARRAY<Item>[] AS a))";
    for calls in [
        "",
        "; FROM penguins |> CALL f(species); FROM penguins |> CALL f(body_mass_g)",
    ] {
        let doc = document(&format!("{sql}{calls}"));
        let at = find(&doc, "Item", 0);
        for i in 1..7 {
            assert_eq!(target(&doc, "Item", i), Some(("Item", usize::from(at))));
        }
        assert_eq!(doc.rename(at, "Other").unwrap().len(), 7);
        assert!(doc.rename(at, "Point").is_err());
    }
}

#[test]
fn alias_parameters_have_lexical_references_and_rename_protection() {
    let doc = document("CREATE TYPE DateKey AS DATE; CREATE TYPE Pair<Item,Other = DateKey> AS STRUCT<x Item, y ARRAY<Item>>;");
    let at = find(&doc, "Item", 0);
    assert_eq!(target(&doc, "Item", 2), Some(("Item", usize::from(at))));
    assert_eq!(doc.rename(at, "Element").unwrap().len(), 3);
    assert!(doc.rename(at, "DateKey").is_err());
    assert!(doc.rename(at, "Other").is_err());
    let broken = document("CREATE TYPE Pair<Item> AS STRUCT<x Item, y Missing>;");
    assert!(broken.rename(find(&broken, "Item", 0), "INT64").is_err());
}

#[test]
fn argument_title_links_to_the_formal_even_when_a_column_shadows_it() {
    let doc = document(
        "CREATE COMPONENT badge(species STRING NOT AGGREGATE) BEGIN
        FROM penguins |> SELECT text_box(ARGUMENT_TITLE(species)) AS chart; END;",
    );
    assert_eq!(
        target(&doc, "species", 1),
        Some(("species", usize::from(find(&doc, "species", 0))))
    );
}

#[test]
fn inline_group_by_aliased_outer_key_goes_to_its_alias() {
    let doc = document(
        "FROM penguins |> AGGREGATE AVG(body_mass_g GROUP BY sp) AS v GROUP BY UPPER(species) AS sp",
    );
    assert!(doc.diagnostics().is_empty(), "{:?}", doc.diagnostics());
    assert_eq!(
        target(&doc, "sp", 0),
        Some(("sp", usize::from(find(&doc, "AS sp", 0)) + 3))
    );
}
