//! Project imports and changes to the files that supply them.
use avenger_sql::{analysis::Options, catalog::MemoryCatalog, library::Library};
use avenger_sql_language::{Diagnostic, FileRole, Offset, Project, Severity, Source};
use datafusion::arrow::datatypes::DataType;
use std::sync::Arc;

fn modules() -> Project {
    Project::new(Arc::new(MemoryCatalog::new()),Arc::new(Library::new()),Options::default())
   .with_modules_root("modules").with_files([
    ("modules/src.av.sql",FileRole::Module{names:vec!["src".into()]}, "MODULE src; CREATE PRIVATE TABLE raw AS FROM one_row |> SELECT 1 AS n; CREATE PUBLIC VIEW totals AS FROM raw;"),
    ("modules/report.av.sql",FileRole::Module{names:vec!["report".into()]}, "MODULE report; IMPORT MODULE src; CREATE PUBLIC VIEW summary AS FROM src.totals;"),
    ("test.av.sql",FileRole::Chart,"IMPORT MODULE report; FROM report.summary |> SELECT n"),
    ("other.av.sql",FileRole::Chart,"FROM one_row")
   ])
}

#[test]
fn private_tables_with_the_same_name_keep_their_own_columns() {
    let mut project = modules();
    let other = "MODULE other; CREATE PRIVATE TABLE raw AS FROM one_row |> SELECT 2 AS x;
                 CREATE PUBLIC VIEW result AS FROM raw |> SELECT x;";
    project.add(
        "modules/other.av.sql",
        FileRole::Module {
            names: vec!["other".into()],
        },
        other,
    );
    let src = "modules/src.av.sql";
    let text = project
        .document(src)
        .unwrap()
        .text()
        .replace("FROM raw;", "FROM raw |> SELECT n;");
    for column in ["x", "y"] {
        project.set_texts([
            (src, text.clone()),
            ("modules/other.av.sql", other.replace('x', column)),
        ]);
        for file in [src, "modules/other.av.sql"] {
            assert_eq!(project.diagnostics(file), [], "{file}");
        }
    }
}

#[test]
fn a_module_edit_reaches_direct_and_transitive_importers() {
    let mut p = modules();
    for file in p.files() {
        assert_eq!(p.diagnostics(file), [], "{file}");
    }
    let src = "modules/src.av.sql";
    let text = p.document(src).unwrap().text().to_string();
    let affected = p.set_texts([(src, text.replace("AS n", "AS other"))]);
    assert_eq!(
        affected.into_iter().collect::<Vec<_>>(),
        ["modules/report.av.sql", src, "test.av.sql"]
    );
    assert!(!p.diagnostics("test.av.sql").is_empty());
    p.remove(src);
    assert!(!p.diagnostics("modules/report.av.sql").is_empty());
    p.add(
        src,
        FileRole::Module {
            names: vec!["src".into()],
        },
        text,
    );
    assert!(p.diagnostics("test.av.sql").is_empty());
}

#[test]
fn missing_import_offers_a_unique_export_and_never_a_private_table() {
    let mut p = modules();
    let path = "other.av.sql";
    p.set_texts([(path, "FROM raw")]);
    assert!(p.diagnostics(path)[0].fixes.is_empty());
    p.set_texts([(path, "FROM totals")]);
    let fixes = fixed("FROM totals", &p.diagnostics(path)[0]);
    let text = fixes
        .into_iter()
        .find(|(name, _)| name == "Import src.totals")
        .unwrap()
        .1;
    p.set_texts([(path, text)]);
    assert_eq!(p.diagnostics(path), []);
    p.add(
        "modules/second.av.sql",
        FileRole::Module {
            names: vec!["second".into()],
        },
        "MODULE second; CREATE PUBLIC VIEW totals AS FROM one_row;",
    );
    p.set_texts([(path, "FROM totals")]);
    let err = &p.diagnostics(path)[0];
    assert!(err.fixes.is_empty());
    assert!(err
        .help
        .as_ref()
        .is_some_and(|s| s.contains("second.totals") && s.contains("src.totals")));
}

