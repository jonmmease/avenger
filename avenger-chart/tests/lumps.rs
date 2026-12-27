//! Columns of lumps: the categorical scales that they infer and take, and the encodings that
//! cannot read them.

use std::sync::Arc;

use arrow::{
    array::{Float64Array, Int64Array, RecordBatch, StringArray},
    datatypes::{DataType, Field, Fields},
};
use avenger_chart::{lump, prelude::*, proto::scale, ChartError};

/// Ports by tons, lumped to the top 2: Rotterdam and Hamburg are kept, and Antwerp and Le Havre
/// are the Other group.
fn ports() -> RecordBatch {
    let lumps = lump::pack(
        Arc::new(StringArray::from(vec![
            Some("Rotterdam"),
            Some("Hamburg"),
            None,
            None,
        ])),
        Arc::new(StringArray::from(vec![
            None,
            None,
            Some("Other"),
            Some("Other"),
        ])),
        Arc::new(Float64Array::from(vec![40.0, 30.0, 25.0, 25.0])),
        Arc::new(Int64Array::from(vec![1, 1, 2, 2])),
        None,
    );
    RecordBatch::try_from_iter([
        ("port", lumps),
        (
            "tons",
            Arc::new(Float64Array::from(vec![40.0, 30.0, 15.0, 10.0])),
        ),
    ])
    .unwrap()
}

fn bars(x: EncodingBuilder) -> Result<Chart, ChartError> {
    let bars = CartesianLayer::bar(ports(), BarMark::builder().x(x).y("tons"));
    Chart::builder(Plot::cartesian([bars])).build()
}

/// The scale type of the encoding of `channel` of the first mark of `chart`.
fn scale_type(chart: &Chart, x: bool) -> scale::Type {
    let resolved = chart.resolve();
    let group = resolved
        .scales
        .iter()
        .find(|group| (group.channel == Channel::X) == x)
        .expect("a scale of the channel");
    group.spec.r#type.clone().expect("an inferred type")
}

#[track_caller]
fn invalid(built: Result<Chart, ChartError>, path: &str, reason: &str) {
    match built {
        Err(ChartError::Invalid {
            path: at,
            reason: why,
        }) => {
            assert_eq!(at, path, "the error names the path ({why})");
            assert!(why.contains(reason), "`{why}` says `{reason}`");
        }
        other => panic!("expected an error at {path}, got {other:?}"),
    }
}

#[test]
fn a_lump_is_a_tagged_union() {
    let port = ports().column(0).clone();
    assert!(lump::is_lump(port.data_type()));
    assert_eq!(lump::values_type(port.data_type()), DataType::Utf8);
    let DataType::Struct(outer) = port.data_type() else {
        panic!("expected struct");
    };
    assert!(!outer[0].is_nullable(), "__tag must be non-nullable");
    assert_eq!(
        outer[0].metadata().get("ARROW:extension:name").map(String::as_str),
        Some("avenger.union")
    );
    let DataType::Struct(kept_fields) = outer[1].data_type() else {
        panic!("expected kept struct");
    };
    let DataType::Struct(other_fields) = outer[2].data_type() else {
        panic!("expected other struct");
    };
    assert_eq!(
        kept_fields[0]
            .metadata()
            .get("ARROW:extension:metadata")
            .map(String::as_str),
        Some("\"kept\"")
    );
    assert_eq!(
        other_fields[0]
            .metadata()
            .get("ARROW:extension:metadata")
            .map(String::as_str),
        Some("\"other\"")
    );
    let others = lump::others(&port).unwrap();
    assert_eq!(
        others.iter().collect::<Vec<_>>(),
        [Some(false), Some(false), Some(true), Some(true)]
    );
    let keys = lump::keys(&port).unwrap();
    assert_eq!(keys.data_type(), &lump::key_type(port.data_type()).unwrap());
    // A struct of another shape, such as a span, is not a lump.
    let span = DataType::Struct(Fields::from(vec![
        Field::new("start", DataType::Float64, true),
        Field::new("end", DataType::Float64, true),
    ]));
    assert!(!lump::is_lump(&span));
    // A tagged-union struct with the same field names but wrong literal tags is not a lump.
    let wrong_tag = DataType::Struct(Fields::from(vec![
        Field::new("__tag", DataType::Int8, false),
        Field::new(
            "_0",
            DataType::Struct(Fields::from(vec![
                Field::new("kind", DataType::Utf8View, true),
                Field::new("value", DataType::Utf8, true),
                Field::new("weight", DataType::Float64, true),
            ])),
            true,
        ),
        Field::new(
            "_1",
            DataType::Struct(Fields::from(vec![
                Field::new("kind", DataType::Utf8View, true),
                Field::new("label", DataType::Utf8View, true),
                Field::new("weight", DataType::Float64, true),
                Field::new("category_count", DataType::Int64, true),
            ])),
            true,
        ),
    ]));
    assert!(!lump::is_lump(&wrong_tag));
}

