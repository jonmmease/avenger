//! The mark functions of avenger-sql: the binding of their calls at planning, and the
//! charts of their rows.

#[path = "common/mounted.rs"]
mod mounted;
use std::{collections::HashMap, sync::Arc};

use arrow::{
    array::{ArrayRef, AsArray, Float64Array, Int64Array, RecordBatch, StringArray, StructArray},
    datatypes::{DataType, Field, Float64Type, Schema},
};
use avenger_chart::{
    charts_from_arrow,
    functions::marks,
    prelude::*,
    proto::{encoding, node},
    Decode, LayerRef, EXTENSION_NAME,
};
use datafusion::{
    datasource::MemTable,
    prelude::{SessionConfig, SessionContext},
};

/// Eight rows in four batches: numbers `a` and `b`, a category `c`, a draw order `k`, strings `s`,
/// a number `m` whose field has metadata, and a struct `st`.
fn batches() -> (Arc<Schema>, Vec<RecordBatch>) {
    let metadata = HashMap::from([("label".to_string(), "Mass".to_string())]);
    let span = DataType::Struct(
        vec![
            Field::new("start", DataType::Float64, true),
            Field::new("end", DataType::Float64, true),
        ]
        .into(),
    );
    let schema = Arc::new(Schema::new(vec![
        Field::new("a", DataType::Float64, false),
        Field::new("b", DataType::Float64, false),
        Field::new("c", DataType::Utf8, false),
        Field::new("k", DataType::Int64, false),
        Field::new("s", DataType::Utf8, false),
        Field::new("m", DataType::Float64, false).with_metadata(metadata),
        Field::new("st", span.clone(), false),
    ]));
    let batch = |rows: &[(f64, f64, &str, i64)]| {
        let starts: ArrayRef = Arc::new(Float64Array::from_iter_values(rows.iter().map(|r| r.0)));
        let ends: ArrayRef = Arc::new(Float64Array::from_iter_values(
            rows.iter().map(|r| r.0 + 1.0),
        ));
        let DataType::Struct(fields) = &span else {
            unreachable!()
        };
        let columns: Vec<ArrayRef> = vec![
            Arc::new(Float64Array::from_iter_values(rows.iter().map(|r| r.0))),
            Arc::new(Float64Array::from_iter_values(rows.iter().map(|r| r.1))),
            Arc::new(StringArray::from_iter_values(rows.iter().map(|r| r.2))),
            Arc::new(Int64Array::from_iter_values(rows.iter().map(|r| r.3))),
            Arc::new(StringArray::from_iter_values(
                rows.iter().map(|r| format!("s{}", r.3)),
            )),
            Arc::new(Float64Array::from_iter_values(
                rows.iter().map(|r| r.1 * 10.0),
            )),
            Arc::new(StructArray::new(fields.clone(), vec![starts, ends], None)),
        ];
        RecordBatch::try_new(schema.clone(), columns).unwrap()
    };
    let batches = vec![
        batch(&[(1.0, 4.0, "p", 7), (2.0, 6.0, "q", 2)]),
        batch(&[(3.0, 5.0, "p", 5), (4.0, 3.0, "q", 0)]),
        batch(&[(5.0, 2.0, "p", 6), (6.0, 1.0, "q", 3)]),
        batch(&[(7.0, 8.0, "p", 1), (8.0, 7.0, "q", 4)]),
    ];
    (schema, batches)
}

/// A session of four partitions with the marks and the table `t`, one batch in each partition.
fn session() -> SessionContext {
    let ctx = SessionContext::new_with_config(SessionConfig::new().with_target_partitions(4));
    avenger_sql::register(&ctx).unwrap();
    let (schema, batches) = batches();
    let partitions = batches.into_iter().map(|batch| vec![batch]).collect();
    let table = MemTable::try_new(schema, partitions).unwrap();
    ctx.register_table("t", Arc::new(table)).unwrap();
    ctx
}

/// The batches of `query`.
async fn run(query: &str) -> datafusion::error::Result<Vec<RecordBatch>> {
    mounted::sql(&session(), query).await?.collect().await
}

/// The charts of the column `chart` of `query`.
async fn charts(query: &str) -> Vec<Chart> {
    let batches = run(query).await.unwrap();
    let mut charts = Vec::new();
    for batch in batches {
        let column = batch.column_by_name("chart").expect("a chart column");
        for chart in charts_from_arrow(column, Decode::Auto).unwrap() {
            charts.push(chart.expect("a chart"));
        }
    }
    charts
}