#[test]
fn a_missing_import_can_reach_a_renamed_public_table() {
    let mut p = modules();
    let path = "other.av.sql";
    p.set_texts([(
        "modules/report.av.sql",
        "MODULE report; IMPORT PUBLIC MODULE src.totals AS counts;",
    )]);
    for hidden in ["FROM report.raw", "FROM report.totals"] {
        p.set_texts([(path, hidden)]);
        assert!(p.diagnostics(path)[0].fixes.is_empty());
    }
    let query = "FROM report.counts";
    p.set_texts([(path, query)]);
    let fixes = fixed(query, &p.diagnostics(path)[0]);
    assert_eq!(fixes.len(), 1);
    p.set_texts([(path, fixes[0].1.as_str())]);
    assert_eq!(p.diagnostics(path), []);
}

#[test]
fn an_imported_table_links_and_renames_across_files() {
    let p = modules();
    let pos = Offset::from(36);
    let path = "test.av.sql";
    assert_eq!(
        p.definition(path, pos).unwrap().path,
        "modules/report.av.sql"
    );
    assert!(p.references(path, pos).iter().any(|r| r.path == path));
    let edits = p.rename(path, pos, "again").unwrap();
    assert_eq!(edits.len(), 2);
}
#[test]
fn a_module_that_imports_a_module_follows_its_changes() {
    let mut project = Project::new(
        Arc::new(MemoryCatalog::new()),
        Arc::new(Library::new()),
        Options::default(),
    );
    let module = |name: &str| FileRole::Module {
        names: vec![name.to_string()],
    };
    project.add(
        "modules/util.av.sql",
        module("util"),
        "MODULE util;\nCREATE PUBLIC CONSTANT ten = 10;",
    );
    project.add(
        "modules/wrapper.av.sql",
        module("wrapper"),
        "MODULE wrapper;\nIMPORT MODULE util;\nCREATE PUBLIC CONSTANT twenty = util.ten * 2;",
    );
    let ty = |project: &Project| {
        let document = project.document("modules/wrapper.av.sql").unwrap();
        document.module_analysis().unwrap().members[0]
            .ty
            .as_ref()
            .map(|f| f.data_type().clone())
    };
    assert_eq!(ty(&project), Some(DataType::Int64));
    project.add(
        "modules/util.av.sql",
        module("util"),
        "MODULE util;\nCREATE PUBLIC CONSTANT ten = 10.5;",
    );
    assert_eq!(ty(&project), Some(DataType::Float64));
}

/// The texts of `text` after each fix of `diagnostic`, by the fix's label.
fn fixed(text: &str, diagnostic: &Diagnostic) -> Vec<(String, String)> {
    (diagnostic.fixes.iter())
        .map(|fix| {
            let mut fixed = text.to_string();
            let mut edits = fix.edits.clone();
            edits.sort_by_key(|edit| std::cmp::Reverse(edit.range.start()));
            for edit in edits {
                fixed.replace_range(
                    std::ops::Range::<usize>::from(edit.range),
                    &edit.replacement,
                );
            }
            (fix.label.clone(), fixed)
        })
        .collect()
}

