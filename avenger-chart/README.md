# avenger-chart

The avenger chart format and its reader. A chart is a protobuf message of package `avenger.chart.v1`: a tree of plots, concats, wraps, stacks, flows, overlays, text boxes, and widget leaves over Arrow data tables, with the selections that its plots and widgets write and read, the variables that its widgets set, and the modes that decide which of its tools are active. A chart holds no runtime state and no size of its own, so a renderer draws it at any size, and a chart renders the same after a round trip through bytes. The crate depends on prost, Arrow, and thiserror only.

## The format

Charts and fragments, including change and focus messages, use format version 0. The reader rejects any other version.

The `.proto` files are in `proto/avenger/chart/v1/`, and their comments are the specification of the format. [VEGA-LITE.md](VEGA-LITE.md) maps the names of Vega-Lite and Altair to the format's fields and to the forms of avenger-sql, with the concepts of Avenger that Vega-Lite doesn't have. The comment of `Chart` in `chart.proto` holds the rules that apply to every message. prost generates the messages of the `proto` module from the files, with the comments as their documentation, and build.rs generates a builder for each message beside it, so a producer in Rust builds a chart with the builders, and a producer in another language generates its own messages from the same files.

An anchored overlay has two children. Its base participates in the enclosing layout and scale sharing. Its foreground has its own layout and scales. The renderer places the foreground relative to the whole base or to a single plot inside its guides.

The data tables are Arrow IPC streams inside the message. A layer refers to its table by a `TableRef`, the position of the table in `Chart.tables`. The other Arrow values of a chart, such as constants, explicit domains, domain summaries, and partition values, are scalars that the fields of the message refer to by a `ValueRef`, so each value keeps its exact Arrow type.

The schema decides the shape of a chart: a scale always has a type, a plot always has a coordinate system, and the oneofs hold the kinds of each. A rule that spans messages accepts each way of writing one chart that has one meaning. Keyed lists, such as partition values and initial clauses, come in any order, and two equal entries with one key count as one. Partition values can be declared on any node above the layers that hold them. Selections with one name join, and so do modes with one name, and equal variables with one name count as one. Equal copies of a table can stand in for one table. Two different entries with one key are a conflict, as are two layers whose shared scale has specs that disagree, and two declarations of one widget that disagree.

## Reading a chart

Every constructor of a `Chart` decodes the chart, checks it against every rule of the format, and rewrites it into one canonical form:

| Constructor | Input |
|---|---|
| `Chart::from_bytes` | The bytes of a serialized chart |
| `Chart::from_message` | A `proto::Chart` whose tables and values are IPC streams inside it |
| `Chart::from_parts` | A `proto::Chart` with its tables as `RecordBatch`es and its values as `ArrayRef`s, for a producer that holds its Arrow data already |

A chart that breaks a rule, or two parts that conflict, give a `ChartError::Invalid` that names the path of the field and the rule, such as `root.plot.cartesian.layers: a plot has a layer or more`. The checks that need a renderer are left to the renderer: the names of custom scales and custom projections, and whether its text engine has formatters of the chart's format syntaxes.

Text that the producer writes is Typst markup, and text from the data is plain. A `Title`, the title and the subtitle of a plot, a concat, a wrap, an axis, a legend, a facet, or a widget, reads as Typst markup unless its `syntax` is plain, so `Title::new("*Fuel* economy")` draws bold text, and a title of untrusted text sets `TextSyntax::Plain`. The titles that a part takes from the data are plain: an axis's or a legend's title from the titles of its encodings or its columns' names, and a facet's or a widget's title from its column's name. The values of labels, tooltips, and the `text` channel are plain, and the markup of labels, the credits of an attribution, and the labels of modes are Typst markup.

The canonical form:

- declares each partition value once, on the highest node whose layers and empty cells all hold it
- joins the selections with one name, orders the selections by name, and orders the initial clauses of each selection by the tree order of their owners
- orders each other keyed list by its key, with one entry for each key
- gives each widget without an id its default id, the name of its selection or of its variable, or of its mode widget's group or toggle
- orders the variables by name, with one variable for each name
- leaves out the fields that a comment says a reader ignores, such as the width of a plot in a cell of a wrap, and the option messages whose fields are all at their defaults where the comment says that leaving the message out means each default
- holds one copy of each table, in the order of the first layer that refers to it, and the values in the order that `Chart.values` describes

