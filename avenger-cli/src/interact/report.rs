//! The text blocks and JSON Lines describe the same frame or request.
use super::{host::Host, script::Line};
use avenger_selection::{Clause, Condition};
use datafusion::{
    arrow::{
        array::{ArrayRef, RecordBatch},
        util::display::array_value_to_string,
    },
    scalar::ScalarValue,
};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub(super) fn header(
    line: &Line,
    time: f64,
    repeat: &[(u32, u32)],
    index: u64,
    count: u64,
) -> String {
    let times = repeat
        .iter()
        .map(|(at, total)| format!("{at} of {total}"))
        .collect::<Vec<_>>()
        .join(", ");
    let repeat = if times.is_empty() {
        String::new()
    } else {
        format!(" (repeat {times})")
    };
    let suffix = if count > 1 {
        format!("  (frame {} of {count})", index + 1)
    } else {
        String::new()
    };
    format!(
        "line {}{repeat}  {time:.3}s  {}{suffix}",
        line.number, line.text
    )
}

pub(super) fn print(header: &str, lines: &[String]) {
    println!("{header}");
    for line in lines {
        for row in line.lines() {
            println!("  {row}")
        }
    }
}

pub(super) fn rows(batches: &[RecordBatch]) -> Result<Value, String> {
    if batches.iter().all(|b| b.num_rows() == 0) {
        return Ok(json!([]));
    }
    serde_json::from_slice(&crate::query::json_rows(batches)?).map_err(|e| e.to_string())
}

