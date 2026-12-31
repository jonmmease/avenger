//! Built-in plot tools (`avenger.tools`) and controls (`avenger.controls`) require explicit
//! `IMPORT MODULE` statements, matching SQL-implemented standard tools and controls.

use crate::pass;

use avenger_sql::analysis::StatementPlan;

/// Applies all edits of a quick fix to `text` and returns the updated script.
fn apply_fix(text: &str, fix: &avenger_sql_syntax::Fix) -> String {
    let mut fixed = text.to_string();
    for edit in fix.edits.iter().rev() {
        let start = usize::from(edit.range.start());
        let end = usize::from(edit.range.end());
        fixed.replace_range(start..end, &edit.replacement);
    }
    fixed
}

#[test]
fn unimported_tools_and_controls_error_with_working_quick_fixes() {
    let cases = [
        (
            "FROM penguins |> AGGREGATE mark_symbol(x => bill_length_mm, y => body_mass_g, tools => [tooltip()]) AS chart",
            "avenger.tools",
        ),
        (
            "FROM penguins |> AGGREGATE mark_symbol(x => bill_length_mm, y => body_mass_g, tools => [tools.navigate()]) AS chart",
            "avenger.tools",
        ),
        (
            "DECLARE s SELECTION;\nFROM penguins |> AGGREGATE mark_symbol(x => bill_length_mm, y => body_mass_g, tools => [select(&s)]) AS chart",
            "avenger.tools",
        ),
        (
            "DECLARE x FLOAT64 DEFAULT 4000 WITH STREAM;\nFROM penguins |> AGGREGATE slider(x, &x, body_mass_g) AS chart",
            "avenger.controls",
        ),
        (
            "DECLARE x FLOAT64 DEFAULT 4000 WITH STREAM;\nFROM penguins |> AGGREGATE controls.slider(x, &x, body_mass_g) AS chart",
            "avenger.controls",
        ),
        (
            "DECLARE flag BOOL DEFAULT FALSE WITH STREAM;\nFROM one_row |> AGGREGATE mark_symbol(x => 1, controls => [checkbox(flag, &flag)]) AS chart",
            "avenger.controls",
        ),
        (
            "DECLARE flag BOOL DEFAULT FALSE WITH STREAM;\nFROM one_row |> SELECT checkbox(flag, &flag) AS chart",
            "avenger.controls",
        ),
        (
            "DECLARE flag BOOL WITH STREAM; FROM one_row |> SELECT controls.checkbox(flag, &flag) AS chart",
            "avenger.controls",
        ),
    ];

    for (script, expected_module) in cases {
        let analysis = pass::analysis(script);
        assert_eq!(
            analysis.diagnostics.len(),
            1,
            "expected one diagnostic for:\n{script}\ngot: {:?}",
            analysis.diagnostics
        );
        let diag = &analysis.diagnostics[0];
        assert!(
            diag.message.contains(expected_module),
            "diagnostic should name `{expected_module}` for:\n{script}\ngot: {}",
            diag.message
        );
        let fix = diag
            .fixes
            .first()
            .unwrap_or_else(|| panic!("expected quick fix for:\n{script}"));
        assert!(
            fix.edits
                .iter()
                .any(|edit| edit.replacement.contains(expected_module)),
            "quick fix should import `{expected_module}`: {:?}",
            fix
        );
        // Applying the quick fix must produce a script with zero diagnostics (including respecting
        // GoogleSQL's requirement that DECLARE precedes IMPORT MODULE).
        let fixed = apply_fix(script, fix);
        let fixed_analysis = pass::analysis(&fixed);
        assert!(
            fixed_analysis.diagnostics.is_empty(),
            "fixed script still has diagnostics:\n{fixed}\n{:?}",
            fixed_analysis.diagnostics
        );
    }
}

