//! The events of a document's charts: the columns of the rows that the apps of the charts capture,
//! which the log of the document holds and its queries read.
//!
//! A frame of events is a batch of [`schema`]. A log numbers the rows in a column `seq` before
//! these columns. The columns of [`SCRIPT_COLUMNS`] are the same in every script. The other
//! columns hold text that no script reads: a query gets their values as the typed fields of the
//! marks and of the facets that it names.

use std::sync::Arc;

use arrow::{
    array::{
        ArrayRef, BooleanArray, Float64Array, Int64Array, ListBuilder, RecordBatch, StringArray,
        StringBuilder, TimestampMicrosecondArray,
    },
    datatypes::{DataType, Field, Schema, SchemaRef, TimeUnit},
};

/// The place of an event in its log, from 1, which the log assigns.
pub const SEQ: &str = "seq";
/// The time of the capture, in microseconds of UTC.
pub const TS: &str = "ts";
/// The type of the event, one of [`types`].
pub const TYPE: &str = "type";
/// The button of a press, a release, or a click.
pub const BUTTON: &str = "button";
/// The key of a key event.
pub const KEY: &str = "key";
pub const SHIFT: &str = "shift";
pub const ALT: &str = "alt";
pub const CTRL: &str = "ctrl";
pub const META: &str = "meta";
/// Whether a handler consumed the input, or the input stopped at a scene above the chart's.
pub const CONSUMED: &str = "consumed";
/// The position of the pointer, in logical pixels from the top-left corner of the chart.
pub const PX: &str = "px";
pub const PY: &str = "py";
/// The `id` of the mark under the pointer.
pub const MARK: &str = "mark";
/// The index of the instance under the pointer among the instances that its mark draws.
pub const INSTANCE: &str = "instance";

/// The `id` of the mark of each layer of the plot under the pointer, in the order of the layers,
/// with a NULL for a mark without one.
pub const PLOT_MARKS: &str = "plot_marks";
/// The `id` of each facet with an `id` around the plot under the pointer, from the root.
pub const PLOT_FACETS: &str = "plot_facets";
/// The values of the keys of the instance under the pointer, in the order of its mark's keys.
pub const KEY_TEXTS: &str = "key_texts";
/// The value of the key of each facet of [`PLOT_FACETS`] at the plot under the pointer.
pub const FACET_TEXTS: &str = "facet_texts";
/// The position of the pointer through the scales of each layer of [`PLOT_MARKS`]: two values
/// for each layer, in the order of the dimensions of its coordinate system.
pub const INVERTED_TEXTS: &str = "inverted_texts";

/// The struct column of a read of the table, which holds the keys of the instance under the
/// pointer in a field of its mark, from [`KEY_TEXTS`].
pub const KEYS: &str = "keys";
/// The struct column of a read of the table, which holds the key of the panel under the pointer
/// in a field of its facet, from [`FACET_TEXTS`].
pub const FACET: &str = "facet";
/// The struct column of a read of the table, which holds the position of the pointer in a field
/// of each mark of the plot, from [`INVERTED_TEXTS`].
pub const INVERTED: &str = "inverted";

/// The columns of the table of events that are the same in every script, after [`SEQ`].
pub const SCRIPT_COLUMNS: [&str; 13] = [
    TS, TYPE, BUTTON, KEY, SHIFT, ALT, CTRL, META, CONSUMED, PX, PY, MARK, INSTANCE,
];

/// The values of [`TYPE`].
pub mod types {
    pub const MOUSE_DOWN: &str = "mouse_down";
    pub const MOUSE_UP: &str = "mouse_up";
    /// A press that ends without its release.
    pub const MOUSE_CANCEL: &str = "mouse_cancel";
    pub const CURSOR_MOVED: &str = "cursor_moved";
    /// The pointer leaves the chart.
    pub const CURSOR_LEFT: &str = "cursor_left";
    pub const MOUSE_WHEEL: &str = "mouse_wheel";
    pub const KEY_PRESS: &str = "key_press";
    pub const KEY_RELEASE: &str = "key_release";
    pub const CLICK: &str = "click";
    pub const DOUBLE_CLICK: &str = "double_click";
}

