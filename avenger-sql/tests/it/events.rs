//! Event columns, gesture inputs and typed fields from a single unread delivery.

use crate::pass;

use std::sync::Arc;

use arrow::datatypes::DataType;
use avenger_chart::events::Event;
use datafusion::arrow::util::pretty::pretty_format_batches;
use datafusion::logical_expr::LogicalPlan;

/// The rows of the script `text`, as a table.
async fn table(text: &str) -> String {
    let batches = pass::run(text)
        .await
        .unwrap_or_else(|errors| panic!("{text}: {errors:?}"));
    pretty_format_batches(&batches).unwrap().to_string()
}

/// The values of the column of a table of one column, in the order of its rows.
fn values(table: &str) -> Vec<String> {
    (table.lines().skip(3))
        .filter(|line| line.starts_with('|'))
        .map(|line| line.trim_matches(|c| c == '|' || c == ' ').to_string())
        .collect()
}

#[test]
fn a_read_has_the_columns_that_every_script_reads() {
    let plan = projection("FROM STREAM_NEW(avenger.events)");
    let fields = plan.schema().fields();
    let columns: Vec<String> = fields
        .iter()
        .map(|field| format!("{} {}", field.name(), field.data_type()))
        .collect();
    assert_eq!(columns.len(), 5, "{columns:?}");
    assert_eq!(
        &columns[..4],
        [
            "seq Int64",
            "ts Timestamp(µs, \"UTC\")",
            "consumed Boolean",
            "popup_session Utf8View",
        ]
    );
    assert_eq!(fields[4].name(), "event");
    assert_eq!(
        fields[4]
            .metadata()
            .get("ARROW:extension:name")
            .map(String::as_str),
        Some("avenger.union")
    );
    // The path is the table's whatever the case of its names, and behind a range variable.
    let analysis = pass::analysis(
        "CREATE STREAM mixed_case AS (FROM Avenger.Events AS e |> SELECT e.seq, e.event.type AS type);",
    );
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    // Removed or unread columns of the log are not columns of the table.
    for missing in ["plot_marks", "variable", "value"] {
        let errors = pass::errors(&format!(
            "CREATE STREAM bad AS (FROM avenger.events |> SELECT {missing});"
        ));
        assert_eq!(errors.len(), 1, "{missing}: {errors:?}");
        assert_eq!(errors[0].1, missing);
    }
}

#[tokio::test]
async fn before_any_event_a_table_has_no_row_and_a_value_is_null() {
    let script = "DECLARE latest STRING;\n\
                  SET latest = (FROM STREAM_NEW(avenger.events) |> ORDER BY seq DESC |> LIMIT 1 |> SELECT event.type);\n\
                  FROM one_row |> SELECT latest IS NULL AS none";
    assert_eq!(values(&table(script).await), ["true"]);
    let script = "DECLARE clicks INT64;\n\
                  SET clicks = (FROM STREAM_NEW(avenger.events) |> WHERE event.type = 'click' |> AGGREGATE COUNT(*));\n\
                  FROM one_row |> SELECT clicks";
    assert_eq!(values(&table(script).await), ["0"]);
}

#[test]
fn raw_events_are_only_a_producer_input() {
    for text in [
        "FROM avenger.events",
        "FROM Avenger.Events AS e |> SELECT e.event.type",
        "DECLARE n INT64; SET n=(FROM avenger.events |> AGGREGATE COUNT(*));",
        "CREATE VIEW v AS (FROM avenger.events); FROM v",
        "CREATE TABLE t (k STRING) AS (FROM avenger.events |> WHERE event.type = 'key_press' |> SELECT event.key); FROM t",
        "FROM one_row |> SELECT (FROM avenger.events |> AGGREGATE COUNT(*)) AS n",
    ] {
        let diagnostics = pass::analysis(text).diagnostics;
        assert!(
            diagnostics
                .iter()
                .any(|e| e.message.contains("STREAM_NEW(avenger.events)")),
            "{text}: {diagnostics:?}"
        );
    }
}

/// The event of the type `ty` on `mark`, with the texts `keys` of the keys of its instance, over
/// a plot of the layers `plot_marks` with the texts `inverted` of the position through the
/// scales of each.
fn event(
    ty: &str,
    mark: Option<&str>,
    keys: &[&str],
    plot_marks: &[Option<&str>],
    inverted: &[&str],
) -> Event {
    let texts = |values: &[&str]| values.iter().map(|value| Some(value.to_string())).collect();
    Event {
        ty: ty.to_string(),
        mark_id: mark.map(String::from),
        instance: mark.map(|_| 0),
        key_texts: texts(keys),
        plot_marks: (plot_marks.iter())
            .map(|mark| mark.map(String::from))
            .collect(),
        inverted_texts: texts(inverted),
        ..Event::default()
    }
}

/// Inspect the input to a typed count statement so that these tests can
/// assert the exact field shapes without declaring the expected types in SQL.
fn statement(text: &str) -> String {
    let (prefix, body) = text.rsplit_once(';').unwrap_or(("", text));
    if !body.to_lowercase().contains("from stream_new(") {
        return text.to_string();
    }
    let prefix = if prefix.is_empty() {
        String::new()
    } else {
        format!("{prefix};")
    };
    format!("{prefix} CREATE TABLE inspected (n INT64) AS ({body} |> AGGREGATE COUNT(*) AS n);")
}
fn projection(text: &str) -> LogicalPlan {
    let analysis = pass::analysis(&statement(text));
    assert!(
        analysis.diagnostics.is_empty(),
        "{text}: {:?}",
        analysis.diagnostics
    );
    let stmt = analysis
        .statements
        .iter()
        .find(|s| matches!(&s.plan, avenger_sql::analysis::StatementPlan::Table { name, .. } if name == "inspected"))
        .or_else(|| analysis.statements.last())
        .unwrap_or_else(|| panic!("{text}"));
    match &stmt.plan {
        avenger_sql::analysis::StatementPlan::Table { plan, .. } => {
            let mut node = plan;
            while let [input] = node.inputs().as_slice() {
                if matches!(node, LogicalPlan::Aggregate(_)) {
                    return (*input).clone();
                }
                node = input;
            }
            panic!("{plan:?}")
        }
        _ => analysis.plan.unwrap(),
    }
}
async fn table_in(events: &[Event], text: &str) -> String {
    let input = pass::event_batch(events);
    let plan =
        avenger_sql::analysis::replace_held(&projection(text), |_| Some(input.clone())).unwrap();
    let rows = pass::session()
        .execute_logical_plan(plan)
        .await
        .unwrap()
        .collect()
        .await
        .unwrap();
    pretty_format_batches(&rows).unwrap().to_string()
}

/// The type `ty` as a test reads it: the fields of a struct in braces.
fn shape(ty: &DataType) -> String {
    match ty {
        DataType::Struct(fields) => {
            let fields: Vec<String> = (fields.iter())
                .map(|field| format!("{}: {}", field.name(), shape(field.data_type())))
                .collect();
            format!("{{{}}}", fields.join(", "))
        }
        ty => ty.to_string(),
    }
}

/// The names and the types of the columns of the last query of `text`, which has no error.
fn columns(text: &str) -> Vec<String> {
    let plan = projection(text);
    (plan.schema().fields().iter())
        .map(|field| format!("{} {}", field.name(), shape(field.data_type())))
        .collect()
}

/// A scatter of the penguins with the id `dots` and two keys, and bars with the id `bars` and
/// one key.
const MARKS: &str = "\
FROM penguins
|> AGGREGATE mark_symbol(
     x => bill_length_mm, y => island, id => 'dots', keys => ['species', 'body_mass_g']
   ) AS chart;
FROM penguins
|> AGGREGATE mark_bar(x => species, y => COUNT(*), id => 'bars', keys => ['species']) AS chart;
";

#[test]
fn a_read_holds_the_fields_of_the_marks_that_its_statement_names() {
    // The keys have the names and the types of their columns, and a position has a
    // floating-point number for a numeric column and the type of another column.
    let found = columns(&format!(
        "{MARKS}FROM STREAM_NEW(avenger.events) |> SELECT keys.dots, inverted.dots, inverted.bars"
    ));
    assert_eq!(
        found,
        [
            "dots {species: Utf8, body_mass_g: Float64}",
            "dots {x: Float64, y: Utf8}",
            "bars {x: Utf8, y: Float64}",
        ]
    );
    // A statement has a struct column only where it names a mark in it, and a field only of
    // the marks that it names.
    let found = columns(&format!(
        "{MARKS}FROM STREAM_NEW(avenger.events) |> WHERE keys.bars.species = 'Adelie' |> SELECT keys"
    ));
    assert_eq!(found, ["keys {bars: {species: Utf8}}"]);
    let errors = pass::errors(&statement(&format!(
        "{MARKS}FROM STREAM_NEW(avenger.events) |> SELECT inverted"
    )));
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].1, "inverted");
    // A polar mark and a mark of a map have the channels of their coordinate systems.
    let found = columns(
        "FROM penguins
         |> AGGREGATE mark_polar_bar(theta => species, radius => COUNT(*), id => 'wedges') AS chart;
         FROM penguins
         |> AGGREGATE mark_geo_symbol(
              longitude => bill_length_mm, latitude => bill_depth_mm, id => 'quakes',
              coord => geo(projection => 'equal_earth')
            ) AS chart;
         FROM STREAM_NEW(avenger.events) |> SELECT inverted.wedges, inverted.quakes",
    );
    assert_eq!(
        found,
        [
            "wedges {theta: Utf8, radius: Float64}",
            "quakes {longitude: Float64, latitude: Float64}",
        ]
    );
}