So the ways of writing one chart read as equal charts, and `Chart::to_bytes` writes them to equal bytes, unless their Arrow data holds equal values in different buffers, such as different bytes under a null. A field set to the default that its comment gives when it is not set stays as it is written. The writer places each table and the values at a multiple of 64 bytes, and `Chart::from_bytes` decodes their columns in place in its input, without a copy.

```rust
use std::sync::Arc;

use arrow::{
    array::{ArrayRef, Float64Array},
    datatypes::{DataType, Field, Schema},
    record_batch::RecordBatch,
};
use avenger_chart::{
    proto::{self, cartesian_layer, encoding, node, plot},
    Chart, ChartError, FORMAT_VERSION,
};

// A table of two columns.
let schema = Schema::new(vec![
    Field::new("a", DataType::Float64, false),
    Field::new("b", DataType::Float64, false),
]);
let columns: Vec<ArrayRef> = vec![
    Arc::new(Float64Array::from(vec![1.0, 2.0, 3.0])),
    Arc::new(Float64Array::from(vec![4.0, 6.0, 5.0])),
];
let table = RecordBatch::try_new(Arc::new(schema), columns)?;

// A scatter plot of `a` against `b`. The reader infers a linear scale of each, fitted to the data.
let column = |name: &str| proto::Encoding {
    kind: Some(encoding::Kind::ScaledField(name.to_string())),
    ..Default::default()
};
let layer = proto::CartesianLayer {
    table: Some(proto::TableRef { index: 0 }),
    mark: Some(cartesian_layer::Mark::Symbol(proto::SymbolMark {
        x: Some(column("a")),
        y: Some(column("b")),
        ..Default::default()
    })),
    ..Default::default()
};
let message = proto::Chart {
    version: FORMAT_VERSION,
    root: Some(proto::Node {
        node: Some(node::Node::Plot(proto::Plot {
            coord: Some(plot::Coord::Cartesian(proto::CartesianPlot {
                layers: vec![layer],
                ..Default::default()
            })),
            ..Default::default()
        })),
    }),
    ..Default::default()
};

let chart = Chart::from_parts(message.clone(), vec![table.clone()], vec![])?;
let bytes = chart.to_bytes()?;
assert_eq!(Chart::from_bytes(bytes)?, chart);

// A plot without layers breaks a rule, and the error names the field.
let mut empty = message;
if let Some(node::Node::Plot(plot)) = &mut empty.root.as_mut().unwrap().node {
    if let Some(plot::Coord::Cartesian(cartesian)) = &mut plot.coord {
        cartesian.layers.clear();
    }
}
match Chart::from_parts(empty, vec![table], vec![]) {
    Err(ChartError::Invalid { path, .. }) => assert_eq!(path, "root.plot.cartesian.layers"),
    other => panic!("expected an invalid chart, got {other:?}"),
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Producing charts

Each message `Foo` of `proto` has a builder, `FooBuilder`, an alias of the generic `builder::Builder<Foo>`, whose methods set the fields of the message and nothing else: a builder applies no defaults, so an unset field keeps the meaning that its comment gives. The constructors take the content that the `required` and `required_oneof` options of `annotation.proto` mark as required, so a builder cannot leave it out:

| Message | Constructors |
|---|---|
| No required content | `Foo::builder()`, such as `BarMark::builder()` |
| Required fields | `Foo::new(..)`, with the required fields in the order of their numbers, such as `Selection::new("brush", SelectionResolution::Global)` |
| A required oneof | One constructor for each member, which takes the required fields first and the member last, such as `ConditionalValue::direct_value(predicate, "lightgray")` or `CartesianLayer::symbol(table, mark)` |

Each member of a oneof that is not required also has a constructor, which takes the required fields first, such as `Scale::band(..)` or `Select::interval("brush", ..)`. A member whose message has no fields takes no argument, such as `Scale::quantile()`, and a member whose message has one repeated field takes its items, such as `Predicate::all([..])`.

Each field and member that is not required content has one method, named after it, with the field's comment as its documentation:

| Field | Method takes |
|---|---|
| A scalar | Its exact Rust type, `impl Into<String>` for a string, or `impl Into<Bytes>` for bytes |
| An enum | The Rust enum, such as `Orient::Vertical` |
| An encoding of a channel | `impl IntoEncoding`: a string, a number, a bool, or an `EncodingBuilder` |
| Another message | `impl Into` of its builder |
| A `TableRef` | A `RecordBatch` |
| A `ValueRef` | `impl IntoValue`: a Rust scalar, which becomes one element of its own Arrow type, an array, a `Vec`, or a slice of them, which becomes a list, or a `builder::Value` of any Arrow type |
| A repeated field | `impl IntoIterator` of the items, which it appends |

An encoding holds one of four kinds of values: a `scaled_field` or a `direct_field`, a column of the layer's table, and a `scaled_value` or a `direct_value`, one value. A scaled value goes through the channel's scale, and a direct value is what the mark draws, such as a CSS color. A string names a column: a scaled field on a channel that has a scale or follows the scale of its partner, such as `x`, `color`, or `x2`, and a direct field on a channel of direct values, such as `text`, `longitude`, or `width`, as the `channel_scale` option of the channel's value says. A number is a scaled value on a position of a coordinate system with a scale, such as `.x(2.5)` for a reference line at 2.5 in the data, and a direct value on any other channel, such as `.size(100.0)`, as the `position` option of the channel's value says. A bool is a direct value. A direct position is explicit, and places a mark by the plot rather than the data: a direct `x` or `y` is a fraction of the plot's width or height from its left or bottom edge, such as `.x(Encoding::direct_value(1.0))` at the right edge at any size, and a direct `radius` is a fraction of the outer radius. Any other value is explicit, such as `Encoding::direct_value("#e45756")`, since `.color("#e45756")` names a column, and the error of a missing column says so.

A builder converts from other types where the conversion is unambiguous:

- A message whose only required content is one field converts from that field's argument, so `Plot::cartesian([layer])`, `Predicate::selected("brush")`, and `Scale::custom("dots")` build the message with that field.
- A message with one oneof and no required field converts from each member that is a message of its own type, so `.navigation(Interval::builder().low(0.0).high(10.0))` and `Chart::builder(plot)` set the member.
- A message without required content converts from the type of each field that the `lift` option marks. A title converts from its text and from whether it shows, so `.title("Mass")` sets its text and `.title(false)` hides it. Labels convert from their format and from whether they show. An axis, a legend, and a facet convert from whether they show, so `.axis(false)` on an encoding hides its axis, and a facet also converts from its column, so `.facet("genre")` facets the column `genre`. A conversion is one step, so it takes part in no other conversion.

An encoding holds the axis or the legend of its scale beside the scale, as `.axis(Axis::builder().grid(true))` and `.legend(Legend::builder().columns(2))` set them. The encodings that share a scale share its axis and its legend, which merge: a setting that one encoding gives applies to both, settings that both give must be equal, and the classes join. `EncodingBuilder::no_axis` and `EncodingBuilder::no_legend` hide the axis or the legend of an encoding's scale, and `no_guides` on the builders of Cartesian, polar, and geo plots hides the axes and the legends of the scales of the plot's layers.

A builder holds the tables and the values that its fields take, and `ChartBuilder::build` writes them into the chart with the references to them and the format version, then reads the chart, which infers its unset scales, checks it, and puts it in the canonical form, as every reader does. A builder of a message other than a chart builds alone when it holds no data, such as a scale for a unit test.

The reader infers the unset scale of each encoding of a scaled value, and the unset type of its scale, so a chart that another language writes gets the defaults that a builder's chart gets: a position of numbers takes a linear scale, of dates and timestamps a time scale, and of categories a band scale for bars and rects and a point scale for other marks, categories on `size`, the opacities, and `stroke_width` take a point scale, which spreads them over the range, categories on another channel take an ordinal scale, and an unset domain is the layer's data domain. The comments of `Scale.type` and `Scale.domain` give the rules. Inference leaves fits, sort orders, axes, legends, titles, and styles to the producer and the renderer's stylesheets, and it never changes a field that is set.

A producer in another language reads the same rules from the descriptors: the `required` and `required_oneof` options of the fields and the oneofs, the `lift` option of their fields, and the `channel_scale` and `position` options of the values of `Channel`.

The `markup` option marks the string fields that hold Typst markup, which the text engine renders: a title's text and subtitle, unless the title's `syntax` is plain, the credits of an attribution and their separator, the markup of labels and of a tooltip's values, the labels of modes, and the label that clears a radio widget. Text from the rows, such as the text of a text mark, the values of labels, and the titles of encodings, is not markup. The parameter model gives such a field the shape `Shape::Markup`, so avenger-sql's library records which arguments take Typst, and its editor tools say so. The `format_pattern` option marks the string fields that hold format patterns, in the syntaxes of `Chart.number_format_syntax` and `Chart.datetime_format_syntax`: the format of labels, of the text of a text mark, and of a tooltip's title and fields. The parameter model gives such a field the shape `Shape::FormatPattern`, and avenger-sql checks a literal pattern of a chart when it analyzes the script.

The builders also compose charts:

| Method | What it does |
|---|---|
| `From<Chart> for NodeBuilder` | A finished chart as a node, such as a child of a concat or a wrap, whose selections join the chart's and whose format syntaxes must agree with the chart's; its tables keep their IPC streams, and its width, height, and padding do not carry over |
| `Plot::overlay`, `PlotBuilder::overlay` | Plots whose layers join the plot, after its own, where the plot's own fields win and the overlaid plots' fields must agree, and widget leaves, at any place among the plots, whose widgets the plot declares. An overlay of widget leaves alone is an error |
| `NodeBuilder::partition` | Partition values on the node's member, such as the cell of a finished chart in a facet |
| `Node::partitions` | One node for each value of a column of a table, in the order in which the values appear or sorted, from the rows that hold the value |

Every error of a builder, such as two overlaid plots with different titles, is a `ChartError::Invalid` at the path of its field in the chart.

A builder of a message other than a chart converts to and from a `proto::Fragment`, the serialized form of a builder outside a chart: `to_fragment` encodes the message with the values that its references refer to, and `from_fragment` decodes it, after it checks the version, the full name of the message, and each reference. A fragment holds no tables and no embedded charts, which mean something only in a chart, and its bytes are canonical, so builders that set equal content in different orders give equal fragments.

`use avenger_chart::prelude::*` imports everything that building a chart takes: the checked `Chart`, every message and its builder, every enum of the format, `Value`, `IntoValue`, `IntoEncoding`, `PartitionOrder`, and `ChartError`. The prelude names the message `proto::Chart`, the wire form of a chart, `ChartMessage`, so `Chart` is the checked chart, whose `Chart::builder(root)` builds one.

```rust
use std::sync::Arc;

