//! Refresh requests from the project's source files. This command does not
//! analyze a query, load its data or evaluate a module.
use crate::{Output, Status};
use avenger_sql_project::{find_root, qmd::Qmd, ProjectFiles};
use avenger_sql_syntax::{
    ast::{AstNode, CreateFunctionStmt},
    parse, parse_module,
};
use std::{collections::BTreeSet, path::Path};

fn libraries(text: &str, module: bool) -> Result<BTreeSet<String>, String> {
    let parse = if module {
        parse_module(text)
    } else {
        parse(text)
    };
    if let Some(issue) = parse.diagnostics().first() {
        return Err(issue.message.clone());
    }
    let mut roots = BTreeSet::new();
    for stmt in parse
        .syntax()
        .descendants()
        .filter_map(CreateFunctionStmt::cast)
    {
        roots.extend(avenger_sql::data::javascript_libraries(&stmt)?);
    }
    Ok(roots)
}

async fn discover(files: &ProjectFiles) -> Result<BTreeSet<String>, String> {
    if let Some(skipped) = files.skipped().first() {
        return Err(format!("Incomplete project listing. {skipped}"));
    }
    let mut roots = BTreeSet::new();
    for path in files
        .chart_scripts()
        .iter()
        .chain(files.modules().iter().map(|m| &m.path))
        .chain(files.documents())
    {
        let mut text = files
            .source()
            .read_text(path)
            .await
            .map_err(|e| format!("{path}: {e}"))?;
        if avenger_sql_project::qmd::is_document(path) {
            let doc = Qmd::parse(text);
            if !doc.option_diagnostics().is_empty() {
                return Err(format!("{path}: invalid Quarto options"));
            }
            text = doc.script.text;
        }
        let module = matches!(
            files.manifest().role(path),
            Some(avenger_sql_project::Role::Module(_))
        );
        roots.extend(libraries(&text, module).map_err(|e| format!("{path}: {e}"))?);
    }
    Ok(roots)
}

fn owners(pins: &avenger_sql_js_functions_npm::Npm, id: &str) -> Vec<String> {
    pins.specifiers
        .iter()
        .filter_map(|(req, root)| {
            pins.closure([root.as_str()])
                .ok()?
                .contains(id)
                .then(|| req.clone())
        })
        .collect()
}

fn report(graph: &avenger_sql_js_functions_npm::Resolved) -> Vec<serde_json::Value> {
    use serde_json::json;
    let old = &graph.original;
    let new = &graph.pins;
    let mut changes = Vec::new();
    for request in old
        .specifiers
        .keys()
        .chain(new.specifiers.keys())
        .collect::<BTreeSet<_>>()
    {
        let before = old.specifiers.get(request);
        let after = new.specifiers.get(request);
        if before != after {
            changes.push(json!({"request":request,"before":before,"after":after}));
        }
    }
    for id in old
        .modules
        .keys()
        .chain(new.modules.keys())
        .collect::<BTreeSet<_>>()
    {
        let before = old.modules.get(id);
        let after = new.modules.get(id);
        if before != after {
            let names = owners(old, id)
                .into_iter()
                .chain(owners(new, id))
                .collect::<BTreeSet<_>>();
            changes.push(json!({"module":id,"requests":names,
                "before":before.map(|p|json!({"integrity":p.integrity,"size":p.size,"imports":p.imports})),
                "after":after.map(|p|json!({"integrity":p.integrity,"size":p.size,"imports":p.imports}))}));
        }
    }
    changes
}

fn stale(
    root: &Path,
    pins: &avenger_sql_js_functions_npm::Npm,
) -> Result<BTreeSet<String>, String> {
    use avenger_sql_js_functions_npm::{filename, VENDOR};
    let mut unused = BTreeSet::new();
    let mut path = root.to_path_buf();
    for part in VENDOR.split('/') {
        path.push(part);
        if !path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return Ok(unused);
        }
    }
    for item in std::fs::read_dir(path).map_err(|e| e.to_string())? {
        let name = item
            .map_err(|e| e.to_string())?
            .file_name()
            .to_string_lossy()
            .into_owned();
        if name.strip_suffix(".esm").is_some_and(|hex| {
            hex.len() == 128
                && hex
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        }) {
            unused.insert(format!("{VENDOR}/{name}"));
        }
    }
    for pin in pins.modules.values() {
        let name = filename(&pin.integrity).map_err(|e| e.to_string())?;
        unused.remove(&format!("{VENDOR}/{name}"));
    }
    Ok(unused)
}