/// The one chart of `query`.
async fn chart(query: &str) -> Chart {
    let mut charts = charts(query).await;
    assert_eq!(charts.len(), 1, "the query has one chart");
    charts.remove(0)
}

/// The planning error of `query`.
async fn error(query: &str) -> String {
    let result = mounted::sql(&session(), query).await;
    let result = match result {
        Ok(frame) => frame.into_optimized_plan().map(|_| ()),
        Err(error) => Err(error),
    };
    result.expect_err("the query fails to plan").to_string()
}

/// The first layer of the root plot of `chart`.
fn layer(chart: &Chart) -> LayerRef<'_> {
    let Some(node::Node::Plot(plot)) = &chart.root().node else {
        panic!("the root is a plot")
    };
    LayerRef::of(plot).remove(0)
}

/// The table of the first layer of `chart`.
fn table(chart: &Chart) -> &RecordBatch {
    chart.table(layer(chart).table().expect("the layer has a table"))
}

/// The encoding of `channel` of the first layer of `chart`.
fn encoding(chart: &Chart, channel: Channel) -> Option<&encoding::Kind> {
    layer(chart)
        .mark()
        .expect("a mark")
        .encoding(channel)?
        .kind
        .as_ref()
}

fn floats(table: &RecordBatch, column: &str) -> Vec<f64> {
    let column = table.column_by_name(column).expect("the column");
    column.as_primitive::<Float64Type>().values().to_vec()
}

#[tokio::test]
async fn a_call_binds_at_planning_and_keeps_its_name() {
    let ctx = session();
    let query = "FROM t |> AGGREGATE mark_symbol(x => a, y => b)";
    let frame = mounted::sql(&ctx, query).await.unwrap();
    let name = frame.schema().field(0).name().clone();
    let plan = frame.clone().into_optimized_plan().unwrap();
    let display = plan.display_indent().to_string();
    assert!(
        !display.contains("NULL"),
        "the bound call takes only its columns: {display}"
    );
    let batches = frame.collect().await.unwrap();
    let field = batches[0].schema().field(0).clone();
    assert_eq!(field.name(), &name, "the column keeps the name of the call");
    assert_eq!(field.data_type(), &DataType::BinaryView);
    assert_eq!(
        field
            .metadata()
            .get("ARROW:extension:name")
            .map(String::as_str),
        Some(EXTENSION_NAME)
    );
}

#[tokio::test]
async fn a_chart_holds_the_columns_of_its_channels() {
    let chart =
        chart("FROM t |> AGGREGATE mark_symbol(x => a, y => b * 2, color => c) AS chart").await;
    let table = table(&chart);
    let names: Vec<&str> = table
        .schema_ref()
        .fields()
        .iter()
        .map(|f| f.name().as_str())
        .collect();
    assert_eq!(names, ["a", "b * 2", "c"]);
    assert_eq!(table.num_rows(), 8);
    assert!(matches!(
        encoding(&chart, Channel::Y),
        Some(encoding::Kind::ScaledField(field)) if field == "b * 2"
    ));
}

#[tokio::test]
async fn channels_with_one_expression_share_a_column() {
    let chart = chart("FROM t |> AGGREGATE mark_symbol(x => a, y => b, color => a) AS chart").await;
    assert_eq!(table(&chart).num_columns(), 2);
    assert!(matches!(
        encoding(&chart, Channel::Color),
        Some(encoding::Kind::ScaledField(field)) if field == "a"
    ));
}

#[tokio::test]
async fn a_constant_argument_arrives_folded() {
    let chart = chart("FROM t |> AGGREGATE mark_symbol(x => a, y => 2 * 50) AS chart").await;
    let Some(encoding::Kind::ScaledValue(value)) = encoding(&chart, Channel::Y) else {
        panic!("a constant of a position is a scaled value")
    };
    let value = chart.value(value);
    assert_eq!(
        value.as_primitive::<arrow::datatypes::Int64Type>().value(0),
        100
    );
    assert_eq!(table(&chart).num_columns(), 1, "a constant is no column");
}

