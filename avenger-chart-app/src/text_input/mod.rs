//! Interactive single-line text input primitive operating on `KeyboardFocus::Instance`.

mod edit;

use std::{collections::HashMap, ops::Range, sync::Arc};

use avenger_app::{
    app::{BuiltScene, Scenes, Tool, ToolHandler, ToolInstall},
    error::AvengerAppError,
};
use avenger_chart::events::{types, Event};
use avenger_chart_eval::{TextField, TextFieldPaint};
use avenger_common::cursor::CursorIcon;
use avenger_eventstream::{
    manager::SceneTrees,
    scene::{
        SceneComposingEvent, SceneGraphEvent as E, SceneGraphEventType as Ty, SceneKeyPressEvent,
    },
    stream::{Disposition, EventStreamConfig, Rebuild},
    window::{Key, MouseButton, NamedKey},
};
use avenger_scenegraph::scene_graph::SceneGraph;

use crate::{
    events::move_focus,
    focus::{Instance, KeyboardFocus},
    state::ChartAppState,
    CHART_SCENE, RING_SCENE,
};
use edit::{single_line, Edit, Reach};

pub(crate) const SCENE: &str = "text_inputs";

const DOUBLE_CLICK_MICROS: i64 = 500_000;
const DOUBLE_CLICK_RADIUS: f32 = 4.0;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Composition {
    text: String,
    cursor: Option<Range<usize>>,
}

#[derive(Clone, Debug)]
struct Drag {
    owner: Instance,
    count: u32,
    unit: Range<usize>,
}

#[derive(Clone, Debug, Default)]
struct LastClick {
    at: [f32; 2],
    time: i64,
    count: u32,
}

#[derive(Clone, Debug, Default)]
struct FieldState {
    edit: Edit,
    baseline: String,
    pending_clear_value: Option<String>,
    scroll: f32,
    composition: Option<Composition>,
    draft_revision: Option<u64>,
    last_click: LastClick,
}

/// Runtime state for all mounted `Layout.text_input` primitives in a chart app.
#[derive(Default)]
pub(crate) struct TextInputs {
    fields: HashMap<Instance, FieldState>,
    drag: Option<Drag>,
    hover: Option<Instance>,
    focused: Option<Instance>,
    size: [f32; 2],
}

impl TextInputs {
    pub(crate) fn on_popup_dismiss(&mut self) {
        self.drag = None;
        for f in self.fields.values_mut() {
            f.composition = None;
        }
    }
}

enum KeyAction<'a> {
    Move(Reach, bool),
    Delete(Reach, bool),
    SelectAll,
    Cut,
    Clipboard,
    Insert(&'a str),
    Submit,
    Revert,
}

fn field(state: &ChartAppState, id: &Instance) -> Option<Arc<TextField>> {
    state.boxes.iter().find_map(|b| {
        let f = b
            .text_input
            .as_ref()
            .filter(|f| !f.disabled && (!f.in_panel || state.form.is_open()))?;
        (b.component.as_ref() == Some(id) || &f.owner == id).then(|| f.clone())
    })
}

fn focus_owner(state: &ChartAppState, field_owner: &Instance) -> Instance {
    state
        .boxes
        .iter()
        .find(|b| {
            b.text_input
                .as_ref()
                .is_some_and(|f| &f.owner == field_owner)
        })
        .and_then(|b| b.component.clone())
        .unwrap_or_else(|| field_owner.clone())
}

fn focused_field(state: &ChartAppState) -> Option<Arc<TextField>> {
    let KeyboardFocus::Instance(id) = state.keyboard.as_ref()?;
    field(state, id)
}

fn hit(state: &ChartAppState, p: [f32; 2]) -> Option<Arc<TextField>> {
    state
        .boxes
        .iter()
        .rev()
        .filter(|b| b.contains(p) && !state.form.covers(p, b.order))
        .find_map(|b| {
            b.text_input
                .as_ref()
                .filter(|f| !f.disabled && (!f.in_panel || state.form.is_open()))
                .cloned()
        })
}

