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
use avenger_chart_eval::EvaluatedPlot;
use avenger_eventstream::{
    manager::Input,
    scene::{ModifiersState, SceneGraphEvent},
    window::{Key, MouseButton, NamedKey},
};
use avenger_geometry::rtree::SceneGraphRTree;

use crate::{
    focus::{self, KeyboardFocus},
    state::ChartAppState,
    CHART_SCENE,
};

/// The rows of the events that a chart app captures, and what the capture holds between inputs.
#[derive(Default)]
pub(crate) struct Capture {
    /// Whether the host asked for the rows.
    on: bool,
    composing: bool,
    /// A hidden target cannot hand a pending release to another item.
    cancelled: bool,
    /// The rows that the host has not taken.
    rows: Vec<Event>,
    /// The plot of the press, by identity so a layout change can reorder the panels.
    press: Option<avenger_chart::resolve::Identity>,
    /// Keep the identity, including the item keys, across a reflow.
    layout: Option<avenger_chart::resolve::Identity>,
    /// Whether the pointer is over the chart, as the last input of the pointer tells.
    over: bool,
    /// The keyboard focus after the last inputs, before the widgets tool moves it for the next.
    seen: Option<Option<KeyboardFocus>>,
}

impl Capture {
    /// A failed layout has no coordinate system to continue a gesture in.
    pub(crate) fn cancel_geometry(&mut self) {
        self.cancelled |= self.layout.take().is_some();
        self.cancelled |= self.press.take().is_some();
    }

    /// A collapsed drawing has no pointer position. Restoring it cannot resume a drag.
    pub(crate) fn cancel_hidden(
        &mut self,
        plots: &[EvaluatedPlot],
        boxes: &[avenger_chart_eval::EvaluatedBox],
    ) {
        if self
            .layout
            .as_ref()
            .is_some_and(|held| !boxes.iter().any(|b| b.target.as_ref() == Some(held)))
        {
            self.layout = None;
            self.cancelled = true;
        }
        if let Some(pressed) = &self.press {
            if plots
                .iter()
                .any(|plot| &plot.identity == pressed && plot.input_bounds().is_none())
            {
                self.press = None;
            }
        }
    }

    /// A chart update can move or remove the focused widget between inputs.
    pub(crate) fn sync_focus(&mut self, focus: &Option<KeyboardFocus>) {
        if self.seen.as_ref().is_some_and(|old| old != focus) {
            self.composing = false;
        }
        if let Some(seen) = &mut self.seen {
            seen.clone_from(focus);
        }
    }

    /// Starts or stops the capture. The rows that the host has not taken stay.
    pub(crate) fn set(&mut self, on: bool) {
        self.on = on;
        if !on {
            self.cancelled = false;
            self.press = None;
            self.layout = None;
        }
    }

    /// The rows since the last call, in the order of their inputs.
    pub(crate) fn take(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.rows)
    }

    /// Combine adjacent moves or wheel inputs before the host takes them. Keep the latest
    /// hit and position. Tools have already handled each input separately.
    fn push(&mut self, mut row: Event) {
        if let Some(last) = self
            .rows
            .last_mut()
            .filter(|last| last.ty == row.ty && last.panel == row.panel)
        {
            match row.ty.as_str() {
                types::CURSOR_MOVED => {}
                types::MOUSE_WHEEL
                    if last.plot_marks == row.plot_marks
                        && (last.shift, last.alt, last.ctrl, last.meta)
                            == (row.shift, row.alt, row.ctrl, row.meta) =>
                {
                    row.wheel_x = last.wheel_x.zip(row.wheel_x).map(|(a, b)| a + b);
                    row.wheel_y = last.wheel_y.zip(row.wheel_y).map(|(a, b)| a + b);
                    row.consumed |= last.consumed;
                }
                _ => return self.rows.push(row),
            }
            *last = row;
        } else {
            self.rows.push(row);
        }
    }
}