#[tokio::test]
async fn bare_values_take_the_kinds_of_the_builders() {
    let symbols = chart(
        "FROM t |> AGGREGATE mark_symbol(x => a, y => 3, color => c, fill => 'red') AS chart",
    )
    .await;
    assert!(matches!(
        encoding(&symbols, Channel::X),
        Some(encoding::Kind::ScaledField(field)) if field == "a"
    ));
    assert!(matches!(
        encoding(&symbols, Channel::Y),
        Some(encoding::Kind::ScaledValue(_))
    ));
    assert!(matches!(
        encoding(&symbols, Channel::Color),
        Some(encoding::Kind::ScaledField(field)) if field == "c"
    ));
    assert!(
        matches!(
            encoding(&symbols, Channel::Fill),
            Some(encoding::Kind::DirectValue(_))
        ),
        "a constant of a channel other than a position is drawn as it is"
    );
    let text = chart("FROM t |> AGGREGATE mark_text(text => s, x => a, y => b) AS chart").await;
    assert!(matches!(
        encoding(&text, Channel::Text),
        Some(encoding::Kind::DirectField(field)) if field == "s"
    ));
}

#[tokio::test]
async fn datum_and_value_give_their_kinds() {
    let query = "FROM t |> AGGREGATE mark_symbol(x => value(0.5), y => b, color => datum('p'), fill => value(c), \
                 stroke => value(CAST(NULL AS STRING))) AS chart";
    let chart = chart(query).await;
    assert!(
        matches!(
            encoding(&chart, Channel::X),
            Some(encoding::Kind::DirectValue(_))
        ),
        "a direct position is a fraction of the plot"
    );
    assert!(matches!(
        encoding(&chart, Channel::Color),
        Some(encoding::Kind::ScaledValue(_))
    ));
    assert!(matches!(
        encoding(&chart, Channel::Fill),
        Some(encoding::Kind::DirectField(field)) if field == "c"
    ));
    assert!(
        matches!(
            encoding(&chart, Channel::Stroke),
            Some(encoding::Kind::DirectValue(_))
        ),
        "only a bare NULL leaves its channel unset, and a typed NULL is a value"
    );
}

#[tokio::test]
async fn a_channel_function_keeps_the_kind_of_its_value() {
    // A bare value in a channel function takes the kind that it takes bare.
    let bare =
        chart("FROM t |> AGGREGATE mark_symbol(x => a, y => 0, fill => 'red') AS chart").await;
    let wrapped = chart(
        "FROM t |> AGGREGATE mark_symbol(x => x(a), y => y(0), fill => fill('red')) AS chart",
    )
    .await;
    for channel in [Channel::X, Channel::Y, Channel::Fill] {
        assert_eq!(
            encoding(&bare, channel),
            encoding(&wrapped, channel),
            "{channel:?}"
        );
    }
    assert!(matches!(
        encoding(&wrapped, Channel::Fill),
        Some(encoding::Kind::DirectValue(_))
    ));
    assert!(matches!(
        encoding(&wrapped, Channel::Y),
        Some(encoding::Kind::ScaledValue(_))
    ));
    // `datum` and `value` give their kinds bare and in the channel's function.
    for color in ["datum('Adelie')", "color(datum('Adelie'))"] {
        let query =
            format!("FROM t |> AGGREGATE mark_symbol(x => a, y => b, color => {color}) AS chart");
        let chart = chart(&query).await;
        assert!(
            matches!(
                encoding(&chart, Channel::Color),
                Some(encoding::Kind::ScaledValue(_))
            ),
            "{color}"
        );
    }
    for fill in ["value(c)", "fill(value(c))"] {
        let query =
            format!("FROM t |> AGGREGATE mark_symbol(x => a, y => b, fill => {fill}) AS chart");
        let chart = chart(&query).await;
        assert!(
            matches!(
                encoding(&chart, Channel::Fill),
                Some(encoding::Kind::DirectField(field)) if field == "c"
            ),
            "{fill}"
        );
    }
}

#[tokio::test]
async fn a_null_means_the_same_bare_and_in_a_channel_function() {
    for color in [
        "NULL",
        "color(NULL)",
        "CAST(NULL AS STRING)",
        "color(CAST(NULL AS STRING))",
    ] {
        let query =
            format!("FROM t |> AGGREGATE mark_symbol(x => a, y => b, color => {color}) AS chart");
        let chart = chart(&query).await;
        assert!(encoding(&chart, Channel::Color).is_none(), "{color}");
    }
    // In `datum` or `value`, a typed `NULL` is a value, alone or in a channel function.
    for stroke in [
        "value(CAST(NULL AS STRING))",
        "stroke(value(CAST(NULL AS STRING)))",
    ] {
        let query =
            format!("FROM t |> AGGREGATE mark_symbol(x => a, y => b, stroke => {stroke}) AS chart");
        let chart = chart(&query).await;
        assert!(
            matches!(
                encoding(&chart, Channel::Stroke),
                Some(encoding::Kind::DirectValue(_))
            ),
            "{stroke}"
        );
    }
}

