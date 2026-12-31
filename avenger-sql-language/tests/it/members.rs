//! The members of a project's modules by their qualified names: definition, hover, signature
//! help, completion, references, and rename, in a project of a module and two scripts that import
//! it, one by an alias.

use std::sync::Arc;

use avenger_sql::{analysis::Options, catalog::MemoryCatalog, library::Library};
use avenger_sql_language::{CompletionKind, FileRole, Offset, Project, Severity, TextRange};
use avenger_sql_syntax::FunctionRole;

const MODULE: &str = "modules/weather.av.sql";
const PLAIN: &str = "charts/plain.av.sql";
const ALIASED: &str = "charts/aliased.av.sql";
const TYPING: &str = "charts/typing.av.sql";

const WEATHER: &str = "MODULE weather;

CREATE PRIVATE FUNCTION threshold() AS (10.0);

-- Whether a day is warm.
CREATE PUBLIC FUNCTION warm(t FLOAT64 OPTIONS (description = 'The temperature of the day')) AS (t >= threshold());

CREATE PUBLIC CONSTANT freezing = 0.0 OPTIONS (description = 'The freezing point of water');

CREATE PUBLIC FUNCTION cold(t FLOAT64) AS (NOT warm(t));
";

const PLAIN_TEXT: &str = "IMPORT MODULE weather;
FROM UNNEST([1.0, 20.0]) AS t
|> WHERE weather.warm(t)
|> EXTEND weather.freezing AS f
";

const ALIASED_TEXT: &str = "IMPORT MODULE weather AS w;
FROM UNNEST([5.0]) AS t
|> WHERE w.warm(t)
";

fn project() -> Project {
    let module = FileRole::Module {
        names: vec!["weather".to_string()],
    };
    Project::new(
        Arc::new(MemoryCatalog::new()),
        Arc::new(Library::new()),
        Options::default(),
    )
    .with_files(vec![
        (MODULE, module, WEATHER),
        (PLAIN, FileRole::Chart, PLAIN_TEXT),
        (ALIASED, FileRole::Chart, ALIASED_TEXT),
    ])
}

/// The offset of the `nth` occurrence of `needle` in the file at `path`, and `delta` bytes on.
fn at(project: &Project, path: &str, needle: &str, nth: usize, delta: usize) -> Offset {
    let text = project.document(path).unwrap().text();
    let start = (text.match_indices(needle).nth(nth))
        .unwrap_or_else(|| panic!("{needle} #{nth} in {path}"))
        .0;
    Offset::from((start + delta) as u32)
}

/// The range of the `nth` occurrence of `needle` in the file at `path`.
fn range(project: &Project, path: &str, needle: &str, nth: usize) -> TextRange {
    let start = at(project, path, needle, nth, 0);
    TextRange::new(start, start + Offset::from(needle.len() as u32))
}

/// The range of the name of the module's member `name`, in its `CREATE` statement.
fn defined(project: &Project, name: &str) -> TextRange {
    let text = project.document(MODULE).unwrap().text();
    let statement = (text.find(&format!("FUNCTION {name}(")))
        .or_else(|| text.find(&format!("CONSTANT {name} ")))
        .unwrap();
    let start = statement + text[statement..].find(' ').unwrap() + 1;
    let start = Offset::from(start as u32);
    TextRange::new(start, start + Offset::from(name.len() as u32))
}

#[test]
fn the_files_have_no_errors() {
    let project = project();
    for path in [MODULE, PLAIN, ALIASED] {
        let errors: Vec<String> = (project.diagnostics(path).into_iter())
            .filter(|diagnostic| diagnostic.severity == Severity::Error)
            .map(|diagnostic| diagnostic.message)
            .collect();
        assert!(errors.is_empty(), "{path}: {errors:?}");
    }
}

#[test]
fn a_qualified_name_goes_to_its_member_and_its_qualifier_to_its_import() {
    let project = project();
    let link = project
        .definition(PLAIN, at(&project, PLAIN, "weather.warm", 0, 9))
        .unwrap();
    assert_eq!(link.origin, range(&project, PLAIN, "warm", 0));
    assert_eq!(link.path, MODULE);
    assert_eq!(link.target, defined(&project, "warm"));
    let constant = project
        .definition(PLAIN, at(&project, PLAIN, "weather.freezing", 0, 9))
        .unwrap();
    assert_eq!(
        (constant.path.as_str(), constant.target),
        (MODULE, defined(&project, "freezing"))
    );
    // A qualifier goes to its import: to the module's path, or to its alias.
    let qualifier = project
        .definition(PLAIN, at(&project, PLAIN, "weather.warm", 0, 1))
        .unwrap();
    assert_eq!(
        (qualifier.path.as_str(), qualifier.target),
        (PLAIN, range(&project, PLAIN, "weather", 0))
    );
    let alias = project
        .definition(ALIASED, at(&project, ALIASED, "w.warm", 0, 0))
        .unwrap();
    assert_eq!(alias.target, range(&project, ALIASED, "w", 1));
}

#[test]
fn a_member_s_hover_gives_its_header_its_module_and_its_comment() {
    let project = project();
    let hover = project
        .hover(PLAIN, at(&project, PLAIN, "weather.warm", 0, 9))
        .unwrap();
    assert_eq!(hover.range, range(&project, PLAIN, "warm", 0));
    for part in [
        "weather.warm(t: FLOAT64) -> BOOL",
        // A parameter's options document it after the header, and the header leaves them out.
        "+ `t`: The temperature of the day",
        "Whether a day is warm.",
    ] {
        assert!(hover.markdown.contains(part), "{part}: {}", hover.markdown);
    }
}

#[test]
fn a_call_of_a_member_takes_its_signature() {
    let project = project();
    let help = project
        .signature_help(ALIASED, at(&project, ALIASED, "w.warm(t", 0, 7))
        .unwrap();
    let signature = &help.signatures[0];
    assert_eq!(signature.label, "w.warm(t: FLOAT64) -> BOOL");
    let parameter = &signature.parameters[signature.active_parameter.unwrap()];
    assert_eq!(&signature.label[parameter.range.clone()], "t: FLOAT64");
}