#[test]
fn a_path_reads_a_field_behind_a_range_variable_in_backticks_and_through_a_wildcard() {
    let script = "\
FROM penguins
|> AGGREGATE mark_symbol(
     x => bill_length_mm, y => bill_depth_mm, id => 'my-dots', keys => ['species', 'island']
   ) AS chart;
FROM STREAM_NEW(avenger.events) AS e
|> SELECT e.keys.`my-dots`.species, E.Keys.`MY-DOTS`.island AS place, e.inverted.`my-dots`.*";
    assert_eq!(
        columns(script),
        ["species Utf8", "place Utf8", "x Float64", "y Float64"]
    );
    // The measures of a pattern read the fields behind its variables.
    let script = format!(
        "{MARKS}FROM STREAM_NEW(avenger.events)
|> MATCH_RECOGNIZE(
     ORDER BY seq
     MEASURES
       ANY_VALUE(press.keys.dots.species) AS species,
       MAX(drag.inverted.dots.x) AS reach
     PATTERN (press drag+)
     DEFINE
       press AS event.type = 'mouse_down' AND event.mark_id = 'dots',
       drag AS event.type = 'cursor_moved'
   )"
    );
    assert_eq!(columns(&script), ["species Utf8", "reach Float64"]);
}

#[tokio::test]
async fn a_field_is_set_in_the_rows_of_its_mark() {
    let layers = [Some("dots"), None, Some("bars")];
    let positions = ["41.5", "Biscoe", "41.5", "Biscoe", "Gentoo", "12"];
    let click = |mark: Option<&str>, keys: &[&str]| event("click", mark, keys, &layers, &positions);
    let catalog = vec![
        // A click on a dot, on a bar, and on no instance of the plot of the two marks.
        click(Some("dots"), &["Adelie", "3750"]),
        click(Some("bars"), &["Gentoo"]),
        click(None, &[]),
        // A move outside of every plot.
        event("cursor_moved", None, &[], &[], &[]),
    ];
    // The keys of the two marks have other columns, of other types.
    let rows = table_in(
        &catalog,
        &format!(
            "{MARKS}FROM STREAM_NEW(avenger.events)
|> SELECT seq, keys.dots.species AS dot, keys.dots.body_mass_g AS mass, keys.bars.species AS bar
|> ORDER BY seq"
        ),
    )
    .await;
    assert_eq!(
        rows,
        "\
+-----+--------+--------+--------+
| seq | dot    | mass   | bar    |
+-----+--------+--------+--------+
| 1   | Adelie | 3750.0 |        |
| 2   |        |        | Gentoo |
| 3   |        |        |        |
| 4   |        |        |        |
+-----+--------+--------+--------+"
    );
    // A position is set for each named mark of the plot under the pointer, at the place of
    // the mark among the layers of the plot.
    let rows = table_in(
        &catalog,
        &format!(
            "{MARKS}FROM STREAM_NEW(avenger.events)
|> SELECT seq, inverted.dots.x, inverted.dots.y, inverted.bars.x AS bar, inverted.bars.y AS count,
     inverted.dots IS NULL AS outside
|> ORDER BY seq"
        ),
    )
    .await;
    assert_eq!(
        rows,
        "\
+-----+------+--------+--------+-------+---------+
| seq | x    | y      | bar    | count | outside |
+-----+------+--------+--------+-------+---------+
| 1   | 41.5 | Biscoe | Gentoo | 12.0  | false   |
| 2   | 41.5 | Biscoe | Gentoo | 12.0  | false   |
| 3   | 41.5 | Biscoe | Gentoo | 12.0  | false   |
| 4   |      |        |        |       | true    |
+-----+------+--------+--------+-------+---------+"
    );
}

#[tokio::test]
async fn a_read_holds_the_domains_of_the_positions_of_the_marks_that_it_names() {
    // A domain is an array of the type of the position.
    let found = columns(&format!(
        "{MARKS}FROM STREAM_NEW(avenger.events) |> SELECT domain.dots, domain.bars"
    ));
    assert_eq!(
        found,
        [
            "dots {x: List(Float64), y: List(Utf8)}",
            "bars {x: List(Utf8), y: List(Float64)}",
        ]
    );
    let text = |value: &str| Some(value.to_string());
    let events = [
        Event {
            ty: "key_press".to_string(),
            domain_marks: vec![text("dots"), None],
            domain_texts: vec![
                Some(vec![text("32.1"), text("59.6")]),
                Some(vec![text("Biscoe"), text("Dream"), text("Torgersen")]),
                None,
                None,
            ],
            ..Event::default()
        },
        Event {
            ty: "key_press".to_string(),
            ..Event::default()
        },
    ];
    let rows = table_in(
        &events,
        &format!(
            "{MARKS}FROM STREAM_NEW(avenger.events)
|> SELECT seq, domain.dots.x, ARRAY_LENGTH(domain.dots.y) AS islands, domain.bars IS NULL AS no_bars
|> ORDER BY seq"
        ),
    )
    .await;
    assert_eq!(
        rows,
        "\
+-----+--------------+---------+---------+
| seq | x            | islands | no_bars |
+-----+--------------+---------+---------+
| 1   | [32.1, 59.6] | 3       | true    |
| 2   |              |         | true    |
+-----+--------------+---------+---------+"
    );
}

#[test]
fn the_keys_of_two_marks_of_the_same_keys_coalesce() {
    let script = "\
FROM penguins
|> AGGREGATE mark_bar(x => species, y => COUNT(*), id => 'bars', keys => ['species']) AS chart;
FROM penguins
|> AGGREGATE mark_text(x => species, text => species, id => 'crumbs', keys => ['species'])
   AS chart;
FROM STREAM_NEW(avenger.events)
|> SELECT COALESCE(keys.bars, keys.crumbs).species AS species";
    assert_eq!(columns(script), ["species Utf8"]);
}

/// The values of the column at `place` of the table `table`, in the order of its rows.
fn pass_values(table: &str, place: usize) -> Vec<String> {
    (table.lines().skip(3))
        .filter(|line| line.starts_with('|'))
        .map(|line| line.split('|').nth(place + 1).unwrap().trim().to_string())
        .collect()
}

#[tokio::test]
async fn the_text_of_a_key_casts_back_to_its_value() {
    use arrow::compute::cast;
    // A key of each type, whose text the log holds as Arrow casts the value.
    let script = "\
FROM t
|> EXTEND
     DATE '2024-02-29' AS d,
     TIMESTAMP '2024-02-29 13:45:10.123456+00' AS moment,
     0.1 + 0.2 AS f,
     x > 1 AS b
|> AGGREGATE mark_symbol(x => x, y => f, id => 'dots', keys => ['x', 's', 'd', 'moment', 'f', 'b'])
   AS chart;
FROM STREAM_NEW(avenger.events)
|> SELECT
     keys.dots.x = 9007199254740993 AS x,
     keys.dots.s = 'a|b, c' AS s,
     keys.dots.d = DATE '2024-02-29' AS d,
     keys.dots.moment = TIMESTAMP '2024-02-29 13:45:10.123456+00' AS moment,
     keys.dots.f = 0.1 + 0.2 AS f,
     keys.dots.b AS b";
    let value = |array: arrow::array::ArrayRef| -> String {
        let text = cast(&array, &DataType::Utf8).unwrap();
        let text = text.as_any().downcast_ref::<arrow::array::StringArray>();
        text.unwrap().value(0).to_string()
    };
    let moment = arrow::array::TimestampMicrosecondArray::from(vec![1_709_214_310_123_456])
        .with_timezone("UTC");
    let keys = [
        value(Arc::new(arrow::array::Int64Array::from(vec![
            9_007_199_254_740_993,
        ]))),
        "a|b, c".to_string(),
        value(Arc::new(arrow::array::Date32Array::from(vec![19_782]))),
        value(Arc::new(moment)),
        value(Arc::new(arrow::array::Float64Array::from(vec![0.1 + 0.2]))),
        value(Arc::new(arrow::array::BooleanArray::from(vec![true]))),
    ];
    let keys: Vec<&str> = keys.iter().map(String::as_str).collect();
    let catalog = vec![event("click", Some("dots"), &keys, &[], &[])];
    let rows = table_in(&catalog, script).await;
    let values: Vec<String> = (0..6)
        .map(|place| pass_values(&rows, place)[0].clone())
        .collect();
    assert_eq!(values, ["true"; 6], "{rows}");
}

