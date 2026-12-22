//! Navigation for an inline list or a select popup. Input is claimed above every tool,
//! then processed in capture order so focus and confirmations have the app clock.
use crate::{
    focus::{Instance, KeyboardFocus},
    state::ChartAppState,
    surface::SCENE,
};
use avenger_app::{app::Scenes, error::AvengerAppError};
use avenger_chart_eval::Select;
use avenger_eventstream::{
    scene::SceneGraphEvent as E,
    window::{Key, MouseButton, NamedKey as K},
};
use avenger_scenegraph::scene_graph::SceneGraph;
use std::sync::Arc;

#[derive(Default)]
pub(crate) struct Popup {
    size: [f32; 2],
    open: Option<Open>,
    press: Option<Press>,
    session: Option<(Instance, String)>,
}
struct Open {
    field: Arc<Select>,
    cursor: usize,
    hover: Option<usize>,
    scroll: f32,
    prefix: String,
    last: i64,
}
enum Press {
    Trigger(Arc<Select>),
    Row(Arc<Select>, usize),
    Scroll(f32),
    Dismiss,
}
fn contains([x, y, w, h]: [f32; 4], [px, py]: [f32; 2]) -> bool {
    px >= x && px < x + w && py >= y && py < y + h
}

pub(crate) fn field(state: &ChartAppState, id: &Instance) -> Option<Arc<Select>> {
    state
        .boxes
        .iter()
        .filter_map(|b| b.listbox.as_ref())
        .find(|d| &d.owner == id && !d.disabled)
        .cloned()
}
fn focused(state: &ChartAppState) -> Option<Arc<Select>> {
    let KeyboardFocus::Instance(id) = state.keyboard.as_ref()? else {
        return None;
    };
    field(state, id)
}
fn trigger(state: &ChartAppState, p: [f32; 2]) -> Option<Arc<Select>> {
    state
        .boxes
        .iter()
        .rev()
        .filter(|b| b.contains(p) && !state.form.covers(p, b.order))
        .find_map(|b| b.listbox.clone())
}
impl Popup {
    pub(crate) fn showing(&self, id: &Instance) -> bool {
        self.open
            .as_ref()
            .is_some_and(|o| !o.field.inline && &o.field.owner == id)
    }
    pub(crate) fn is_open(&self) -> bool {
        self.open.as_ref().is_some_and(|o| !o.field.inline)
    }
    pub(crate) fn session(&self) -> Option<String> {
        self.session.as_ref().map(|(_, s)| s.clone())
    }
    pub(crate) fn list(&self) -> Option<[f32; 4]> {
        self.open.as_ref().map(|o| o.field.list(self.size))
    }
    fn show(&mut self, field: Arc<Select>, last: bool) {
        let rows = &field.menu.options;
        let Some(cursor) = field.selected.filter(|&i| !rows[i].disabled).or_else(|| {
            if last {
                rows.iter().rposition(|r| !r.disabled)
            } else {
                rows.iter().position(|r| !r.disabled)
            }
        }) else {
            return;
        };
        let size = field.list(self.size)[3];
        if size < field.height && !field.inline {
            return;
        }
        let mut open = Open {
            scroll: field.initial_scroll(size),
            field,
            cursor,
            hover: None,
            prefix: String::new(),
            last: 0,
        };
        open.reveal(size);
        self.open = Some(open);
    }
}

pub(crate) fn reconcile(state: &mut ChartAppState, size: [f32; 2], time: i64) {
    update(state, size);
    sync(state, time);
}

// Inline lists follow focus. Only detached lists have an independent lifetime.
pub(crate) fn sync(state: &mut ChartAppState, time: i64) {
    let next = focused(state);
    let p = &mut state.popup;
    if p.open
        .as_ref()
        .is_some_and(|o| next.as_ref().is_none_or(|f| f.owner != o.field.owner))
    {
        p.open = None;
    }
    if let Some(f) = next.filter(|f| f.inline && p.open.is_none()) {
        p.show(f, false);
    }
    let active = p
        .open
        .as_ref()
        .filter(|o| !o.field.inline)
        .map(|o| &o.field.owner);
    if p.session.as_ref().map(|(id, _)| id) == active {
        return;
    }
    if let Some((owner, session)) = p.session.take() {
        state.capture.action(
            &owner,
            avenger_chart::events::types::POPUP_CLOSE,
            Some(session),
            time,
        );
    }
    if let Some(owner) = active {
        let session = state.form.ticket(time);
        state.capture.action(
            owner,
            avenger_chart::events::types::POPUP_OPEN,
            Some(session.clone()),
            time,
        );
        p.session = Some((owner.clone(), session));
    }
}