#[test]
fn a_call_of_a_member_completes_its_parameters() {
    let mut project = project();
    let typing = "IMPORT MODULE weather.*;\nIMPORT MODULE weather AS w;\nIMPORT MODULE avenger.stack;\nFROM UNNEST([1.0]) AS t\n|> WHERE warm()\n|> WHERE w.warm()\n|> WHERE warm('')\n|> EXTEND stack.stack(value => t, ) OVER (ORDER BY t) AS s\n";
    project.add(TYPING, FileRole::Chart, typing);
    let parameters = |needle: &str, delta: usize| -> Vec<(String, String)> {
        let offset = at(&project, TYPING, needle, 0, delta);
        (project.completions(TYPING, offset).items.into_iter())
            .filter(|item| item.kind == CompletionKind::Parameter)
            .map(|item| (item.label, item.insert))
            .collect()
    };
    let t = vec![("t".to_string(), "t => ".to_string())];
    // The names of the parameters come first, before the columns and the functions.
    let mut items = project
        .completions(TYPING, at(&project, TYPING, "warm()", 0, 5))
        .items;
    items.sort_by(|a, b| a.sort.cmp(&b.sort));
    assert_eq!(items[0].kind, CompletionKind::Parameter, "{:?}", items[0]);
    // A bare name that an import of all of the module's members binds, and a qualified name.
    assert_eq!(parameters("warm()", 5), t);
    assert_eq!(parameters("w.warm()", 7), t);
    // A string literal in the argument list takes no name.
    assert_eq!(parameters("warm('')", 6), vec![]);
    // A function of a standard module, without the parameter that the call names.
    let needle = "stack.stack(value => t, ";
    assert_eq!(
        parameters(needle, needle.len()),
        vec![("offset".to_string(), "offset => ".to_string())]
    );
}

#[test]
fn a_standard_module_s_import_completes_its_members() {
    let mut project = project();
    let typing = "IMPORT MODULE avenger.stack;\nFROM UNNEST([1.0]) AS t\n|> EXTEND stack.\n";
    project.add(TYPING, FileRole::Chart, typing);
    let offset = at(&project, TYPING, "stack.\n", 0, "stack.".len());
    let labels: Vec<String> = (project.completions(TYPING, offset).items.into_iter())
        .map(|item| item.label)
        .collect();
    assert_eq!(labels, ["stack"]);
}

#[test]
fn a_call_of_a_standard_module_s_function_takes_its_signature() {
    let mut project = project();
    let typing = "IMPORT MODULE avenger.stack;\nFROM UNNEST([1.0]) AS t\n|> EXTEND stack.stack(value => t, offset => 'center') OVER (ORDER BY t) AS s\n";
    project.add(TYPING, FileRole::Chart, typing);
    let offset = at(&project, TYPING, "offset =>", 0, 0);
    let help = project.signature_help(TYPING, offset).unwrap();
    let signature = &help.signatures[0];
    assert!(
        signature
            .label
            .starts_with("stack.stack(value: FLOAT64[, offset: 'zero' | 'normalize' | 'center'"),
        "{}",
        signature.label
    );
    let parameter = &signature.parameters[signature.active_parameter.unwrap()];
    assert!(
        signature.label[parameter.range.clone()]
            .starts_with("offset: 'zero' | 'normalize' | 'center'"),
        "{}",
        signature.label
    );
}

#[test]
fn a_qualifier_completes_the_public_members_of_its_module() {
    let mut project = project();
    let typing = "IMPORT MODULE weather;\nIMPORT MODULE weather AS w;\nFROM UNNEST([1.0]) AS t\n|> WHERE weather.\n|> WHERE w.\n|> WHERE t.\n";
    project.add(TYPING, FileRole::Chart, typing);
    let labels = |needle: &str| -> Vec<String> {
        let offset = at(&project, TYPING, needle, 0, needle.len());
        (project.completions(TYPING, offset).items.into_iter())
            .map(|item| item.label)
            .collect()
    };
    // A constant among the variables, before the functions.
    let members = ["freezing", "cold", "warm"].map(String::from).to_vec();
    assert_eq!(labels("weather."), members);
    assert_eq!(labels("w."), members);
    // A range variable's columns, and no members.
    assert!(!labels("t.").contains(&"warm".to_string()));
}

#[test]
fn a_member_s_references_are_in_its_module_and_every_importer() {
    let project = project();
    // By files in the order of their paths: the module's name of it and its use in `cold`.
    let expected = vec![
        (ALIASED.to_string(), range(&project, ALIASED, "warm", 0)),
        (PLAIN.to_string(), range(&project, PLAIN, "warm", 0)),
        (MODULE.to_string(), defined(&project, "warm")),
        (MODULE.to_string(), {
            let start = at(&project, MODULE, "warm(t)", 0, 0);
            TextRange::new(start, start + Offset::from(4))
        }),
    ];
    let from_call = project.references(PLAIN, at(&project, PLAIN, "weather.warm", 0, 9));
    let found: Vec<(String, TextRange)> = (from_call.into_iter())
        .map(|reference| (reference.path, reference.range))
        .collect();
    assert_eq!(found, expected);
    let name = defined(&project, "warm").start() + Offset::from(1);
    let from_module = project.references(MODULE, name);
    assert_eq!(from_module.len(), expected.len());
}

#[test]
fn a_rename_of_a_member_edits_every_file_and_refuses_a_collision() {
    let project = project();
    let edits = project
        .rename(PLAIN, at(&project, PLAIN, "weather.warm", 0, 9), "hot")
        .unwrap();
    let paths: Vec<&str> = edits.keys().map(String::as_str).collect();
    assert_eq!(paths, [ALIASED, PLAIN, MODULE]);
    assert_eq!(edits[MODULE].len(), 2);
    assert!((edits.values().flatten()).all(|edit| edit.replacement == "hot"));
    let collision = project.rename(PLAIN, at(&project, PLAIN, "weather.warm", 0, 9), "cold");
    assert_eq!(
        collision.unwrap_err(),
        "The module `weather` has a function `cold` already"
    );
}

#[test]
fn a_rename_of_a_qualifier_renames_its_alias_or_adds_one() {
    let project = project();
    let alias = project
        .rename(ALIASED, at(&project, ALIASED, "w.warm", 0, 0), "wx")
        .unwrap();
    let ranges: Vec<TextRange> = alias[ALIASED].iter().map(|edit| edit.range).collect();
    assert_eq!(
        ranges,
        [
            range(&project, ALIASED, "w", 1),
            range(&project, ALIASED, "w", 2)
        ]
    );
    let plain = project
        .rename(PLAIN, at(&project, PLAIN, "weather.warm", 0, 1), "wx")
        .unwrap();
    let edits = &plain[PLAIN];
    assert_eq!(edits[0].replacement, " AS wx");
    assert_eq!(edits.len(), 3);
}