#[test]
fn a_module_s_statement_names_the_path_of_its_file() {
    const SALES: &str = "modules/shop/sales.av.sql";
    const BODY: &str = "CREATE PUBLIC CONSTANT one = 1;";
    let sales = || FileRole::Module {
        names: vec!["shop".to_string(), "sales".to_string()],
    };
    let project = |text: &str| {
        Project::new(
            Arc::new(MemoryCatalog::new()),
            Arc::new(Library::new()),
            Options::default(),
        )
        .with_modules_root("modules")
        .with_files([(SALES, sales(), text.to_string())])
    };
    // The statement names the module of the file's path, without regard to case.
    for text in ["MODULE shop.sales;\n", "module Shop.`SALES`;\n"] {
        let text = format!("{text}{BODY}");
        let found = project(&text).diagnostics(SALES);
        assert!(found.is_empty(), "{text}: {found:?}");
    }
    // A statement that names another module is an error at its path, which names the file of
    // that module, with a fix that writes the name of the file's path.
    let text = format!("-- The sales.\nMODULE shop.sale OPTIONS (description = 'Sales');\n{BODY}");
    let found = project(&text).diagnostics(SALES);
    let [diagnostic] = found.as_slice() else {
        panic!("{found:?}");
    };
    assert_eq!(
        &text[std::ops::Range::<usize>::from(diagnostic.range)],
        "shop.sale"
    );
    assert_eq!(
        (diagnostic.source, diagnostic.severity),
        (Source::Project, Severity::Error)
    );
    assert_eq!(
        diagnostic.message,
        "The file 'modules/shop/sales.av.sql' is the module shop.sales, and its MODULE statement names shop.sale"
    );
    assert_eq!(
        diagnostic.help.as_deref(),
        Some("A module's name is the path of its file under the modules root: write `MODULE shop.sales;`, or move the file to 'modules/shop/sale.av.sql'")
    );
    let fixes = fixed(&text, diagnostic);
    assert_eq!(
        fixes,
        [(
            "Name the module shop.sales".to_string(),
            text.replace("shop.sale ", "shop.sales ")
        )]
    );
    assert!(project(&fixes[0].1).diagnostics(SALES).is_empty());
    // A module that starts with no statement has the fix that writes it, before its text.
    for text in [
        BODY.to_string(),
        String::new(),
        format!("-- The sales.\n{BODY}"),
    ] {
        let found = project(&text).diagnostics(SALES);
        let diagnostic = &found[0];
        assert_eq!(diagnostic.source, Source::Syntax, "{found:?}");
        assert!(
            diagnostic.message.starts_with("expected `MODULE`"),
            "{found:?}"
        );
        assert_eq!(
            diagnostic.help.as_deref(),
            Some("A file under the modules root is a module, which starts with its name, `MODULE shop.sales;`")
        );
        let fixes = fixed(&text, diagnostic);
        assert_eq!(
            fixes,
            [(
                "Start the module with MODULE shop.sales".to_string(),
                format!("MODULE shop.sales;\n{text}")
            )]
        );
        let found = project(&fixes[0].1).diagnostics(SALES);
        assert!(found.is_empty(), "{text}: {found:?}");
    }
    for text in ["MODULE", "module ;", "-- Sales\nMODULE ;"] {
        let found = project(text).diagnostics(SALES);
        assert!(!found.is_empty());
        assert!(
            found
                .iter()
                .flat_map(|diagnostic| &diagnostic.fixes)
                .all(|fix| !fix.label.starts_with("Start the module")),
            "{found:?}"
        );
    }
    // A name of the path that is not a plain name is quoted in the fix.
    const YEAR: &str = "modules/2024/group.av.sql";
    let year = FileRole::Module {
        names: vec!["2024".to_string(), "group".to_string()],
    };
    let project = Project::new(
        Arc::new(MemoryCatalog::new()),
        Arc::new(Library::new()),
        Options::default(),
    )
    .with_files([(YEAR, year, BODY)]);
    let found = project.diagnostics(YEAR);
    assert_eq!(
        fixed(BODY, &found[0]),
        [(
            "Start the module with MODULE `2024`.`group`".to_string(),
            format!("MODULE `2024`.`group`;\n{BODY}")
        )]
    );
}