fn update(state: &mut ChartAppState, size: [f32; 2]) {
    let next = focused(state);
    let was = state.popup.size;
    let popup = &mut state.popup;
    popup.size = size;
    if let Some(Press::Trigger(old) | Press::Row(old, _)) = &popup.press {
        if next.as_ref().is_none_or(|f| {
            f.owner != old.owner
                || f.source != old.source
                || f.menu != old.menu
                || f.rect != old.rect
                || f.list(size) != old.list(was)
        }) {
            popup.press = Some(Press::Dismiss);
        }
    }
    let Some(open) = popup.open.as_mut() else {
        return;
    };
    let Some(next) = next.filter(|f| {
        f.owner == open.field.owner
            && f.source == open.field.source
            && (f.inline || f.list(size)[3] >= f.height)
    }) else {
        popup.open = None;
        return;
    };
    let resized = next.list(size) != open.field.list(was) || next.height != open.field.height;
    let changed = next.menu.options != open.field.menu.options;
    if changed {
        let token = &open.field.menu.options[open.cursor].token;
        let Some(i) = next
            .menu
            .options
            .iter()
            .position(|r| r.token == *token && !r.disabled)
        else {
            popup.show(next, false);
            return;
        };
        open.cursor = i;
        open.hover = None;
    }
    open.field = next;
    if changed || resized {
        open.reveal(open.field.list(size)[3]);
    }
}

impl Open {
    fn reveal(&mut self, size: f32) {
        let y = self.field.tops[self.cursor];
        self.scroll = self
            .scroll
            .min(y)
            .max(y + self.field.height - size)
            .clamp(0., (self.field.extent - size).max(0.));
    }
    fn navigate(&mut self, key: Key, time: i64, size: f32) {
        self.hover = None;
        let rows = &self.field.menu.options;
        if let Key::Character(c) = key {
            let s = c.to_lowercase().to_string();
            if time - self.last > 700_000 || self.prefix == s {
                self.prefix.clear()
            }
            self.last = time;
            let start = self.cursor + usize::from(self.prefix.is_empty());
            self.prefix.push_str(&s);
            if let Some(i) = (start..start + rows.len())
                .map(|i| i % rows.len())
                .find(|&i| {
                    !rows[i].disabled && rows[i].label.to_lowercase().starts_with(&self.prefix)
                })
            {
                self.cursor = i;
            }
        } else {
            self.prefix.clear();
            let page = (size / self.field.height).floor().max(1.) as usize;
            let end = rows.len() - 1;
            let (from, back) = match key {
                Key::Named(K::Home) => (0, false),
                Key::Named(K::End) => (end, true),
                Key::Named(K::ArrowUp) => (self.cursor.saturating_sub(1), true),
                Key::Named(K::ArrowDown) => (self.cursor + 1, false),
                Key::Named(K::PageDown) => ((self.cursor + page).min(end), false),
                Key::Named(K::PageUp) => (self.cursor.saturating_sub(page), true),
                _ => return,
            };
            let i = if back {
                (0..=from)
                    .rev()
                    .find(|&i| !rows[i].disabled)
                    .or_else(|| (from..self.cursor).find(|&i| !rows[i].disabled))
            } else {
                (from..rows.len())
                    .find(|&i| !rows[i].disabled)
                    .or_else(|| (self.cursor + 1..from).rev().find(|&i| !rows[i].disabled))
            };
            if let Some(i) = i {
                self.cursor = i;
            }
        }
        self.reveal(size);
    }
}

fn accept(state: &mut ChartAppState, i: usize, time: i64) {
    let Some(open) = &state.popup.open else {
        return;
    };
    let f = &open.field;
    if !f.menu.options[i].disabled {
        let session = state.popup.session().or_else(|| state.form.session());
        state
            .capture
            .activate_row(&f.source, f.menu.options[i].token.clone(), session, time);
    }
    if !f.inline {
        state.popup.open = None;
    }
}