#[test]
fn a_private_member_takes_none_of_them() {
    let mut project = project();
    let private =
        "IMPORT MODULE weather;\nFROM UNNEST([1.0]) AS t\n|> WHERE weather.threshold() > t\n";
    project.add(TYPING, FileRole::Chart, private);
    let offset = at(&project, TYPING, "weather.threshold", 0, 9);
    assert_eq!(project.definition(TYPING, offset), None);
    let hover = project.hover(TYPING, offset);
    assert!(hover.is_none_or(|hover| !hover.markdown.contains(MODULE)));
}

#[test]
fn a_member_s_description_goes_to_its_hover_and_its_completion() {
    let project = project();
    let hover = project
        .hover(PLAIN, at(&project, PLAIN, "weather.freezing", 0, 9))
        .unwrap();
    // A constant shows its path and its type, and not its value.
    assert!(
        hover.markdown.starts_with(
            "```googlesql\nweather.freezing: FLOAT64\n```\n\nThe freezing point of water\n\n"
        ),
        "{}",
        hover.markdown
    );
    let offset = at(&project, PLAIN, "weather.freezing", 0, 8);
    let completions = project.completions(PLAIN, offset);
    let freezing = (completions.items.iter())
        .find(|item| item.label == "freezing")
        .unwrap();
    assert_eq!(
        freezing.documentation.as_deref(),
        Some("The freezing point of water")
    );
}

const CLIMATE: &str = "modules/climate.av.sql";
const BARE: &str = "charts/bare.av.sql";
const HOT: &str = "charts/hot.av.sql";

/// A module that gives its importers the members of `weather`.
const CLIMATE_TEXT: &str = "MODULE climate;\nIMPORT PUBLIC MODULE weather.*;\n";

/// A script that reads the members of `weather` by their bare names: one that it imports, and
/// those that `climate` gives.
const BARE_TEXT: &str = "IMPORT MODULE weather.warm;
IMPORT MODULE climate.*;
FROM UNNEST([1.0, 20.0]) AS t
|> WHERE warm(t) AND NOT cold(t)
|> EXTEND freezing AS f
";

/// A script that imports a member under an alias.
const HOT_TEXT: &str =
    "IMPORT MODULE weather.warm AS hot;\nFROM UNNEST([5.0]) AS t\n|> WHERE hot(t)\n";

/// The project of `project`, with `climate` and the scripts of bare names.
fn bare_project() -> Project {
    let mut project = project();
    let climate = FileRole::Module {
        names: vec!["climate".to_string()],
    };
    project.add(CLIMATE, climate, CLIMATE_TEXT);
    project.add(BARE, FileRole::Chart, BARE_TEXT);
    project.add(HOT, FileRole::Chart, HOT_TEXT);
    project
}

#[test]
fn a_bare_name_that_an_import_binds_goes_to_its_member() {
    let project = bare_project();
    for path in [CLIMATE, BARE, HOT] {
        let errors: Vec<String> = (project.diagnostics(path).into_iter())
            .filter(|diagnostic| diagnostic.severity == Severity::Error)
            .map(|diagnostic| diagnostic.message)
            .collect();
        assert!(errors.is_empty(), "{path}: {errors:?}");
    }
    // A member that the script imports, the members that `climate` gives, an alias, and the
    // last name of the path of an import of one member.
    for (path, needle, nth, member) in [
        (BARE, "warm(t)", 0, "warm"),
        (BARE, "cold(t)", 0, "cold"),
        (BARE, "freezing", 0, "freezing"),
        (BARE, "warm", 0, "warm"),
        (HOT, "hot(t)", 0, "warm"),
    ] {
        let link = (project.definition(path, at(&project, path, needle, nth, 1)))
            .unwrap_or_else(|| panic!("{path}: {needle}"));
        assert_eq!(
            (link.path.as_str(), link.target),
            (MODULE, defined(&project, member)),
            "{path}: {needle}"
        );
    }
    let hover = project
        .hover(BARE, at(&project, BARE, "cold(t)", 0, 1))
        .unwrap();
    assert_eq!(hover.range, range(&project, BARE, "cold", 0));
    assert!(
        hover.markdown.contains("cold(t: FLOAT64) -> BOOL"),
        "{}",
        hover.markdown
    );
    let help = project
        .signature_help(HOT, at(&project, HOT, "hot(t", 0, 4))
        .unwrap();
    assert_eq!(help.signatures[0].label, "hot(t: FLOAT64) -> BOOL");
}

#[test]
fn the_references_of_a_member_hold_its_bare_names_and_not_an_alias() {
    let project = bare_project();
    let name = defined(&project, "warm").start() + Offset::from(1);
    let found: Vec<(String, TextRange)> = (project.references(MODULE, name).into_iter())
        .filter(|reference| reference.path == BARE || reference.path == HOT)
        .map(|reference| (reference.path, reference.range))
        .collect();
    // The script's import of it and its call, and the path of the import under an alias, whose
    // call is a name of the alias.
    assert_eq!(
        found,
        [
            (BARE.to_string(), range(&project, BARE, "warm", 0)),
            (BARE.to_string(), range(&project, BARE, "warm", 1)),
            (HOT.to_string(), range(&project, HOT, "warm", 0)),
        ]
    );
}

#[test]
fn an_import_completes_the_members_of_its_module_and_a_bare_name_its_imports() {
    let mut project = bare_project();
    for (guard, expected) in [
        ("", true),
        ("TRUE ", false),
        ("CAST(1 AS ", false),
        ("1 IS ", false),
    ] {
        let source = format!("IMPORT MODULE climate.*; FROM one_row |> IF {guard}");
        project.add(TYPING, FileRole::Chart, &source);
        let items = project
            .completions(TYPING, (source.len() as u32).into())
            .items;
        assert_eq!(
            items.iter().any(|i| i.label == "freezing"),
            expected,
            "{source}"
        );
        assert!(!items.iter().any(|i| i.label == "warm"));
    }
    let typing = "IMPORT MODULE climate.\n";
    project.add(TYPING, FileRole::Chart, typing);
    let offset = at(&project, TYPING, "climate.", 0, "climate.".len());
    let labels: Vec<String> = (project.completions(TYPING, offset).items.into_iter())
        .map(|item| item.label)
        .collect();
    assert_eq!(labels, ["freezing", "cold", "warm", "*"]);
    let typing = "IMPORT MODULE climate.*;\nFROM UNNEST([1.0]) AS t\n|> WHERE \n";
    project.add(TYPING, FileRole::Chart, typing);
    let offset = at(&project, TYPING, "WHERE ", 0, "WHERE ".len());
    let labels: Vec<String> = (project.completions(TYPING, offset).items.into_iter())
        .map(|item| item.label)
        .collect();
    for name in ["cold", "freezing", "warm"] {
        assert!(labels.contains(&name.to_string()), "{name}: {labels:?}");
    }
    // A bound function sorts among the library's functions of its role.
    let items = project.completions(TYPING, offset).items;
    let group = |label: &str| {
        let item = items.iter().find(|item| item.label == label).unwrap();
        item.sort[..2].to_string()
    };
    assert_eq!(group("cold"), group("ABS"));
}