/// Moves the keyboard focus of the chart's instances for each of `inputs`, and writes a row for
/// each input that the table of events holds, with a `blur` and a `focus` row for each move of
/// the focus, while the host asks for the rows. The plots of `state` are those that the inputs
/// met, since the scenes rebuild after.
pub(crate) fn capture(state: &mut ChartAppState, inputs: &Inputs<'_>) {
    let (Some(scene), Some(tree)) = (inputs.scene(CHART_SCENE), inputs.tree(CHART_SCENE)) else {
        return;
    };
    let widgets = inputs.scene(crate::WIDGET_SCENE);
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
    // The focus after the last capture, before the widgets tool moved it for these inputs.
    let seen = state.capture.seen.take();
    // An instance whose focus the widgets tool took for a widget before this capture, whose
    // `blur` row follows the press on the widget.
    let mut taken = match seen.clone().flatten() {
        Some(KeyboardFocus::Instance(id))
            if state.keyboard.as_ref() != Some(&KeyboardFocus::Instance(id.clone())) =>
        {
            Some(id)
        }
        _ => None,
    };
    // The focus before each input: the widgets tool moved the focus for the inputs before this
    // capture, so it is the focus after the last capture until a press or a key moves it.
    let mut before = match &seen {
        Some(focus) => focus.clone(),
        None => state.keyboard.clone(),
    };
    for input in others.chain(inputs.inputs.iter().filter(click)) {
        match &input.event {
            SceneGraphEvent::CursorLeft => state.capture.over = false,
            SceneGraphEvent::MouseDown(_) => {
                state.capture.press = None;
                state.capture.layout = None;
                state.capture.cancelled = false;
                state.capture.over = true;
            }
            SceneGraphEvent::CursorMoved(_) | SceneGraphEvent::MouseWheel(_) => {
                state.capture.over = true
            }
            SceneGraphEvent::MouseUp(_)
            | SceneGraphEvent::MouseCancel(_)
            | SceneGraphEvent::WindowFocused(false) => released = true,
            _ => {}
        }
        let editing = matches!(&before, Some(KeyboardFocus::Widget(f))
            if state.widgets().get(f.widget).is_some_and(|w| matches!(w.spec, avenger_chart_eval::WidgetSpec::TextInput { .. })));
        let on_widget =
            widgets.is_some_and(|widgets| matches!(input.marks.get(widgets), Some(Some(_))));
        let capture = &mut state.capture;
        match &input.event {
            SceneGraphEvent::Composing(event) => {
                capture.composing = !event.text.is_empty() && editing;
            }
            SceneGraphEvent::Composed(_)
            | SceneGraphEvent::Paste(_)
            | SceneGraphEvent::MouseDown(_)
            | SceneGraphEvent::WindowFocused(false) => capture.composing = false,
            SceneGraphEvent::KeyPress(key) if key.key == Key::Named(NamedKey::Tab) => {
                capture.composing = false;
            }
            SceneGraphEvent::KeyPress(key)
                if matches!(key.key, Key::Named(NamedKey::Enter | NamedKey::Escape))
                    && editing
                    && capture.composing =>
            {
                // Candidate acceptance/cancellation belongs to the IME. The
                // editor ignores it too. Do not deliver a second action to SQL.
                continue;
            }
            _ => {}
        }
        let focused = (before.as_ref()).and_then(|focus| focus::id_of(state, focus));
        if state.capture.on {
            if let Some((mut row, plot)) = row(state, input, scene, tree, inputs.time, on_widget) {
                // A key row holds the domains of every plot of the instance that has the focus,
                // whose private parts can stand in plots of their own.
                let key = [types::KEY_PRESS, types::KEY_RELEASE].contains(&row.ty.as_str());
                if let (true, Some(KeyboardFocus::Instance(id))) = (key, &before) {
                    row.focus_panel = id.panel.clone();
                    row.domain_marks.clear();
                    row.domain_texts.clear();
                    let layers = |plot: &&EvaluatedPlot| {
                        id.panel
                            .as_ref()
                            .is_none_or(|key| plot.identity.panel_key() == *key)
                            && (plot.layers.iter()).any(|layer| layer.component == id.id)
                    };
                    for plot in state.plots.iter().filter(layers) {
                        let (marks, texts) = domains(plot);
                        row.domain_marks.extend(marks);
                        row.domain_texts.extend(texts);
                    }
                }
                if matches!(input.event, SceneGraphEvent::MouseDown(_)) {
                    if plot.is_none() && row.mark_id.is_some() {
                        state.capture.layout = input
                            .event
                            .position()
                            .and_then(|at| layout_at(state, at))
                            .and_then(|b| b.target.clone());
                    }
                    state.capture.press = plot.map(|index| state.plots[index].identity.clone());
                    released = false;
                }
                row.focused = focused;
                state.capture.push(row);
            }
        }
        if on_widget && matches!(input.event, SceneGraphEvent::MouseDown(_)) {
            if let Some(id) = taken.take() {
                focus_row(state, types::BLUR, id, None, inputs.time);
            }
        }
        if let SceneGraphEvent::KeyPress(press) = &input.event {
            if press.key == Key::Named(NamedKey::Tab)
                && matches!(state.keyboard, Some(KeyboardFocus::Widget(_)))
            {
                if let Some(id) = taken.take() {
                    focus_row(state, types::BLUR, id, None, inputs.time);
                }
            }
        }
        let (next, key) = match &input.event {
            SceneGraphEvent::MouseDown(down) if !on_widget => {
                let hit =
                    (input.marks.get(scene).and_then(Option::as_ref)).map(|hit| hit.name.as_str());
                let plot = plot_under(state, down.position);
                match focus::instance_at(&state.plots, hit, plot).or_else(|| {
                    state
                        .boxes
                        .iter()
                        .rev()
                        .filter(|b| b.contains(down.position))
                        .find_map(focus::component)
                }) {
                    Some(id) => (Some(Some(KeyboardFocus::Instance(id))), None),
                    None => (Some(None), None),
                }
            }
            SceneGraphEvent::KeyPress(press) if press.key == Key::Named(NamedKey::Tab) => {
                let next = tab(state, before.as_ref(), !press.modifiers.shift);
                (next, Some("Tab".to_string()))
            }
            SceneGraphEvent::WindowFocused(false) => (Some(None), None),
            _ => (None, None),
        };
        // A press hides the focus, on the instance that has it too.
        if matches!(input.event, SceneGraphEvent::MouseDown(_)) {
            state.visible = false;
        }
        if let Some(next) = next {
            move_focus(state, next, key, inputs.time);
        }
        // A key shows the focus that a press gave, so the instance has its ring.
        if let SceneGraphEvent::KeyPress(press) = &input.event {
            if matches!(state.keyboard, Some(KeyboardFocus::Instance(_))) {
                state.visible |= avenger_widgets::shows_focus(&press.key);
            }
        }
        if matches!(
            input.event,
            SceneGraphEvent::MouseDown(_)
                | SceneGraphEvent::KeyPress(_)
                | SceneGraphEvent::WindowFocused(false)
        ) {
            before = state.keyboard.clone();
        }
    }
    if let Some(id) = taken {
        focus_row(state, types::BLUR, id, None, inputs.time);
    }
    if released {
        state.capture.press = None;
        state.capture.layout = None;
        state.capture.cancelled = false;
    }
    state.capture.seen = Some(state.keyboard.clone());
}