use arrow::{
    array::{ArrayRef, Float64Array, StringArray},
    record_batch::RecordBatch,
};
use avenger_chart::prelude::*;

let table = RecordBatch::try_from_iter([
    ("species", Arc::new(StringArray::from(vec!["Adelie", "Gentoo"])) as ArrayRef),
    ("count", Arc::new(Float64Array::from(vec![152.0, 124.0])) as ArrayRef),
])?;

// Bars of `count` by `species`: a band scale of the species and a linear scale of the counts,
// which the reader infers, and whose domain contains zero.
let bars = CartesianLayer::bar(
    table,
    BarMark::builder()
        .x("species")
        .y(Encoding::scaled_field("count").scale(Scale::builder().zero(true))),
);
let chart = Chart::builder(Plot::cartesian([bars])).build()?;

// Two copies of the chart side by side, which share one table.
let both = Chart::builder(Concat::new(Direction::Row).children([chart.clone(), chart])).build()?;
assert_eq!(both.tables().len(), 1);
# Ok::<(), Box<dyn std::error::Error>>(())
```

## Models

A renderer or an app reads a chart through `Chart::resolve`, which builds the models that a reader also builds to check the rules that span messages. A chart is valid, so it always resolves.

| Field of `Resolved` | What it holds |
|---|---|
| `tree` | The plots, the layers, the widget leaves, and the concats, wraps, and facets with ids, in tree order, with their paths, their identities, by id or by path, and their partitions: the values that apply to every layer and empty cell below each node. Its `widgets` are the declarations of widgets in tree order, each with its `WidgetSite`: a plot or a leaf |
| `scales` | The scales: the encodings that share each scale by the resolve rules and the share families, with the spec, the axis, and the legend that merge theirs, the node that owns the scale's axis or legend, and its identity |
| `projections` | The geo plots that share each projection |
| `tables` | The place of each node in its table of tracks, with the length that plots and concats fix for each track |
| `matches` | The tracks whose lengths the plots of shared position scales and projections match |
| `widgets` | The widgets: the declarations of each id, which are one widget, the declarations of plots or of one leaf, with the declaration that merges theirs and the node that holds them, in whose guide area a widget of plots draws |

The `layer` module gives a view of a layer of any coordinate system, and its mark's encodings by channel.

Plots, layers, concats, wraps, axes, legends, and facets share one namespace of identities, and two parts with one id and one partition are a conflict whatever their kinds, so an identity names one part of a chart. The id of a widget is in the namespace too, without a partition: it is the id of none of those parts. An app carries the views and the selections of a plot to a new chart by its identity, its id and its partition, so the plot of a facet keeps them when a new query reorders the facets. A plot or a layer without an id has the identity of its path in the tree and its partition, where the cells of a facet take `children[*]` for their index, so its tools keep their views in a new chart of the same structure, and start anew when the plot moves to another path. A view carries to a scale of the same type that scales the same fields. An id is needed only where something names the part: a stylesheet's `#id`, a selection's clauses, which name their owner by id, so a plot or a layer that declares a selection has one, as a plot whose navigation moves a scale whose domain reads a selection does.