#[test]
fn a_module_statement_in_a_script_names_the_file_of_its_module() {
    const CHART: &str = "charts/sales.av.sql";
    let text = "MODULE shop.sales;\nCREATE PUBLIC CONSTANT one = 1;";
    let project = Project::new(
        Arc::new(MemoryCatalog::new()),
        Arc::new(Library::new()),
        Options::default(),
    );
    let help = |project: Project, text: &str| {
        let project = project.with_files([(CHART, FileRole::Chart, text)]);
        let found = project.diagnostics(CHART);
        let diagnostic = (found.iter())
            .find(|diagnostic| diagnostic.message.contains("MODULE statement"))
            .unwrap_or_else(|| panic!("{found:?}"));
        assert_eq!(
            diagnostic.message,
            "a MODULE statement starts a module, not a script"
        );
        diagnostic.help.clone()
    };
    assert_eq!(
        help(project.with_modules_root("lib"), text).as_deref(),
        Some("In this project, the module shop.sales is the file 'lib/shop/sales.av.sql'")
    );
    // A host that gives no modules root has no file to name.
    let project = Project::new(
        Arc::new(MemoryCatalog::new()),
        Arc::new(Library::new()),
        Options::default(),
    );
    assert_eq!(help(project, text), None);
    for statement in ["MODULE avenger.shop;", "MODULE `../shop`;", "MODULE `a/b`;"] {
        let project = Project::new(
            Arc::new(MemoryCatalog::new()),
            Arc::new(Library::new()),
            Options::default(),
        );
        assert_eq!(help(project.with_modules_root("lib"), statement), None);
    }
}

#[test]
fn type_imports_keep_their_identity() {
    let module = "MODULE geo; CREATE PUBLIC TYPE Point AS STRUCT<x FLOAT64,y FLOAT64> OPTIONS(description='Coordinates'); CREATE PUBLIC FUNCTION point(v INT64) AS (v); CREATE PRIVATE TYPE Hidden AS STRING;";
    let sql = "IMPORT MODULE geo AS g; CREATE TYPE P AS g.Point; FROM one_row |> SELECT NEW P {x: 1, y: 2} AS v, g.point(2) AS n";
    let mut project = Project::new(
        Arc::new(MemoryCatalog::new()),
        Arc::new(Library::new()),
        Options::default(),
    )
    .with_modules_root("modules")
    .with_files([
        (
            "modules/geo.av.sql",
            FileRole::Module {
                names: vec!["geo".into()],
            },
            module,
        ),
        ("test.av.sql", FileRole::Chart, sql),
    ]);
    let path = "test.av.sql";
    assert_eq!(project.diagnostics(path), []);
    let at = |s: &str| Offset::from(sql.find(s).unwrap() as u32);
    let link = project.definition(path, at("Point")).unwrap();
    assert_eq!(&module[link.target], "Point");
    assert_eq!(
        &module[project.definition(path, at("point")).unwrap().target],
        "point"
    );
    let hover = project.hover(path, at("Point")).unwrap();
    assert!(hover.markdown.contains("Coordinates"), "{hover:?}");
    let items = project.completions(path, at("Point")).items;
    assert!(
        items.iter().any(|i| i.label == "Point")
            && !items
                .iter()
                .any(|i| i.label == "point" || i.label == "Hidden"),
        "{items:?}"
    );
    let qualifier = project.rename(path, at("g.Point"), "shapes").unwrap();
    assert_eq!(qualifier[path].len(), 3);
    let local = project.rename(path, at("P AS"), "Position").unwrap();
    assert_eq!(local[path].len(), 2);
    let edits = project.rename(path, at("Point"), "Vector").unwrap();
    assert_eq!(edits[path].len(), 1);
    assert_eq!(edits["modules/geo.av.sql"].len(), 1);
    let references = project.references(path, at("Point"));
    assert_eq!(references.len(), 2, "{references:?}");
    project.set_texts([(
        "modules/geo.av.sql",
        module.replace("y FLOAT64", "z STRING"),
    )]);
    assert!(project
        .diagnostics(path)
        .iter()
        .any(|d| d.message.contains("Unknown field")));
    let captured = "IMPORT MODULE geo.*; CREATE FUNCTION f<T>(a T, b Point) RETURNS T AS (a);";
    project.set_texts([("modules/geo.av.sql", module), (path, captured)]);
    assert_eq!(project.diagnostics(path), []);
    let at_point = Offset::from(captured.find("Point").unwrap() as u32);
    assert!(project
        .rename(path, at_point, "T")
        .unwrap_err()
        .contains("type aliases"));
    let body = "IMPORT MODULE geo.*;
        CREATE FUNCTION f<Item>(x Item) AS (STRUCT<pt Point, v Item>(NEW Point{x:1,y:2}, x));
        FROM one_row |> SELECT f(1) AS a, f('hello') AS b";
    project.set_texts([(path, body)]);
    assert_eq!(project.diagnostics(path), []);
    let at = |s: &str| Offset::from(body.find(s).unwrap() as u32);
    assert!(project.rename(path, at("Item"), "Point").is_err());
    assert!(project.rename(path, at("Point"), "Item").is_err());
    assert_eq!(
        project.rename(path, at("Item"), "Other").unwrap()[path].len(),
        3
    );
    let shadowed = "IMPORT MODULE geo.*; CREATE FUNCTION f<Point>(v Point) AS (NEW  {})";
    project.set_texts([(path, shadowed)]);
    let cursor = Offset::from(shadowed.find(" {}").unwrap() as u32);
    assert!(!project
        .completions(path, cursor)
        .items
        .iter()
        .any(|i| i.label == "Point"));
    let mixed = "IMPORT MODULE geo.Point AS Pt; FROM one_row |> SELECT NEW Pt {x: 1, y: 2} AS p, Pt(2) AS n";
    project.set_texts([("modules/geo.av.sql", module), (path, mixed)]);
    assert_eq!(project.diagnostics(path), []);
    let use_site = Offset::from(mixed.find("Pt {").unwrap() as u32);
    assert!(project
        .hover(path, use_site)
        .unwrap()
        .markdown
        .contains("TYPE Pt AS"));
    assert!(project
        .rename(path, use_site, "Other")
        .unwrap_err()
        .contains("both"));
}