fn key_action<'a>(press: &'a SceneKeyPressEvent, submit_mode: bool) -> Option<KeyAction<'a>> {
    let m = press.modifiers;
    let command = m.meta || (m.control && !m.alt);
    let reach = if m.meta {
        Reach::Line
    } else if m.alt || m.control {
        Reach::Word
    } else {
        Reach::Grapheme
    };
    Some(match press.key {
        Key::Named(NamedKey::ArrowLeft) => KeyAction::Move(reach, false),
        Key::Named(NamedKey::ArrowRight) => KeyAction::Move(reach, true),
        Key::Named(NamedKey::Home) => KeyAction::Move(Reach::Line, false),
        Key::Named(NamedKey::End) => KeyAction::Move(Reach::Line, true),
        Key::Named(NamedKey::Backspace) => KeyAction::Delete(reach, false),
        Key::Named(NamedKey::Delete) => KeyAction::Delete(reach, true),
        Key::Named(NamedKey::Enter) => KeyAction::Submit,
        Key::Named(NamedKey::Escape) if submit_mode => KeyAction::Revert,
        Key::Named(NamedKey::Escape | NamedKey::Tab) => return None,
        Key::Character(key) if command => match key.to_ascii_lowercase() {
            'a' => KeyAction::SelectAll,
            'x' => KeyAction::Cut,
            'c' | 'v' => KeyAction::Clipboard,
            _ => return None,
        },
        _ if command => return None,
        _ => KeyAction::Insert(press.text.as_deref()?),
    })
}

pub(crate) fn claims(state: &ChartAppState, event: &E) -> bool {
    if state.popup.is_open() {
        return false;
    }
    match event {
        E::MouseDown(e) => e.button == MouseButton::Left && hit(state, e.position).is_some(),
        E::CursorMoved(_) | E::MouseUp(_) | E::MouseCancel(_) => state.text_inputs.drag.is_some(),
        E::KeyPress(e) => {
            let Some(f) = focused_field(state) else {
                return false;
            };
            let composing = state
                .text_inputs
                .fields
                .get(&f.owner)
                .is_some_and(|s| s.composition.is_some());
            if composing && matches!(e.key, Key::Named(NamedKey::Enter | NamedKey::Escape)) {
                return true;
            }
            key_action(e, f.spec.submit).is_some()
        }
        E::Composing(_) | E::Paste(_) => focused_field(state).is_some(),
        _ => false,
    }
}

fn emit_event(
    state: &mut ChartAppState,
    field: &TextField,
    ty: &str,
    text: String,
    time: i64,
) -> u64 {
    let edit_revision = state.capture.next_edit();
    if state.capture.on {
        state.capture.push(Event {
            ts: time,
            ty: ty.into(),
            mark_id: Some(field.owner.id.clone()),
            panel: field.owner.panel.clone(),
            key_texts: vec![Some(text)],
            popup_session: field.in_panel.then(|| state.form.session()).flatten(),
            tool_recipients: Some(vec![]),
            edit_revision,
            ..Default::default()
        });
    }
    edit_revision
}