### Widgets

A chart declares a widget in one of two places, and the place decides where the widget draws:

| Declaration | Where it draws |
|---|---|
| `Plot.widgets` | The guide area of the plot, with its legends |
| `WidgetNode`, a leaf of the tree | A cell of its own: the root of a chart, or a track of a concat or a wrap, as a plot takes one |

A widget reads no table. Its domain is explicit or a summary: the values that the producer gives it, such as the smallest and the largest value of a column, which the domain fits by its fit fields. A widget takes the type of its values from its domain, or a check box from its `value`, and the column of its selection target is a name alone, the column that its clause tests in the rows that a reader of the selection filters. `Widget.width` is the width of a widget in pixels. Without it, a leaf fills its cell, and a widget of a guide area takes the preferred width of its content. `PlotBuilder::overlay` moves the widget of a leaf into the plot that it overlays, so a producer composes a widget beside a chart with a concat and into a chart with an overlay. A concat of widget leaves alone, with or without empty cells, is a panel: it takes one cell of the table of tracks of the concat around it, as a plot does, and is a table of its own for its children. So a plot beside a column of widgets stands in one row, can fix its `height`, and shares its scales with the plots around it as it does without the panel, and a track of the outer concat sizes the panel. `table::widgets_alone` tells whether nodes are such a panel's.