/// The move of the Tab key from `before`, the focus before the key, through the stops of the
/// instances, forward or back: `None` for a key that the widgets keep, and `Some(None)` for a key
/// past the end of the cycle, which ends the focus. When Shift+Tab leaves the first widget and
/// the chart has focusable instances, focus moves to the last instance.
fn tab(
    state: &ChartAppState,
    before: Option<&KeyboardFocus>,
    forward: bool,
) -> Option<Option<KeyboardFocus>> {
    if matches!(state.keyboard, Some(KeyboardFocus::Widget(_))) {
        return None;
    }
    let stops = &state.stops;
    let current = match before.cloned() {
        Some(KeyboardFocus::Widget(_)) => {
            if !forward && !stops.is_empty() {
                return Some(Some(KeyboardFocus::Instance(stops.last().unwrap().clone())));
            }
            return None;
        }
        Some(KeyboardFocus::Instance(id)) => stops.iter().position(|stop| *stop == id),
        None if stops.is_empty() => return None,
        None => None,
    };
    let next = match (current, forward) {
        (None, true) => Some(0),
        (None, false) => stops.len().checked_sub(1),
        (Some(at), true) => Some(at + 1).filter(|next| *next < stops.len()),
        (Some(at), false) => at.checked_sub(1),
    };
    Some(next.map(|next| KeyboardFocus::Instance(stops[next].clone())))
}