#[test]
fn module_and_component_stylesheet_diagnostics_and_definition() {
    let mut project = Project::new(
        Arc::new(MemoryCatalog::new()),
        Arc::new(Library::new()),
        Options::default(),
    )
    .with_modules_root("modules")
    .with_styles(
        "styles",
        &[
            "styles/shared.css".to_string(),
            "modules/team/common.css".to_string(),
            "modules/team/badge.css".to_string(),
        ],
    );
    let text = "MODULE team.ui OPTIONS (stylesheet = './common.css');
        CREATE PUBLIC COMPONENT badge() OPTIONS (stylesheet = './badge.css')
        BEGIN FROM one_row |> SELECT text_box('ok') AS chart; END;
        CREATE PUBLIC COMPONENT themed() OPTIONS (stylesheet = 'shared.css')
        BEGIN FROM one_row |> SELECT text_box('ok') AS chart; END;
        CREATE PUBLIC COMPONENT missing() OPTIONS (stylesheet = './nope.css')
        BEGIN FROM one_row |> SELECT text_box('x') AS chart; END;
        CREATE PUBLIC COMPONENT outside() OPTIONS (stylesheet = '../../outside.css')
        BEGIN FROM one_row |> SELECT text_box('x') AS chart; END;";
    project.add(
        "modules/team/ui.av.sql",
        FileRole::Module {
            names: vec!["team".into(), "ui".into()],
        },
        text,
    );
    let diags = project.diagnostics("modules/team/ui.av.sql");
    assert_eq!(diags.len(), 2, "{diags:#?}");
    assert!(diags.iter().any(|d| d.message.contains("./nope.css")));
    assert!(diags
        .iter()
        .any(|d| d.message.contains("../../outside.css")));

    let mod_link = project
        .definition(
            "modules/team/ui.av.sql",
            Offset::from((text.find("./common.css").unwrap() + 1) as u32),
        )
        .unwrap();
    assert_eq!(mod_link.path, "modules/team/common.css");
    let comp_link = project
        .definition(
            "modules/team/ui.av.sql",
            Offset::from((text.find("./badge.css").unwrap() + 1) as u32),
        )
        .unwrap();
    assert_eq!(comp_link.path, "modules/team/badge.css");
    let shared_link = project
        .definition(
            "modules/team/ui.av.sql",
            Offset::from((text.find("shared.css").unwrap() + 1) as u32),
        )
        .unwrap();
    assert_eq!(shared_link.path, "styles/shared.css");
}
