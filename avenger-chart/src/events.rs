//! The events of a document's charts: the columns of the rows that the apps of the charts capture,
//! which the log of the document holds and its queries read.
//!
//! A frame of events is a batch of [`schema`]. A log numbers the rows in a column `seq` before
//! these columns. The columns of [`SCRIPT_COLUMNS`] are the same in every script. The other
//! columns hold text that no script reads: a query gets their values as the typed fields of the
//! marks, of the facets, and of the variables that it names.
//!
//! A row of the type [`types::SET`] is no input of a window: the graph of the document's queries
//! writes it for a new value of a variable whose `SET` asks for its rows.

use std::sync::Arc;

use arrow::{
    array::{
        ArrayRef, BooleanArray, Float64Array, Int64Array, ListBuilder, RecordBatch, StringArray,
        StringBuilder, TimestampMicrosecondArray,
    },
    datatypes::{DataType, Field, Schema, SchemaRef, TimeUnit},
};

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
/// Horizontal and vertical travel in wheel notches, positive to the right and down.
pub const WHEEL_X: &str = "wheel_x";
pub const WHEEL_Y: &str = "wheel_y";
/// The `id` of the mark under the pointer.
pub const MARK_ID: &str = "mark_id";
/// The name of the mark function that drew the instance under the pointer, such as
/// `mark_symbol`.
pub const MARK_TYPE: &str = "mark_type";
/// The path of the roles of the mark under the pointer, from the root of the chart down to the
/// mark, joined by dots, such as `boxplot.outliers`, or NULL when no node on the path has a role.
pub const MARK_ROLE: &str = "mark_role";
/// The index of the instance under the pointer among the instances that its mark draws.
pub const INSTANCE: &str = "instance";
/// The id of the instance of a component, or of the widget, that has the keyboard focus, or NULL
/// when nothing in the chart has it.
pub const FOCUSED: &str = "focused";
/// The name of the variable that a row of [`types::SET`] sets, as its `DECLARE` writes it.
pub const VARIABLE: &str = "variable";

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
/// The `id` of the mark of each layer whose domains [`DOMAIN_TEXTS`] holds: the layers of the
/// plot under the pointer, or for a key row, the layers of every plot of the focused instance.
pub const DOMAIN_MARKS: &str = "domain_marks";
/// The domains of the scales of the positions of each layer of [`DOMAIN_MARKS`]: two lists of
/// values for each layer, in the order of the dimensions of its coordinate system, with a NULL
/// for a dimension without a scale.
pub const DOMAIN_TEXTS: &str = "domain_texts";
/// The value that a row of [`types::SET`] gives its variable, or NULL for the value NULL.
pub const VALUE_TEXT: &str = "value_text";
/// Identity of one open popup, scoped to its owning component.
pub const POPUP_SESSION: &str = "popup_session";
/// Scope entitled to receive a semantic action (empty for script scope).
pub const ACTION_OWNER: &str = "action_owner";

/// The struct column of a read of the table, which holds the keys of the instance under the
/// pointer in a field of its mark, from [`KEY_TEXTS`].
pub const KEYS: &str = "keys";
/// The struct column of a read of the table, which holds the key of the panel under the pointer
/// in a field of its facet, from [`FACET_TEXTS`].
pub const FACET: &str = "facet";
/// The struct column of a read of the table, which holds the position of the pointer in a field
/// of each mark of the plot, from [`INVERTED_TEXTS`].
pub const INVERTED: &str = "inverted";
/// The struct column of a read of the table, which holds the domains of the scales of the
/// positions of each mark in a field of the mark, from [`DOMAIN_TEXTS`].
pub const DOMAIN: &str = "domain";
/// The struct column of a read of the table, which holds the value that a row gives its
/// variable in a field of the variable's name, from [`VALUE_TEXT`].
pub const VALUE: &str = "value";