pub(crate) fn claims(state: &ChartAppState, event: &E) -> bool {
    let p = &state.popup;
    let open = p.is_open();
    match event {
        E::MouseDown(e) => {
            open || (e.button == MouseButton::Left && trigger(state, e.position).is_some())
        }
        E::MouseUp(_) | E::Click(_) | E::DoubleClick(_) => p.press.is_some(),
        E::MouseWheel(e) => {
            if open {
                p.list().is_some_and(|b| contains(b, e.position))
            } else {
                trigger(state, e.position).is_some_and(|f| f.inline && !f.disabled)
            }
        }
        E::CursorMoved(e) => {
            open || p.press.is_some()
                || p.open
                    .as_ref()
                    .is_some_and(|o| o.hover.is_some() || contains(o.field.rect, e.position))
        }
        E::KeyPress(e) => {
            focused(state).is_some()
                && ((e.modifiers.alt
                    && !e.modifiers.control
                    && !e.modifiers.meta
                    && (e.key == Key::Named(K::ArrowDown)
                        || (open && e.key == Key::Named(K::ArrowUp))))
                    || e.modifiers.allows_tab()
                        && match e.key {
                            Key::Named(
                                K::Space | K::Enter | K::ArrowUp | K::ArrowDown | K::Home | K::End,
                            )
                            | Key::Character(_) => true,
                            Key::Named(K::Escape) => open || p.press.is_some(),
                            Key::Named(K::PageUp | K::PageDown) => p.open.is_some(),
                            _ => false,
                        })
        }
        _ => false,
    }
}