Each kind other than the mode widget has one `WidgetTarget`. A selection target names a selection and a column, and the widget writes one clause of the selection over the column. A variable target names a variable of `Chart.variables`, and the widget sets its value: the value at the thumb of a slider, a struct of the fields `low` and `high` for a range slider, the chosen item of a radio group or null, the list of the checked items of a check box list, and a Boolean for a check box. A `Variable` has a name, which no selection of the chart has, and an initial value, which gives its type and can be null. Nothing in a chart reads a variable: the host reads it, as it reads a selection to run a query. One widget sets a variable, so the widgets of one variable have one id. A widget of a variable has no column, and `comparison` and `value` belong to the widgets of selections.

A widget has an id, and it draws in one place of its chart. A widget leaf holds its widget alone: no other leaf and no plot declares the id of its widget. The plots of a chart can each declare a widget of one id, as the charts that a producer builds for each group of its data do. The plots of a facet, or the plots below a concat or a wrap, then hold one widget, which draws once, in the guide area of the innermost node that holds them all. Their declarations agree, as `Widget` describes, and the summaries of their domains fit together. A plot declares the id of a widget at most once. The id of a widget is the id of no other part of the chart: no plot, layer, concat, wrap, facet, axis, or legend. The id owns the clause of the widget, as the id of a plot or of a layer owns the clauses of its tools: the `owner` of a widget's clause is its id, without a partition, so the widget keeps its value across chart updates as a brush does. A stylesheet selects the widget with `#id`. A declaration without an id takes the name of its selection or of its variable, or for a mode widget the name of its group or its toggle, so two widgets of one selection each need an id of their own.

## Changes

A `ChangeMessage` is what the reader of a chart changed, which the host that draws the chart sends to the host that builds it, such as a page to its server: the domains that a navigation settled, each by the identity of its scale, the clauses of the selections that a gesture wrote, the values of the variables that a gesture set, the modes that are on, and whether the gesture ended. Its bytes are a `Fragment` of a `ChartChange`, so its domains and its clauses keep the Arrow types of their columns, and the values of its variables keep their types. `ChangeMessage::new` takes a `ChartChangeBuilder`, and `from_bytes` decodes a fragment and checks the change by the rules of a chart's clauses and partitions, so a change from a page or a network never reaches a reader unchecked. avenger-chart-eval's `change` module converts its clauses to and from avenger-selection's, and avenger-chart-app's `ChartChange::to_message` and `from_message` convert a whole change.

