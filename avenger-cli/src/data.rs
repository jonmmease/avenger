//! `avenger tables` and `avenger schema`: fixed queries of the tables of `INFORMATION_SCHEMA`,
//! which run as `avenger query` runs a query of its command line. `tables` reads `TABLES`, and
//! `schema` reads `COLUMNS`, of the tables that it names, or of every table. Each prints the
//! `avenger query` command of its query to standard error, then its rows, so a reader can copy
//! the command and change the query, and with `--json`, adds the text of the query to the
//! object as `query`. The data scripts load as `check` loads them, and the errors of a data
//! script that did not load go to standard error, or with `--json`, to the object's
//! `diagnostics`.

use std::path::Path;

use avenger_sql_project::{add::string_literal, Status as LoadStatus};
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
    let default_schema = opened.loader.default_schema().await;
    let mut tables = Vec::new();
    for name in names {
        let parts = name.split('.').map(str::to_string).collect::<Vec<_>>();
        if let Some(len) = (1..parts.len())
            .rev()
            .find(|n| opened.files.module(&parts[..*n]).is_some())
        {
            let module = parts[..len].join(".");
            let schema = parts[len..parts.len() - 1].join(".");
            let table = parts.last().expect("a name");
            tables.push(format!(
                "(table_catalog = {} AND table_schema = {} AND table_name = {})",
                string_literal(&module),
                string_literal(&schema),
                string_literal(table)
            ));
            continue;
        }
        let names = match opened.table(name).await {
            Ok((_, table)) => table.names.clone(),
            Err(error) => return Err(missing(&opened, output, error)),
        };
        let (schema, table) = match names.as_slice() {
            [table] => (default_schema.clone(), table.clone()),
            [.., schema, table] => (schema.clone(), table.clone()),
            [] => continue,
        };
        let test = format!(
            "(table_schema = {} AND table_name = {})",
            string_literal(&schema),
            string_literal(&table)
        );
        if !tables.contains(&test) {
            tables.push(test);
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
    let mut errors = opened.load_errors().await;
    let failed = !errors.is_empty();
    let mut fields = serde_json::Map::new();
    if output.json() {
        fields.insert("query".into(), json!(text));
        let errors = std::mem::take(&mut errors);
        let diagnostics = output.diagnostic_values(errors);
        fields.insert("diagnostics".into(), json!(diagnostics));
    } else {
        eprintln!("{}", command(&text, options));
    }
    let target = definitions_target(opened, text).await?;
    let status = run_target(target, options, output, fields).await?;
    // The errors of the data scripts, after the rows, as `check` prints them.
    output.write_diagnostics(&mut std::io::stderr().lock(), errors);
    Ok(match (status, failed) {
        (Status::Ok, true) => Status::Failed,
        (status, _) => status,
    })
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

/// The error of a table that the project lacks, `error`, with the data scripts that did not
/// load, whose tables are missing.
fn missing(opened: &Opened, output: &Output, error: String) -> String {
    let unloaded: Vec<String> = (opened.state.scripts.iter())
        .filter(|script| script.status != LoadStatus::Loaded)
        .map(|script| output.display(&opened.root.join(&script.path)))
        .collect();
    match unloaded.is_empty() {
        true => error,
        false => format!(
            "{error}; these data scripts did not load, so their tables are missing: {} (run \
             `avenger check`)",
            unloaded.join(", ")
        ),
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