#[test]
fn all_four_import_forms_work_for_tools_and_controls() {
    let scripts = [
        // 1. Qualified module imports (default module name)
        "DECLARE s SELECTION;
DECLARE x FLOAT64 DEFAULT 4000 WITH STREAM;
DECLARE r STRUCT<low FLOAT64, high FLOAT64> DEFAULT STRUCT(3500, 5000) WITH STREAM;
DECLARE sp STRING DEFAULT 'Adelie' WITH STREAM;
DECLARE pick ARRAY<STRING> DEFAULT ['Adelie'] WITH STREAM;
DECLARE flag BOOL DEFAULT FALSE WITH STREAM;
IMPORT MODULE avenger.tools;
IMPORT MODULE avenger.controls;
FROM penguins
|> AGGREGATE vconcat(
    mark_symbol(
        x => bill_length_mm,
        y => body_mass_g,
        tools => [
            tools.navigate(),
            tools.tooltip(fields => [field(column => 'species', title => 'Species')]),
            tools.select(&s, type => interval(channels => ['x'])),
        ],
    ),
    controls.slider(x, &x, domain => [3000, 6000]),
    controls.range_slider(r, &r, body_mass_g),
    controls.radio(sp, &sp, species),
    controls.checkboxes(pick, &pick, species),
    controls.checkbox(flag, &flag, label => 'Show'),
) AS chart",
        // 2. Module alias imports
        "DECLARE s SELECTION;
DECLARE x FLOAT64 DEFAULT 4000 WITH STREAM;
IMPORT MODULE avenger.tools AS t;
IMPORT MODULE avenger.controls AS c;
FROM penguins
|> AGGREGATE vconcat(
    mark_symbol(
        x => bill_length_mm,
        y => body_mass_g,
        tools => [
            t.navigate(),
            t.tooltip(fields => [field(column => 'species')]),
            t.select(&s, type => point(channels => ['x'])),
        ],
    ),
    c.slider(x, &x, body_mass_g, readout => FALSE),
) AS chart",
        // 3. Single-item imports (with and without alias)
        "DECLARE s SELECTION;
DECLARE x FLOAT64 DEFAULT 4000 WITH STREAM;
IMPORT MODULE avenger.tools.tooltip AS tip;
IMPORT MODULE avenger.tools.select;
IMPORT MODULE avenger.controls.slider AS sldr;
FROM penguins
|> AGGREGATE vconcat(
    mark_symbol(
        x => bill_length_mm,
        y => body_mass_g,
        tools => [
            tip(fields => [field(column => 'species', title => 'Kind')]),
            select(&s, type => lasso()),
        ],
    ),
    sldr(x, &x, body_mass_g),
) AS chart",
        // 4. Wildcard imports
        "DECLARE s SELECTION;
DECLARE x FLOAT64 DEFAULT 4000 WITH STREAM;
IMPORT MODULE avenger.tools.*;
IMPORT MODULE avenger.controls.*;
FROM penguins
|> AGGREGATE vconcat(
    mark_symbol(
        x => bill_length_mm,
        y => body_mass_g,
        tools => [navigate(), tooltip(), select(&s)],
    ),
    slider(x, &x, body_mass_g),
) AS chart",
    ];

    for script in scripts {
        let analysis = pass::analysis(script);
        assert!(
            analysis.diagnostics.is_empty(),
            "unexpected diagnostics for:\n{script}\n{:?}",
            analysis.diagnostics
        );
    }
}

#[test]
fn transitive_public_reexport_of_builtin_tools_and_controls() {
    let prelude = "MODULE prelude;
IMPORT PUBLIC MODULE avenger.tools.*;
IMPORT PUBLIC MODULE avenger.controls.*;
";
    let catalog = pass::catalog().with_module(&["prelude"], prelude);

    // Qualified through `prelude`
    let qualified = "DECLARE x FLOAT64 DEFAULT 4000 WITH STREAM;
IMPORT MODULE prelude;
FROM penguins
|> AGGREGATE vconcat(
    mark_symbol(x => bill_length_mm, y => body_mass_g, tools => [prelude.tooltip()]),
    prelude.slider(x, &x, body_mass_g),
) AS chart";
    let a1 = pass::analysis_in(&catalog, qualified);
    assert!(a1.diagnostics.is_empty(), "{:?}", a1.diagnostics);

    // Wildcard through `prelude.*`
    let wildcard = "DECLARE x FLOAT64 DEFAULT 4000 WITH STREAM;
IMPORT MODULE prelude.*;
FROM penguins
|> AGGREGATE vconcat(
    mark_symbol(x => bill_length_mm, y => body_mass_g, tools => [tooltip()]),
    slider(x, &x, body_mass_g),
) AS chart";
    let a2 = pass::analysis_in(&catalog, wildcard);
    assert!(a2.diagnostics.is_empty(), "{:?}", a2.diagnostics);
}

#[test]
fn qualified_select_tracks_writes_generated_id_and_exclude() {
    let script = "DECLARE s SELECTION;
IMPORT MODULE avenger.tools AS t;
FROM penguins
|> AGGREGATE mark_symbol(
    x => bill_length_mm,
    y => body_mass_g,
    tools => [t.select(&s, type => interval(channels => ['x']))],
) AS scatter;
FROM penguins
|> WHERE selected(s, exclude => 'mark_symbol_1')
|> AGGREGATE mark_bar(x => species, y => COUNT(*)) AS bars";

    let analysis = pass::analysis(script);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
    assert_eq!(analysis.selections.len(), 1);
    assert!(
        analysis.selections[0]
            .fields
            .iter()
            .any(|field| field.as_slice() == ["bill_length_mm"]),
        "expected bill_length_mm in selection fields: {:?}",
        analysis.selections[0].fields
    );

    let second_plan = analysis
        .statements
        .iter()
        .filter_map(|stmt| match &stmt.plan {
            StatementPlan::Query(plan) => Some(plan.display_indent().to_string()),
            _ => None,
        })
        .nth(1)
        .expect("second query plan");
    assert!(
        second_plan.contains("List([mark_symbol_1])"),
        "{second_plan}"
    );
}