#[test]
fn a_rename_at_a_name_of_an_alias_renames_the_alias() {
    let project = bare_project();
    let edits = project
        .rename(HOT, at(&project, HOT, "hot(t)", 0, 1), "warmish")
        .unwrap();
    let paths: Vec<&str> = edits.keys().map(String::as_str).collect();
    assert_eq!(paths, [HOT]);
    let ranges: Vec<TextRange> = edits[HOT].iter().map(|edit| edit.range).collect();
    assert_eq!(
        ranges,
        [
            range(&project, HOT, "hot", 0),
            range(&project, HOT, "hot", 1)
        ]
    );
}

#[test]
fn a_module_s_own_member_hides_a_name_of_its_public_import_of_all_members() {
    let mut project = bare_project();
    let shadow = FileRole::Module {
        names: vec!["shadow".to_string()],
    };
    project.add(
        "modules/shadow.av.sql",
        shadow,
        "MODULE shadow;\nIMPORT PUBLIC MODULE weather.*;\nCREATE PUBLIC FUNCTION warm(t FLOAT64) AS (t > 30.0);\n",
    );
    project.add(
        TYPING,
        FileRole::Chart,
        "IMPORT MODULE shadow;\nFROM UNNEST([1.0]) AS t\n|> WHERE shadow.warm(t)\n|> WHERE shadow.\n",
    );
    let link = project
        .definition(TYPING, at(&project, TYPING, "shadow.warm", 0, 8))
        .unwrap();
    assert_eq!(link.path, "modules/shadow.av.sql");
    let offset = at(&project, TYPING, "shadow.\n", 0, "shadow.".len());
    let labels: Vec<String> = (project.completions(TYPING, offset).items.into_iter())
        .map(|item| item.label)
        .collect();
    assert_eq!(labels, ["freezing", "cold", "warm"]);
}

const CONTROLS: &str = "modules/controls.av.sql";
const COUNTERS: &str = "charts/counters.av.sql";

const CONTROLS_TEXT: &str = "MODULE controls;

-- A button that counts its clicks.
CREATE PUBLIC COMPONENT counter(
    OUT clicks STREAM (delta INT64) DEFAULT NULL,
    color STRING DEFAULT 'steelblue' NOT AGGREGATE,
)
OPTIONS (description = 'Counts the clicks of a button')
BEGIN
    INSERT INTO clicks
    FROM STREAM_NEW(avenger.events)
    |> WHERE event.type = 'click' AND event.mark_id = 'button'
    |> SELECT 1 AS delta;
    FROM one_row
    |> AGGREGATE mark_rect(x => value(0), x2 => value(1), y => value(0), y2 => value(1), fill => value(color), id => 'button') AS chart;
END;
";

const COUNTERS_TEXT: &str = "CREATE STREAM clicks (delta INT64);
CREATE STREAM more (delta INT64);
IMPORT MODULE controls AS c;
IMPORT MODULE controls.*;
FROM one_row
|> SELECT vconcat(c.counter(&clicks, id => 'first'), counter(&more, color => 'red', id => 'second')) AS chart
";

/// The project of `project`, with the module `controls` of a component and a script that calls
/// it by a qualified name and by a bare name.
fn component_project() -> Project {
    let mut project = project();
    let controls = FileRole::Module {
        names: vec!["controls".to_string()],
    };
    project.add(CONTROLS, controls, CONTROLS_TEXT);
    project.add(COUNTERS, FileRole::Chart, COUNTERS_TEXT);
    project
}

#[test]
fn the_component_of_a_module_takes_definition_hover_signature_help_completion_references_and_rename(
) {
    let project = component_project();
    for path in [CONTROLS, COUNTERS] {
        let errors: Vec<String> = (project.diagnostics(path).into_iter())
            .filter(|diagnostic| diagnostic.severity == Severity::Error)
            .map(|diagnostic| diagnostic.message)
            .collect();
        assert!(errors.is_empty(), "{path}: {errors:?}");
    }
    let name = range(&project, CONTROLS, "counter", 0);
    // A qualified name and a bare name go to the component's name in its module.
    for (needle, delta) in [("c.counter", 2), ("counter(&more", 1)] {
        let link = (project.definition(COUNTERS, at(&project, COUNTERS, needle, 0, delta)))
            .unwrap_or_else(|| panic!("{needle}"));
        assert_eq!(
            (link.path.as_str(), link.target),
            (CONTROLS, name),
            "{needle}"
        );
    }
    let hover = project
        .hover(COUNTERS, at(&project, COUNTERS, "c.counter", 0, 3))
        .unwrap();
    for part in [
        "c.counter([&clicks: STREAM (delta INT64) DEFAULT NULL]",
        "Counts the clicks of a button",
        "A button that counts its clicks.",
    ] {
        assert!(hover.markdown.contains(part), "{part}: {}", hover.markdown);
    }
    let help = project
        .signature_help(COUNTERS, at(&project, COUNTERS, "red'", 0, 0))
        .unwrap();
    let signature = &help.signatures[0];
    assert_eq!(
        signature.label,
        "counter([&clicks: STREAM (delta INT64) DEFAULT NULL][, color: STRING NOT AGGREGATE DEFAULT 'steelblue'][, id => STRING][, classes => ARRAY<STRING>][, orient => STRING]) -> CHART"
    );
    let parameter = &signature.parameters[signature.active_parameter.unwrap()];
    assert!(signature.label[parameter.range.clone()].starts_with("color: STRING"));
    // The references from the module: its name and each call.
    let references: Vec<(String, TextRange)> = (project
        .references(CONTROLS, name.start() + Offset::from(1))
        .into_iter())
    .map(|reference| (reference.path, reference.range))
    .collect();
    assert!(
        references.contains(&(
            COUNTERS.to_string(),
            range(&project, COUNTERS, "counter", 0)
        )) && references.contains(&(
            COUNTERS.to_string(),
            range(&project, COUNTERS, "counter", 1)
        )),
        "{references:?}"
    );
    let edits = project
        .rename(COUNTERS, at(&project, COUNTERS, "c.counter", 0, 3), "tally")
        .unwrap();
    assert!(
        edits.contains_key(CONTROLS) && edits.contains_key(COUNTERS),
        "{edits:?}"
    );
}