pub(crate) fn input(state: &mut ChartAppState, event: &E, time: i64, claimed: bool) -> bool {
    match event {
        E::CursorMoved(e) => {
            state.text_inputs.hover = if state.popup.is_open() {
                None
            } else {
                hit(state, e.position).map(|f| f.owner.clone())
            };
        }
        E::CursorLeft => {
            state.text_inputs.hover = None;
        }
        E::WindowFocused(false) => {
            state.text_inputs.drag = None;
            for f in state.text_inputs.fields.values_mut() {
                f.composition = None;
            }
            return false;
        }
        E::MouseCancel(_) => {
            state.text_inputs.drag = None;
            return claimed;
        }
        _ => {}
    }

    if !claimed {
        return false;
    }

    match event {
        E::MouseDown(e) if e.button == MouseButton::Left => {
            let Some(f) = hit(state, e.position) else {
                return false;
            };
            let owner = f.owner.clone();
            let focus_id = focus_owner(state, &owner);
            // Focus the field first (without keeping select-all from focus entry).
            move_focus(state, Some(KeyboardFocus::Instance(focus_id)), None, time);
            state.text_inputs.focused = Some(owner.clone());
            let entry = state
                .text_inputs
                .fields
                .entry(owner.clone())
                .or_insert_with(|| {
                    let mut fs = FieldState {
                        baseline: f.spec.value.clone(),
                        ..Default::default()
                    };
                    fs.edit.sync(&f.spec.value);
                    fs
                });
            entry.composition = None;
            let same_spot = (e.position[0] - entry.last_click.at[0])
                .hypot(e.position[1] - entry.last_click.at[1])
                <= DOUBLE_CLICK_RADIUS;
            let count =
                if time.saturating_sub(entry.last_click.time) <= DOUBLE_CLICK_MICROS && same_spot {
                    entry.last_click.count.saturating_add(1)
                } else {
                    1
                };
            entry.last_click = LastClick {
                at: e.position,
                time,
                count,
            };
            let engine = state.evaluator.engine();
            if let Ok(shown) = f.layout(&entry.edit.text, engine) {
                let scroll = shown.scroll(entry.edit.caret, entry.scroll, f.inner[2]);
                let local_x = e.position[0] - (f.inner[0] - scroll);
                let pos = shown.hit_test(local_x);
                let unit = shown.unit(pos, count);
                if count == 1 && e.modifiers.shift {
                    entry.edit.place(unit.start, true);
                } else if count == 1 {
                    entry.edit.place(unit.start, false);
                } else {
                    entry.edit.select(unit.clone());
                }
                entry.scroll = shown.scroll(entry.edit.caret, scroll, f.inner[2]);
                state.text_inputs.drag = Some(Drag { owner, count, unit });
            }
            true
        }
        E::CursorMoved(e) => {
            let Some(drag) = state.text_inputs.drag.clone() else {
                return false;
            };
            let Some(f) = field(state, &drag.owner) else {
                state.text_inputs.drag = None;
                return false;
            };
            let engine = state.evaluator.engine();
            if let Some(entry) = state.text_inputs.fields.get_mut(&drag.owner) {
                if let Ok(shown) = f.layout(&entry.edit.text, engine) {
                    let local_x = e.position[0] - (f.inner[0] - entry.scroll);
                    let pos = shown.hit_test(local_x);
                    if drag.count <= 1 {
                        entry.edit.place(shown.offset(pos), true);
                    } else {
                        let to = shown.unit(pos, drag.count);
                        entry.edit.span(drag.unit.clone(), to);
                    }
                    entry.scroll = shown.scroll(entry.edit.caret, entry.scroll, f.inner[2]);
                }
            }
            true
        }
        E::MouseUp(_) => {
            state.text_inputs.drag = None;
            true
        }
        E::KeyPress(e) => {
            let Some(f) = focused_field(state) else {
                return false;
            };
            let owner = f.owner.clone();
            let entry = state
                .text_inputs
                .fields
                .entry(owner.clone())
                .or_insert_with(|| {
                    let mut fs = FieldState {
                        baseline: f.spec.value.clone(),
                        ..Default::default()
                    };
                    fs.edit.sync(&f.spec.value);
                    fs
                });
            if entry.composition.is_some()
                && matches!(e.key, Key::Named(NamedKey::Enter | NamedKey::Escape))
            {
                return true;
            }
            let Some(action) = key_action(e, f.spec.submit) else {
                return false;
            };
            let before = entry.edit.text.clone();
            let mut submitted: Option<String> = None;
            match action {
                KeyAction::Move(reach, forward) => {
                    entry.edit.move_caret(reach, forward, e.modifiers.shift);
                }
                KeyAction::Delete(reach, forward) => {
                    entry.edit.delete(reach, forward);
                }
                KeyAction::SelectAll => {
                    entry.edit.select_all();
                }
                KeyAction::Cut => {
                    entry.edit.insert("");
                }
                KeyAction::Insert(text) => {
                    entry.edit.insert(&single_line(text));
                }
                KeyAction::Revert => {
                    let base = entry.baseline.clone();
                    entry.edit.sync(&base);
                    entry.edit.place(entry.edit.text.len(), false);
                }
                KeyAction::Submit => {
                    if !e.repeat {
                        let text = entry.edit.text.clone();
                        if f.spec.submit && f.spec.clear_on_submit {
                            entry.pending_clear_value = Some(text.clone());
                            entry.edit.sync("");
                            entry.edit.place(0, false);
                        }
                        submitted = Some(text);
                    }
                }
                KeyAction::Clipboard => {}
            }
            let after = entry.edit.text.clone();
            let engine = state.evaluator.engine();
            if let Ok(shown) = f.layout(&after, engine) {
                entry.scroll = shown.scroll(entry.edit.caret, entry.scroll, f.inner[2]);
            }
            if let Some(text) = submitted {
                emit_event(state, &f, types::SUBMIT, text, time);
            } else if after != before && !f.spec.submit {
                let rev = emit_event(state, &f, types::INPUT, after, time);
                if let Some(entry) = state.text_inputs.fields.get_mut(&owner) {
                    entry.draft_revision = Some(rev);
                }
            }
            true
        }
        E::Composing(SceneComposingEvent { text, cursor, .. }) => {
            let Some(f) = focused_field(state) else {
                return false;
            };
            let entry = state.text_inputs.fields.entry(f.owner.clone()).or_default();
            entry.composition = (!text.is_empty()).then(|| Composition {
                text: single_line(text),
                cursor: cursor.clone(),
            });
            true
        }
        E::Paste(paste) => {
            let Some(f) = focused_field(state) else {
                return false;
            };
            let owner = f.owner.clone();
            let entry = state
                .text_inputs
                .fields
                .entry(owner.clone())
                .or_insert_with(|| {
                    let mut fs = FieldState {
                        baseline: f.spec.value.clone(),
                        ..Default::default()
                    };
                    fs.edit.sync(&f.spec.value);
                    fs
                });
            entry.composition = None;
            let before = entry.edit.text.clone();
            entry.edit.insert(&single_line(&paste.text));
            let after = entry.edit.text.clone();
            let engine = state.evaluator.engine();
            if let Ok(shown) = f.layout(&after, engine) {
                entry.scroll = shown.scroll(entry.edit.caret, entry.scroll, f.inner[2]);
            }
            if after != before && !f.spec.submit {
                let rev = emit_event(state, &f, types::INPUT, after, time);
                if let Some(entry) = state.text_inputs.fields.get_mut(&owner) {
                    entry.draft_revision = Some(rev);
                }
            }
            true
        }
        _ => false,
    }
}

