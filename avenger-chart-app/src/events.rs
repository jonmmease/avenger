//! The capture of the events of a chart app: a row of the events of its document for each input
//! of its window, while its host asks for them. A host takes the rows with
//! [`ChartAppState::take_events`] and gives them to the log of its document.

use arrow::{
    array::{Array, ArrayRef, AsArray},
    compute::cast,
    datatypes::DataType,
};
use avenger_app::app::Inputs;
use avenger_chart::events::{types, Event};
use avenger_eventstream::{
    manager::Input,
    scene::{ModifiersState, SceneGraphEvent},
    window::{Key, MouseButton},
};
use avenger_geometry::rtree::SceneGraphRTree;

use crate::{state::ChartAppState, CHART_SCENE};

/// The rows of the events that a chart app captures, and what the capture holds between inputs.
#[derive(Default)]
pub(crate) struct Capture {
    /// Whether the host asked for the rows.
    on: bool,
    /// The rows that the host has not taken.
    rows: Vec<Event>,
    /// The plot of the press that the pointer holds, by its index, for a press on a plot.
    press: Option<usize>,
    /// Whether the pointer is over the chart, as the last input of the pointer tells.
    over: bool,
}

impl Capture {
    /// Starts or stops the capture. The rows that the host has not taken stay.
    pub(crate) fn set(&mut self, on: bool) {
        self.on = on;
        if !on {
            self.press = None;
        }
    }

    /// The rows since the last call, in the order of their inputs.
    pub(crate) fn take(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.rows)
    }

    /// Adds `row`. A move of the pointer replaces the move directly before it among the rows
    /// that the host has not taken, so the moves of one frame of the host make one row.
    fn push(&mut self, row: Event) {
        let moved = |row: &Event| row.ty == types::CURSOR_MOVED;
        match self.rows.last_mut() {
            Some(last) if moved(last) && moved(&row) => *last = row,
            _ => self.rows.push(row),
        }
    }
}

/// Writes a row for each of `inputs` that the table of events holds, while the host asks for
/// the rows. The plots of `state` are those that the inputs met, since the scenes rebuild after.
pub(crate) fn capture(state: &mut ChartAppState, inputs: &Inputs<'_>) {
    if !state.capture.on {
        return;
    }
    let (Some(scene), Some(tree)) = (inputs.scene(CHART_SCENE), inputs.tree(CHART_SCENE)) else {
        return;
    };
    // The dispatch makes the click of a release before the release, and the row of a click
    // comes after the row of its release.
    let click = |input: &&Input| {
        matches!(
            input.event,
            SceneGraphEvent::Click(_) | SceneGraphEvent::DoubleClick(_)
        )
    };
    let others = inputs.inputs.iter().filter(|input| !click(input));
    let mut released = false;
    for input in others.chain(inputs.inputs.iter().filter(click)) {
        match &input.event {
            SceneGraphEvent::CursorLeft => state.capture.over = false,
            SceneGraphEvent::MouseDown(_)
            | SceneGraphEvent::CursorMoved(_)
            | SceneGraphEvent::MouseWheel(_) => state.capture.over = true,
            SceneGraphEvent::MouseUp(_) | SceneGraphEvent::MouseCancel(_) => released = true,
            _ => {}
        }
        let Some((row, plot)) = row(state, input, scene, tree, inputs.time) else {
            continue;
        };
        if matches!(input.event, SceneGraphEvent::MouseDown(_)) {
            state.capture.press = plot;
        }
        state.capture.push(row);
    }
    if released {
        state.capture.press = None;
    }
}