#[test]
fn a_qualifier_completes_the_component_of_its_module_and_a_call_its_parameters() {
    let mut project = component_project();
    let typing = "DECLARE clicks INT64;\nIMPORT MODULE controls AS c;\nFROM one_row\n|> SELECT c.counter(&clicks, ) AS chart\n|> SELECT c.\n";
    project.add(TYPING, FileRole::Chart, typing);
    let offset = at(&project, TYPING, "c.\n", 0, "c.".len());
    let items: Vec<(String, CompletionKind, Option<String>)> =
        (project.completions(TYPING, offset).items.into_iter())
            .map(|item| (item.label, item.kind, item.detail))
            .collect();
    assert_eq!(
        items,
        [(
            "counter".to_string(),
            CompletionKind::Function(FunctionRole::Component),
            Some("counter(OUT &clicks STREAM (delta INT64), color STRING)".to_string())
        )]
    );
    let needle = "c.counter(&clicks, ";
    let offset = at(&project, TYPING, needle, 0, needle.len());
    let parameters: Vec<String> = (project.completions(TYPING, offset).items.into_iter())
        .filter(|item| item.kind == CompletionKind::Parameter)
        .map(|item| item.label)
        .collect();
    for name in ["color", "id", "classes", "orient"] {
        assert!(parameters.iter().any(|s| s == name), "{parameters:?}");
    }
}

#[test]
fn a_bare_name_of_an_imported_component_completes_where_its_call_can_stand() {
    let mut project = component_project();
    let strips = FileRole::Module {
        names: vec!["strips".to_string()],
    };
    let strips_text = "MODULE strips;\n\
                       CREATE PUBLIC COMPONENT strip(v FLOAT64) BEGIN\n\
                       FROM GROUP ROWS |> AGGREGATE mark_tick(x => v) AS chart;\n\
                       END;\n";
    project.add("modules/strips.av.sql", strips, strips_text);
    // The components that complete after `before` in a pipe operator of a script that imports
    // both modules.
    let mut components = |before: &str| {
        let typing = format!(
            "IMPORT MODULE controls.*;\nIMPORT MODULE strips.*;\nFROM penguins\n|> {before} AS chart\n"
        );
        project.add(TYPING, FileRole::Chart, &typing);
        let offset = at(&project, TYPING, before, 0, before.len());
        let mut labels: Vec<(String, Option<String>)> =
            (project.completions(TYPING, offset).items.into_iter())
                .filter(|item| item.kind == CompletionKind::Function(FunctionRole::Component))
                .map(|item| (item.label, item.detail))
                .collect();
        labels.sort();
        labels
    };
    let counter = (
        "counter".to_string(),
        Some("counter(OUT &clicks STREAM (delta INT64), color STRING)".to_string()),
    );
    let strip = ("strip".to_string(), Some("strip(v FLOAT64)".to_string()));
    // A component with a row parameter completes only where an aggregate stands.
    assert_eq!(components("AGGREGATE "), [counter.clone(), strip]);
    assert_eq!(components("SELECT "), [counter]);
}

#[test]
fn qualifier_completion_filters_tools_and_components_in_host_arrays() {
    let mut project = project();
    let mixed = FileRole::Module {
        names: vec!["mixed".to_string()],
    };
    let mixed_text = "MODULE mixed;\n\
                      CREATE PUBLIC FUNCTION helper() AS (1);\n\
                      CREATE PUBLIC COMPONENT panel() BEGIN FROM one_row |> AGGREGATE mark_text(text => 'x') AS chart; END;\n\
                      CREATE PUBLIC TOOL crosshair() BEGIN FROM one_row |> AGGREGATE mark_rule(x => value(0)) AS chart; END;\n";
    project.add("modules/mixed.av.sql", mixed, mixed_text);

    let mut members_at = |query: &str, needle: &str| {
        let script = format!("IMPORT MODULE mixed AS m;\n{query}");
        project.add(TYPING, FileRole::Chart, &script);
        let offset = at(&project, TYPING, needle, 0, needle.len());
        let mut labels: Vec<String> = (project.completions(TYPING, offset).items.into_iter())
            .map(|item| item.label)
            .collect();
        labels.sort();
        labels
    };
    // Inside `tools => [m.‸]`, only tools complete.
    assert_eq!(
        members_at(
            "FROM one_row |> AGGREGATE mark_rect(x => value(0), x2 => value(1), y => value(0), y2 => value(1), tools => [m.]) AS chart",
            "tools => [m."
        ),
        ["crosshair"]
    );
    // Inside `controls => [m.‸]`, only components complete.
    assert_eq!(
        members_at(
            "FROM one_row |> AGGREGATE mark_rect(x => value(0), x2 => value(1), y => value(0), y2 => value(1), controls => [m.]) AS chart",
            "controls => [m."
        ),
        ["panel"]
    );
    // Outside `tools => [...]`, tools do not complete on `m.‸`.
    assert_eq!(
        members_at("FROM one_row |> SELECT m. AS chart", "SELECT m."),
        ["helper", "panel"]
    );
}