/// The texts of a position are those that a chart app writes: a number as Arrow casts a
/// floating-point number, a time as it casts a timestamp of microseconds at the offset of UTC,
/// and a category as its text.
#[tokio::test]
async fn the_text_of_a_position_casts_back_to_its_value() {
    use arrow::compute::cast;
    let script = "\
FROM t
|> EXTEND DATE '2024-02-29' AS d
|> AGGREGATE mark_symbol(x => d, y => x, id => 'days') AS chart;
FROM t
|> EXTEND TIMESTAMP '2024-02-29 13:45:10.123456+00' AS moment
|> AGGREGATE mark_symbol(x => moment, y => s, id => 'moments') AS chart;
FROM STREAM_NEW(avenger.events)
|> SELECT
     inverted.days.x = TIMESTAMP '2024-02-29 06:00:00+00' AS day,
     inverted.days.y = 0.1 + 0.2 AS number,
     inverted.moments.x = TIMESTAMP '2024-02-29 13:45:10.123456+00' AS moment,
     inverted.moments.y = 'a|b, c' AS category";
    let value = |array: arrow::array::ArrayRef| -> String {
        let text = cast(&array, &DataType::Utf8).unwrap();
        let text = text.as_any().downcast_ref::<arrow::array::StringArray>();
        text.unwrap().value(0).to_string()
    };
    let time = |micros: i64| {
        let time = arrow::array::TimestampMicrosecondArray::from(vec![micros]);
        value(Arc::new(time.with_timezone("+00:00")))
    };
    // A time in a domain of dates holds the time of day.
    let day = time(1_709_186_400_000_000);
    let number = value(Arc::new(arrow::array::Float64Array::from(vec![0.1 + 0.2])));
    let moment = time(1_709_214_310_123_456);
    let events = [
        event("click", None, &[], &[Some("days")], &[&day, &number]),
        event("click", None, &[], &[Some("moments")], &[&moment, "a|b, c"]),
    ];
    let rows = table_in(&events, script).await;
    let values: Vec<Vec<String>> = (0..4).map(|place| pass_values(&rows, place)).collect();
    assert_eq!(values[0], ["true", ""], "{rows}");
    assert_eq!(values[1], ["true", ""], "{rows}");
    assert_eq!(values[2], ["", "true"], "{rows}");
    assert_eq!(values[3], ["", "true"], "{rows}");
}

/// The one error of `text`, and the text at it.
fn error(text: &str) -> (String, String) {
    let errors = pass::errors(&statement(text));
    assert_eq!(errors.len(), 1, "{errors:?}");
    let (message, at) = errors.into_iter().next().unwrap();
    (at, message)
}

#[test]
fn a_path_that_names_no_field_has_the_reason_at_the_name() {
    // A name that is the id of no mark.
    let (at, message) = error(&format!(
        "{MARKS}FROM STREAM_NEW(avenger.events) |> SELECT keys.dot.species"
    ));
    assert_eq!(at, "dot");
    assert!(
        message.starts_with("No mark has the id `dot`, which this path names in `keys`: "),
        "{message}"
    );
    // Beside a mark that the statement names, and behind a range variable.
    let (at, _) = error(&format!(
        "{MARKS}FROM STREAM_NEW(avenger.events) AS e |> SELECT e.inverted.dots.x, e.inverted.lines.x"
    ));
    assert_eq!(at, "lines");
    let (at, message) =
        error("FROM STREAM_NEW(avenger.events) |> WHERE inverted.dots.x > 1 |> AGGREGATE COUNT(*)");
    assert_eq!(at, "dots");
    assert!(
        message.ends_with("the script defines no mark with an `id`"),
        "{message}"
    );
    // A mark of a statement below the read that has an error.
    let errors = pass::errors(
        "CREATE STREAM bad AS (FROM avenger.events |> SELECT keys.dots.species);
         FROM penguins
         |> AGGREGATE mark_symbol(
              x => bill_length_mm, y => depth, id => 'dots', keys => ['species']
            ) AS chart",
    );
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert_eq!(errors[0].1, "dots");
    assert_eq!(
        errors[0].0,
        "The mark `dots` is of a statement below this read that has an error, so the read has no field of the mark"
    );
    assert_eq!(errors[1].1, "depth");
    // A mark without keys has a position and no keys.
    let lines = "FROM penguins
         |> AGGREGATE mark_line(x => bill_length_mm, y => bill_depth_mm, id => 'lines') AS chart;";
    let (at, message) = error(&format!(
        "{lines}FROM STREAM_NEW(avenger.events) |> SELECT inverted.lines.x, keys.lines"
    ));
    assert_eq!(at, "lines");
    assert_eq!(
        message,
        "The mark `lines` has no keys, so `keys` has no field of it: give the mark its keys, as `keys => ['id']`"
    );
    // A field of a mark that the mark does not have keeps its error.
    let (at, message) = error(&format!(
        "{MARKS}FROM STREAM_NEW(avenger.events) |> SELECT keys.dots.island"
    ));
    assert_eq!(at, "island");
    assert!(
        message.starts_with("Field name island does not exist in STRUCT<"),
        "{message}"
    );
}

#[test]
fn two_marks_of_one_id_have_one_field_when_they_have_the_same_fields() {
    let mark = |id: &str, key: &str| {
        format!(
            "FROM penguins
             |> AGGREGATE mark_symbol(
                  x => bill_length_mm, y => bill_depth_mm, id => '{id}', keys => ['{key}']
                ) AS chart;"
        )
    };
    let read = "FROM STREAM_NEW(avenger.events) |> SELECT keys.dots.species";
    let same = format!(
        "{}{}{read}",
        mark("dots", "species"),
        mark("dots", "species")
    );
    assert_eq!(columns(&same), ["species Utf8"]);
    let (at, message) = error(&format!(
        "{}{}FROM STREAM_NEW(avenger.events) |> SELECT keys.dots",
        mark("dots", "species"),
        mark("dots", "island")
    ));
    assert_eq!(at, "dots");
    assert_eq!(
        message,
        "Two marks have the id `dots`, and their keys or their coordinate systems differ, so the field has no one type: give one of the marks another `id`"
    );
    // Two ids that differ only in case are one name of a field.
    let (at, message) = error(&format!(
        "{}{}{read}",
        mark("dots", "species"),
        mark("Dots", "species")
    ));
    assert_eq!(at, "dots");
    assert_eq!(
        message,
        "The ids `dots` and `Dots` of two marks differ only in case, and the name of a field ignores case: give one of the marks another `id`"
    );
}

#[test]
fn a_struct_column_without_a_mark_has_the_help_of_its_rule() {
    let help = ": a read of avenger.events has the column `keys` in a statement that names a mark in it, as `keys.bars`, so the statement that reads avenger.events names the mark";
    // An alias of the whole struct names no mark.
    let (at, message) = error(&format!(
        "{MARKS}FROM STREAM_NEW(avenger.events) |> EXTEND keys AS k |> SELECT k.bars.species"
    ));
    assert_eq!(at, "keys");
    assert_eq!(message, format!("Unrecognized name: keys{help}"));
    // A temporary table has the columns of its own statement.
    let (at, message) = error(&format!(
        "{MARKS}CREATE TABLE clicks (seq INT64) AS (FROM STREAM_NEW(avenger.events) |> SELECT seq);
         FROM clicks |> SELECT keys.bars.species"
    ));
    assert_eq!(at, "keys");
    assert_eq!(message, format!("Unrecognized name: keys{help}"));
    // A script that reads no event has the plain error.
    let (_, message) = error("FROM t |> SELECT keys.bars");
    assert_eq!(message, "Unrecognized name: keys");
}

/// Bars of the penguins with the id `bars` and the key `species`, of the rows that `filter`
/// keeps.
fn bars(filter: &str) -> String {
    format!(
        "FROM penguins
         |> WHERE {filter}
         |> AGGREGATE mark_bar(x => species, y => COUNT(*), id => 'bars', keys => ['species'])
            AS chart"
    )
}

/// The latest click on the bars, as a query of one value.
const PICKED: &str = "FROM STREAM_NEW(avenger.events)
|> WHERE event.type = 'click' AND event.mark_id = 'bars'
|> ORDER BY seq DESC
|> LIMIT 1
|> SELECT keys.bars.species";