/// The columns of the table of events that are the same in every script, after `seq`.
pub const SCRIPT_COLUMNS: [&str; 20] = [
    TS,
    TYPE,
    BUTTON,
    KEY,
    SHIFT,
    ALT,
    CTRL,
    META,
    CONSUMED,
    PX,
    PY,
    WHEEL_X,
    WHEEL_Y,
    MARK_ID,
    MARK_TYPE,
    MARK_ROLE,
    INSTANCE,
    FOCUSED,
    VARIABLE,
    POPUP_SESSION,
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
    pub const INPUT: &str = "input";
    pub const SUBMIT: &str = "submit";
    pub const ACTIVATE: &str = "activate";
    pub const POPUP_OPEN: &str = "popup_open";
    pub const POPUP_CLOSE: &str = "popup_close";
    pub const CLICK: &str = "click";
    pub const DOUBLE_CLICK: &str = "double_click";
    /// An instance of a component takes the keyboard focus.
    pub const FOCUS: &str = "focus";
    /// An instance of a component loses the keyboard focus.
    pub const BLUR: &str = "blur";
    /// The live document was rebuilt after an edit.
    pub const RELOAD: &str = "reload";
    /// A new value of a variable, which no input of a window is.
    pub const SET: &str = "set";
}

/// The type of [`TS`].
pub fn timestamp() -> DataType {
    DataType::Timestamp(TimeUnit::Microsecond, Some("UTC".into()))
}

/// The type of a column of text values: a list of strings.
fn texts() -> DataType {
    DataType::new_list(DataType::Utf8, true)
}

/// Panel of the pointer target, or of the transition subject on focus and blur.
pub const PANEL: &str = "__avenger_panel";
/// Panel of the owner named by FOCUSED, including the new owner on blur.
pub const FOCUS_PANEL: &str = "__avenger_focus_panel";

/// Visible tools in the view that captured this input. A document can
/// combine rows from multiple views with different container sizes.
pub const TOOL_RECIPIENTS: &str = "__avenger_tool_recipients";
/// Only this tool receives a synthetic cancellation. Other inputs have no target.
pub const CANCEL_TOOL: &str = "__avenger_cancel_tool";
/// A repeat or release whose press lost its owner. Only the script observes it.
pub const CANCELED_KEY: &str = "__avenger_canceled_key";

/// A qualified SQL instance path cannot contain an empty part. Keep the typed
/// partition in the key so panels can hide independently of the hit panel.
pub fn tool_key(id: &str, panel: Option<&[u8]>) -> String {
    use std::fmt::Write;
    let mut key = id.to_owned();
    if let Some(panel) = panel {
        key.push_str("..");
        for byte in panel {
            write!(key, "{byte:02x}").unwrap();
        }
    }
    key
}

/// Transported by Arrow IPC with the input frame and the corresponding result.
pub const EDIT_REVISION: &str = "avenger.edit_revision";

pub fn edit_revision(batch: &RecordBatch) -> u64 {
    batch
        .schema_ref()
        .metadata()
        .get(EDIT_REVISION)
        .and_then(|v| v.parse().ok())
        .unwrap_or_default()
}