pub(crate) async fn run(
    path: Option<&Path>,
    update: Option<(Option<String>, Vec<String>)>,
    out: &Output,
) -> Result<Status, String> {
    use avenger_sql_js_functions_npm::Action;
    let path = path
        .unwrap_or_else(|| Path::new("."))
        .canonicalize()
        .map_err(|e| e.to_string())?;
    let root =
        find_root(&path).ok_or_else(|| format!("No avenger.toml above {}", path.display()))?;
    let project = crate::npm::project(root.clone(), true)?;
    let vendor = update.is_none();
    let (roots, action) = if let Some((target, approvals)) = update {
        if project.offline || project.locked {
            return Err("avenger update cannot use --locked or --offline".into());
        }
        let name = target
            .map(|s| {
                s.strip_prefix("npm:")
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .ok_or("Expected npm:package")
            })
            .transpose()?;
        let mut accept = std::collections::BTreeMap::new();
        for value in approvals {
            let (id, hash) = value
                .split_once('=')
                .ok_or("Expected --accept-rebuild ID=sha512-BASE64")?;
            avenger_sql_js_functions_npm::filename(hash).map_err(|e| e.to_string())?;
            if accept.insert(id.to_owned(), hash.to_owned()).is_some() {
                return Err(format!("Duplicate rebuild approval for {id}"));
            }
        }
        let files = ProjectFiles::find(root.clone())
            .await
            .map_err(|e| e.to_string())?;
        (discover(&files).await?, Action::Update { name, accept })
    } else {
        (BTreeSet::new(), Action::Vendor)
    };
    let graph = project
        .prepare(&roots, action, async |graph| Ok(graph))
        .await
        .map_err(|e| format!("{e:#}"))?;
    let changes = report(&graph);
    let unused = if vendor || project.vendor {
        stale(&root, &graph.pins)?
    } else {
        BTreeSet::new()
    };
    if out.json() {
        out.object(serde_json::Map::from_iter([
            ("changes".to_owned(), serde_json::json!(changes)),
            (
                "modules".to_owned(),
                serde_json::json!(graph.pins.modules.len()),
            ),
            ("stale".to_owned(), serde_json::json!(unused)),
        ]));
    } else {
        if vendor {
            println!(
                "Verified {} modules in {}",
                graph.pins.modules.len(),
                avenger_sql_js_functions_npm::VENDOR
            )
        } else if changes.is_empty() {
            println!("No changes to avenger.lock")
        }
        for change in changes {
            let key = change
                .get("module")
                .unwrap_or(&change["request"])
                .as_str()
                .unwrap();
            let show = |v: &serde_json::Value| {
                if v.is_null() {
                    "-".into()
                } else {
                    v.to_string()
                }
            };
            println!(
                "{key}  {} -> {}",
                show(&change["before"]),
                show(&change["after"])
            );
            if let Some(roots) = change.get("requests") {
                println!("  Used by {roots}")
            }
        }
        for file in unused {
            println!("Unused vendor file {file}")
        }
    }
    Ok(Status::Ok)
}

#[test]
fn discovers_unused_declarations_without_evaluation() {
    let sql="CREATE FUNCTION f() RETURNS INT64 LANGUAGE js OPTIONS(library=['a@*','b@2']) AS 'throw Error()'; FROM UNNEST([1]) AS x";
    assert_eq!(
        libraries(sql, false).unwrap(),
        BTreeSet::from(["a".to_string(), "b@2".to_string()])
    );
    assert!(libraries(&format!("{sql}; SELECT ("), false).is_err());
    assert!(libraries(&sql.replace("a@*", "b@3"), false).is_err());
}