/// Moves the focus of the instances to `next`, with a `blur` row for the instance that loses it
/// and a `focus` row for the instance that takes it, whose `key` is `key`. A focus of a widget,
/// which the widgets tool moves, stays where `next` takes nothing from an instance.
fn move_focus(
    state: &mut ChartAppState,
    next: Option<KeyboardFocus>,
    key: Option<String>,
    ts: i64,
) {
    let instance = |focus: &Option<KeyboardFocus>| match focus {
        Some(KeyboardFocus::Instance(id)) => Some(id.clone()),
        _ => None,
    };
    let before = instance(&state.keyboard);
    let after = instance(&next);
    if before == after {
        return;
    }
    // A press beside every instance takes the focus from an instance, not from a widget.
    if next.is_some() || before.is_some() {
        state.keyboard = next;
    }
    if let Some(id) = before {
        focus_row(state, types::BLUR, id, None, ts);
    }
    if let Some(id) = after {
        // The Tab key shows the focus that it gives, and a press does not.
        state.visible = key.is_some();
        focus_row(state, types::FOCUS, id, key, ts);
    }
}

/// Writes a `focus` or a `blur` row of the instance `id`, while the host asks for the rows.
fn focus_row(
    state: &mut ChartAppState,
    ty: &str,
    id: focus::Instance,
    key: Option<String>,
    ts: i64,
) {
    if state.capture.on {
        let focused = focus::focused_id(state);
        state.capture.push(Event {
            ts,
            ty: ty.to_string(),
            key,
            mark_id: Some(id.id),
            focus_panel: id.panel,
            focused,
            ..Default::default()
        });
    }
}

/// The plot under the pointer at `at`, the last that holds it.
fn plot_under(state: &ChartAppState, at: [f32; 2]) -> Option<usize> {
    state.plots.iter().rposition(|plot| {
        plot.input_bounds().is_some_and(|[low, high]| {
            (0..2).all(|i| (low[i]..=high[i]).contains(&(at[i] - plot.rect[i])))
        })
    })
}

/// The row of `input`, with the index of its plot, or `None` for an input that makes no row:
/// an event that the table does not hold, and a click whose press and release have two targets
/// in the chart's scene, `scene`, whose hit-testing tree is `tree`.
fn layout_at(state: &ChartAppState, at: [f32; 2]) -> Option<&avenger_chart_eval::EvaluatedBox> {
    state
        .boxes
        .iter()
        .rev()
        .find(|b| b.target.is_some() && b.contains(at))
}