#[tokio::test]
async fn a_chart_reads_a_typed_variable_whose_set_names_the_mark_of_the_chart() {
    let script = format!(
        "DECLARE picked STRING;
         SET picked = ({PICKED});
         CREATE TABLE chart AS ({});
         FROM one |> SELECT picked",
        bars("picked IS NULL OR species = picked")
    );
    let analysis = pass::analysis(&script);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
    let marks: Vec<&str> = (analysis.event_marks.iter())
        .map(|mark| mark.id.as_str())
        .collect();
    assert_eq!(marks, ["bars"]);
    // The read holds the keys of the mark below it: the variable is the key of the latest click.
    let click = |species: &str| event("click", Some("bars"), &[species], &[Some("bars")], &[]);
    let catalog = vec![click("Adelie"), click("Gentoo")];
    let rows = pretty_format_batches(&pass::run_delivery(&script, &catalog).await)
        .unwrap()
        .to_string();
    assert_eq!(values(&rows), ["Gentoo"], "{rows}");
    // Before any event, the variable is NULL.
    let rows = table(&script).await;
    assert_eq!(values(&rows), [""], "{rows}");
    // A `DEFAULT` is computed once, so a `DEFAULT` that reads the events is an error at the
    // read, with a help that moves the read to a `SET`.
    let script = format!(
        "DECLARE picked STRING DEFAULT ({PICKED});
         {}",
        bars("species = picked")
    );
    let analysis = pass::analysis(&script);
    assert!(!analysis.diagnostics.is_empty());
}

#[test]
fn a_chart_reads_a_table_with_columns_whose_query_names_the_mark_of_the_chart() {
    let script = format!(
        "CREATE TABLE clicks (seq INT64, species STRING) AS (
           FROM STREAM_NEW(avenger.events)
           |> WHERE event.type = 'click'
           |> SELECT seq, keys.bars.species AS species
         );
         CREATE TABLE latest AS (FROM clicks |> ORDER BY seq DESC |> LIMIT 1);
         CREATE TABLE picked (species STRING) AS (FROM latest |> SELECT species);
         {}",
        bars("species IN (FROM picked |> SELECT species)")
    );
    assert_eq!(pass::errors(&script), []);
    let script = format!(
        "CREATE TABLE clicks (species STRING) AS (
           FROM STREAM_NEW(avenger.events) |> WHERE event.type = 'click' |> SELECT keys.bars.species AS species
         );
         {};
         FROM clicks |> AGGREGATE COUNT(*) AS n GROUP BY species",
        bars("TRUE")
    );
    assert_eq!(pass::errors(&script), []);
    assert_eq!(columns(&script), ["species Utf8View", "n Int64"]);
}

#[test]
fn a_read_waits_for_a_mark_above_it_whose_statement_waits() {
    // The dots read the events of the bars below them, a table with columns reads the events
    // of the dots, and the bars read the table.
    let script = "\
DECLARE choice STRING;
SET choice=(FROM STREAM_NEW(avenger.events) |> ORDER BY seq DESC |> LIMIT 1 |> SELECT keys.bars.species);
FROM penguins |> WHERE species = choice
|> AGGREGATE mark_symbol(
     x => bill_length_mm, y => bill_depth_mm, id => 'dots', keys => ['body_mass_g']
   ) AS chart;
CREATE TABLE picked (mass FLOAT64) AS (
  FROM STREAM_NEW(avenger.events) |> ORDER BY seq DESC |> LIMIT 1 |> SELECT keys.dots.body_mass_g
);
FROM penguins
|> WHERE body_mass_g > (FROM picked |> SELECT mass)
|> AGGREGATE mark_bar(x => species, y => COUNT(*), id => 'bars', keys => ['species']) AS chart";
    assert_eq!(pass::errors(script), []);
    // A mark above the read whose statement has an error.
    let errors = pass::errors(
        "FROM penguins
         |> AGGREGATE mark_symbol(
              x => bill_length_mm, y => depth, id => 'dots', keys => ['species']
            ) AS chart;
         CREATE STREAM bad AS (FROM avenger.events |> SELECT keys.dots.species);",
    );
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert!(errors.iter().any(|(_, at)| at == "depth"), "{errors:?}");
    assert!(
        errors.iter().any(|(msg, at)| at == "dots"
            && msg.contains("The mark `dots` is of a statement")
            && msg.contains("has an error, so the read has no field of the mark")),
        "{errors:?}"
    );
}

#[test]
fn a_cycle_with_no_declaration_has_the_declaration_to_add() {
    // A `DECLARE` without a type whose `DEFAULT` names a mark below it, which reads the
    // variable.
    let errors = pass::errors(&format!(
        "DECLARE picked DEFAULT ({PICKED});
         {}",
        bars("species = picked")
    ));
    assert_eq!(errors[0].1, "bars", "{errors:?}");
    assert_eq!(
        errors[0].0,
        "The statement of the mark `bars` reads the variable `picked`, and `picked` takes its type from this read of the events of the mark: declare `picked` with a type, and read the events in a `SET`, as `DECLARE picked STRING; SET picked = ...`"
    );
    // A way of tables without columns from the statement of the mark back to the read.
    let errors = pass::errors(&format!(
        "CREATE TABLE clicks AS (
           FROM STREAM_NEW(avenger.events)
           |> WHERE event.type = 'click'
           |> SELECT seq, keys.bars.species AS species
         );
         CREATE TABLE latest AS (FROM clicks |> ORDER BY seq DESC |> LIMIT 1);
         {}",
        bars("species IN (FROM latest |> SELECT species)")
    ));
    assert_eq!(errors[0].1, "bars", "{errors:?}");
    assert_eq!(
        errors[0].0,
        "The statement of the mark `bars` reads the table `latest`, and the columns of `latest` take their types from this read of the events of the mark: declare the columns of `latest`, as `CREATE TABLE latest (column TYPE, ...) AS ...`"
    );
    // A statement that reads the events of its own mark.
    let (at, message) = error(&bars(&format!("species = ({PICKED})")));
    assert_eq!(at, "bars");
    assert_eq!(
        message,
        "The statement of the mark `bars` reads the events of the mark, and a statement can't wait for its own marks: read the events in a statement above it, in the `SET` of a variable whose `DECLARE` has a type or in a temporary table that declares its columns"
    );
}

#[test]
fn the_generated_ids_of_a_script_of_several_rounds_are_those_of_one_round() {
    let dots = "FROM penguins
         |> AGGREGATE mark_symbol(
              x => bill_length_mm, y => bill_depth_mm, tools => [select(&f)]
            ) AS chart";
    let analysis = pass::analysis(&format!(
        "DECLARE f SELECTION;
         DECLARE picked STRING;
         IMPORT MODULE avenger.tools.*;
         SET picked = ({PICKED});
         {dots};
         {};
         {dots}",
        bars("picked IS NULL OR species = picked")
    ));
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let marks: Vec<&str> = (analysis.event_marks.iter())
        .map(|mark| mark.id.as_str())
        .collect();
    assert_eq!(marks, ["mark_symbol_1", "bars", "mark_symbol_2"]);
}

/// Dots of the penguins in the panels of a row facet `by_sex` around a column facet `by_island`.
const PANELS: &str = "\
FROM penguins
|> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm, id => 'dots') AS chart
   GROUP BY island, sex
|> AGGREGATE facet_column(chart, island, id => 'by_island') AS chart GROUP BY sex
|> AGGREGATE facet_row(chart, sex, id => 'by_sex') AS chart";

#[test]
fn a_read_holds_the_key_of_each_facet_that_its_statement_names() {
    // A row facet around a column facet, each with the name and the type of its key.
    let found = columns(&format!(
        "{PANELS};
         FROM STREAM_NEW(avenger.events) |> SELECT facet.by_sex, facet.by_island.island, facet"
    ));
    assert_eq!(
        found,
        [
            "by_sex {sex: Utf8}",
            "island Utf8",
            "facet {by_sex: {sex: Utf8}, by_island: {island: Utf8}}",
        ]
    );
    // A wrap, whose key is of another type, over the charts of a temporary table.
    let found = columns(
        "CREATE TABLE charts AS (
           FROM penguins
           |> EXTEND body_mass_g > 4000 AS heavy
           |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm) AS chart
              GROUP BY heavy
         );
         FROM charts |> AGGREGATE facet_wrap(chart, heavy, id => 'weights') AS chart;
         FROM STREAM_NEW(avenger.events) |> SELECT facet.weights",
    );
    assert_eq!(found, ["weights {heavy: Boolean}"]);
    // A facet below the read.
    let found = columns(&format!(
        "CREATE TABLE panels (island STRING) AS (FROM STREAM_NEW(avenger.events) |> SELECT facet.by_island.island);
         {PANELS};
         FROM panels"
    ));
    assert_eq!(found, ["island Utf8View"]);
    // A statement that names no facet does not have the column, and a facet without an `id`
    // has no field.
    let plan = projection(
        "FROM penguins
         |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm) AS chart
            GROUP BY island
         |> AGGREGATE facet_column(chart, island) AS chart;
         FROM STREAM_NEW(avenger.events) |> SELECT *",
    );
    assert!(plan.schema().field_with_unqualified_name("facet").is_err());
}