/// The type of [`TS`].
pub fn timestamp() -> DataType {
    DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into()))
}

/// The type of a column of text values: a list of strings.
pub fn texts() -> DataType {
    DataType::new_list(DataType::Utf8, true)
}

/// The columns of the rows of a frame of events, without [`SEQ`].
pub fn schema() -> SchemaRef {
    let text = |name: &str| Field::new(name, DataType::Utf8, true);
    let flag = |name: &str| Field::new(name, DataType::Boolean, false);
    let number = |name: &str| Field::new(name, DataType::Float64, true);
    let list = |name: &str| Field::new(name, texts(), true);
    Arc::new(Schema::new(vec![
        Field::new(TS, timestamp(), false),
        Field::new(TYPE, DataType::Utf8, false),
        text(BUTTON),
        text(KEY),
        flag(SHIFT),
        flag(ALT),
        flag(CTRL),
        flag(META),
        flag(CONSUMED),
        number(PX),
        number(PY),
        text(MARK),
        Field::new(INSTANCE, DataType::Int64, true),
        list(PLOT_MARKS),
        list(PLOT_FACETS),
        list(KEY_TEXTS),
        list(FACET_TEXTS),
        list(INVERTED_TEXTS),
    ]))
}

/// An event of a frame, as an app captures it: a row of [`schema`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Event {
    /// The time of the capture, in microseconds since the epoch.
    pub ts: i64,
    /// One of [`types`].
    pub ty: String,
    pub button: Option<String>,
    pub key: Option<String>,
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
    pub meta: bool,
    pub consumed: bool,
    pub px: Option<f64>,
    pub py: Option<f64>,
    pub mark: Option<String>,
    pub instance: Option<i64>,
    /// The values of [`PLOT_MARKS`], [`PLOT_FACETS`], [`KEY_TEXTS`], [`FACET_TEXTS`], and
    /// [`INVERTED_TEXTS`].
    pub plot_marks: Vec<Option<String>>,
    pub plot_facets: Vec<Option<String>>,
    pub key_texts: Vec<Option<String>>,
    pub facet_texts: Vec<Option<String>>,
    pub inverted_texts: Vec<Option<String>>,
}

/// The frame of `events`, in their order.
pub fn frame(events: &[Event]) -> RecordBatch {
    let text = |value: &dyn Fn(&Event) -> Option<&str>| -> ArrayRef {
        Arc::new(StringArray::from_iter(events.iter().map(value)))
    };
    let flag = |value: &dyn Fn(&Event) -> bool| -> ArrayRef {
        Arc::new(BooleanArray::from_iter(
            events.iter().map(|event| Some(value(event))),
        ))
    };
    let number = |value: &dyn Fn(&Event) -> Option<f64>| -> ArrayRef {
        Arc::new(Float64Array::from_iter(events.iter().map(value)))
    };
    let list = |values: &dyn Fn(&Event) -> &[Option<String>]| -> ArrayRef {
        let mut builder = ListBuilder::new(StringBuilder::new());
        for event in events {
            builder.append_value(values(event).iter().map(Option::as_deref));
        }
        Arc::new(builder.finish())
    };
    let times = TimestampMicrosecondArray::from_iter_values(events.iter().map(|event| event.ts));
    let columns: Vec<ArrayRef> = vec![
        Arc::new(times.with_timezone("UTC")),
        text(&|event| Some(event.ty.as_str())),
        text(&|event| event.button.as_deref()),
        text(&|event| event.key.as_deref()),
        flag(&|event| event.shift),
        flag(&|event| event.alt),
        flag(&|event| event.ctrl),
        flag(&|event| event.meta),
        flag(&|event| event.consumed),
        number(&|event| event.px),
        number(&|event| event.py),
        text(&|event| event.mark.as_deref()),
        Arc::new(Int64Array::from_iter(
            events.iter().map(|event| event.instance),
        )),
        list(&|event| &event.plot_marks),
        list(&|event| &event.plot_facets),
        list(&|event| &event.key_texts),
        list(&|event| &event.facet_texts),
        list(&|event| &event.inverted_texts),
    ];
    RecordBatch::try_new(schema(), columns).expect("the columns of a frame have its schema")
}