#[tokio::test]
async fn a_channel_function_sets_the_options_of_its_encoding() {
    let query = "FROM t |> AGGREGATE mark_symbol(x => x(a, title => 'A', axis => FALSE), y => b, \
                 color => color(datum('p'), legend => FALSE, title => 'P')) AS chart";
    let chart = chart(query).await;
    let mark = layer(&chart).mark().expect("a mark");
    let x = mark.encoding(Channel::X).expect("x");
    assert_eq!(x.title.as_deref(), Some("A"));
    assert!(x.axis.is_some());
    let color = mark.encoding(Channel::Color).expect("color");
    assert_eq!(color.title.as_deref(), Some("P"));
    assert!(color.legend.is_some());
}

#[tokio::test]
async fn a_null_argument_leaves_its_channel_unset() {
    let chart =
        chart("FROM t |> AGGREGATE mark_symbol(x => a, y => b, color => NULL) AS chart").await;
    assert!(encoding(&chart, Channel::Color).is_none());
}

#[tokio::test]
async fn a_named_argument_after_an_omitted_one_binds() {
    let chart =
        chart("FROM t |> AGGREGATE mark_symbol(x => a, y => b, opacity => a) AS chart").await;
    assert_eq!(table(&chart).num_rows(), 8);
}

#[tokio::test]
async fn the_draw_order_survives_a_partial_aggregation() {
    let query = "FROM t |> AGGREGATE mark_symbol(x => a, y => b ORDER BY k DESC) AS chart";
    let chart = chart(query).await;
    let table = table(&chart);
    assert_eq!(table.num_columns(), 2, "the order keys are no columns");
    assert_eq!(floats(table, "a"), [1.0, 5.0, 3.0, 8.0, 6.0, 2.0, 7.0, 4.0]);
}

#[tokio::test]
async fn group_by_gives_a_chart_for_each_group() {
    let batches =
        run("FROM t |> AGGREGATE mark_bar(x => c, y => a) AS chart GROUP BY c |> ORDER BY c")
            .await
            .unwrap();
    let batch = arrow::compute::concat_batches(&batches[0].schema(), &batches).unwrap();
    let charts = charts_from_arrow(batch.column_by_name("chart").unwrap(), Decode::Auto).unwrap();
    assert_eq!(charts.len(), 2);
    for (chart, expected) in charts
        .iter()
        .zip([[1.0, 3.0, 5.0, 7.0], [2.0, 4.0, 6.0, 8.0]])
    {
        let mut values = floats(table(chart.as_ref().unwrap()), "a");
        values.sort_by(f64::total_cmp);
        assert_eq!(values, expected);
    }
}

#[tokio::test]
async fn a_where_selects_the_rows() {
    let chart =
        chart("FROM t |> WHERE c = 'p' |> AGGREGATE mark_symbol(x => a, y => b) AS chart").await;
    assert_eq!(table(&chart).num_rows(), 4);
}

#[tokio::test]
async fn a_call_builds_the_chart_of_its_builder() {
    let chart = chart("FROM t |> AGGREGATE mark_bar(x => c, y => a ORDER BY k) AS chart").await;
    let table = table(&chart).clone();
    let layer = CartesianLayer::bar(table, BarMark::builder().x("c").y("a"));
    // A chart of avenger-sql names GoogleSQL's syntaxes of format patterns.
    let expected = Chart::builder(Plot::cartesian([layer]))
        .number_format_syntax("googlesql")
        .datetime_format_syntax("googlesql")
        .build()
        .unwrap();
    assert_eq!(chart, expected);
}

#[tokio::test]
async fn field_metadata_and_struct_types_reach_the_layer_table() {
    let chart = chart("FROM t |> AGGREGATE mark_bar(x => st, y => m) AS chart").await;
    let schema = table(&chart).schema();
    assert!(matches!(
        schema.field_with_name("st").unwrap().data_type(),
        DataType::Struct(_)
    ));
    let metadata = schema.field_with_name("m").unwrap().metadata();
    assert_eq!(metadata.get("label").map(String::as_str), Some("Mass"));
}