/// Preview rows after SQL has run. An explicit final LIMIT already selects the page.
pub(super) fn table(
    batches: &[RecordBatch],
    preview: Option<usize>,
    json: bool,
) -> Result<(Value, Vec<String>), String> {
    let total = batches.iter().map(RecordBatch::num_rows).sum::<usize>();
    let count = preview.unwrap_or(total).min(total);
    let more = total - count;
    let mut page = Vec::new();
    let mut shown = batches;
    let mut hint = None;
    if more > 0 {
        let mut left = count;
        for batch in batches {
            if left == 0 {
                break;
            }
            let n = batch.num_rows().min(left);
            page.push(batch.slice(0, n));
            left -= n;
        }
        shown = &page;
        hint = Some(format!(
            "To page through ordered results in `show query`, append `|> LIMIT {count} OFFSET {count}`."
        ));
    }

    // With an explicit LIMIT the page may be large. Only format the requested output.
    if json {
        let columns = batches
            .first()
            .map(|batch| {
                batch
                    .schema()
                    .fields()
                    .iter()
                    .map(|f| json!({"name":f.name(),"type":f.data_type().to_string()}))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let mut value = json!({
            "columns": columns, "total_rows": total, "truncated": more > 0, "more": more
        });
        value["rows"] = rows(shown)?;
        if let Some(hint) = hint {
            value["hint"] = Value::String(hint);
        }
        return Ok((value, vec![]));
    }

    let mut text = Vec::new();
    if let Some(first) = batches.first() {
        let pretty = datafusion::arrow::util::pretty::pretty_format_batches_with_schema(
            first.schema(),
            shown,
        )
        .map_err(|e| e.to_string())?;
        text.push(pretty.to_string());
    }
    if let Some(hint) = hint {
        text.push(format!(
            "Result truncated. Now showing {count} of {total} rows."
        ));
        text.push(hint);
    }
    Ok((Value::Null, text))
}

pub(super) fn event_rows(batches: &[RecordBatch]) -> Result<Vec<Value>, String> {
    let mut events = Vec::new();
    for batch in batches {
        let fields = [
            "type",
            "button",
            "key",
            "px",
            "py",
            "wheel_x",
            "wheel_y",
            "mark_id",
            "instance",
            "variable",
            "value_text",
            "shift",
            "alt",
            "ctrl",
            "meta",
            "consumed",
        ];
        let indices = fields
            .iter()
            .filter_map(|name| batch.schema().index_of(name).ok())
            .collect::<Vec<_>>();
        let projected = batch.project(&indices).map_err(|e| e.to_string())?;
        for mut row in rows(&[projected])?.as_array().unwrap().clone() {
            let object = row.as_object_mut().unwrap();
            object.retain(|_, v| !v.is_null() && v.as_bool() != Some(false));
            for (key, rename) in [("mark_id", "mark"), ("value_text", "value")] {
                if let Some(value) = object.remove(key) {
                    object.insert(rename.into(), value);
                }
            }
            events.push(row);
        }
    }
    Ok(events)
}

pub(super) fn event_text(row: &Value) -> String {
    let mut s = format!("event {}", row["type"].as_str().unwrap_or_default());
    for key in [
        "button", "key", "px", "py", "wheel_x", "wheel_y", "mark", "instance", "variable", "value",
        "shift", "alt", "ctrl", "meta", "consumed",
    ] {
        if let Some(value) = row.get(key) {
            s.push(' ');
            s.push_str(key);
            if !value.is_boolean() {
                s.push('=');
                s.push_str(&display(value));
            }
        }
    }
    s
}

fn display(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Number(n) if n.is_f64() => n.as_f64().unwrap().to_string(),
        _ => value.to_string(),
    }
}

fn cell(array: &ArrayRef, i: usize) -> String {
    if array.is_null(i) {
        return "NULL".into();
    }
    use datafusion::arrow::{array::AsArray, datatypes::DataType::*};
    let list = |values: ArrayRef| {
        let items = (0..values.len())
            .map(|i| cell(&values, i))
            .collect::<Vec<_>>();
        format!("[{}]", items.join(", "))
    };
    let text = || array_value_to_string(array, i).unwrap_or_default();
    match array.data_type() {
        List(_) => list(array.as_list::<i32>().value(i)),
        LargeList(_) => list(array.as_list::<i64>().value(i)),
        FixedSizeList(_, _) => list(array.as_fixed_size_list().value(i)),
        Struct(fields) => {
            let inner = array.as_struct();
            let items = fields
                .iter()
                .zip(inner.columns())
                .map(|(field, column)| format!("{} AS {}", cell(column, i), field.name()))
                .collect::<Vec<_>>();
            format!("STRUCT({})", items.join(", "))
        }
        Utf8 | LargeUtf8 | Utf8View => avenger_sql_project::add::string_literal(&text())
            .replace('\n', "\\n")
            .replace('\r', "\\r"),
        Boolean => text().to_uppercase(),
        Timestamp(..) => format!("TIMESTAMP '{}'", text()),
        Date32 | Date64 => format!("DATE '{}'", text()),
        _ => text(),
    }
}

fn condition(c: &Condition) -> String {
    match c {
        Condition::Range {
            column,
            ends,
            exclude_start,
            exclude_end,
            ..
        } => {
            let (a, b) = (cell(ends, 0), cell(ends, 1));
            let greater = if *exclude_start { ">" } else { ">=" };
            let less = if *exclude_end { "<" } else { "<=" };
            if ends.is_null(0) {
                format!("{column} {less} {b}")
            } else if ends.is_null(1) {
                format!("{column} {greater} {a}")
            } else if *exclude_start || *exclude_end {
                format!("{column} {greater} {a} AND {column} {less} {b}")
            } else {
                format!("{column} BETWEEN {a} AND {b}")
            }
        }
        Condition::Set {
            columns,
            values,
            complement,
            ..
        } => {
            let tuple = |items: Vec<String>| {
                if items.len() == 1 {
                    items[0].clone()
                } else {
                    format!("({})", items.join(", "))
                }
            };
            let list = (0..values.first().map_or(0, |v| v.len()))
                .map(|i| tuple(values.iter().map(|array| cell(array, i)).collect()))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "{} {}IN ({list})",
                tuple(columns.clone()),
                if *complement { "NOT " } else { "" }
            )
        }
        Condition::CyclicRange {
            column,
            start,
            end,
            period,
            ..
        } => format!("{column} FROM {start} TO {end} MOD {period}"),
        Condition::Polygon {
            x_column,
            y_column,
            polygons,
            ..
        } => {
            let points = polygons
                .iter()
                .map(|(x, y)| {
                    (0..x.len())
                        .map(|i| format!("({}, {})", cell(x, i), cell(y, i)))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("({x_column}, {y_column}) IN POLYGON ({points})")
        }
    }
}

fn clause(c: &Clause) -> String {
    c.conditions
        .iter()
        .map(condition)
        .collect::<Vec<_>>()
        .join(" AND ")
}

#[derive(Default)]
pub(super) struct Snapshot {
    pub variables: BTreeMap<String, ScalarValue>,
    pub selections: BTreeMap<String, Vec<Clause>>,
}

impl Snapshot {
    pub fn of(host: &Host) -> Self {
        let mut state = Self::default();
        if let Some(graph) = host.session.graph() {
            state.variables = graph.current_values().unwrap_or_default();
            for name in graph.selections() {
                state.selections.insert(name.to_string(), Vec::new());
            }
        }
        state.variables.extend(host.session.widget_values().clone());
        state.selections.extend(host.session.clauses());
        state
    }
    pub fn changes(&self, previous: &Self) -> Self {
        Self {
            variables: self
                .variables
                .iter()
                .filter(|(k, v)| previous.variables.get(*k) != Some(*v))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            selections: self
                .selections
                .iter()
                .filter(|(k, v)| {
                    previous.selections.get(*k).is_none_or(|old| {
                        !old.iter()
                            .map(Clause::fingerprint)
                            .eq(v.iter().map(Clause::fingerprint))
                    })
                })
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
        }
    }
    pub fn describe(
        &self,
        variables: bool,
        name: Option<&str>,
        prefix: &str,
    ) -> Result<(Value, Vec<String>), String> {
        let mut lines = Vec::new();
        let mut fields = serde_json::Map::new();
        if variables {
            for (key, value) in &self.variables {
                if name.is_some_and(|n| n != key) {
                    continue;
                }
                let array = value.to_array().map_err(|e| e.to_string())?;
                lines.push(format!("{prefix}{key} = {}", cell(&array, 0)));
                let batch =
                    RecordBatch::try_from_iter([("v", array)]).map_err(|e| e.to_string())?;
                fields.insert(key.clone(), rows(&[batch])?[0]["v"].take());
            }
        } else {
            for (key, clauses) in &self.selections {
                if name.is_some_and(|n| n != key) {
                    continue;
                }
                let texts = clauses.iter().map(clause).collect::<Vec<_>>();
                lines.push(format!("{prefix}{key} = [{}]", texts.join(", ")));
                fields.insert(key.clone(), json!(texts));
            }
        }
        if let Some(name) = name {
            if fields.is_empty() {
                return Err(format!(
                    "no {} `{name}` in the document",
                    if variables { "variable" } else { "selection" }
                ));
            }
        }
        Ok((Value::Object(fields), lines))
    }
}