fn row(
    state: &ChartAppState,
    input: &Input,
    scene: usize,
    tree: &SceneGraphRTree,
    time: i64,
    on_widget: bool,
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
    if let SceneGraphEvent::MouseWheel(wheel) = &input.event {
        let [x, y] = wheel.delta.notches();
        event.wheel_x = Some(x);
        event.wheel_y = Some(y);
    }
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
    if state.capture.cancelled
        && matches!(
            input.event,
            SceneGraphEvent::Click(_)
                | SceneGraphEvent::DoubleClick(_)
                | SceneGraphEvent::MouseUp(_)
                | SceneGraphEvent::MouseCancel(_)
        )
    {
        return match input.event {
            SceneGraphEvent::Click(_) | SceneGraphEvent::DoubleClick(_) => None,
            _ => Some((event, None)),
        };
    }
    // A captured layout keeps its item through reordering. If removed, the
    // remainder of the gesture cannot activate a different item.
    let under = || {
        (!on_widget && !event.consumed && drawing().is_none())
            .then(|| layout_at(state, at))
            .flatten()
    };
    // The event stream knows that both ends are on the chart background.
    // A click also requires the same layout occurrence at both ends.
    if matches!(
        input.event,
        SceneGraphEvent::Click(_) | SceneGraphEvent::DoubleClick(_)
    ) && under().and_then(|b| b.target.as_ref()) != state.capture.layout.as_ref()
    {
        return None;
    }
    let target = if let Some(held) = &state.capture.layout {
        let Some(b) = state.boxes.iter().find(|b| b.target.as_ref() == Some(held)) else {
            return Some((event, None));
        };
        Some(b)
    } else if state.capture.press.is_none() {
        under()
    } else {
        None
    };
    if let Some(b) = target {
        event.mark_id = b
            .target
            .as_ref()
            .and_then(|id| id.given_id())
            .map(String::from);
        event.panel = Some(b.panel.clone());
        event.mark_type = Some(b.kind.to_owned());
        event.mark_role = (!b.role.is_empty()).then(|| b.role.clone());
        event.key_texts = b.keys.iter().map(|value| text(value, 0)).collect();
        return Some((event, None));
    }
    let held = state
        .capture
        .press
        .as_ref()
        .and_then(|pressed| plots.iter().position(|plot| &plot.identity == pressed));
    // A removed panel cannot pass the rest of its gesture to its neighbour.
    if state.capture.press.is_some() && held.is_none() {
        return Some((event, None));
    }
    let Some(index) = held.or_else(drawing).or_else(|| plot_under(state, at)) else {
        return Some((event, None));
    };
    let plot = &plots[index];
    // The position in the plot. A drag that leaves the plot of its press stays at its edge.
    let Some([low, high]) = plot.input_bounds() else {
        return Some((event, None));
    };
    let at_plot = [at[0] - plot.rect[0], at[1] - plot.rect[1]];
    let local = std::array::from_fn(|i| at_plot[i].clamp(low[i], high[i]));
    if held.is_none() && plot.kind == avenger_chart::CoordKind::Canvas && local != at_plot {
        return Some((event, None));
    }
    let id = |identity: &avenger_chart::resolve::Identity| identity.given_id().map(String::from);
    event.panel = Some(plot.identity.panel_key());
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
    (event.domain_marks, event.domain_texts) = domains(plot);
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

/// The texts of the values of a domain, with `None` for a null.
type Texts = Vec<Option<String>>;

/// The `id` of the mark of each layer of `plot`, and the domains of the scales of the positions
/// of each layer, as texts: two for each layer, with `None` for a dimension without a scale.
fn domains(plot: &EvaluatedPlot) -> (Vec<Option<String>>, Vec<Option<Texts>>) {
    let marks = (plot.layers.iter())
        .map(|layer| layer.identity.given_id().map(String::from))
        .collect();
    let texts = (plot.layers.iter())
        .flat_map(|layer| {
            [0, 1].map(|dimension| {
                let domain = layer.coords.scale(dimension)?.domain();
                Some((0..domain.len()).map(|row| text(domain, row)).collect())
            })
        })
        .collect();
    (marks, texts)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_travel_stays_with_its_plot_even_without_a_panel_key() {
        let mut capture = Capture::default();
        for plot in ["left", "right"] {
            capture.push(Event {
                ty: types::MOUSE_WHEEL.into(),
                wheel_y: Some(1.0),
                plot_marks: vec![Some(plot.into())],
                ..Event::default()
            });
        }
        let rows = capture.take();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| row.wheel_y == Some(1.0)));
    }

    #[test]
    fn wheel_runs_keep_the_latest_target_and_any_consumption() {
        let mut capture = Capture::default();
        let last = Event {
            ty: types::MOUSE_WHEEL.into(),
            wheel_x: Some(0.0),
            wheel_y: Some(0.5),
            ts: 2,
            mark_id: Some("second".into()),
            ..Event::default()
        };
        capture.push(Event {
            ts: 1,
            mark_id: Some("first".into()),
            consumed: true,
            ..last.clone()
        });
        capture.push(last.clone());
        assert_eq!(
            capture.take(),
            [Event {
                consumed: true,
                wheel_y: Some(1.0),
                ..last
            }]
        );
    }
}