#[test]
fn a_lump_infers_a_categorical_scale() {
    let chart = bars(Encoding::scaled_field("port")).unwrap();
    assert!(matches!(scale_type(&chart, true), scale::Type::Band(_)));

    let symbols = CartesianLayer::symbol(
        ports(),
        SymbolMark::builder().x("tons").y("tons").color("port"),
    );
    let chart = Chart::builder(Plot::cartesian([symbols])).build().unwrap();
    let resolved = chart.resolve();
    let color = (resolved.scales.iter())
        .find(|group| group.channel == Channel::Color)
        .unwrap();
    assert!(matches!(color.spec.r#type, Some(scale::Type::Ordinal(_))));
}

#[test]
fn a_lump_takes_only_a_categorical_scale() {
    let path = "root.plot.cartesian.layers[0].bar.x.scale";
    invalid(
        bars(Encoding::scaled_field("port").scale(Scale::builder().linear(LinearScale::builder()))),
        path,
        "a column of lumps",
    );
    invalid(
        bars(
            Encoding::scaled_field("port")
                .scale(Scale::builder().nested_band(NestedBandScale::builder())),
        ),
        path,
        "a column of lumps",
    );
    // A lump goes through its scale, so it is never a direct field.
    let symbols = CartesianLayer::symbol(
        ports(),
        SymbolMark::builder()
            .x("tons")
            .y("tons")
            .color(Encoding::direct_field("port")),
    );
    invalid(
        Chart::builder(Plot::cartesian([symbols])).build(),
        "root.plot.cartesian.layers[0].symbol.color",
        "a `scaled_field`",
    );
}

#[test]
fn the_explicit_categories_of_a_lump_are_kept_values() {
    let domain = vec!["Hamburg", "Rotterdam"];
    bars(
        Encoding::scaled_field("port")
            .scale(Scale::builder().band(BandScale::builder()).explicit(domain)),
    )
    .unwrap();
}

/// Bars of the lumped ports with a point selection `pick` of `points` and the initial clauses
/// `initial`.
fn picked(points: PointSelectBuilder, initial: Vec<ClauseBuilder>) -> Result<Chart, ChartError> {
    let bars = CartesianLayer::bar(ports(), BarMark::builder().x("port").y("tons"))
        .id("bars")
        .tools([Select::point("pick", points)]);
    Chart::builder(Plot::cartesian([bars]))
        .selections([Selection::new("pick", SelectionResolution::Union).initial(initial)])
        .build()
}

#[test]
fn a_channel_of_lumps_is_the_one_channel_of_a_click_and_no_channel_of_a_lasso() {
    let channels = |channels: Vec<Channel>| PointSelect::builder().channels(channels);
    let tool = "root.plot.cartesian.layers[0].tools[0].select";
    picked(channels(vec![Channel::X]), Vec::new()).unwrap();
    invalid(
        picked(channels(vec![Channel::X, Channel::Y]), Vec::new()),
        &format!("{tool}.point.channels[0]"),
        "one channel",
    );
    // A key names no column of lumps, which a selection reads through their channel.
    let keyed = CartesianLayer::bar(ports(), BarMark::builder().x("port").y("tons"))
        .id("bars")
        .keys(["port"]);
    invalid(
        Chart::builder(Plot::cartesian([keyed])).build(),
        "root.plot.cartesian.layers[0].keys[0]",
        "a column of lumps, which a key does not name",
    );
    let lasso = Select::lasso("pick", LassoSelect::builder().channels([Channel::X]));
    let bars = CartesianLayer::bar(ports(), BarMark::builder().x("port").y("tons"))
        .id("bars")
        .tools([lasso]);
    invalid(
        Chart::builder(Plot::cartesian([bars]))
            .selections([Selection::new("pick", SelectionResolution::Union)])
            .build(),
        &format!("{tool}.lasso.channels[0]"),
        "a lasso does not select through",
    );
}

#[test]
fn a_complement_round_trips() {
    let clause = Clause::new([Condition::set(
        ValueSetBuilder::from([SetColumn::new("harbor", ["Rotterdam", "Hamburg"])])
            .complement(true),
    )])
    .owner("bars");
    let chart = picked(PointSelect::builder().channels([Channel::X]), vec![clause]).unwrap();
    let read = Chart::from_bytes(chart.to_bytes().unwrap()).unwrap();
    let set = match &read.selections()[0].initial[0].conditions[0].kind {
        Some(avenger_chart::proto::condition::Kind::Set(set)) => set.clone(),
        kind => panic!("a set, and not {kind:?}"),
    };
    assert!(set.complement);
    let values = read.list_elements(set.columns[0].values.as_ref().unwrap());
    let values = values.as_any().downcast_ref::<StringArray>().unwrap();
    assert_eq!(
        values.iter().flatten().collect::<Vec<_>>(),
        ["Rotterdam", "Hamburg"]
    );
}

#[test]
fn a_scale_that_a_lump_shares_is_categorical() {
    // The bars infer a band scale of the lumps, which a linear scale of another layer cannot share.
    let bars = CartesianLayer::bar(ports(), BarMark::builder().x("port").y("tons"));
    let rules = CartesianLayer::rule(
        ports(),
        RuleMark::builder()
            .x(Encoding::scaled_field("tons").scale(Scale::linear(LinearScale::builder())))
            .y("tons"),
    );
    let chart = Chart::builder(Plot::cartesian([bars, rules])).build();
    let error = chart.expect_err("a lump on a linear scale");
    assert!(error.to_string().contains("share a scale"), "{error}");
}