A `FocusMessage` is the selection of a chart that is about to move, which the host that draws the chart sends to the host that runs its queries: the selection of the plot where the pointer rests or presses, the owner whose clause moves, and each dimension that the clauses of the owner check, with the grid of a box that selects whole cells. A grid holds the scale of its dimension, with each of its options and an explicit domain, the range of the scale in pixels, and its cells. The host of the queries can then aggregate their rows by the cells once, and answer each move from the cells. A change writes a range by its ends alone, and a box of cells writes its ends on the edges of its cells, so the grid of the focus gives a range its cells again. A message without a focus tells that no selection is about to move. Its bytes are a `Fragment` of a `SelectionFocus`, which `from_bytes` checks. avenger-chart-eval's `change` module converts a grid to and from avenger-selection's, and avenger-chart-app's `SelectionFocus::to_message` and `from_message` convert a whole focus.

## Columns of charts

A column of charts is a `Binary`, `LargeBinary`, or `BinaryView` column whose field has the extension name `avenger.chart`, which `chart_field` gives. `charts_to_arrow` writes charts to a `BinaryView` column, with each chart at a multiple of 64 bytes, and `charts_from_arrow` reads them, in place or from a copy as `Decode` says.

`results::QueryResult` holds the result of a query that returns charts: its batches, and the decoded charts of each column of charts, by row, with the text of its other values. Its `Shape` is the one rule of every host that shows results, such as an image of `avenger render` or the window of `avenger view`: a result of one row whose one column holds a chart is that chart, and any other result is a table.

## Functions for bindings

The `functions` feature adds `avenger_chart::functions`, which a binding of an interface, such as the SQL functions of avenger-sql, uses to expose the constructors of the options, the mark functions, and the widget functions. It adds no dependencies.

- `constructors()`, `marks()`, and `channel_functions()`, a function for each channel with a scale, which takes the channel's value and the options of its encoding, describe every function: its name, its documentation, and its parameters. A parameter lists each input that it accepts as an `Accept`: the class of the argument, the chain of fields and members from the parameter to the field that the argument sets, and the shape of that field, such as an enum with the names of its values.
- `Arg` is a constant argument: a Boolean, an integer, a floating-point number, a string, bytes, an array, a fragment, or another value, such as a date, as an Arrow array of one element. `Arg::from_array` reads one element of an Arrow array. `None` in the arguments of a function leaves its parameter unset.
- `Constructor::build` builds the fragment of a constructor from one argument for each parameter.
- `Mark::call` gives a `MarkCall`, which takes channel arguments, each a column or a value with its kind, the properties, the options of its plot and its layer (`Mark::options`), and `coord`, and checks them by the rules of the mark. Its `bind` gives a `MarkTemplate`, whose `chart` builds the chart of one layer from a table.
- `widgets()` describes the widget functions `slider`, `range_slider`, `radio`, `checkboxes`, and `checkbox`, as the section on them below describes. `WidgetFunction::call` gives a `WidgetCall`, which takes its target and its options, and checks them by the rules of its kind: `WidgetCall::selection` takes the selection that the widget writes, with the name and the type of its column, and `WidgetCall::variable` the variable that the widget sets, with its value at the run of the call and whether the call reads a column. Its `bind` gives a `WidgetTemplate`, whose `chart` builds the chart of the widget, a widget leaf at its root, from the summary of its column that `WidgetTemplate::summary` asks the binding for.
- `compositions()` describes the composition functions `layer`, `hconcat`, `vconcat`, `facet_row`, `facet_column`, and `facet_wrap`, whose parameters are the options of `Plot`, `Concat`, and `Wrap`. `Composition::compose` composes the charts of a group, each a `Child` with its key for a facet: `layer` overlays plots and moves the widgets of widget leaves into the plot, where charts that are only widgets are an error, the concats place charts in a row or a column, and the facets lay out charts by their keys, ascending with `NULL` last unless the binding gives an order. A `NULL` chart is not a child of a layer or a concat, and it is an empty cell of a facet. A facet of facets in the other direction aligns them, with an empty cell for each value that an inner facet lacks, so a `facet_row` of `facet_column` charts is a grid. Without children, the chart has an empty root.
- `MarkTemplate::chart`, `WidgetCall::bind`, `WidgetTemplate::chart`, and `Composition::compose` take the binding's `FormatSyntaxes`, the syntaxes of number and date patterns that each chart names in `number_format_syntax` and `datetime_format_syntax`, such as `googlesql` for both in avenger-sql. A composition's children agree with them, and an empty syntax leaves the field unset.
- An `ArgError` holds the path of the parameters from the function to the argument and the reason, with what the parameter accepts, so a binding can word it in the terms of its language. Its display is the text of the SQL errors.