#[tokio::test]
async fn every_mark_builds_a_chart_of_its_channels() {
    let names: Vec<&str> = marks().iter().map(|mark| mark.name).collect();
    assert!(names.contains(&"mark_bar") && names.contains(&"mark_polar_bar"));
    assert!(names.contains(&"mark_geo_shape") && names.contains(&"mark_geo_symbol"));
    // A geo mark needs `coord`, which the tests of the constructors give, a canvas shape needs a
    // GeoArrow column, and a raster mark needs a Raster2D or list column, which their own tests
    // give.
    for name in names.into_iter().filter(|name| {
        !name.starts_with("mark_geo_") && *name != "mark_canvas_shape" && *name != "mark_raster"
    }) {
        // The required channels take strings, which every one of them takes, and the positions
        // are numbers, or the categories that a rect spans the bands of.
        let required = match name {
            "mark_text" | "mark_polar_text" | "mark_canvas_text" => "text => s, ",
            "mark_image" | "mark_polar_image" | "mark_canvas_image" => "image => s, ",
            "mark_path" | "mark_polar_path" | "mark_canvas_path" => "path => s, ",
            _ => "",
        };
        let positions = match name {
            "mark_canvas_rect" => "x => a, y => b, width => 4, height => 3",
            "mark_rect" => "x => c, y => s",
            "mark_polar_rect" => "theta => c, radius => s",
            "mark_polar_bar" => "theta => c, radius => a",
            _ if name.starts_with("mark_polar_") => "theta => a, radius => b",
            _ => "x => a, y => b",
        };
        let query = format!("FROM t |> AGGREGATE {name}({required}{positions}) AS chart");
        let charts = charts(&query).await;
        let chart = &charts[0];
        let layer = layer(chart);
        // The mark's kind: its name without `mark_` and its coordinate system's prefix.
        let kind = name.strip_prefix("mark_").unwrap();
        let expected = kind
            .strip_prefix("polar_")
            .or_else(|| kind.strip_prefix("canvas_"))
            .unwrap_or(kind);
        assert_eq!(layer.mark().unwrap().name(), expected, "{query}");
        assert_eq!(table(chart).num_rows(), 8, "{query}");
    }
}

#[tokio::test]
async fn invalid_calls_fail_at_planning() {
    for (query, expected) in [
        (
            "FROM t |> AGGREGATE mark_text(text => NULL, x => a)",
            "mark_text() needs a value for `text`",
        ),
        (
            "FROM t |> AGGREGATE mark_symbol(DISTINCT a, b)",
            "symbol does not support DISTINCT",
        ),
        (
            "FROM t |> AGGREGATE mark_symbol(x => value(a) + 1, y => b)",
            "value() is the whole value",
        ),
        (
            "FROM t |> AGGREGATE mark_symbol(x => datum(value(1)), y => b)",
            "value() is the whole value",
        ),
        (
            "FROM t |> AGGREGATE mark_symbol(x => x(x(a)), y => b)",
            "`value` takes no constructor, not `x(...)`",
        ),
        (
            "FROM t |> AGGREGATE mark_text(text => datum('s'), x => a)",
            "datum() needs a channel with a scale, and `text` of mark_text() has none",
        ),
        (
            "FROM t |> AGGREGATE mark_symbol(x => a, y => b, color => datum(c))",
            "datum() takes a constant, and `color` of mark_symbol() holds `c`",
        ),
    ] {
        let message = error(query).await;
        assert!(message.contains(expected), "{query}: {message}");
    }
}

#[tokio::test]
async fn order_orders_a_path_and_order_by_draws_the_rows() {
    // The `order` channel of a line orders its path by a column.
    let line = chart("FROM t |> AGGREGATE mark_line(x => a, y => b, order => k) AS chart").await;
    assert!(matches!(
        encoding(&line, Channel::Order),
        Some(encoding::Kind::DirectField(field)) if field == "k"
    ));
    // A mark without a path has no `order`, and its error names `ORDER BY`.
    let message =
        error("FROM t |> AGGREGATE mark_symbol(x => a, y => b, order => k) AS chart").await;
    assert!(
        message.contains("symbol has no parameter named `order`")
            && message.contains("`ORDER BY` of the call gives the draw order of the rows"),
        "{message}"
    );
}