pub(crate) fn input(state: &mut ChartAppState, event: &E, time: i64, claimed: bool) -> bool {
    match event {
        E::WindowFocused(false) | E::MouseCancel(_) => {
            state.popup.open = None;
            state.popup.press = None;
        }
        E::KeyPress(e) if e.traverses_focus() || claimed => {
            if e.traverses_focus() {
                state.popup.open = None;
            }
            // A held pointer must not commit over a newer keyboard choice.
            if state.popup.press.is_some() {
                state.popup.press = Some(Press::Dismiss);
            }
        }
        E::CursorLeft => {
            if let Some(o) = &mut state.popup.open {
                o.hover = None
            }
        }
        _ => {}
    }
    if !claimed {
        return false;
    }
    if !state.popup.is_open() && matches!(event, E::MouseDown(_) | E::MouseWheel(_)) {
        if let Some(f) = event
            .position()
            .and_then(|at| trigger(state, at))
            .filter(|f| f.inline && !f.disabled)
        {
            crate::events::move_focus(
                state,
                Some(KeyboardFocus::Instance(f.owner.clone())),
                None,
                time,
            );
            state.visible = false;
            sync(state, time);
        }
    }
    let list = state.popup.list();
    match event {
        E::MouseDown(e) => {
            let pos = e.position;
            let mut press = Press::Dismiss;
            if e.button == MouseButton::Left && list.is_some_and(|b| contains(b, pos)) {
                let o = state.popup.open.as_mut().unwrap();
                o.hover = o.field.hit(pos[1] - list.unwrap()[1] + o.scroll);
                let [x, y, w, h] = list.unwrap();
                if let Some((thumb_y, thumb)) = (pos[0] >= x + w - 10.)
                    .then(|| o.field.scrollbar_thumb(h, o.scroll))
                    .flatten()
                {
                    let offset = pos[1] - y - thumb_y;
                    let grab = if (0.0..=thumb).contains(&offset) {
                        offset
                    } else {
                        thumb / 2.
                    };
                    o.scroll = o.field.scroll_for_thumb(h, pos[1] - y - grab);
                    press = Press::Scroll(grab);
                    o.hover = None;
                } else if let Some(i) = o.hover {
                    press = Press::Row(o.field.clone(), i);
                }
            } else {
                let previous = state.popup.open.take();
                if let Some(f) =
                    trigger(state, pos).filter(|f| !f.disabled && e.button == MouseButton::Left)
                {
                    crate::events::move_focus(
                        state,
                        Some(KeyboardFocus::Instance(f.owner.clone())),
                        None,
                        time,
                    );
                    state.visible = false;
                    if !f.inline && previous.is_none_or(|o| o.field.owner != f.owner) {
                        press = Press::Trigger(f);
                    }
                }
            }
            state.popup.press = Some(press);
        }
        // A secondary button release cannot complete a primary-button press.
        E::MouseUp(e)
            if e.button == MouseButton::Left
                || matches!(state.popup.press, Some(Press::Dismiss)) =>
        {
            match state.popup.press.take() {
                Some(Press::Trigger(f))
                    if trigger(state, e.position).is_some_and(|n| n.owner == f.owner) =>
                {
                    state.popup.show(f, false)
                }
                Some(Press::Row(f, i)) => {
                    if let Some(o) = &state.popup.open {
                        if let Some(b) = list.filter(|b| contains(*b, e.position)) {
                            if f.owner == o.field.owner
                                && o.field.hit(e.position[1] - b[1] + o.scroll) == Some(i)
                            {
                                accept(state, i, time);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        E::CursorMoved(e) => {
            if let (Some(o), Some(b)) = (&mut state.popup.open, list) {
                if let Some(Press::Scroll(grab)) = state.popup.press {
                    o.scroll = o.field.scroll_for_thumb(b[3], e.position[1] - b[1] - grab);
                    return true;
                }
                o.hover = if contains(b, e.position) {
                    o.field.hit(e.position[1] - b[1] + o.scroll)
                } else {
                    None
                };
            }
        }
        E::MouseWheel(e) => {
            if let (Some(o), Some(b)) = (&mut state.popup.open, list) {
                o.scroll = (o.scroll - e.delta.notches()[1] as f32 * o.field.height)
                    .clamp(0., (o.field.extent - b[3]).max(0.));
                o.hover = o.field.hit(e.position[1] - b[1] + o.scroll);
            }
        }
        E::KeyPress(e) => {
            state.visible = true;
            if e.modifiers.alt {
                if e.key == Key::Named(K::ArrowUp) {
                    state.popup.open = None;
                } else if list.is_none() {
                    if let Some(f) = focused(state) {
                        state.popup.show(f, false);
                    }
                }
                return true;
            }
            if matches!(e.key, Key::Named(K::Space) | Key::Character(' ')) {
                if let (Some(o), Some(b)) = (&mut state.popup.open, list) {
                    if !o.prefix.is_empty() && time - o.last <= 700_000 {
                        o.navigate(Key::Character(' '), time, b[3]);
                        return true;
                    }
                }
            }
            let activate = matches!(e.key, Key::Named(K::Enter | K::Space) | Key::Character(' '));
            if e.key == Key::Named(K::Escape) {
                if state.popup.is_open() {
                    state.popup.open = None;
                }
            } else if !(activate && e.repeat) {
                if let (Some(o), Some(b)) = (&mut state.popup.open, list) {
                    if activate {
                        let i = o.cursor;
                        accept(state, i, time);
                    } else {
                        o.navigate(e.key, time, b[3]);
                    }
                } else if let Some(f) = focused(state) {
                    state.popup.show(f, e.key == Key::Named(K::ArrowUp));
                    if !activate
                        && matches!(e.key, Key::Character(_) | Key::Named(K::Home | K::End))
                    {
                        if let Some(b) = state.popup.list() {
                            state
                                .popup
                                .open
                                .as_mut()
                                .unwrap()
                                .navigate(e.key, time, b[3]);
                        }
                    }
                }
            }
        }
        _ => {}
    }
    true
}

pub(crate) fn paint(state: &ChartAppState, scenes: &mut Scenes<'_>) -> Result<(), AvengerAppError> {
    let Some(o) = &state.popup.open else {
        return scenes.clear(SCENE);
    };
    let [width, height] = scenes.size();
    let mut marks = o.field.paint(
        o.field.list(scenes.size()),
        o.scroll,
        o.cursor,
        o.hover,
        state.popup.press.is_some(),
    );
    if o.field.inline {
        if let Some(clip) = state
            .boxes
            .iter()
            .find(|b| b.component.as_ref() == Some(&o.field.owner))
            .and_then(|b| b.clip)
        {
            marks = marks
                .into_iter()
                .map(|m| avenger_geometry::place_mark(m, 0, Some(clip)))
                .collect();
        }
    }
    scenes.set(
        SCENE,
        SceneGraph {
            marks,
            width,
            height,
            origin: [0.; 2],
        }
        .into(),
    )
}
/// One focused field and the rows a host needs to mirror. A scrolled-off
/// keyboard candidate remains reachable even outside the painted window.
#[derive(Clone)]
pub struct DropdownSnapshot {
    pub field: Arc<Select>,
    pub cursor: Option<usize>,
    pub visible: std::ops::Range<usize>,
}

impl DropdownSnapshot {
    pub fn same_window(&self, other: &Self) -> bool {
        let extra = |s: &Self| s.cursor.filter(|i| !s.visible.contains(i));
        Arc::ptr_eq(&self.field, &other.field)
            && self.visible == other.visible
            && extra(self) == extra(other)
    }
    pub fn same(&self, other: &Self) -> bool {
        self.cursor == other.cursor && self.same_window(other)
    }
}

impl ChartAppState {
    pub fn focused_dropdown(&self) -> Option<DropdownSnapshot> {
        let field = focused(self).filter(|f| !f.inline)?;
        let mut cursor = None;
        let mut visible = 0..0;
        if let Some(o) = self
            .popup
            .open
            .as_ref()
            .filter(|o| o.field.owner == field.owner)
        {
            let height = field.list(self.popup.size)[3];
            cursor = Some(o.cursor);
            visible = field.visible(o.scroll, height);
        }
        Some(DropdownSnapshot {
            field,
            cursor,
            visible,
        })
    }
}