The names of the functions and their parameters are the same in every interface. A binding escapes a name that its language reserves, such as the parameter `lambda` in Python.

### Mark functions

build.rs generates the mark functions from the mark messages: the name of a function is `mark_` and the name of its message without `Mark`, in snake case, such as `mark_bar` and `mark_polar_bar`. Its parameters are the channels of its mark, the required channels first, then the others in the order of their field numbers, each named after its field, then the properties of its mark, such as `orient` and `corner_radius` of `bar`, then the options of its plot that concern no other layer, `title`, `attribution`, `tools`, `width`, and `height`, and of its layer, `id`, `classes`, `keys`, `role`, and `interactive`, without an option whose name its mark's own parameters take, such as the `width` channel of `text`, then `coord`, the options of its plot's coordinate system. A geo mark requires `coord`, because a geo plot requires its options. A mark places each of its `tools` on the narrowest part that holds it: a navigation, such as `navigate()`, on its plot, and a tooltip or a selection on its layer, where it acts on that mark's instances only. Its `id` names its layer, and its plot has none, so its path identifies it. A `layer` composition merges the options of its charts' plots: its own options win, then each option comes from the one chart that sets it, two different values are a conflict, the tools of the charts join, and two equal navigations are one. The examples below use the SQL syntax of avenger-sql.

A call gives one chart of one plot of one layer, whose table holds a column for each channel argument that reads the rows. Channels that name one column share it. A bare argument takes the kind that the builders give it: a field is a scaled field on a channel with a scale and a direct field on a channel without one, such as `text`, and a value is a scaled value on a position with a scale, such as `y => 0` for a reference line, and a direct value on another channel, such as `fill => 'steelblue'`. A channel with a scale takes its channel function, named after the channel, which keeps the kind of its value and adds the options of the channel's encoding, such as `x => x(body_mass, scale => scale(zero => FALSE), title => 'Mass', axis => axis(grid => FALSE))`. A position with a scale of its own takes `scale`, `axis`, `title`, `band_position`, `band_level`, and `selection_field`, the second position of a pair takes none, since it follows the first, and another channel with a scale takes `scale`, `legend`, `title`, and `selection_field`. `datum` gives a constant the scaled kind, such as `color => datum('Adelie')`, and is an error on a channel without a scale. `value` gives a constant or a column the direct kind, such as `fill => value(css_color)`. A channel function takes either around its value, as `color => color(datum('Adelie'), legend => FALSE)` does.

### Widget functions

A widget function builds the chart of one widget, which writes a clause of a selection over a column or sets a variable: `slider`, `range_slider`, `radio`, `checkboxes`, and `checkbox`. Its options are parameters of the parameter model, so they take the values and the constructors that the same options take elsewhere:

- `domain`, `zero`, `nice`, `pin`, and `domain_empty` of the sliders, and `domain` and `sort` of a radio group and a check box list, are the parameters of `Scale`, with the forms that they have in `scale(...)`. Without `domain`, the widget fits its domain to a summary of its column, which the binding computes over its rows: the least and the greatest value for a slider, and the distinct values for items. A list is an explicit domain, which takes no fit option, and `domain(summary => ...)` is a summary of constants. The function moves them into the `WidgetDomain` of its widget.
- The options of the kind's message other than its target and its domain: `step`, `comparison`, and `readout` of a slider, `step` and `readout` of a range slider, `labels` and `clear_label` of a radio group, `labels` of a check box list, and `value` of a check box. An `equal` slider, the default, steps by 1 over a column of integers and by a day over a column of dates, and takes a `step` over another column. A step of dates or timestamps is a duration, or an interval of days and smaller units, which the function converts.
- `selection_field`, the name of the column that the widget's clause tests, which a call needs when its column is an expression and not a column of its rows.
- The options of `Widget`: `id`, `title`, `width`, `orient`, and `classes`.