#[tokio::test]
async fn a_field_of_a_facet_is_set_in_the_rows_of_its_panels() {
    let texts = |values: &[&str]| values.iter().map(|value| Some(value.to_string())).collect();
    let panel = |facets: &[&str], keys: &[&str]| Event {
        ty: "click".to_string(),
        plot_facets: texts(facets),
        facet_texts: texts(keys),
        ..Event::default()
    };
    let catalog = vec![
        panel(&["by_sex", "by_island"], &["female", "Biscoe"]),
        // A plot under one of the facets, and a plot under none.
        panel(&["by_island"], &["Dream"]),
        panel(&[], &[]),
    ];
    let rows = table_in(
        &catalog,
        &format!(
            "{PANELS};
             FROM STREAM_NEW(avenger.events)
             |> SELECT
                  seq, facet.by_sex.sex, facet.by_island.island, facet.by_sex IS NULL AS outside
             |> ORDER BY seq"
        ),
    )
    .await;
    assert_eq!(pass_values(&rows, 1), ["female", "", ""], "{rows}");
    assert_eq!(pass_values(&rows, 2), ["Biscoe", "Dream", ""], "{rows}");
    assert_eq!(pass_values(&rows, 3), ["false", "true", "true"], "{rows}");
}

#[test]
fn a_faceted_chart_reads_a_typed_variable_whose_set_names_its_facet() {
    let script = "DECLARE picked STRING;
         SET picked = (
           FROM STREAM_NEW(avenger.events)
           |> WHERE event.type = 'click'
           |> ORDER BY seq DESC
           |> LIMIT 1
           |> SELECT facet.by_island.island
         );
         FROM penguins
         |> WHERE picked IS NULL OR island != picked
         |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm) AS chart
            GROUP BY island
         |> AGGREGATE facet_column(chart, island, id => 'by_island') AS chart";
    let analysis = pass::analysis(script);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
    let facets: Vec<(&str, String)> = (analysis.event_facets.iter())
        .map(|facet| (facet.id.as_str(), shape(&facet.field_type())))
        .collect();
    assert_eq!(facets, [("by_island", "{island: Utf8}".to_string())]);
    // Without the type of the variable, the read and the facet wait for each other.
    let errors = pass::errors(
        &script
            .replace("DECLARE picked STRING;", "")
            .replace("SET picked = (", "DECLARE picked DEFAULT ("),
    );
    assert_eq!(errors[0].1, "by_island", "{errors:?}");
    assert_eq!(
        errors[0].0,
        "The statement of the facet `by_island` reads the variable `picked`, and `picked` takes its type from this read of the events of the facet: declare `picked` with a type, and read the events in a `SET`, as `DECLARE picked STRING; SET picked = ...`"
    );
}

#[test]
fn a_path_that_names_no_facet_has_the_reason_at_the_name() {
    // A name that is the id of no facet.
    let (at, message) = error(&format!(
        "{PANELS};
         FROM STREAM_NEW(avenger.events) |> SELECT facet.by_species"
    ));
    assert_eq!(at, "by_species");
    assert!(
        message.starts_with("No facet has the id `by_species`, which this path names in `facet`: "),
        "{message}"
    );
    // The id of a mark.
    let (at, message) = error(&format!(
        "{PANELS};
         FROM STREAM_NEW(avenger.events) |> SELECT facet.dots"
    ));
    assert_eq!(at, "dots");
    assert!(
        message.ends_with(
            ". `dots` is the `id` of a mark, whose fields are in `keys`, `inverted`, `domain`, and `size`"
        ),
        "{message}"
    );
    // Two facets of one id whose keys differ.
    let facet = |key: &str| {
        format!(
            "FROM penguins
             |> AGGREGATE mark_symbol(x => bill_length_mm, y => bill_depth_mm) AS chart
                GROUP BY {key}
             |> AGGREGATE facet_column(chart, {key}, id => 'panels') AS chart;"
        )
    };
    let read = "FROM STREAM_NEW(avenger.events) |> SELECT facet.panels";
    let (at, message) = error(&format!("{}{}{read}", facet("island"), facet("sex")));
    assert_eq!(at, "panels");
    assert_eq!(
        message,
        "Two facets have the id `panels`, and their keys differ in name or in type, so the field has no one type: give one of the facets another `id`"
    );
    assert_eq!(
        columns(&format!("{}{}{read}", facet("island"), facet("island"))),
        ["panels {island: Utf8}"]
    );
    // The whole struct behind an alias has the help of the rule.
    let (at, message) = error(&format!(
        "{PANELS};
         FROM STREAM_NEW(avenger.events) |> EXTEND facet AS f |> SELECT f.by_island"
    ));
    assert_eq!(at, "facet");
    assert_eq!(
        message,
        "Unrecognized name: facet: a read of avenger.events has the column `facet` in a statement that names a facet in it, as `facet.panels`, so the statement that reads avenger.events names the facet"
    );
}

/// `OPTIONS (events = ...)` has been removed in favor of `STREAM_CHANGES(<expr>)`.
#[test]
fn options_events_is_rejected_and_stream_changes_observes_variable_updates() {
    let script = "DECLARE gap FLOAT64 DEFAULT 0.5;\n\
                  SET gap = RAND() OPTIONS (every = 1500, events = TRUE);";
    let errors = pass::errors(script);
    assert!(
        errors.iter().any(|(msg, _)| msg.contains("STREAM_CHANGES")),
        "{errors:?}"
    );
    let ok = "DECLARE gap FLOAT64 DEFAULT 0.5;\n\
              SET gap = RAND() OPTIONS (every = 1500);\n\
              DECLARE seen FLOAT64;\n\
              SET seen = STREAM_REDUCE(STREAM_CHANGES(gap), avenger.previous.seen, (s, e) -> e.value);\n\
              FROM one_row |> SELECT seen";
    let analysis = pass::analysis(ok);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
}

/// A `SET` whose read of the events reads its own variable via `avenger.previous` runs with a
/// chart that reads the variable: before any event and after one.
#[tokio::test]
async fn a_set_that_reads_its_own_variable_in_a_read_of_the_events_runs_with_a_chart() {
    let script = "DECLARE v INT64 DEFAULT 5;
         SET v = IFNULL((
           FROM STREAM_NEW(avenger.events)
           |> WHERE event.type = 'click'
           |> ORDER BY seq DESC
           |> LIMIT 1
           |> SELECT seq + avenger.previous.v
         ), avenger.previous.v);
         FROM UNNEST([1.0, 2.0]) AS m
         |> EXTEND v AS cur
         |> AGGREGATE mark_symbol(x => m, y => cur, id => 'track') AS chart";
    pass::run(script)
        .await
        .unwrap_or_else(|errors| panic!("{errors:?}"));
    pass::run_delivery(script, &[event("click", None, &[], &[], &[])]).await;
}

#[test]
fn canvas_events_have_float_positions_even_for_integer_and_constant_inputs() {
    let sql = "FROM UNNEST([1,2]) AS i |> AGGREGATE mark_canvas_symbol(x => i, y => 10, id => 'ball', keys => ['i']) AS chart;
        FROM STREAM_NEW(avenger.events) |> SELECT keys.ball, inverted.ball";
    assert_eq!(
        columns(sql),
        ["ball {i: Int64}", "ball {x: Float64, y: Float64}"]
    );
}

#[test]
fn layout_events_expose_typed_keys_but_no_positions() {
    let script="FROM penguins |> SELECT layout(text_box(species),id=>'choice',interactive=>TRUE,keys=>['species']) AS chart;";
    assert_eq!(
        columns(&format!(
            "{script} FROM STREAM_NEW(avenger.events) |> SELECT keys.choice"
        )),
        ["choice {species: Utf8}"]
    );
    for field in ["inverted", "domain"] {
        let (_, message) = error(&format!(
            "{script} FROM STREAM_NEW(avenger.events) |> SELECT {field}.choice"
        ));
        assert!(message.contains("no positions"), "{message}");
    }
    let (_, message) = error(
        "FROM one_row |> SELECT layout(text_box('A'),id=>'box') AS chart; FROM STREAM_NEW(avenger.events) |> SELECT keys.box",
    );
    assert!(message.contains("interactive"), "{message}");
}

