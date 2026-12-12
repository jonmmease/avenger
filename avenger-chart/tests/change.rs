//! Changes of a chart: a `ChartChange` in a fragment with its values, checked as it decodes.

use std::sync::Arc;

use arrow::{
    array::{
        Array, ArrayRef, Decimal128Array, Float64Array, Int64Array, StringArray, StructArray,
        TimestampMillisecondArray,
    },
    datatypes::{DataType, Field, Fields, TimeUnit},
};
use avenger_chart::{prelude::*, proto::Fragment, ChangeMessage, FORMAT_VERSION};
use prost::Message;

/// Fails unless `result` is invalid at `path`, for a reason that contains `reason`.
#[track_caller]
fn invalid<T: std::fmt::Debug>(result: Result<T, ChartError>, path: &str, reason: &str) {
    match result {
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

fn timestamps() -> ArrayRef {
    Arc::new(TimestampMillisecondArray::from(vec![
        1_700_000_000_000,
        1_800_000_000_000,
    ]))
}

fn decimals() -> ArrayRef {
    Arc::new(
        Decimal128Array::from(vec![1250, 9875])
            .with_precision_and_scale(10, 2)
            .unwrap(),
    )
}

fn square() -> ArrayRef {
    let fields = Fields::from(vec![
        Field::new("x", DataType::Float64, true),
        Field::new("y", DataType::Float64, true),
    ]);
    let x: ArrayRef = Arc::new(Float64Array::from(vec![0.0, 1.0, 1.0, 0.0]));
    let y: ArrayRef = Arc::new(Float64Array::from(vec![0.0, 0.0, 1.0, 1.0]));
    Arc::new(StructArray::try_new(fields, vec![x, y], None).unwrap())
}

/// A change with a domain of each kind of identity, one clause of each kind of condition, and
/// the modes.
fn change() -> ChartChangeBuilder {
    let set = ValueSet::new([
        SetColumn::new(
            "cylinders",
            Value::list(Arc::new(Int64Array::from(vec![4, 6]))),
        ),
        SetColumn::new(
            "origin",
            Value::list(Arc::new(StringArray::from(vec!["USA", "Japan"]))),
        ),
    ]);
    let open = ValueRange::new("weight")
        .channel(Channel::X)
        .low(Value::scalar(Arc::new(Float64Array::from(vec![2000.0]))));
    let lasso = Polygon::new("weight", "mpg", [Value::list(square())]);
    let wrap = CyclicRange::new("longitude")
        .start(170.0)
        .end(-170.0)
        .period(360.0);
    let clause = Clause::new([
        ConditionBuilder::from(set),
        open.into(),
        lasso.into(),
        wrap.into(),
    ])
    .owner("plot")
    .partition([PartitionValue::new("origin", "USA")]);
    ChartChange::builder()
        .domains([
            ScaleDomain::new(
                ScaleKey::family(Channel::X, "time"),
                Value::list(timestamps()),
            ),
            ScaleDomain::new(
                ScaleKey::plot(
                    Channel::Y,
                    PlotKey::given("plot").partition([PartitionValue::new("origin", "USA")]),
                )
                .position(1),
                Value::list(decimals()),
            ),
        ])
        .selections([SelectionClauses::new("brush").clauses([clause])])
        .modes(ModesOn::builder().names(["pan"]))
        .settled(true)
}

#[test]
fn a_change_round_trips_through_its_bytes_with_the_types_of_its_values() {
    let change = ChangeMessage::new(change()).unwrap();
    let read = ChangeMessage::from_bytes(change.to_bytes().unwrap()).unwrap();
    assert_eq!(read.message(), change.message());
    assert_eq!(read.values().len(), change.values().len());
    for (a, b) in read.values().iter().zip(change.values()) {
        assert_eq!(a.to_data(), b.to_data());
    }
    let domains = &read.message().domains;
    let first = read.list_elements(domains[0].domain.as_ref().unwrap());
    let second = read.list_elements(domains[1].domain.as_ref().unwrap());
    assert_eq!(
        first.data_type(),
        &DataType::Timestamp(TimeUnit::Millisecond, None)
    );
    assert_eq!(second.data_type(), &DataType::Decimal128(10, 2));
    assert_eq!(read.message().modes.as_ref().unwrap().names, ["pan"]);
}

#[test]
fn bytes_that_are_not_a_fragment_of_a_change_of_this_version_fail() {
    invalid(
        ChangeMessage::from_bytes(vec![0xff, 0xff, 0xff]),
        "",
        "not a fragment",
    );
    let modes = ModesOn::builder().names(["pan"]).to_fragment().unwrap();
    invalid(
        ChangeMessage::from_bytes(modes.encode_to_vec()),
        "type",
        "`avenger.chart.v1.ModesOn`",
    );
    let mut fragment = change().to_fragment().unwrap();
    fragment.version = 8;
    ChangeMessage::from_bytes(fragment.encode_to_vec()).unwrap();
    fragment.version = FORMAT_VERSION + 1;
    invalid(
        ChangeMessage::from_bytes(Fragment::encode_to_vec(&fragment)),
        "version",
        "this reader reads",
    );
}

#[test]
fn a_change_follows_the_rules_of_the_clauses_and_the_partitions_of_a_chart() {
    let endless = ValueRange::new("weight");
    let change = ChartChange::builder().selections([
        SelectionClauses::new("brush").clauses([Clause::new([endless]).owner("plot")])
    ]);
    invalid(
        ChangeMessage::new(change),
        "selections[0].clauses[0].conditions[0].range",
        "a low end, a high end, or both",
    );
    let unnamed = ChartChange::builder().selections([SelectionClauses::new("")]);
    invalid(ChangeMessage::new(unnamed), "selections[0].name", "");
    let twice = ChartChange::builder().domains([ScaleDomain::new(
        ScaleKey::plot(
            Channel::X,
            PlotKey::given("plot").partition([
                PartitionValue::new("origin", "USA"),
                PartitionValue::new("origin", "Japan"),
            ]),
        ),
        Value::list(timestamps()),
    )]);
    invalid(
        ChangeMessage::new(twice),
        "domains[0].scale.plot.partition",
        "partition values",
    );
}

#[test]
fn a_change_holds_the_values_of_variables_with_their_types() {
    let fields = Fields::from(vec![
        Field::new("low", DataType::Int64, true),
        Field::new("high", DataType::Int64, true),
    ]);
    let low: ArrayRef = Arc::new(Int64Array::from(vec![1970]));
    let high: ArrayRef = Arc::new(Int64Array::from(vec![1982]));
    let years: ArrayRef = Arc::new(StructArray::try_new(fields, vec![low, high], None).unwrap());
    let none: ArrayRef = Arc::new(StringArray::from(vec![None::<&str>]));
    let change = ChartChange::builder()
        .variables([
            VariableValue::new("bins", 20_i64),
            VariableValue::new("years", Value::scalar(years.clone())),
            VariableValue::new("origin", Value::scalar(none)),
        ])
        .settled(true);
    let change = ChangeMessage::new(change).unwrap();
    let read = ChangeMessage::from_bytes(change.to_bytes().unwrap()).unwrap();
    assert_eq!(read.message(), change.message());
    let variables = &read.message().variables;
    let names: Vec<&str> = (variables.iter())
        .map(|variable| variable.name.as_str())
        .collect();
    assert_eq!(names, ["bins", "years", "origin"]);
    let value = |index: usize| read.value(variables[index].value.as_ref().unwrap());
    assert_eq!(value(0).data_type(), &DataType::Int64);
    assert_eq!(value(1).to_data(), years.to_data());
    assert!(value(2).is_null(0));

    let unnamed = ChartChange::builder().variables([VariableValue::new("", 20_i64)]);
    invalid(ChangeMessage::new(unnamed), "variables[0].name", "");
    let twice = ChartChange::builder().variables([
        VariableValue::new("bins", 20_i64),
        VariableValue::new("bins", 30_i64),
    ]);
    invalid(
        ChangeMessage::new(twice),
        "variables",
        "two variables with the key",
    );
}

// ---------------------------------------------------------------------------------------
// The focus of a selection
// ---------------------------------------------------------------------------------------

/// A grid of a linear scale over the timestamps, 400 pixels wide, in cells of one pixel.
fn grid(scale: ScaleBuilder) -> PixelGridBuilder {
    PixelGrid::new(scale)
        .range_start(0.0)
        .range_end(400.0)
        .origin(0.0)
        .cell(1.0)
}

/// A focus of the box of the plot `plot` of a facet, with the grid `grid` of its dates and the
/// key `origin` of its scope.
fn focus(grid: PixelGridBuilder) -> SelectionFocusBuilder {
    let dimensions = [
        FocusDimension::new("date").channel(Channel::X).grid(grid),
        FocusDimension::new("origin"),
    ];
    let focused = FocusedSelection::new("brush", "plot", dimensions)
        .partition([PartitionValue::new("origin", "USA")]);
    SelectionFocus::builder().focused(focused)
}

fn time_grid() -> PixelGridBuilder {
    grid(Scale::time(TimeScale::builder().timezone("UTC")).explicit(Value::list(timestamps())))
}

#[test]
fn a_focus_crosses_its_bytes_with_the_types_of_its_values() {
    let message = avenger_chart::FocusMessage::new(focus(time_grid())).unwrap();
    let bytes = message.to_bytes().unwrap();
    let read = avenger_chart::FocusMessage::from_bytes(bytes).unwrap();
    assert_eq!(read.message(), message.message());
    let focused = read.message().focused.as_ref().unwrap();
    assert_eq!(
        (focused.selection.as_str(), focused.owner.as_str()),
        ("brush", "plot")
    );
    let grid = focused.dimensions[0].grid.as_ref().unwrap();
    let Some(avenger_chart::proto::scale::Domain::Explicit(domain)) =
        &grid.scale.as_ref().unwrap().domain
    else {
        panic!("an explicit domain");
    };
    assert_eq!(
        read.list_elements(domain).data_type(),
        &DataType::Timestamp(TimeUnit::Millisecond, None)
    );
    assert!(focused.dimensions[1].grid.is_none());
    // No selection is about to move.
    let none = avenger_chart::FocusMessage::new(SelectionFocus::builder()).unwrap();
    let none = avenger_chart::FocusMessage::from_bytes(none.to_bytes().unwrap()).unwrap();
    assert!(none.message().focused.is_none());
    // The bytes of a change are no focus.
    let change = change().to_fragment().unwrap();
    invalid(
        avenger_chart::FocusMessage::from_bytes(change.encode_to_vec()),
        "type",
        "`avenger.chart.v1.ChartChange`",
    );
}

#[test]
fn a_focus_follows_the_rules_of_its_grids() {
    let ends = || Value::list(timestamps());
    let cases = [
        (
            grid(Scale::band(BandScale::builder()).explicit(ends())),
            "focused.dimensions[0].grid.scale",
            "a linear, log, pow, symlog, or time scale",
        ),
        (
            grid(Scale::linear(LinearScale::builder())),
            "focused.dimensions[0].grid.scale",
            "an explicit domain",
        ),
        (
            grid(Scale::linear(LinearScale::builder()).explicit(Value::list(square()))),
            "focused.dimensions[0].grid.scale.explicit",
            "its two ends",
        ),
        (
            grid(
                Scale::linear(LinearScale::builder())
                    .explicit(ends())
                    .zero(true),
            ),
            "focused.dimensions[0].grid.scale",
            "no other field",
        ),
        (
            time_grid().cell(0.0),
            "focused.dimensions[0].grid.cell",
            "positive and finite",
        ),
        (
            time_grid().range_end(f64::NAN),
            "focused.dimensions[0].grid.range_end",
            "finite",
        ),
    ];
    for (grid, path, reason) in cases {
        invalid(avenger_chart::FocusMessage::new(focus(grid)), path, reason);
    }
    // A focus names its selection, its owner, and a dimension.
    let unnamed = FocusedSelection::new("", "plot", [FocusDimension::new("date")]);
    invalid(
        avenger_chart::FocusMessage::new(SelectionFocus::builder().focused(unnamed)),
        "focused.selection",
        "",
    );
    let empty = FocusedSelection::new("brush", "plot", Vec::<FocusDimensionBuilder>::new());
    invalid(
        avenger_chart::FocusMessage::new(SelectionFocus::builder().focused(empty)),
        "focused.dimensions",
        "",
    );
}