/// The row of `input`, with the index of its plot, or `None` for an input that makes no row:
/// an event that the table does not hold, and a click whose press and release have two targets
/// in the chart's scene, `scene`, whose hit-testing tree is `tree`.
fn row(
    state: &ChartAppState,
    input: &Input,
    scene: usize,
    tree: &SceneGraphRTree,
    time: i64,
) -> Option<(Event, Option<usize>)> {
    let hears = input.hears.get(scene).copied().unwrap_or(false);
    let none = ModifiersState::default();
    let (ty, button, key, modifiers) = match &input.event {
        SceneGraphEvent::MouseDown(event) => {
            (types::MOUSE_DOWN, Some(event.button), None, event.modifiers)
        }
        SceneGraphEvent::MouseUp(event) => {
            (types::MOUSE_UP, Some(event.button), None, event.modifiers)
        }
        SceneGraphEvent::MouseCancel(event) => (
            types::MOUSE_CANCEL,
            Some(event.button),
            None,
            event.modifiers,
        ),
        SceneGraphEvent::Click(event) if hears => {
            (types::CLICK, Some(event.button), None, event.modifiers)
        }
        SceneGraphEvent::DoubleClick(event) if hears => (
            types::DOUBLE_CLICK,
            Some(MouseButton::Left),
            None,
            event.modifiers,
        ),
        SceneGraphEvent::MouseWheel(event) => (types::MOUSE_WHEEL, None, None, event.modifiers),
        SceneGraphEvent::CursorMoved(event) => (types::CURSOR_MOVED, None, None, event.modifiers),
        SceneGraphEvent::CursorLeft => (types::CURSOR_LEFT, None, None, none),
        SceneGraphEvent::KeyPress(event) => {
            (types::KEY_PRESS, None, Some(event.key), event.modifiers)
        }
        SceneGraphEvent::KeyRelease(event) => {
            (types::KEY_RELEASE, None, Some(event.key), event.modifiers)
        }
        _ => return None,
    };
    // A key has the position of the pointer while the pointer is over the chart.
    let at = input.event.position().filter(|_| state.capture.over);
    let mut event = Event {
        ts: time,
        ty: ty.to_string(),
        button: button.map(|button| button_name(button).to_string()),
        key: key.map(key_name),
        shift: modifiers.shift,
        alt: modifiers.alt,
        ctrl: modifiers.control,
        meta: modifiers.meta,
        consumed: input.consumed || input.lowest > scene,
        px: at.map(|at| f64::from(at[0])),
        py: at.map(|at| f64::from(at[1])),
        ..Default::default()
    };
    let Some(at) = at else {
        return Some((event, None));
    };
    // The plot of the press that the pointer holds, the plot that draws the instance under the
    // pointer, which can reach past the plot's rectangle, as a symbol at its edge does, or the
    // plot under the pointer.
    let plots = &state.plots;
    let hit = input.marks.get(scene).and_then(Option::as_ref);
    let drawing = || {
        let hit = hit?;
        (plots.iter())
            .rposition(|plot| (plot.layers.iter()).any(|layer| layer.marks.contains(&hit.name)))
    };
    let under = || {
        plots.iter().rposition(|plot| {
            let [left, top, width, height] = plot.rect;
            (left..=left + width).contains(&at[0]) && (top..=top + height).contains(&at[1])
        })
    };
    let held = state.capture.press.filter(|index| *index < plots.len());
    let Some(index) = held.or_else(drawing).or_else(under) else {
        return Some((event, None));
    };
    let plot = &plots[index];
    // The position in the plot. A drag that leaves the plot of its press stays at its edge.
    let [left, top, width, height] = plot.rect;
    let local = [
        (at[0] - left).clamp(0.0, width),
        (at[1] - top).clamp(0.0, height),
    ];
    let id = |identity: &avenger_chart::resolve::Identity| identity.given_id().map(String::from);
    event.plot_marks = plot
        .layers
        .iter()
        .map(|layer| id(&layer.identity))
        .collect();
    event.plot_facets = (plot.facets.iter())
        .map(|facet| Some(facet.id.clone()))
        .collect();
    event.facet_texts = (plot.facets.iter())
        .map(|facet| {
            let value = plot.identity.partition.get(&facet.column)?;
            text(value, 0)
        })
        .collect();
    // Two texts for each layer, also for a position without data, so the place of a layer
    // among the marks of the plot tells the place of its texts.
    event.inverted_texts = (plot.layers.iter())
        .flat_map(|layer| {
            let position = layer.coords.projection().position(local);
            [0, 1].map(|dimension| {
                let datum = layer.coords.datum(dimension, position?[dimension])?;
                text(&datum, 0)
            })
        })
        .collect();
    // The instance under the pointer, when a layer of the plot draws it.
    let drawn = hit.and_then(|hit| {
        let layer = (plot.layers.iter()).position(|layer| layer.marks.contains(&hit.name))?;
        Some((hit, layer))
    });
    if let Some((hit, position)) = drawn {
        let layer = &plot.layers[position];
        event.mark_id = id(&layer.identity);
        event.mark_type = Some(layer.mark_function.clone());
        event.mark_role = (!layer.roles.is_empty()).then(|| layer.roles.join("."));
        event.instance = hit.instance_index.map(|instance| instance as i64);
        if let Some(datum) = tree.datum(hit) {
            let keys = (state.evaluator.layer_keys(index, Some(position))).unwrap_or_default();
            event.key_texts = (keys.iter())
                .map(|key| match datum.rows.column_by_name(key) {
                    // A lump is its key, its category or its Other group.
                    Some(column) => {
                        let column =
                            avenger_chart::lump::keys(column).unwrap_or_else(|| column.clone());
                        text(&column, datum.row)
                    }
                    // A key that is a partition column has the value of the layer.
                    None => text(layer.identity.partition.get(key)?, 0),
                })
                .collect();
        }
    }
    Some((event, Some(index)))
}

/// The text of the value of `values` at `row`, as Arrow casts it, which the cast of a typed
/// field of the events reads back. `None` for a null and for a type without a cast to text.
fn text(values: &ArrayRef, row: usize) -> Option<String> {
    if row >= values.len() || values.is_null(row) {
        return None;
    }
    let text = cast(&values.slice(row, 1), &DataType::Utf8).ok()?;
    let text = text.as_string::<i32>();
    text.is_valid(0).then(|| text.value(0).to_string())
}

fn button_name(button: MouseButton) -> &'static str {
    match button {
        MouseButton::Left => "left",
        MouseButton::Right => "right",
        MouseButton::Middle => "middle",
        MouseButton::Back => "back",
        MouseButton::Forward => "forward",
        MouseButton::Other(_) => "other",
    }
}

/// The name of a named key, as `Enter` and `ArrowLeft`, and the character of another.
fn key_name(key: Key) -> String {
    match key {
        Key::Named(named) => format!("{named:?}"),
        Key::Character(character) => character.to_string(),
    }
}