#[tokio::test]
async fn a_polar_text_takes_a_text_orient_or_an_angle() {
    let orient = |chart: &Chart| match layer(chart) {
        LayerRef::Polar(avenger_chart::proto::PolarLayer {
            mark: Some(avenger_chart::proto::polar_layer::Mark::Text(text)),
            ..
        }) => text.text_orient,
        _ => panic!("the layer draws polar texts"),
    };
    let tangential = chart(
        "FROM t
         |> AGGREGATE mark_polar_text(text => s, theta => a, radius => b, text_orient => 'tangential') AS chart",
    )
    .await;
    assert_eq!(
        orient(&tangential),
        avenger_chart::proto::PolarTextOrient::Tangential as i32
    );
    let turned = chart(
        "FROM t |> AGGREGATE mark_polar_text(text => s, theta => a, radius => b, angle => a) AS chart",
    )
    .await;
    assert!(matches!(
        encoding(&turned, Channel::Angle),
        Some(encoding::Kind::ScaledField(field)) if field == "a"
    ));
    let message = match run("FROM t
         |> AGGREGATE mark_polar_text(
              text => s,
              theta => a,
              radius => b,
              text_orient => 'radial',
              angle => a,
            ) AS chart")
    .await
    {
        Ok(_) => panic!("a polar text with a text orient and an angle is invalid"),
        Err(error) => error.to_string(),
    };
    assert!(message.contains("not both"), "{message}");
}

#[tokio::test]
async fn a_mark_of_constants_draws_an_instance_for_each_row_of_its_group() {
    for (query, rows) in [
        (
            "FROM t |> AGGREGATE mark_symbol(x => 1, y => 2) AS chart",
            vec![8],
        ),
        (
            "FROM t |> LIMIT 1 |> AGGREGATE mark_rect(x => value(0), x2 => value(1), \
             y => value(0), y2 => value(0.5)) AS chart",
            vec![1],
        ),
        (
            "FROM t |> AGGREGATE mark_symbol(x => value(0.5), y => 2) AS chart GROUP BY c",
            vec![4, 4],
        ),
        (
            "FROM t |> AGGREGATE mark_symbol(x => 1, y => 2 ORDER BY a) AS chart",
            vec![8],
        ),
        (
            "FROM t |> WHERE a > 100 |> AGGREGATE mark_symbol(x => 1, y => 2) AS chart",
            vec![0],
        ),
    ] {
        let found: Vec<usize> = (charts(query).await.iter())
            .map(|chart| {
                let table = table(chart);
                assert_eq!(table.num_columns(), 0, "{query}");
                table.num_rows()
            })
            .collect();
        assert_eq!(found, rows, "{query}");
    }
}

#[tokio::test]
async fn an_empty_group_gives_a_chart_of_no_rows() {
    let chart =
        chart("FROM t |> WHERE a > 100 |> AGGREGATE mark_symbol(x => a, y => b) AS chart").await;
    assert_eq!(table(&chart).num_rows(), 0);
}

#[tokio::test]
async fn a_mark_call_places_its_options_on_its_plot_and_its_layer() {
    let chart = chart(
        "IMPORT MODULE avenger.tools.*;\n\
         FROM t |> AGGREGATE mark_symbol(x => a, y => b, title => 'Points', \
         tools => [navigate(), tooltip(nearest => TRUE, max_radius => 20)], width => 200, \
         id => 'points') AS chart",
    )
    .await;
    let Some(node::Node::Plot(plot)) = &chart.root().node else {
        panic!("the root is a plot")
    };
    assert_eq!(plot.title.as_ref().unwrap().text, "Points");
    assert_eq!(plot.width, Some(200.0));
    // The navigation stays on the plot, and the tooltip acts on the call's layer.
    assert!(matches!(
        plot.tools.as_slice(),
        [avenger_chart::proto::Tool {
            kind: Some(avenger_chart::proto::tool::Kind::Navigate(_)),
        }]
    ));
    let Some(avenger_chart::proto::plot::Coord::Cartesian(cartesian)) = &plot.coord else {
        panic!("a Cartesian plot")
    };
    let layer = &cartesian.layers[0];
    assert_eq!(layer.id, "points");
    let [avenger_chart::proto::LayerTool {
        kind: Some(avenger_chart::proto::layer_tool::Kind::Tooltip(tooltip)),
    }] = layer.tools.as_slice()
    else {
        panic!("the layer has one tooltip")
    };
    assert!(tooltip.nearest);
    assert_eq!(tooltip.max_radius, Some(20.0));
}

#[tokio::test]
async fn a_select_tool_takes_a_selection_that_the_script_declares() {
    // A string names no selection of the script, so the chart could declare none.
    let message = run("IMPORT MODULE avenger.tools.*;\n\
         FROM t |> AGGREGATE mark_symbol(x => a, y => b, id => 'points', \
         tools => [select('brush', type => interval(channels => ['x']))]) \
         AS chart")
    .await
    .unwrap_err()
    .to_string();
    assert!(
        message.contains("a select tool writes a selection that the script declares"),
        "{message}"
    );
}

#[tokio::test]
async fn an_option_of_a_mark_is_a_constant() {
    let message =
        error("FROM t |> AGGREGATE mark_symbol(x => a, y => b, title => s) AS chart").await;
    assert!(message.contains("plan-time constant"), "{message}");
}

#[tokio::test]
async fn canvas_positions_are_direct_and_layers_share_a_view_box() {
    let chart = chart(
        "FROM t |> AGGREGATE layer(
      mark_canvas_rect(x => a, y => b, width => 2, height => 4, color => c,
        coord => canvas(view_box => [0, 0, 100, 50])),
      mark_canvas_symbol(x => k, y => 4, keys => ['k'], id => 'ball', coord => canvas(view_box => [100, 50])),
      width => 300, height => 300) AS chart",
    )
    .await;
    assert!(matches!(
        encoding(&chart, Channel::X),
        Some(encoding::Kind::DirectField(_))
    ));
    assert!(matches!(
        encoding(&chart, Channel::Color),
        Some(encoding::Kind::ScaledField(_))
    ));
    let Some(node::Node::Plot(plot)) = &chart.root().node else {
        panic!()
    };
    let Some(avenger_chart::proto::plot::Coord::Canvas(canvas)) = &plot.coord else {
        panic!()
    };
    assert_eq!(canvas.layers.len(), 2);
    assert_eq!(
        canvas.options.as_ref().unwrap().bounds(),
        Some([0., 0., 100., 50.])
    );
    assert_eq!(canvas.layers[1].keys, ["k"]);
    assert_eq!(Chart::from_bytes(chart.to_bytes().unwrap()).unwrap(), chart);
}