/// Sync focus transitions (select-all when keyboard focus enters a text input).
pub(crate) fn sync_focus(state: &mut ChartAppState) {
    let now = focused_field(state).map(|f| f.owner.clone());
    if now == state.text_inputs.focused {
        return;
    }
    if let Some(prev) = state.text_inputs.focused.take() {
        if let Some(entry) = state.text_inputs.fields.get_mut(&prev) {
            entry.composition = None;
        }
        if state
            .text_inputs
            .drag
            .as_ref()
            .is_some_and(|d| d.owner == prev)
        {
            state.text_inputs.drag = None;
        }
    }
    if let Some(next) = now {
        if let Some(f) = field(state, &next) {
            let entry = state
                .text_inputs
                .fields
                .entry(next.clone())
                .or_insert_with(|| {
                    let mut fs = FieldState {
                        baseline: f.spec.value.clone(),
                        ..Default::default()
                    };
                    fs.edit.sync(&f.spec.value);
                    fs
                });
            entry.edit.select_all();
        }
        state.text_inputs.focused = Some(next);
    }
}

/// Reconcile mounted `TextField` instances after a chart layout/rebuild.
pub(crate) fn reconcile(state: &mut ChartAppState, size: [f32; 2], time: i64) {
    state.text_inputs.size = size;
    let acked = state.edit_revision;
    let mounted: Vec<Arc<TextField>> = state
        .boxes
        .iter()
        .filter_map(|b| b.text_input.clone())
        .collect();
    state
        .text_inputs
        .fields
        .retain(|owner, _| mounted.iter().any(|f| &f.owner == owner));
    if let Some(drag) = &state.text_inputs.drag {
        if !mounted.iter().any(|f| f.owner == drag.owner && !f.disabled) {
            state.text_inputs.drag = None;
        }
    }
    let mut autofocus_target: Option<Instance> = None;
    for f in &mounted {
        if let Some(entry) = state.text_inputs.fields.get_mut(&f.owner) {
            let pending_local = entry.draft_revision.is_some_and(|rev| rev > acked);
            if !pending_local {
                entry.draft_revision = None;
                if entry.baseline != f.spec.value {
                    let cleared_echo = entry
                        .pending_clear_value
                        .as_deref()
                        .is_some_and(|v| v == f.spec.value);
                    entry.baseline = f.spec.value.clone();
                    entry.pending_clear_value = None;
                    if !cleared_echo {
                        entry.edit.sync(&f.spec.value);
                    }
                } else {
                    entry.pending_clear_value = None;
                }
            }
        } else {
            let mut fs = FieldState {
                baseline: f.spec.value.clone(),
                ..Default::default()
            };
            fs.edit.sync(&f.spec.value);
            state.text_inputs.fields.insert(f.owner.clone(), fs);
            if f.spec.autofocus && !f.disabled && autofocus_target.is_none() {
                autofocus_target = Some(focus_owner(state, &f.owner));
            }
        }
    }
    if state.host_focused && state.keyboard.is_none() {
        if let Some(target) = autofocus_target {
            move_focus(state, Some(KeyboardFocus::Instance(target)), None, time);
        }
    }
    sync_focus(state);
}