#[test]
fn local_temp_tool_and_component_can_shadow_unimported_builtins() {
    let script = "CREATE TOOL tooltip() BEGIN
    FROM one_row |> AGGREGATE mark_rule(x => value(0)) AS chart;
END;
CREATE COMPONENT slider() BEGIN
    FROM one_row |> AGGREGATE mark_rect(x => value(0), x2 => value(1), y => value(0), y2 => value(1)) AS chart;
END;
FROM penguins
|> AGGREGATE mark_symbol(
    x => bill_length_mm,
    y => body_mass_g,
    tools => [tooltip()],
    controls => [slider()],
) AS chart";

    let analysis = pass::analysis(script);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
}

#[test]
fn module_body_does_not_inherit_scripts_builtin_imports() {
    let mod_src = "MODULE m;
CREATE PUBLIC COMPONENT c() BEGIN
    FROM penguins
    |> AGGREGATE mark_symbol(x => bill_length_mm, y => body_mass_g, tools => [tooltip()]) AS chart;
END;
";
    let catalog = pass::catalog().with_module(&["m"], mod_src);
    let script = "IMPORT MODULE avenger.tools.*;
IMPORT MODULE m;
FROM one_row |> SELECT m.c() AS chart";
    let analysis = pass::analysis_in(&catalog, script);
    assert!(
        !analysis.diagnostics.is_empty(),
        "module body should not inherit script's `IMPORT MODULE avenger.tools.*`"
    );
}

#[test]
fn lifted_mark_with_qualified_controls_lifts_widget_aggregates() {
    let script =
        "DECLARE mass STRUCT<low FLOAT64, high FLOAT64> DEFAULT STRUCT(3500, 5000) WITH STREAM;
IMPORT MODULE avenger.controls AS c;
FROM penguins
|> AGGREGATE mark_bar(
    x => bin(bill_length_mm),
    y => COUNT(*),
    controls => [c.range_slider(mass, &mass, body_mass_g)],
) AS chart";

    let analysis = pass::analysis(script);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let lifted = analysis
        .lift(script)
        .expect("mark_bar with bin() should be lifted");
    assert!(
        lifted
            .text
            .contains("|> AGGREGATE c.range_slider(mass, &mass, body_mass_g) AS __item_0_0"),
        "qualified widget aggregate in controls should be lifted into __item_0_0:\n{}",
        lifted.text
    );
    let reanalyzed = pass::analysis(&lifted.text);
    assert!(
        reanalyzed.diagnostics.is_empty(),
        "lifted script should analyze cleanly:\n{}\n{:?}",
        lifted.text,
        reanalyzed.diagnostics
    );
}

#[test]
fn standard_controls_call_internal_widgets() {
    let script = "DECLARE tint STRING DEFAULT '#356ad4' WITH STREAM;
DECLARE name STRING DEFAULT 'Adelie' WITH STREAM;
IMPORT MODULE avenger.controls.*;
FROM penguins
|> AGGREGATE layout(
    color_picker(tint, &tint, clear_label => 'Clear'),
    dropdown(name, &name, species),
    text_input(name, &name),
) AS chart";

    let analysis = pass::analysis(script);
    assert!(
        analysis.diagnostics.is_empty(),
        "expected standard controls using widgets.* to analyze cleanly: {:?}",
        analysis.diagnostics
    );
}

#[test]
fn internal_widgets_module_is_hidden_from_discovery() {
    let library = avenger_sql::library::Library::new();
    assert!(
        library
            .module_functions()
            .all(|(module, _)| !module.path.starts_with("avenger.internal.")),
        "internal module leaked into module_functions"
    );
    assert!(
        library.entries().all(|entry| match entry {
            avenger_sql::library::search::Entry::Function(f) => {
                !f.name.starts_with("avenger.internal.")
            }
            avenger_sql::library::search::Entry::Constructor { constructor, .. } => {
                !constructor.name.starts_with("avenger.internal.")
            }
        }),
        "internal module leaked into search entries"
    );
    for (bad, want) in [
        ("button", "avenger.controls"),
        ("listbox", "avenger.controls"),
        ("text_field", "avenger.controls.text_input"),
    ] {
        let sql = format!("FROM one_row |> SELECT {bad}('x') AS chart");
        let analysis = pass::analysis(&sql);
        assert!(
            analysis.diagnostics.iter().any(|d| {
                d.help
                    .as_deref()
                    .is_some_and(|h| h.contains(want) && !h.contains("avenger.internal."))
            }),
            "{bad}: {:?}",
            analysis.diagnostics
        );
    }
}