#[test]
fn standard_tools_and_controls_import_completion_hover_and_signature() {
    let mut project = project();

    // `IMPORT MODULE avenger.tools.‸` lists both Rust built-in tools and SQL `crosshair` plus `*`.
    let import_tools = "IMPORT MODULE avenger.tools.\n";
    project.add(TYPING, FileRole::Chart, import_tools);
    let offset = at(
        &project,
        TYPING,
        "avenger.tools.",
        0,
        "avenger.tools.".len(),
    );
    let mut labels: Vec<String> = (project.completions(TYPING, offset).items.into_iter())
        .map(|item| item.label)
        .collect();
    labels.sort();
    assert_eq!(labels, ["*", "crosshair", "navigate", "select", "tooltip"]);

    // `IMPORT MODULE avenger.controls.‸` lists both Rust built-in widgets and SQL components plus `*`.
    let import_controls = "IMPORT MODULE avenger.controls.\n";
    project.add(TYPING, FileRole::Chart, import_controls);
    let offset = at(
        &project,
        TYPING,
        "avenger.controls.",
        0,
        "avenger.controls.".len(),
    );
    let mut labels: Vec<String> = (project.completions(TYPING, offset).items.into_iter())
        .map(|item| item.label)
        .collect();
    labels.sort();
    assert_eq!(
        labels,
        [
            "*",
            "button",
            "checkbox",
            "checkboxes",
            "color_picker",
            "dropdown",
            "fps",
            "listbox",
            "playback",
            "radio",
            "range_slider",
            "slider",
            "text_input"
        ]
    );

    // Qualified `tools.‸` inside `tools => [...]` and `controls.‸` inside `controls => [...]`.
    let qualified_tools = "IMPORT MODULE avenger.tools;\n\
        FROM penguins |> AGGREGATE mark_symbol(x => bill_length_mm, y => body_mass_g, tools => [tools.]) AS chart\n";
    project.add(TYPING, FileRole::Chart, qualified_tools);
    let offset = at(
        &project,
        TYPING,
        "tools => [tools.",
        0,
        "tools => [tools.".len(),
    );
    let mut labels: Vec<String> = (project.completions(TYPING, offset).items.into_iter())
        .map(|item| item.label)
        .collect();
    labels.sort();
    assert_eq!(labels, ["crosshair", "navigate", "select", "tooltip"]);

    let qualified_controls = "IMPORT MODULE avenger.controls;\n\
        FROM penguins |> AGGREGATE mark_symbol(x => bill_length_mm, y => body_mass_g, controls => [controls.]) AS chart\n";
    project.add(TYPING, FileRole::Chart, qualified_controls);
    let offset = at(
        &project,
        TYPING,
        "controls => [controls.",
        0,
        "controls => [controls.".len(),
    );
    let mut labels: Vec<String> = (project.completions(TYPING, offset).items.into_iter())
        .map(|item| item.label)
        .collect();
    labels.sort();
    assert_eq!(
        labels,
        [
            "button",
            "checkbox",
            "checkboxes",
            "color_picker",
            "dropdown",
            "fps",
            "listbox",
            "playback",
            "radio",
            "range_slider",
            "slider",
            "text_input"
        ]
    );

    // Hover and signature help on qualified `controls.slider(...)` and `tools.tooltip(...)`.
    let script = "DECLARE v FLOAT64 DEFAULT 1.5 WITH STREAM;\n\
        IMPORT MODULE avenger.tools;\n\
        IMPORT MODULE avenger.controls;\n\
        FROM one_row |> SELECT 1.0 AS a, 2.0 AS b |> AGGREGATE vconcat(\n\
            mark_symbol(x => a, y => b, tools => [tools.tooltip(nearest => TRUE)]),\n\
            controls.slider(v, &v, b),\n\
        ) AS chart\n";
    project.add(TYPING, FileRole::Chart, script);
    assert!(
        project.diagnostics(TYPING).is_empty(),
        "{:?}",
        project.diagnostics(TYPING)
    );
    let tip_hover = project
        .hover(
            TYPING,
            at(&project, TYPING, "tools.tooltip", 0, "tools.tool".len()),
        )
        .expect("hover on tools.tooltip");
    assert!(
        tip_hover.markdown.contains("tooltip"),
        "{}",
        tip_hover.markdown
    );
    let slider_hover = project
        .hover(
            TYPING,
            at(&project, TYPING, "controls.slider", 0, "controls.sli".len()),
        )
        .expect("hover on controls.slider");
    assert!(
        slider_hover.markdown.contains("slider"),
        "{}",
        slider_hover.markdown
    );
    let slider_sig = project
        .signature_help(
            TYPING,
            at(
                &project,
                TYPING,
                "controls.slider(v, &v, ",
                0,
                "controls.slider(v, &v, ".len(),
            ),
        )
        .expect("signature help on controls.slider");
    assert!(
        slider_sig.signatures[slider_sig.active_signature]
            .label
            .starts_with("controls.slider("),
        "{:?}",
        slider_sig.signatures
    );
}

#[test]
fn a_nested_module_view_has_a_definition_and_hover_through_an_alias() {
    let mut p = project();
    let module = "modules/items.av.sql";
    p.add(
        module,
        FileRole::Module {
            names: vec!["items".into()],
        },
        "MODULE items;
        CREATE PUBLIC SCHEMA catalog;
        CREATE PUBLIC VIEW catalog.listing AS FROM UNNEST([1]) AS x |> SELECT x;
        CREATE PUBLIC VIEW `catalog.listing` AS FROM one_row;
        CREATE PUBLIC VIEW follow AS FROM catalog.listing;",
    );
    p.add(
        TYPING,
        FileRole::Chart,
        "IMPORT MODULE items AS i; FROM i.catalog.listing; FROM i.`catalog.listing`",
    );
    let offset = at(&p, TYPING, "listing", 0, 1);
    let link = p.definition(TYPING, offset).unwrap();
    assert_eq!(link.path, module);
    assert_eq!(link.target, range(&p, module, "listing", 0));
    let quoted = at(&p, TYPING, "listing", 1, 1);
    assert_eq!(
        p.definition(TYPING, quoted).unwrap().target,
        range(&p, module, "`catalog.listing`", 0)
    );
    let edits = p.rename(TYPING, offset, "renamed").unwrap();
    assert_eq!(edits[module].len(), 2);
    assert_eq!(edits[TYPING].len(), 1);
    assert_eq!(edits[TYPING][0].range, range(&p, TYPING, "listing", 0));
    assert!(p
        .hover(TYPING, offset)
        .unwrap()
        .markdown
        .contains("listing"));
}

#[test]
fn stylesheet_paths_complete_and_link_from_the_styles_root() {
    let mut p = project().with_styles("theme", &["theme/night.css".into(), "outside.css".into()]);
    p.add(
        TYPING,
        FileRole::Chart,
        "IMPORT STYLESHEET 'night.css'; FROM one_row",
    );
    let offset = at(&p, TYPING, "night.css", 0, 2);
    let list = p.completions(TYPING, offset);
    assert_eq!(list.items.len(), 1);
    assert_eq!(list.items[0].insert, "night.css");
    assert_eq!(
        p.definition(TYPING, offset).unwrap().path,
        "theme/night.css"
    );
    p.add(
        TYPING,
        FileRole::Chart,
        "IMPORT STYLESHEET 'outside.css'; FROM one_row",
    );
    assert!(p
        .diagnostics(TYPING)
        .iter()
        .any(|d| d.message.contains("Stylesheet not found")));
}