#[tokio::test]
async fn canvas_rejects_ambiguous_geometry_and_scaled_positions() {
    for call in [
        "mark_canvas_rect(x => a, x2 => b, width => 3)",
        "mark_canvas_symbol(x => datum(1))",
        "mark_canvas_symbol(x => x(a, axis => FALSE))",
        "mark_canvas_symbol(x => s)",
        "mark_canvas_symbol(x => a, coord => canvas(view_box => [1e40, 1e40]))",
        "mark_canvas_symbol(x => a, coord => canvas(view_box => [1e-30, 1e30]))",
        "mark_canvas_symbol(x => a, coord => canvas(view_box => [10, 0]))",
        "mark_canvas_symbol(x => a, tools => [navigate()])",
        "layer(mark_canvas_symbol(x => a), mark_symbol(x => a))",
        "layer(mark_canvas_symbol(coord => canvas(view_box => [10, 5])), mark_canvas_symbol(coord => canvas(view_box => [20, 5])))",
    ] {
        let query = format!("IMPORT MODULE avenger.tools.*; FROM t |> AGGREGATE {call} AS chart");
        assert!(run(&query).await.is_err(), "{query}");
    }
}

#[tokio::test]
async fn canvas_positions_do_not_inherit_axis_titles() {
    for sql in [
        "FROM t |> AGGREGATE mark_canvas_symbol(x => AVG(a), y => MAX(b)) AS chart",
        "CREATE AGGREGATE FUNCTION dots(px FLOAT64, py FLOAT64) AS ((
            FROM GROUP ROWS |> AGGREGATE mark_canvas_symbol(x => px, y => py)
        ));
        FROM t |> AGGREGATE dots(a, b) AS chart",
    ] {
        let drawn = chart(sql).await;
        assert!(matches!(
            encoding(&drawn, Channel::X),
            Some(encoding::Kind::DirectField(_))
        ));
    }
}

#[tokio::test]
async fn a_canvas_selects_by_keys_only() {
    for kind in [
        "point()",
        "point(channels => ['color'])",
        "interval()",
        "lasso(keyed => TRUE)",
    ] {
        let sql = format!(
            "DECLARE picked SELECTION;
            IMPORT MODULE avenger.tools.*;
            FROM t |> AGGREGATE mark_canvas_symbol(
              x => a, color => c, id => 'dots', keys => ['k'],
              tools => [select(&picked, type => {kind})]) AS chart"
        );
        let result = run(&sql).await;
        match kind {
            "point()" => {
                result.unwrap();
            }
            _ => {
                let message = result.unwrap_err().to_string();
                assert!(
                    message.contains("a canvas selects by keys"),
                    "{kind}: {message}"
                );
            }
        }
    }
}