#[tokio::test]
async fn size_events_type_layouts_and_plots_and_subscribe_only_named_ids() {
    use avenger_chart::events::ViewportSubscription;

    let layout_sql = "FROM one_row |> SELECT layout(text_box('A'), id => 'frame') AS chart;
        DECLARE w FLOAT64;
        SET w = (FROM STREAM_NEW(avenger.events) |> WHERE event.type = 'viewport' |> SELECT size.frame.width);
        DECLARE h FLOAT64;
        SET h = (FROM STREAM_NEW(avenger.events) |> WHERE event.type = 'viewport' |> SELECT size.frame.height);
        DECLARE pr FLOAT64;
        SET pr = (FROM STREAM_NEW(avenger.events) |> WHERE event.type = 'viewport' |> SELECT size.frame.pixel_ratio);
        DECLARE no_plot BOOL;
        SET no_plot = (FROM STREAM_NEW(avenger.events) |> WHERE event.type = 'viewport' |> SELECT size.frame.plot_area IS NULL);
        FROM one_row |> SELECT w, h, pr, no_plot";
    let layout_analysis = pass::analysis(layout_sql);
    assert!(
        layout_analysis.diagnostics.is_empty(),
        "{:?}",
        layout_analysis.diagnostics
    );
    assert_eq!(
        layout_analysis.viewport_subscription,
        ViewportSubscription::Ids(["frame".into()].into())
    );
    let mut vp_layout = Event {
        ty: avenger_chart::events::types::VIEWPORT.into(),
        mark_id: Some("frame".into()),
        size_marks: vec![Some("frame".into())],
        size_widths: vec![Some(376.0)],
        size_heights: vec![Some(276.0)],
        plot_widths: vec![None],
        plot_heights: vec![None],
        pixel_ratio: Some(2.0),
        ..Default::default()
    };
    let rows = pass::run_delivery(layout_sql, &[vp_layout.clone()]).await;
    assert_eq!(
        pretty_format_batches(&rows)
            .unwrap()
            .to_string()
            .lines()
            .nth(3)
            .unwrap()
            .trim(),
        "| 376.0 | 276.0 | 2.0 | true    |"
    );

    let plot_sql = "FROM UNNEST([1.0, 2.0]) AS x |> AGGREGATE mark_symbol(x => x, y => x, id => 'dots') AS chart;
        DECLARE w FLOAT64;
        SET w = (FROM STREAM_NEW(avenger.events) |> WHERE event.type = 'viewport' |> SELECT size.dots.width);
        DECLARE h FLOAT64;
        SET h = (FROM STREAM_NEW(avenger.events) |> WHERE event.type = 'viewport' |> SELECT size.dots.height);
        DECLARE pw FLOAT64;
        SET pw = (FROM STREAM_NEW(avenger.events) |> WHERE event.type = 'viewport' |> SELECT size.dots.plot_area.width);
        DECLARE ph FLOAT64;
        SET ph = (FROM STREAM_NEW(avenger.events) |> WHERE event.type = 'viewport' |> SELECT size.dots.plot_area.height);
        FROM one_row |> SELECT w, h, pw, ph";
    let plot_analysis = pass::analysis(plot_sql);
    assert!(
        plot_analysis.diagnostics.is_empty(),
        "{:?}",
        plot_analysis.diagnostics
    );
    assert_eq!(
        plot_analysis.viewport_subscription,
        ViewportSubscription::Ids(["dots".into()].into())
    );
    vp_layout.mark_id = Some("dots".into());
    vp_layout.size_marks = vec![Some("dots".into())];
    vp_layout.size_widths = vec![Some(400.0)];
    vp_layout.size_heights = vec![Some(300.0)];
    vp_layout.plot_widths = vec![Some(320.0)];
    vp_layout.plot_heights = vec![Some(240.0)];
    let rows = pass::run_delivery(plot_sql, &[vp_layout]).await;
    assert_eq!(
        pretty_format_batches(&rows)
            .unwrap()
            .to_string()
            .lines()
            .nth(3)
            .unwrap()
            .trim(),
        "| 400.0 | 300.0 | 320.0 | 240.0 |"
    );

    // Filtering event.type = 'viewport' without naming size.<id> subscribes to All.
    let all_sql = "FROM one_row |> SELECT layout(text_box('A'), id => 'frame') AS chart;
        DECLARE m STRING;
        SET m = (FROM STREAM_NEW(avenger.events) |> WHERE event.type = 'viewport' |> SELECT event.mark_id);
        FROM one_row |> SELECT m";
    assert_eq!(
        pass::analysis(all_sql).viewport_subscription,
        ViewportSubscription::All
    );

    // Ordinary event-reading scripts leave viewport capture disabled.
    let click_sql = "FROM one_row |> SELECT layout(text_box('A'), id => 'frame') AS chart;
        DECLARE m STRING;
        SET m = (FROM STREAM_NEW(avenger.events) |> WHERE event.type = 'click' |> SELECT event.mark_id);
        FROM one_row |> SELECT m";
    assert_eq!(
        pass::analysis(click_sql).viewport_subscription,
        ViewportSubscription::None
    );

    // Unknown ID reports a compile error.
    let (_, message) = error(
        "FROM one_row |> SELECT layout(text_box('A'), id => 'frame') AS chart;
         DECLARE w FLOAT64;
         SET w = (FROM STREAM_NEW(avenger.events) |> SELECT size.nope.width);
         FROM one_row |> SELECT w",
    );
    assert!(message.contains("nope"), "{message}");
}