/// The columns of the rows of a frame of events, without `seq`.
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
        number(WHEEL_X),
        number(WHEEL_Y),
        text(MARK_ID),
        text(MARK_TYPE),
        text(MARK_ROLE),
        Field::new(INSTANCE, DataType::Int64, true),
        text(FOCUSED),
        text(VARIABLE),
        list(PLOT_MARKS),
        list(PLOT_FACETS),
        list(KEY_TEXTS),
        list(FACET_TEXTS),
        list(INVERTED_TEXTS),
        list(DOMAIN_MARKS),
        Field::new(DOMAIN_TEXTS, DataType::new_list(texts(), true), true),
        text(VALUE_TEXT),
        Field::new(PANEL, DataType::Binary, true),
        Field::new(FOCUS_PANEL, DataType::Binary, true),
        list(TOOL_RECIPIENTS),
        text(CANCEL_TOOL),
        flag(CANCELED_KEY),
        text(POPUP_SESSION),
        text(ACTION_OWNER),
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
    /// Both axes are present for a wheel event, even when one is stationary.
    pub wheel_x: Option<f64>,
    pub wheel_y: Option<f64>,
    pub mark_id: Option<String>,
    pub mark_type: Option<String>,
    pub mark_role: Option<String>,
    pub instance: Option<i64>,
    pub focused: Option<String>,
    pub panel: Option<Vec<u8>>,
    pub focus_panel: Option<Vec<u8>>,
    /// None for unrestricted document events. An empty list routes to no tool.
    pub tool_recipients: Option<Vec<String>>,
    pub cancel_tool: Option<String>,
    pub canceled_key: bool,
    pub variable: Option<String>,
    /// The values of [`PLOT_MARKS`], [`PLOT_FACETS`], [`KEY_TEXTS`], [`FACET_TEXTS`],
    /// [`INVERTED_TEXTS`], [`DOMAIN_MARKS`], and [`DOMAIN_TEXTS`].
    pub plot_marks: Vec<Option<String>>,
    pub plot_facets: Vec<Option<String>>,
    pub key_texts: Vec<Option<String>>,
    pub facet_texts: Vec<Option<String>>,
    pub inverted_texts: Vec<Option<String>>,
    pub domain_marks: Vec<Option<String>>,
    pub domain_texts: Vec<Option<Vec<Option<String>>>>,
    pub value_text: Option<String>,
    pub popup_session: Option<String>,
    /// Delivery metadata, never a column of the SQL event log.
    pub edit_revision: u64,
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
        number(&|event| event.wheel_x),
        number(&|event| event.wheel_y),
        text(&|event| event.mark_id.as_deref()),
        text(&|event| event.mark_type.as_deref()),
        text(&|event| event.mark_role.as_deref()),
        Arc::new(Int64Array::from_iter(
            events.iter().map(|event| event.instance),
        )),
        text(&|event| event.focused.as_deref()),
        text(&|event| event.variable.as_deref()),
        list(&|event| &event.plot_marks),
        list(&|event| &event.plot_facets),
        list(&|event| &event.key_texts),
        list(&|event| &event.facet_texts),
        list(&|event| &event.inverted_texts),
        list(&|event| &event.domain_marks),
        {
            let mut builder = ListBuilder::new(ListBuilder::new(StringBuilder::new()));
            for event in events {
                for domain in &event.domain_texts {
                    match domain {
                        Some(values) => builder
                            .values()
                            .append_value(values.iter().map(Option::as_deref)),
                        None => builder.values().append_null(),
                    }
                }
                builder.append(true);
            }
            Arc::new(builder.finish())
        },
        text(&|event| event.value_text.as_deref()),
        Arc::new(arrow::array::BinaryArray::from_iter(
            events.iter().map(|e| e.panel.as_deref()),
        )),
        Arc::new(arrow::array::BinaryArray::from_iter(
            events.iter().map(|e| e.focus_panel.as_deref()),
        )),
        {
            let mut builder = ListBuilder::new(StringBuilder::new());
            for e in events {
                match &e.tool_recipients {
                    Some(keys) => builder.append_value(keys.iter().map(Some)),
                    None => builder.append_null(),
                }
            }
            Arc::new(builder.finish())
        },
        text(&|e| e.cancel_tool.as_deref()),
        flag(&|e| e.canceled_key),
        text(&|e| e.popup_session.as_deref()),
        text(&|e| match e.ty.as_str() {
            types::INPUT
            | types::SUBMIT
            | types::ACTIVATE
            | types::POPUP_OPEN
            | types::POPUP_CLOSE => Some(
                e.mark_id
                    .as_deref()?
                    .rsplit_once('.')
                    .map_or("", |(owner, _)| owner),
            ),
            _ => None,
        }),
    ];
    let mut batch =
        RecordBatch::try_new(schema(), columns).expect("the columns of a frame have its schema");
    if let Some(revision) = events
        .iter()
        .map(|e| e.edit_revision)
        .max()
        .filter(|r| *r != 0)
    {
        batch
            .schema_metadata_mut()
            .insert(EDIT_REVISION.into(), revision.to_string());
    }
    batch
}

/// Canonical event names for held-key feedback. Escape cancels, Tab traverses.
pub fn activation_key(name: &str) -> bool {
    use avenger_keys::NamedKey;
    match name.parse::<NamedKey>() {
        Ok(NamedKey::Escape | NamedKey::Tab) => false,
        Ok(_) => true,
        Err(_) => {
            name.chars().count() == 1
                && !name.trim().is_empty()
                && !name.chars().any(char::is_control)
        }
    }
}