#[test]
fn imported_signatures_use_visible_type_names() {
    let sql = "IMPORT MODULE weather AS w; FROM UNNEST([1]) AS t |> SELECT w.wrap(t)";
    let module = "MODULE weather; CREATE PUBLIC TYPE Point AS STRUCT<x INT64>; CREATE PRIVATE TYPE Count AS INT64; CREATE PUBLIC FUNCTION wrap(n Count) RETURNS /* public */ Point AS (STRUCT(n AS x));";
    let p = Project::new(
        Arc::new(MemoryCatalog::new()),
        Arc::new(Library::new()),
        Options::default(),
    )
    .with_files([
        (
            MODULE,
            FileRole::Module {
                names: vec!["weather".into()],
            },
            module,
        ),
        (PLAIN, FileRole::Chart, sql),
    ]);
    let label = "w.wrap(n: INT64) -> w.Point";
    let help = p
        .signature_help(PLAIN, at(&p, PLAIN, "wrap(t", 0, 5))
        .unwrap();
    assert_eq!(help.signatures[0].label, label);
    let hover = p.hover(PLAIN, at(&p, PLAIN, "wrap(t", 0, 2)).unwrap();
    assert!(hover.markdown.contains(label), "{hover:?}");
}

#[test]
fn imported_types_complete_only_on_the_type_side_of_a_test() {
    let mut project = project();
    let module = "MODULE weather; CREATE PUBLIC TYPE Point AS STRUCT<x INT64>;";
    for (import, expr, expected) in [
        ("weather.*", "", false),
        ("weather.*", "T IS ", true),
        ("weather", "v IS weather.", false),
        ("weather", "T IS weather.", true),
    ] {
        let sql = format!("IMPORT MODULE {import}; CREATE FUNCTION f<T>(v T) AS ({expr})");
        project.set_texts([(MODULE, module), (PLAIN, sql.as_str())]);
        let at = Offset::from((sql.len() - 1) as u32);
        let items = project.completions(PLAIN, at).items;
        assert_eq!(items.iter().any(|i| i.label == "Point"), expected, "{sql}");
    }
}

#[test]
fn nested_imported_aliases_preserve_arguments_and_hide_private_names() {
    let sql = "IMPORT MODULE weather AS w; FROM one_row |> SELECT w.wrap(1, NULL)";
    let module = "MODULE weather;
        CREATE PUBLIC TYPE Boxed<T> AS STRUCT<v T>;
        CREATE PRIVATE TYPE Hidden<T> AS STRUCT<inner_v T>;
        CREATE PUBLIC FUNCTION wrap(`année` INT64, v Boxed<Hidden<Boxed<INT64>>>) RETURNS Boxed<INT64> AS (v.v.inner_v);";
    let p = Project::new(
        Arc::new(MemoryCatalog::new()),
        Arc::new(Library::new()),
        Options::default(),
    )
    .with_files([
        (
            MODULE,
            FileRole::Module {
                names: vec!["weather".into()],
            },
            module,
        ),
        (PLAIN, FileRole::Chart, sql),
    ]);
    let help = p
        .signature_help(PLAIN, at(&p, PLAIN, "wrap(1, NULL", 0, 10))
        .unwrap();
    assert_eq!(
        help.signatures[0].label,
        "w.wrap(année: INT64, v: w.Boxed<STRUCT<inner_v STRUCT<v INT64>>>) -> w.Boxed<INT64>"
    );
    assert_eq!(help.signatures[0].active_parameter, Some(1));
}

#[test]
fn imported_alias_details_use_public_types_and_declared_parameter_case() {
    let mut p = project();
    let module = "MODULE weather;
        CREATE PRIVATE TYPE Coord AS FLOAT64;
        CREATE PRIVATE TYPE RawPair<T> AS STRUCT<x T, y T>;
        CREATE PUBLIC TYPE Point<Item = Coord> AS RawPair<Item>;
        CREATE PUBLIC FUNCTION first<Item>(v RawPair<Item>) RETURNS Item AS (v.x);";
    let sql = "IMPORT MODULE weather AS w; DECLARE p w.Point; FROM one_row |> SELECT w.first(p)";
    p.set_texts([(MODULE, module), (PLAIN, sql)]);
    let items = p.completions(PLAIN, at(&p, PLAIN, "w.Point", 0, 2)).items;
    let point = items.iter().find(|i| i.label == "Point").unwrap();
    assert_eq!(
        point.detail.as_deref(),
        Some("TYPE Point<Item = FLOAT64> AS STRUCT<x Item, y Item>")
    );
    let help = p
        .signature_help(PLAIN, at(&p, PLAIN, "first(p", 0, 6))
        .unwrap();
    assert_eq!(
        help.signatures[0].label,
        "w.first(v: STRUCT<x Item, y Item>) -> Item where Item: ANY"
    );
}

#[test]
fn imported_choice_controls_complete_in_aggregates_and_hosted_controls() {
    let mut project = project();
    let options = &["domain", "sort", "clear_label", "title", "id"][..];
    for (prefix, suffix, names) in [
        (
            "AGGREGATE ",
            " AS chart",
            &["radio", "checkboxes", "slider", "range_slider"][..],
        ),
        (
            "AGGREGATE mark_symbol(x => body_mass_g, controls => [",
            "]) AS chart",
            &["radio", "checkboxes", "slider", "range_slider"][..],
        ),
        ("AGGREGATE radio(&pick, ", ") AS chart", options),
        (
            "AGGREGATE slider(&bins, ",
            ") AS chart",
            &["domain", "step", "title", "readout", "id"][..],
        ),
        (
            "AGGREGATE range_slider(&span, ",
            ") AS chart",
            &["domain", "step", "title", "readout", "id"][..],
        ),
        (
            "AGGREGATE checkboxes(&picks, ",
            ") AS chart",
            &["domain", "sort", "title", "id"][..],
        ),
    ] {
        let text = format!(
            "IMPORT MODULE avenger.controls.*; DECLARE pick STRING; DECLARE picks ARRAY<STRING>; DECLARE bins INT64; DECLARE span STRUCT<low INT64, high INT64>; FROM penguins |> {prefix}{suffix}"
        );
        project.add(TYPING, FileRole::Chart, &text);
        let cursor = at(&project, TYPING, prefix, 0, prefix.len());
        let items = project.completions(TYPING, cursor).items;
        if prefix.contains("slider(") {
            assert!(!items.iter().any(|item| item.label == "nice"));
        }
        for name in names {
            assert!(
                items.iter().any(|item| item.label == *name),
                "{prefix} lacks {name}: {:?}",
                items.iter().map(|i| &i.label).collect::<Vec<_>>()
            );
        }
    }
}