#[tokio::test]
async fn layer_can_replace_a_flexible_width_and_a_fixed_height() {
    let result = chart(
        "FROM t |> AGGREGATE layer(
         mark_symbol(x => a, min_width => 60, preferred_width => 160, max_width => 180, height => 40),
         mark_symbol(x => a, max_width => 200),
         width => 240, preferred_height => 80) AS chart",
    )
    .await;
    let Some(node::Node::Plot(plot)) = &result.root().node else {
        panic!()
    };
    assert_eq!(
        (
            plot.width,
            plot.min_width,
            plot.preferred_width,
            plot.max_width
        ),
        (Some(240.), None, None, None)
    );
    assert_eq!((plot.height, plot.preferred_height), (None, Some(80.)));
}

#[tokio::test]
async fn cartesian_layers_share_range_and_plot_size_options() {
    let result = chart(
        "FROM t |> AGGREGATE layer(
       mark_symbol(x => a, coord => cartesian(inset_x => 7), min_width => 60),
       mark_symbol(y => b, coord => cartesian(inset_y => 4), preferred_height => 28),
       preferred_width => 160, max_width => 320, min_height => 14) AS chart",
    )
    .await;
    let Some(node::Node::Plot(plot)) = &result.root().node else {
        panic!()
    };
    assert_eq!(
        (plot.min_width, plot.preferred_width, plot.max_width),
        (Some(60.), Some(160.), Some(320.))
    );
    assert_eq!(
        (plot.min_height, plot.preferred_height),
        (Some(14.), Some(28.))
    );
    let Some(avenger_chart::proto::plot::Coord::Cartesian(cartesian)) = &plot.coord else {
        panic!()
    };
    let options = cartesian.options.as_ref().unwrap();
    assert_eq!((options.inset_x, options.inset_y), (Some(7.), Some(4.)));
    assert_eq!(
        Chart::from_bytes(result.to_bytes().unwrap()).unwrap(),
        result
    );
    for call in [
        "mark_symbol(x => a, coord => cartesian(inset_x => -1))",
        "mark_symbol(x => a, width => 50, min_width => 30)",
        "mark_symbol(x => a, min_height => 40, max_height => 30)",
        "mark_symbol(x => a, preferred_width => 80, max_width => 60)",
        "layer(mark_symbol(x => a, coord => cartesian(inset_x => 1)), mark_symbol(x => a, coord => cartesian(inset_x => 2)))",
    ] {
        let sql=format!("FROM t |> AGGREGATE {call} AS chart");
        assert!(run(&sql).await.is_err(),"{sql}");
    }
}

#[tokio::test]
async fn a_misplaced_inset_points_to_the_cartesian_options() {
    for call in [
        "mark_symbol(x => a, inset_x => 7)",
        "layer(mark_symbol(x => a), inset_x => 7)",
    ] {
        let message = run(&format!("FROM t |> AGGREGATE {call} AS chart"))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            message.contains("coord => cartesian(inset_x => 7)"),
            "{message}"
        );
    }
}

#[tokio::test]
async fn a_canvas_shape_takes_a_geoarrow_column() {
    // One point at (3, 4) as little-endian WKB, in a column whose field names `geoarrow.wkb`.
    let mut point = vec![1u8, 1, 0, 0, 0];
    point.extend(3.0f64.to_le_bytes());
    point.extend(4.0f64.to_le_bytes());
    let field = Field::new("geometry", DataType::Binary, true).with_metadata(
        [(
            "ARROW:extension:name".to_string(),
            "geoarrow.wkb".to_string(),
        )]
        .into(),
    );
    let schema = Arc::new(Schema::new(vec![field]));
    let column = Arc::new(arrow::array::BinaryArray::from_vec(vec![point.as_slice()]));
    let batch = RecordBatch::try_new(schema.clone(), vec![column]).unwrap();
    let ctx = session();
    let table = MemTable::try_new(schema, vec![vec![batch]]).unwrap();
    ctx.register_table("shapes", Arc::new(table)).unwrap();
    let query = "FROM shapes |> AGGREGATE mark_canvas_shape(\
                 geometry => geometry, coord => canvas(view_box => [240, 120])) AS chart";
    let batches = (mounted::sql(&ctx, query).await.unwrap().collect().await).unwrap();
    let column = batches[0].column_by_name("chart").expect("a chart column");
    let chart = (charts_from_arrow(column, Decode::Auto).unwrap().remove(0)).expect("a chart");
    let layer = layer(&chart);
    assert_eq!(layer.kind(), avenger_chart::CoordKind::Canvas);
    assert_eq!(layer.mark().unwrap().name(), "shape");
}