A constant of a domain or of a check box's `value` takes the type of the widget's column, so `domain => [1970, 1982]` over a column of floating-point numbers holds two of them.

A call whose target is a variable builds a chart that declares the variable in `Chart.variables`, with the value that the binding gives the call as its initial value. `WidgetKind::value_type` gives the type of the value that a kind sets over a domain of a type: that type for a slider and a radio group, a struct of the fields `low` and `high` for a range slider, a list for a check box list, and a Boolean for a check box. `WidgetKind::domain_type` is its inverse, the type of the values of the domain for the type of a variable, and a variable of another type is an error of the call. The call takes a column, whose summary the binding gives in that type, or a `domain`, whose constants take that type, and not both, and a check box takes neither. It takes no `comparison`, `selection_field`, or `value`, which belong to a clause, and a slider of a variable gets no step of its own. A `layer` composition moves the widget of a leaf into its plot, and a concat gives the leaf a cell of its own.

### Constructors

A constructor builds the fragment of a message with fields that an option reaches. `constructors()` names each one after its message, such as `scale`, `axis`, `legend`, `log_scale`, and `domain_pin`. The options are the options of `Encoding`, the properties of the marks, the options of the plots of each coordinate system, the `id` and the `classes` of a layer, and the fields of `Plot`, `Concat`, and `Wrap` other than their children, their partitions, their coordinate systems, and the direction of a concat, which a composition sets. So `facet`, `track`, `part_rules`, and `resolve` have constructors. `facet(...)` takes no column, because the composition that builds a facet sets the column from its key. A oneof that is a parameter of its own has a constructor too, such as `scale.type`, which builds the oneof of its message, and takes the oneof's values first and then its members by name, of which a call gives one. A oneof whose members all take one kind of value, such as the `length` and the `share` of a track, gives a parameter for each member, of which a call gives one, and so does the oneof of a message that holds only a choice, such as a tool.

A constructor's name is the name of its message in snake case, or of its message and its oneof, which is unique and names the constructor in a plan. A binding names a constructor after the place that it fills: `Param::constructor` gives the name of the constructor of a parameter's own form, the field's or the oneof's name, or for a repeated message field the `element` option of the field, as `level` for the `levels` of an axis. So SQL writes `scale(type => log(base => 2), pin => pin(1000, position => 'low'))`, where `log` builds a `LogScale` and `pin` a `DomainPin`, and takes one level down a constructor of a parameter of the parameter's own constructor, which it wraps in the parameter's own constructor.

A constructor takes its shorthand first, by position, then a parameter for each field and for each oneof by name, the required content first, then the others in the order of their field numbers. The shorthands of a message are the fields that the `lift` option marks and the oneofs that the `lift_oneof` option marks, as `title => 'Mass'` fills the text of a title and `scale => 'log'` the type of a scale, so the first parameter takes exactly what `foo => v` takes and fills the same field: `title('Mass', font_size => 14)`. A shorthand converts to its message alone only when its field is the message's only required content, so `pin(1000, position => 'low')` is valid and a value alone is not a pin. A field's argument converts as the setter of the field takes it, so a constructor builds the fragment that its builder builds: a value of the field's type, the lowercase name of an enum value without its prefix, such as `'left'`, an array for a repeated field, such as `rotate => [96, 0]` of a projection, a struct for the named options of a custom scale or a custom projection, one option for each field, such as `options => STRUCT(4 AS lobes)`, any constant for a `ValueRef`, and a fragment of the parameter's own constructor for a message or a oneof. The argument of a oneof picks its member: a member's name, such as `scale(type => 'log')`, in a oneof whose members take no strings, a value of a member's type, such as `scale(nice => 5)`, a constant for a `ValueRef` member, the first of them by number when a oneof has several, as `scale(domain => [0, 100])` sets an explicit domain and not a summary, or a fragment of the oneof's constructor, as `domain(summary => [0, 100])` sets the summary. `tests/baselines/constructors.txt` lists every constructor, its parameters, and the arguments that each takes, and the lifted fields, and a test compares it with `surface()`, the text of the tables. Another test checks that each shorthand means the same bare and in its constructor. build.rs fails when a lift marks a field that holds a message, or when one kind of value would fill two lifted fields of a message.

build.rs checks the oneofs of the messages that options reach in every build: two members of one oneof never take one kind of argument or one message, except `ValueRef` members, of which the first by number takes the values, so an argument picks one member.