#[tokio::test]
async fn size_events_isolate_component_instances() {
    use avenger_chart::events::ViewportSubscription;

    let sql = "CREATE COMPONENT pane(label STRING NOT AGGREGATE) BEGIN
        DECLARE w FLOAT64 DEFAULT 0.0;
        SET w = IFNULL((
            FROM STREAM_NEW(avenger.events)
            |> WHERE event.type = 'viewport' AND size.frame.width IS NOT NULL
            |> ORDER BY seq DESC
            |> LIMIT 1
            |> SELECT size.frame.width
        ), avenger.previous.w);
        FROM one_row |> SELECT layout(text_box(CONCAT(label, ':', CAST(CAST(w AS INT64) AS STRING))), id => 'frame') AS view;
    END;
    FROM one_row |> SELECT layout(pane('L', id => 'left'), pane('R', id => 'right')) AS chart";
    let analysis = pass::analysis(sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    assert_eq!(
        analysis.viewport_subscription,
        ViewportSubscription::Ids(["left.frame".into(), "right.frame".into()].into())
    );
    let left = Event {
        ty: avenger_chart::events::types::VIEWPORT.into(),
        mark_id: Some("left.frame".into()),
        size_marks: vec![Some("left.frame".into())],
        size_widths: vec![Some(120.0)],
        size_heights: vec![Some(80.0)],
        plot_widths: vec![None],
        plot_heights: vec![None],
        pixel_ratio: Some(1.0),
        ..Default::default()
    };
    let right = Event {
        ty: avenger_chart::events::types::VIEWPORT.into(),
        mark_id: Some("right.frame".into()),
        size_marks: vec![Some("right.frame".into())],
        size_widths: vec![Some(300.0)],
        size_heights: vec![Some(100.0)],
        plot_widths: vec![None],
        plot_heights: vec![None],
        pixel_ratio: Some(1.0),
        ..Default::default()
    };
    let rows = pass::run_delivery(sql, &[left, right]).await;
    assert_eq!(rows.iter().map(|b| b.num_rows()).sum::<usize>(), 1);
}

#[test]
fn event_field_matches_standard_events_module() {
    let sql = "IMPORT MODULE avenger.events.*;
        DECLARE sample Event;
        CREATE TABLE raw (event Event) AS (FROM STREAM_NEW(avenger.events) |> SELECT event);
        FROM one_row |> SELECT sample;";
    let analysis = pass::analysis(sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "{:?}",
        analysis.diagnostics
    );
    let module_field = analysis
        .statements
        .iter()
        .find_map(|s| match &s.plan {
            avenger_sql::analysis::StatementPlan::Variable { name, plan, .. }
                if name == "sample" =>
            {
                Some(plan.schema().field(0).data_type().clone())
            }
            _ => None,
        })
        .expect("sample variable");
    let expected = avenger_sql::analysis::event_field();
    assert_eq!(&module_field, expected.data_type());
    let raw_meta = analysis
        .statements
        .iter()
        .find_map(|s| match &s.plan {
            avenger_sql::analysis::StatementPlan::Table { name, plan, .. } if name == "raw" => {
                Some(plan.schema().field(0).metadata().clone())
            }
            _ => None,
        })
        .expect("raw table");
    assert_eq!(
        raw_meta.get("ARROW:extension:name").map(String::as_str),
        Some("avenger.union")
    );
    assert_eq!(&raw_meta, expected.metadata());
}

#[tokio::test]
async fn event_union_narrowing_pipe_match_and_module_coexistence() {
    use avenger_chart::events::ViewportSubscription;

    // 1. WHERE event.type = 'click' AND event.button = 'left' narrows `event`,
    //    and rejects invalid fields or invalid literal values.
    let ok_narrow = "CREATE STREAM s AS (FROM avenger.events
        |> WHERE event.type = 'click' AND event.button = 'left'
        |> SELECT event.px, event.modifiers.shift);";
    assert_eq!(pass::errors(ok_narrow), []);

    let bad_field = "CREATE STREAM s AS (FROM avenger.events
        |> WHERE event.type = 'click' AND event.button = 'left'
        |> SELECT event.key);";
    assert!(
        !pass::errors(bad_field).is_empty(),
        "expected event.key error on click"
    );

    let bad_lit = "CREATE STREAM s AS (FROM avenger.events
        |> WHERE event.type = 'clicked');";
    assert!(
        !pass::errors(bad_lit).is_empty(),
        "expected invalid event.type literal error"
    );

    // 2. IMPORT MODULE avenger.events.* coexists cleanly with FROM avenger.events.
    let coexist_sql = format!(
        "IMPORT MODULE avenger.events.*;
         {MARKS}
         CREATE STREAM actions AS (
             FROM avenger.events
             |> MATCH event
                 WHEN {{ type: 'click', modifiers: {{ shift, ... }}, ... }} THEN (
                     |> SELECT keys.dots.species AS species, shift
                 )
                 WHEN KeyEvent {{ key, modifiers: {{ shift, ... }}, ... }} THEN (
                     |> SELECT key AS species, shift
                 )
             END
         );
         DECLARE last_label STRING;
         SET last_label = STREAM_REDUCE(actions, CAST(NULL AS STRING), (_, e) -> CONCAT(e.species, ':', CAST(e.shift AS STRING)));
         FROM one_row |> SELECT last_label;"
    );
    let analysis = pass::analysis(&coexist_sql);
    assert!(
        analysis.diagnostics.is_empty(),
        "coexistence + |> MATCH errors: {:?}",
        analysis.diagnostics
    );

    // 3. MATCH_RECOGNIZE narrowing over avenger.events.
    let mr_sql = "CREATE STREAM s AS (FROM avenger.events
        |> MATCH_RECOGNIZE(
            MEASURES FIRST(press.event.px) AS start_x
            ALL ROWS PER MATCH
            PATTERN (press)
            DEFINE press AS event.type = 'mouse_down' AND event.button = 'left'
        ));";
    assert_eq!(pass::errors(mr_sql), []);

    // 4. Viewport subscription activates for |> MATCH and IS ViewportEvent.
    let vp_match = "IMPORT MODULE avenger.events.*;
        FROM one_row |> SELECT layout(text_box('A'), id => 'frame') AS chart;
        CREATE STREAM vps AS (
            FROM avenger.events
            |> MATCH event
                WHEN { type: 'viewport', mark_id, ... } THEN (|> SELECT mark_id)
            END
        );
        DECLARE m STRING;
        SET m = STREAM_REDUCE(vps, CAST(NULL AS STRING), (_, e) -> e.mark_id);
        FROM one_row |> SELECT m;";
    assert_eq!(
        pass::analysis(vp_match).viewport_subscription,
        ViewportSubscription::All
    );

    let vp_is = "IMPORT MODULE avenger.events.*;
        FROM one_row |> SELECT layout(text_box('A'), id => 'frame') AS chart;
        DECLARE m STRING;
        SET m = (FROM STREAM_NEW(avenger.events) |> WHERE event IS ViewportEvent |> SELECT event.mark_id);
        FROM one_row |> SELECT m;";
    assert_eq!(
        pass::analysis(vp_is).viewport_subscription,
        ViewportSubscription::All
    );

    let vp_struct_pat = "IMPORT MODULE avenger.events.*;
        FROM one_row |> SELECT layout(text_box('A'), id => 'frame') AS chart;
        CREATE STREAM vps AS (
            FROM avenger.events
            |> MATCH event WHEN ViewportEvent { mark_id, ... } THEN (|> SELECT mark_id) END
        );
        DECLARE m STRING;
        SET m = STREAM_REDUCE(vps, CAST(NULL AS STRING), (_, e) -> e.mark_id);
        FROM one_row |> SELECT m;";
    assert_eq!(
        pass::analysis(vp_struct_pat).viewport_subscription,
        ViewportSubscription::All
    );

    let vp_qualified = "IMPORT MODULE avenger.events;
        FROM one_row |> SELECT layout(text_box('A'), id => 'frame') AS chart;
        DECLARE m STRING;
        SET m = (FROM STREAM_NEW(avenger.events) |> WHERE event IS events.ViewportEvent |> SELECT event.mark_id);
        FROM one_row |> SELECT m;";
    assert_eq!(
        pass::analysis(vp_qualified).viewport_subscription,
        ViewportSubscription::All
    );

    // 5. Component focusable check triggers for event IS KeyEvent, qualified events.KeyEvent,
    //    named struct patterns, and OR-patterns on `type`.
    for (label, sql) in [
        (
            "IS KeyEvent",
            "IMPORT MODULE avenger.events.*;
             CREATE COMPONENT c() BEGIN
                 DECLARE k STRING;
                 SET k = (FROM STREAM_NEW(avenger.events) |> WHERE event IS KeyEvent |> SELECT event.key);
                 FROM one_row |> SELECT text_box(IFNULL(k, '')) AS chart;
             END;
             FROM one_row |> SELECT c() AS chart;",
        ),
        (
            "IS events.KeyEvent",
            "IMPORT MODULE avenger.events;
             CREATE COMPONENT c() BEGIN
                 DECLARE k STRING;
                 SET k = (FROM STREAM_NEW(avenger.events) |> WHERE event IS events.KeyEvent |> SELECT event.key);
                 FROM one_row |> SELECT text_box(IFNULL(k, '')) AS chart;
             END;
             FROM one_row |> SELECT c() AS chart;",
        ),
        (
            "WHEN KeyEvent struct pattern",
            "IMPORT MODULE avenger.events.*;
             CREATE COMPONENT c() BEGIN
                 CREATE STREAM ks AS (FROM avenger.events |> MATCH event WHEN KeyEvent { key, ... } THEN (|> SELECT key) END);
                 DECLARE k STRING;
                 SET k = STREAM_REDUCE(ks, CAST(NULL AS STRING), (_, e) -> e.key);
                 FROM one_row |> SELECT text_box(IFNULL(k, '')) AS chart;
             END;
             FROM one_row |> SELECT c() AS chart;",
        ),
        (
            "WHEN FocusEvent struct pattern",
            "IMPORT MODULE avenger.events.*;
             CREATE COMPONENT c() BEGIN
                 CREATE STREAM fs AS (FROM avenger.events |> MATCH event WHEN FocusEvent { mark_id, ... } THEN (|> SELECT mark_id) END);
                 DECLARE k STRING;
                 SET k = STREAM_REDUCE(fs, CAST(NULL AS STRING), (_, e) -> e.mark_id);
                 FROM one_row |> SELECT text_box(IFNULL(k, '')) AS chart;
             END;
             FROM one_row |> SELECT c() AS chart;",
        ),
        (
            "WHEN OR-pattern on type",
            "CREATE COMPONENT c() BEGIN
                 CREATE STREAM ks AS (
                     FROM avenger.events
                     |> MATCH event WHEN { type: 'key_press' | 'key_release', key, ... } THEN (|> SELECT key) END
                 );
                 DECLARE k STRING;
                 SET k = STREAM_REDUCE(ks, CAST(NULL AS STRING), (_, e) -> e.key);
                 FROM one_row |> SELECT text_box(IFNULL(k, '')) AS chart;
             END;
             FROM one_row |> SELECT c() AS chart;",
        ),
    ] {
        let errs = pass::errors(sql);
        assert!(
            errs.iter().any(|(m, _)| m.contains("keyboard focus")),
            "expected keyboard focus error for {label}: {errs:?}"
        );
    }

    // 6. Runtime event packing across pointer (incl. 'back'/'other' + modifiers), wheel,
    //    popup, focus, pointer-end, reload, and unrecognized raw `ty` -> NULL event.
    let runtime_sql = "DECLARE out ARRAY<STRUCT<is_null BOOL, tag STRING>>;
    SET out = (
        FROM STREAM_NEW(avenger.events)
        |> SELECT
            seq,
            event IS NULL AS is_null,
            MATCH event
                WHEN { type: 'click', button, modifiers: { shift, ... }, ... } THEN CONCAT('click:', button, ':', CAST(shift AS STRING))
                WHEN { type: 'mouse_wheel', wheel_x, wheel_y, ... } THEN CONCAT('wheel:', CAST(CAST(wheel_x AS INT64) AS STRING), ',', CAST(CAST(wheel_y AS INT64) AS STRING))
                WHEN { type: 'popup_open', session, ... } THEN CONCAT('popup:', session)
                WHEN { type: 'focus', mark_id, ... } THEN CONCAT('focus:', IFNULL(mark_id, 'none'))
                WHEN { type: 'cursor_left' } THEN 'left'
                WHEN { type: 'reload' } THEN 'reload'
                WHEN { type: 'viewport', settled, ... } THEN CONCAT('viewport:', CAST(settled AS STRING))
                ELSE 'other'
            END AS tag
        |> AGGREGATE ARRAY_AGG(STRUCT(is_null, tag) ORDER BY seq)
    );
    FROM UNNEST(IFNULL(out, [])) AS r |> SELECT 0 AS seq, r.is_null, r.tag";
    let evs = [
        Event {
            ty: "click".into(),
            button: Some("back".into()),
            shift: true,
            ..Default::default()
        },
        Event {
            ty: "mouse_wheel".into(),
            wheel_x: Some(1.0),
            wheel_y: Some(-2.0),
            ..Default::default()
        },
        Event {
            ty: "popup_open".into(),
            popup_session: Some("s1".into()),
            ..Default::default()
        },
        Event {
            ty: "focus".into(),
            mark_id: Some("btn".into()),
            ..Default::default()
        },
        Event {
            ty: "cursor_left".into(),
            ..Default::default()
        },
        Event {
            ty: "reload".into(),
            ..Default::default()
        },
        Event {
            ty: "viewport".into(),
            mark_id: Some("p".into()),
            settled: false,
            ..Default::default()
        },
        Event {
            ty: "viewport".into(),
            mark_id: Some("p".into()),
            settled: true,
            ..Default::default()
        },
        Event {
            ty: "unknown_future_event".into(),
            ..Default::default()
        },
    ];
    let batches = pass::run_delivery(runtime_sql, &evs).await;
    let mut tags = Vec::new();
    for b in &batches {
        let is_null = b
            .column(1)
            .as_any()
            .downcast_ref::<datafusion::arrow::array::BooleanArray>()
            .unwrap();
        let tag = b
            .column(2)
            .as_any()
            .downcast_ref::<datafusion::arrow::array::StringViewArray>()
            .unwrap();
        for r in 0..b.num_rows() {
            tags.push((is_null.value(r), tag.value(r).to_string()));
        }
    }
    assert_eq!(
        tags,
        vec![
            (false, "click:back:true".into()),
            (false, "wheel:1,-2".into()),
            (false, "popup:s1".into()),
            (false, "focus:btn".into()),
            (false, "left".into()),
            (false, "reload".into()),
            (false, "viewport:false".into()),
            (false, "viewport:true".into()),
            (true, "other".into()),
        ]
    );
}