#[test]
fn dual_mode_controls_complete_in_select_without_row_parameters() {
    let mut project = project();
    // Dual-mode imported controls complete in SELECT; required-row local components stay hidden.
    let select_body = "IMPORT MODULE avenger.controls.*;\n\
        CREATE COMPONENT fitted(col INT64) BEGIN FROM GROUP ROWS |> AGGREGATE mark_symbol(x => col) AS chart; END;\n\
        CREATE FUNCTION adder(x INT64, y INT64) AS (x + y);\n\
        DECLARE n INT64 DEFAULT 5 WITH STREAM;\n\
        FROM one_row |> SELECT ";
    project.add(TYPING, FileRole::Chart, select_body);
    let cursor = at(&project, TYPING, "SELECT ", 0, "SELECT ".len());
    let items = project.completions(TYPING, cursor).items;
    assert!(items.iter().any(|i| i.label == "slider"), "{items:?}");
    assert!(items.iter().any(|i| i.label == "range_slider"), "{items:?}");
    assert!(!items.iter().any(|i| i.label == "fitted"), "{items:?}");

    // Named-argument completion in SELECT omits row parameters like `col`.
    let select_args = "IMPORT MODULE avenger.controls.*;\n\
        DECLARE n INT64 DEFAULT 5 WITH STREAM;\n\
        FROM one_row |> SELECT slider(n, &n, ) AS chart";
    project.add(TYPING, FileRole::Chart, select_args);
    let cursor = at(
        &project,
        TYPING,
        "slider(n, &n, ",
        0,
        "slider(n, &n, ".len(),
    );
    let items = project.completions(TYPING, cursor).items;
    for expected in ["domain", "step", "title", "readout"] {
        assert!(
            items.iter().any(|i| i.label == expected),
            "SELECT slider args lack {expected}: {:?}",
            items.iter().map(|i| &i.label).collect::<Vec<_>>()
        );
    }
    assert!(
        !items.iter().any(|i| i.label == "col"),
        "SELECT slider args should omit col: {:?}",
        items.iter().map(|i| &i.label).collect::<Vec<_>>()
    );

    // AGGREGATE still offers `col`.
    let agg_args = "IMPORT MODULE avenger.controls.*;\n\
        DECLARE n INT64 DEFAULT 5 WITH STREAM;\n\
        FROM penguins |> AGGREGATE slider(n, &n, ) AS chart";
    project.add(TYPING, FileRole::Chart, agg_args);
    let cursor = at(
        &project,
        TYPING,
        "slider(n, &n, ",
        0,
        "slider(n, &n, ".len(),
    );
    let items = project.completions(TYPING, cursor).items;
    assert!(
        items.iter().any(|i| i.label == "col"),
        "AGGREGATE slider args should include col: {:?}",
        items.iter().map(|i| &i.label).collect::<Vec<_>>()
    );

    // Scalar SQL functions still offer their parameter names in SELECT.
    let fn_args = "CREATE FUNCTION adder(x INT64, y INT64) AS (x + y);\n\
        FROM one_row |> SELECT adder()";
    project.add(TYPING, FileRole::Chart, fn_args);
    let cursor = at(&project, TYPING, "adder(", 1, "adder(".len());
    let items = project.completions(TYPING, cursor).items;
    for expected in ["x", "y"] {
        assert!(
            items.iter().any(|i| i.label == expected),
            "SELECT adder args lack {expected}: {:?}",
            items.iter().map(|i| &i.label).collect::<Vec<_>>()
        );
    }

    // Bare SELECT (without FROM one_row |>) also completes dual-mode controls and layout.
    let bare = "IMPORT MODULE avenger.controls.*;\nDECLARE n INT64 DEFAULT 5 WITH STREAM;\nSELECT ";
    project.add(TYPING, FileRole::Chart, bare);
    let cursor = at(&project, TYPING, "SELECT ", 0, "SELECT ".len());
    let items = project.completions(TYPING, cursor).items;
    for expected in ["slider", "range_slider", "checkbox", "layout"] {
        assert!(
            items.iter().any(|i| i.label == expected),
            "bare SELECT lacks {expected}: {:?}",
            items.iter().map(|i| &i.label).collect::<Vec<_>>()
        );
    }
}

#[test]
fn imported_checkbox_completes_component_options_and_plain_label() {
    let mut project = project();
    let text = "IMPORT MODULE avenger.controls.*;
        DECLARE flag BOOL; FROM one_row |> SELECT checkbox(&flag, ) AS chart";
    project.add(TYPING, FileRole::Chart, text);
    let call = "checkbox(&flag, ";
    let cursor = at(&project, TYPING, call, 0, call.len());
    let options = project
        .completions(TYPING, cursor)
        .items
        .into_iter()
        .filter(|item| item.kind == CompletionKind::Parameter)
        .map(|item| item.label)
        .collect::<Vec<_>>();
    for name in ["label", "id", "classes", "orient"] {
        assert!(options.iter().any(|s| s == name), "{options:?}");
    }
    assert!(!options.iter().any(|s| s == "title" || s == "width"));
}

#[test]
fn imported_color_picker_completes_editor_options_and_shows_the_target_type() {
    let mut project = project();
    let text = "IMPORT MODULE avenger.controls.color_picker;
        DECLARE ink STRING WITH STREAM;
        FROM one_row |> SELECT color_picker(ink, &ink, ) AS chart";
    project.add(TYPING, FileRole::Chart, text);
    let call = "color_picker(ink, &ink, ";
    let cursor = at(&project, TYPING, call, 0, call.len());
    let options = project.completions(TYPING, cursor).items;
    for name in [
        "palette",
        "title",
        "allow_custom",
        "alpha",
        "clear_label",
        "disabled",
    ] {
        assert!(
            options
                .iter()
                .any(|item| item.kind == CompletionKind::Parameter && item.label == name),
            "{name}"
        );
    }
    let help = project.signature_help(TYPING, cursor).unwrap();
    let signature = &help.signatures[help.active_signature].label;
    assert!(
        signature.contains("STRING") && signature.contains("on_change"),
        "{signature}"
    );
}
