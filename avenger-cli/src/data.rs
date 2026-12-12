//! `avenger tables` and `avenger schema`: fixed queries of the tables of `INFORMATION_SCHEMA`,
//! which run as `avenger query` runs a query of its command line. `tables` reads `TABLES`, and
//! `schema` reads `COLUMNS`, of the tables that it names, or of every table. Each prints the
//! `avenger query` command of its query to standard error, then its rows, so a reader can copy
//! the command and change the query, and with `--json`, adds the text of the query to the
//! object as `query`. The data scripts load as `check` loads them, and the errors of a data
//! script that did not load go to standard error, or with `--json`, to the object's
//! `diagnostics`.

use std::path::Path;

use avenger_sql::catalog::{references, same_path};
use avenger_sql_project::add::string_literal;
use serde_json::json;

use crate::{
    project::{open, Opened},
    query::{check, definitions_target, run_target, Limit, Options},
    report::Output,
    Status,
};

/// The query of `avenger tables`.
const TABLES: &str =
    "FROM INFORMATION_SCHEMA.TABLES |> SELECT table_catalog, table_schema, table_name, \
                      table_type, table_file |> ORDER BY table_catalog, table_schema, table_name";

/// Prints the tables and the views of the project of `options`, with their kinds and their data
/// scripts.
pub async fn tables(options: &Options, output: &Output) -> Result<Status, String> {
    check(options, output)?;
    let opened = open(options.project.as_deref()).await?;
    run(opened, TABLES.to_string(), options, output).await
}

/// Prints the columns and the types of the tables `names` of the project of `options`, or of
/// every table without one.
pub async fn schema(
    names: &[String],
    options: &Options,
    output: &Output,
) -> Result<Status, String> {
    check(options, output)?;
    let opened = open(options.project.as_deref()).await?;
    let mut tables = Vec::new();
    for name in names {
        // Parse quoted segments as SQL does, so m.`s.t` and m.s.t
        // identify different tables. Keep plain CLI names literal.
        let path: Vec<String> = if name.contains('`') {
            let sql = format!("FROM {name}");
            let parsed = avenger_sql_syntax::parse(&sql);
            let mut reads = references(&parsed.syntax()).tables;
            match reads.pop() {
                Some(read)
                    if parsed.diagnostics().is_empty()
                        && &sql[std::ops::Range::<usize>::from(read.range)] == name =>
                {
                    read.names
                }
                _ => return Err(format!("invalid table path: {name}")),
            }
        } else {
            name.split('.').map(str::to_owned).collect()
        };
        let mut matches = Vec::new();
        for m in opened.files.modules() {
            if path.len() <= m.names.len() || !same_path(&m.names, &path[..m.names.len()]) {
                continue;
            }
            let Some(doc) = opened.analysis.project().document(&m.path) else {
                continue;
            };
            let Some(module) = doc.module_analysis() else {
                continue;
            };
            for (public, def) in &module.relations {
                if !public || def.schema.is_none() {
                    continue;
                }
                if same_path(&def.names, &path[m.names.len()..]) {
                    let module = m.names.join(".");
                    let Some((table, schema)) = def.names.split_last() else {
                        continue;
                    };
                    matches.push(format!(
                        "(table_catalog = {} AND table_schema = {} AND table_name = {})",
                        string_literal(&module),
                        string_literal(&schema.join(".")),
                        string_literal(table)
                    ));
                }
            }
        }
        match matches.len() {
            0 => {
                return Err(format!(
                    "no table `{name}`: use the full path of a public module table or view"
                ))
            }
            1 => tables.extend(matches),
            _ => return Err(format!("ambiguous table `{name}`")),
        }
    }
    let filter = match tables.is_empty() {
        true => String::new(),
        false => format!(" |> WHERE {}", tables.join(" OR ")),
    };
    let text = format!(
        "FROM INFORMATION_SCHEMA.COLUMNS{filter} |> ORDER BY table_catalog, table_schema, table_name, \
         ordinal_position |> SELECT table_catalog, table_schema, table_name, column_name, data_type"
    );
    run(opened, text, options, output).await
}

/// Runs the query of the text `text` in the project `opened`, after the `avenger query` command
/// of it, with the errors of the data scripts that did not load, which fail the command.
async fn run(
    opened: Opened,
    text: String,
    options: &Options,
    output: &Output,
) -> Result<Status, String> {
    let mut fields = serde_json::Map::new();
    if output.json() {
        fields.insert("query".into(), json!(text));
        fields.insert("diagnostics".into(), json!([]));
    } else {
        eprintln!("{}", command(&text, options));
    }
    let target = definitions_target(opened, text).await?;
    run_target(target, options, output, fields).await
}

/// The `avenger query` command of the query `text` with the options `options`, quoted so that
/// a shell runs it: with `--project` and `--output` as `options` gives them, and the limit of
/// `options`, or every row.
fn command(text: &str, options: &Options) -> String {
    let mut words = vec!["avenger".to_string(), "query".to_string()];
    if let Some(project) = &options.project {
        words.push("--project".into());
        words.push(quoted(&project.display().to_string()));
    }
    words.push("--limit".into());
    words.push(match options.limit {
        Some(Limit::Rows(rows)) => rows.to_string(),
        Some(Limit::All) | None => "all".into(),
    });
    if let Some(format) = &options.format {
        words.push("--output".into());
        words.push(quoted(format));
    }
    words.push(quoted(text));
    words.join(" ")
}

/// `text` quoted for a shell: in double quotes when none of its characters is special in them,
/// and otherwise in single quotes.
fn quoted(text: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_./=:,".contains(c);
    if !text.is_empty() && text.chars().all(plain) {
        return text.to_string();
    }
    match text.chars().any(|c| "\"$`\\!".contains(c)) {
        false => format!("\"{text}\""),
        true => format!("'{}'", text.replace('\'', r"'\''")),
    }
}

/// The options of `tables` and `schema` from their arguments: every row without `--limit`.
pub fn options(
    project: Option<&Path>,
    limit: Option<Limit>,
    format: Option<String>,
    out: Option<std::path::PathBuf>,
) -> Options {
    Options {
        project: project.map(Path::to_path_buf),
        limit: Some(limit.unwrap_or(Limit::All)),
        format,
        explain: false,
        out,
    }
}