#[test]
fn stream_debounce_analysis_and_validation() {
    // Valid forms: positional wait, named options, partition + flush lambdas, TVF form,
    // composition with STREAM_CHANGES, STREAM_MERGE, STREAM_REDUCE, and CREATE STREAM.
    let valid_sqls = [
        "DECLARE s STRING DEFAULT '' WITH STREAM;
         DECLARE deb STRING DEFAULT '';
         SET deb = STREAM_REDUCE(STREAM_DEBOUNCE(STREAM_CHANGES(s), 200), avenger.previous.deb, (_, r) -> r.value);
         FROM one_row |> SELECT deb",
        "CREATE STREAM ev AS (
           FROM avenger.events
           |> MATCH event WHEN { type: 'click', mark_id, modifiers: { shift, ... }, px, ... } THEN (|> SELECT mark_id, shift, px) END
         );
         CREATE STREAM deb AS (
           FROM STREAM_DEBOUNCE(
             ev,
             wait => 100,
             leading => FALSE,
             trailing => TRUE,
             max_wait => 200,
             partition => r -> r.mark_id,
             flush => r -> r.shift
           )
         );
         DECLARE last_px FLOAT64 DEFAULT 0.0;
         SET last_px = STREAM_REDUCE(deb, avenger.previous.last_px, (_, r) -> COALESCE(r.px, 0.0));
         FROM one_row |> SELECT last_px",
        "CREATE STREAM a (v INT64);
         CREATE STREAM b (v INT64);
         DECLARE out INT64 DEFAULT 0;
         SET out = STREAM_REDUCE(
           STREAM_DEBOUNCE(STREAM_MERGE(a, b), 50, leading => TRUE, trailing => FALSE),
           avenger.previous.out,
           (_, r) -> r.v
         );
         FROM one_row |> SELECT out",
        // IN stream covariant projection exposes declared columns with declared types.
        "CREATE STREAM src (v INT64, secret STRING);
         CREATE COMPONENT watcher(IN s STREAM (v FLOAT64)) BEGIN
           DECLARE last_v FLOAT64 DEFAULT 0.0;
           SET last_v = STREAM_REDUCE(
             STREAM_DEBOUNCE(s, 50, partition => r -> r.v),
             avenger.previous.last_v,
             (_, r) -> r.v
           );
           FROM one_row |> AGGREGATE mark_text(x => 1, y => 1, text => CAST(last_v AS STRING)) AS chart;
         END;
         FROM one_row |> AGGREGATE watcher(src) AS chart",
        // Component using STREAM_DEBOUNCE inside a faceted chart (panels.rs rebinding).
        "CREATE COMPONENT panel_deb(x FLOAT64) BEGIN
           CREATE STREAM clicks AS (
             FROM avenger.events
             |> MATCH event WHEN { type: 'click', mark_id, modifiers: { shift, ... }, px, ... } THEN (|> SELECT mark_id, shift, px) END
           );
           DECLARE last_px FLOAT64 DEFAULT 0.0;
           SET last_px = STREAM_REDUCE(
             STREAM_DEBOUNCE(
               clicks,
               50,
               partition => r -> r.mark_id,
               flush => r -> r.shift
             ),
             avenger.previous.last_px,
             (_, r) -> COALESCE(r.px, 0.0)
           );
           FROM GROUP ROWS |> AGGREGATE mark_symbol(x => x, y => last_px) AS chart;
         END;
         FROM penguins
         |> AGGREGATE panel_deb(bill_length_mm) AS chart
            GROUP BY island
         |> AGGREGATE facet_column(chart, island, id => 'by_island') AS chart",
    ];
    for sql in valid_sqls {
        let analysis = pass::analysis(sql);
        assert!(
            analysis.diagnostics.is_empty(),
            "unexpected diagnostics for {sql}:\n{:?}",
            analysis.diagnostics
        );
    }

    // Invalid forms.
    let invalid_cases = [
        (
            "DECLARE x INT64 DEFAULT 0;
             SET x = STREAM_DEBOUNCE(avenger.events, 100);
             FROM one_row |> SELECT x",
            "STREAM_DEBOUNCE produces a stream, not a scalar value",
        ),
        (
            "FROM STREAM_DEBOUNCE(avenger.events, 100)",
            "STREAM_DEBOUNCE produces a stream. Use FROM STREAM_NEW(STREAM_DEBOUNCE(...))",
        ),
        (
            "CREATE STREAM s AS (FROM STREAM_DEBOUNCE(avenger.events, -1));
             FROM STREAM_NEW(s)",
            "non-negative INT64",
        ),
        (
            "CREATE STREAM s AS (FROM STREAM_DEBOUNCE(avenger.events, 100, leading => FALSE, trailing => FALSE));
             FROM STREAM_NEW(s)",
            "at least one of leading or trailing",
        ),
        (
            "CREATE STREAM s AS (FROM STREAM_DEBOUNCE(avenger.events, 200, max_wait => 100));
             FROM STREAM_NEW(s)",
            "greater than or equal to wait",
        ),
        (
            "CREATE STREAM s AS (FROM STREAM_DEBOUNCE(avenger.events, 100, flush => r -> r.popup_session));
             FROM STREAM_NEW(s)",
            "flush must return BOOL",
        ),
        (
            "CREATE STREAM s AS (FROM STREAM_DEBOUNCE(avenger.events, 100, bog => 1));
             FROM STREAM_NEW(s)",
            "no parameter named `bog`",
        ),
        (
            "DECLARE p STRING DEFAULT 'a';
             CREATE STREAM ev AS (
               FROM avenger.events
               |> MATCH event WHEN { type: 'click', mark_id, ... } THEN (|> SELECT mark_id) END
             );
             CREATE STREAM s AS (FROM STREAM_DEBOUNCE(ev, 100, partition => r -> p));
             FROM one_row |> SELECT p",
            "immutable values",
        ),
        (
            "CREATE STREAM ev AS (
               FROM avenger.events
               |> MATCH event WHEN { type: 'click', mark_id, ... } THEN (|> SELECT mark_id) END
             );
             CREATE STREAM s AS (FROM STREAM_DEBOUNCE(ev, 100, flush => r -> COUNT(*) > 0));
             FROM one_row",
            "Aggregate",
        ),
        (
            "CREATE STREAM src (v INT64, secret STRING);
             CREATE COMPONENT watcher(IN s STREAM (v FLOAT64)) BEGIN
               DECLARE last_v FLOAT64 DEFAULT 0.0;
               SET last_v = STREAM_REDUCE(
                 STREAM_DEBOUNCE(s, 50, partition => r -> r.secret),
                 avenger.previous.last_v,
                 (_, r) -> r.v
               );
               FROM one_row |> AGGREGATE mark_text(x => 1, y => 1, text => CAST(last_v AS STRING)) AS chart;
             END;
             FROM one_row |> AGGREGATE watcher(src) AS chart",
            "secret",
        ),
    ];
    for (sql, expected) in invalid_cases {
        let analysis = pass::analysis(sql);
        assert!(
            analysis
                .diagnostics
                .iter()
                .any(|d| d.message.contains(expected)),
            "expected `{expected}` in diagnostics for {sql}:\n{:?}",
            analysis.diagnostics
        );
    }
}
