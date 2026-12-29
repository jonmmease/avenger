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
        let (schema, formatted) = display_union_batches(&first.schema(), shown)?;
        let pretty = datafusion::arrow::util::pretty::pretty_format_batches_with_schema(
            schema,
            &formatted,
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
            "popup_session",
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

fn contains_union(field: &datafusion::arrow::datatypes::Field) -> bool {
    use datafusion::arrow::datatypes::DataType::*;
    if avenger_sql::types::is_union(field) {
        return true;
    }
    match field.data_type() {
        List(f) | LargeList(f) | ListView(f) | LargeListView(f) | FixedSizeList(f, _) => {
            contains_union(f)
        }
        Struct(fs) => fs.iter().any(|f| contains_union(f)),
        _ => false,
    }
}

/// Replace columns matching `predicate` with Utf8 text produced by `format_cell`.
pub(crate) fn format_columns(
    schema: &datafusion::arrow::datatypes::SchemaRef,
    batches: &[RecordBatch],
    predicate: impl Fn(&datafusion::arrow::datatypes::Field) -> bool,
    format_cell: impl Fn(&ArrayRef, usize) -> String,
) -> Result<(datafusion::arrow::datatypes::SchemaRef, Vec<RecordBatch>), String> {
    use datafusion::arrow::{
        array::StringArray,
        datatypes::{DataType, Field, Schema},
    };
    use std::sync::Arc;
    let mask: Vec<bool> = schema.fields().iter().map(|f| predicate(f)).collect();
    if !mask.iter().any(|&m| m) {
        return Ok((schema.clone(), batches.to_vec()));
    }
    let fields: Vec<Field> = schema
        .fields()
        .iter()
        .zip(&mask)
        .map(|(f, &m)| {
            if m {
                Field::new(f.name(), DataType::Utf8, true)
            } else {
                f.as_ref().clone()
            }
        })
        .collect();
    let out_schema = Arc::new(Schema::new_with_metadata(fields, schema.metadata().clone()));
    let out_batches = batches
        .iter()
        .map(|batch| {
            let cols: Vec<ArrayRef> = batch
                .columns()
                .iter()
                .zip(&mask)
                .map(|(col, &m)| {
                    if m {
                        let vals = (0..col.len())
                            .map(|row| (!col.is_null(row)).then(|| format_cell(col, row)));
                        Arc::new(vals.collect::<StringArray>()) as ArrayRef
                    } else {
                        col.clone()
                    }
                })
                .collect();
            RecordBatch::try_new(out_schema.clone(), cols).map_err(|e| e.to_string())
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok((out_schema, out_batches))
}

/// Replace any column containing a tagged-struct union with its formatted active variant text
/// for human-readable table printing.
pub(crate) fn display_union_batches(
    schema: &datafusion::arrow::datatypes::SchemaRef,
    batches: &[RecordBatch],
) -> Result<(datafusion::arrow::datatypes::SchemaRef, Vec<RecordBatch>), String> {
    format_columns(schema, batches, contains_union, cell)
}

fn cell(array: &ArrayRef, i: usize) -> String {
    if array.is_null(i) {
        return "NULL".into();
    }
    use datafusion::arrow::{
        array::{Array, AsArray},
        datatypes::{DataType::*, Int8Type},
    };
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
        ListView(_) => list(array.as_list_view::<i32>().value(i)),
        LargeListView(_) => list(array.as_list_view::<i64>().value(i)),
        FixedSizeList(_, _) => list(array.as_fixed_size_list().value(i)),
        Struct(fields) => {
            let inner = array.as_struct();
            if avenger_sql::types::is_union_data_type(array.data_type()) {
                let tags = inner.column(0).as_primitive::<Int8Type>();
                if tags.is_null(i) {
                    return "NULL".into();
                }
                if let Some(active) = usize::try_from(tags.value(i))
                    .ok()
                    .and_then(|t| t.checked_add(1))
                    .and_then(|idx| inner.columns().get(idx))
                {
                    return cell(active, i);
                }
            }
            let items = fields
                .iter()
                .zip(inner.columns())
                .map(|(field, column)| {
                    if field.name().is_empty() {
                        cell(column, i)
                    } else {
                        format!("{} AS {}", cell(column, i), field.name())
                    }
                })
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
                    previous
                        .selections
                        .get(*k)
                        .is_none_or(|old| !avenger_selection::same_clauses(old, v))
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

#[cfg(test)]
mod tests {
    use super::display_union_batches;
    use datafusion::arrow::{
        array::{
            Array, ArrayRef, AsArray, Int64Array, Int8Array, RecordBatch, StringViewArray,
            StructArray,
        },
        buffer::NullBuffer,
        datatypes::{DataType, Field, Fields, Schema},
    };
    use std::sync::Arc;

    #[test]
    fn formats_union_values_as_active_variant_not_internal_tag_struct() {
        let idle_field = Field::new(
            "_0",
            DataType::Struct(Fields::from(vec![avenger_sql::types::literal_field(
                "kind", "idle",
            )])),
            true,
        );
        let ready_field = Field::new(
            "_1",
            DataType::Struct(Fields::from(vec![
                avenger_sql::types::literal_field("kind", "ready"),
                Field::new("n", DataType::Int64, true),
            ])),
            true,
        );
        let union_field = avenger_sql::types::union_field("state", &[idle_field, ready_field]);
        let DataType::Struct(union_fields) = union_field.data_type() else {
            unreachable!()
        };
        let DataType::Struct(idle_fields) = union_fields[1].data_type() else {
            unreachable!()
        };
        let DataType::Struct(ready_fields) = union_fields[2].data_type() else {
            unreachable!()
        };

        let tags: ArrayRef = Arc::new(Int8Array::from(vec![0, 1, 0]));
        let idle_col: ArrayRef = Arc::new(
            StructArray::try_new(
                idle_fields.clone(),
                vec![Arc::new(StringViewArray::from(vec![Some("idle"), None, None]))],
                Some(NullBuffer::from(vec![true, false, false])),
            )
            .unwrap(),
        );
        let ready_col: ArrayRef = Arc::new(
            StructArray::try_new(
                ready_fields.clone(),
                vec![
                    Arc::new(StringViewArray::from(vec![None, Some("ready"), None])),
                    Arc::new(Int64Array::from(vec![None, Some(42), None])),
                ],
                Some(NullBuffer::from(vec![false, true, false])),
            )
            .unwrap(),
        );
        let union_arr: ArrayRef = Arc::new(
            StructArray::try_new(
                union_fields.clone(),
                vec![tags, idle_col, ready_col],
                Some(NullBuffer::from(vec![true, true, false])),
            )
            .unwrap(),
        );

        let schema = Arc::new(Schema::new(vec![union_field]));
        let batch = RecordBatch::try_new(schema.clone(), vec![union_arr]).unwrap();
        let (out_schema, out_batches) = display_union_batches(&schema, &[batch]).unwrap();
        assert_eq!(out_schema.field(0).data_type(), &DataType::Utf8);
        let col = out_batches[0].column(0).as_string::<i32>();
        assert_eq!(col.value(0), "STRUCT('idle' AS kind)");
        assert_eq!(col.value(1), "STRUCT('ready' AS kind, 42 AS n)");
        assert!(col.is_null(2));
    }

    #[test]
    fn formats_nested_and_edge_case_unions_without_panicking() {
        use datafusion::arrow::array::{ListArray, ListViewArray};
        use datafusion::arrow::buffer::{OffsetBuffer, ScalarBuffer};

        let anon_field = Field::new(
            "_0",
            DataType::Struct(Fields::from(vec![Field::new("", DataType::Int64, true)])),
            true,
        );
        let ready_field = Field::new(
            "_1",
            DataType::Struct(Fields::from(vec![avenger_sql::types::literal_field(
                "kind", "ready",
            )])),
            true,
        );
        let union_field = avenger_sql::types::union_field("item", &[anon_field, ready_field]);
        let DataType::Struct(u_fields) = union_field.data_type() else {
            unreachable!()
        };
        let u_fields: Fields = std::iter::once(Arc::new(u_fields[0].as_ref().clone().with_nullable(true)))
            .chain(u_fields.iter().skip(1).cloned())
            .collect();
        let union_field = Field::new("item", DataType::Struct(u_fields.clone()), true)
            .with_metadata(union_field.metadata().clone());
        let DataType::Struct(anon_fields) = u_fields[1].data_type() else {
            unreachable!()
        };
        let DataType::Struct(ready_fields) = u_fields[2].data_type() else {
            unreachable!()
        };

        let make_union = |tags: Vec<Option<i8>>, anons: Vec<Option<i64>>| -> ArrayRef {
            let n = tags.len();
            let valid_anon: Vec<bool> = tags.iter().map(|t| *t == Some(0)).collect();
            let valid_ready: Vec<bool> = tags.iter().map(|t| *t == Some(1)).collect();
            Arc::new(
                StructArray::try_new(
                    u_fields.clone(),
                    vec![
                        Arc::new(Int8Array::from(tags)),
                        Arc::new(
                            StructArray::try_new(
                                anon_fields.clone(),
                                vec![Arc::new(Int64Array::from(anons))],
                                Some(NullBuffer::from(valid_anon)),
                            )
                            .unwrap(),
                        ),
                        Arc::new(
                            StructArray::try_new(
                                ready_fields.clone(),
                                vec![Arc::new(StringViewArray::from(
                                    valid_ready
                                        .iter()
                                        .map(|&v| v.then_some("ready"))
                                        .collect::<Vec<_>>(),
                                ))],
                                Some(NullBuffer::from(valid_ready)),
                            )
                            .unwrap(),
                        ),
                    ],
                    Some(NullBuffer::from(vec![true; n])),
                )
                .unwrap(),
            )
        };

        // Row 0: anonymous field, Row 1: NULL tag, Row 2: negative tag (no overflow panic).
        let edge_union = make_union(vec![Some(0), None, Some(-1)], vec![Some(7), None, None]);
        let list_field = Field::new("l", DataType::List(Arc::new(union_field.clone())), true);
        let list_arr: ArrayRef = Arc::new(ListArray::new(
            Arc::new(union_field.clone()),
            OffsetBuffer::new(ScalarBuffer::from(vec![0i32, 2, 2, 2])),
            edge_union.slice(0, 2),
            None,
        ));
        let lv_field = Field::new(
            "lv",
            DataType::ListView(Arc::new(union_field.clone())),
            true,
        );
        let lv_arr: ArrayRef = Arc::new(ListViewArray::new(
            Arc::new(union_field.clone()),
            ScalarBuffer::from(vec![0i32, 0, 0]),
            ScalarBuffer::from(vec![1i32, 0, 0]),
            edge_union.slice(0, 1),
            None,
        ));
        let mut meta = std::collections::HashMap::new();
        meta.insert("k".to_string(), "v".to_string());
        let schema = Arc::new(Schema::new_with_metadata(
            vec![union_field, list_field, lv_field],
            meta,
        ));
        let batch = RecordBatch::try_new(schema.clone(), vec![edge_union, list_arr, lv_arr])
            .unwrap();
        let (out_schema, out_batches) = display_union_batches(&schema, &[batch]).unwrap();
        assert_eq!(out_schema.metadata().get("k").map(String::as_str), Some("v"));
        let u_col = out_batches[0].column(0).as_string::<i32>();
        assert_eq!(u_col.value(0), "STRUCT(7)");
        assert_eq!(u_col.value(1), "NULL");
        assert!(u_col.value(2).starts_with("STRUCT("));
        let l_col = out_batches[0].column(1).as_string::<i32>();
        assert_eq!(l_col.value(0), "[STRUCT(7), NULL]");
        let lv_col = out_batches[0].column(2).as_string::<i32>();
        assert_eq!(lv_col.value(0), "[STRUCT(7)]");
    }
}