pub(crate) struct TextInputTool;

#[async_trait::async_trait]
impl Tool<ChartAppState> for TextInputTool {
    type State = ();

    fn install(&self, tool: &mut ToolInstall<'_, ChartAppState, ()>) {
        tool.scene(SCENE, 4);
        tool.stream(
            SCENE,
            EventStreamConfig {
                types: vec![
                    Ty::MouseDown,
                    Ty::MouseUp,
                    Ty::MouseCancel,
                    Ty::CursorMoved,
                    Ty::CursorLeft,
                    Ty::KeyPress,
                    Ty::Composing,
                    Ty::Paste,
                    Ty::WindowFocused,
                ],
                ..Default::default()
            },
            TextInputTool,
        );
    }

    async fn update(
        &self,
        state: &ChartAppState,
        _: &mut (),
        scenes: &mut Scenes<'_>,
    ) -> Result<(), AvengerAppError> {
        if !scenes.requested(SCENE) && !scenes.changed(CHART_SCENE) {
            return Ok(());
        }
        let mut marks = Vec::new();
        let focused = focused_field(state).map(|f| f.owner.clone());
        let engine = state.evaluator.engine();
        for b in &state.boxes {
            let Some(f) = &b.text_input else {
                continue;
            };
            if state.form.frame.is_some() && !f.in_panel {
                continue;
            }
            let is_focused = focused.as_ref() == Some(&f.owner) && state.host_focused;
            let drawn = if let Some(entry) = state.text_inputs.fields.get(&f.owner) {
                let comp = entry
                    .composition
                    .as_ref()
                    .map(|c| (c.text.as_str(), c.cursor.clone()));
                f.paint(
                    &TextFieldPaint {
                        text: &entry.edit.text,
                        anchor: entry.edit.anchor,
                        caret: entry.edit.caret,
                        scroll: entry.scroll,
                        focused: is_focused,
                        composition: comp,
                    },
                    engine,
                )
            } else {
                f.paint_static(engine)
            };
            if let Ok(m) = drawn {
                marks.extend(m);
            }
        }
        if marks.is_empty() {
            scenes.clear(SCENE)?;
        } else {
            let [width, height] = state.text_inputs.size;
            scenes.set(
                SCENE,
                BuiltScene {
                    scene: SceneGraph {
                        marks,
                        width,
                        height,
                        origin: [0.0, 0.0],
                    },
                    data: Default::default(),
                },
            )?;
        }
        Ok(())
    }

    fn cursor(&self, state: &ChartAppState, _: &()) -> Option<CursorIcon> {
        (state.text_inputs.drag.is_some() || state.text_inputs.hover.is_some())
            .then_some(CursorIcon::Text)
    }

    fn copy_text<'a>(&'a self, state: &'a ChartAppState, _: &'a ()) -> Option<&'a str> {
        let f = focused_field(state)?;
        let entry = state.text_inputs.fields.get(&f.owner)?;
        let sel = entry.edit.selection();
        (!sel.is_empty()).then(|| &entry.edit.text[sel])
    }

    fn text_entry(&self, state: &ChartAppState, _: &()) -> Option<[f32; 4]> {
        let f = focused_field(state)?;
        let entry = state.text_inputs.fields.get(&f.owner)?;
        Some(f.ime_rect(
            &entry.edit.text,
            entry.edit.caret,
            entry.scroll,
            state.evaluator.engine(),
        ))
    }
}

#[async_trait::async_trait]
impl ToolHandler<ChartAppState, ()> for TextInputTool {
    fn disposition(&self, e: &E, state: &ChartAppState, _: &(), _: &SceneTrees<'_>) -> Disposition {
        if claims(state, e) {
            Disposition::Consume
        } else if !state.text_inputs.fields.is_empty()
            && matches!(
                e,
                E::CursorMoved(_) | E::CursorLeft | E::WindowFocused(false)
            )
        {
            Disposition::Handle
        } else {
            Disposition::Ignore
        }
    }

    async fn handle(
        &self,
        event: &E,
        state: &mut ChartAppState,
        _: &mut (),
        _: &SceneTrees<'_>,
    ) -> Rebuild {
        if claims(state, event) || matches!(event, E::WindowFocused(false)) {
            Rebuild::scene(SCENE).and_scene(RING_SCENE)
        } else {
            Rebuild::none()
        }
    }
}
