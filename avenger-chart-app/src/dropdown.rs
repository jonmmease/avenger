//! Transient state of a select-only popup. Input is claimed above every tool,
//! then processed in capture order so focus and confirmations have the app clock.
use crate::{
    focus::{Instance, KeyboardFocus},
    state::ChartAppState,
    CHART_SCENE, RING_SCENE,
};
use avenger_app::{
    app::{Scenes, Tool, ToolHandler, ToolInstall},
    error::AvengerAppError,
};
use avenger_chart_eval::Select;
use avenger_eventstream::{
    manager::SceneTrees,
    scene::{SceneGraphEvent as E, SceneGraphEventType as Ty},
    stream::{Disposition, EventStreamConfig, Rebuild},
    window::{Key, MouseButton, NamedKey as K},
};
use avenger_scenegraph::scene_graph::SceneGraph;
use std::sync::Arc;

pub(crate) const SCENE: &str = "dropdown";
pub(crate) struct PopupTool;

#[derive(Default)]
pub(crate) struct Popup {
    size: [f32; 2],
    open: Option<Open>,
    press: Option<Press>,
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
        .filter_map(|b| b.dropdown.as_ref())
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
        .filter(|b| b.contains(p))
        .find_map(|b| {
            b.dropdown
                .clone()
                .or_else(|| field(state, b.component.as_ref()?))
        })
}
impl Popup {
    pub(crate) fn showing(&self, id: &Instance) -> bool {
        self.open.as_ref().is_some_and(|o| &o.field.owner == id)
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
        if size < field.height {
            return;
        }
        let mut open = Open {
            field,
            cursor,
            hover: None,
            scroll: 0.,
            prefix: String::new(),
            last: 0,
        };
        open.reveal(size);
        self.open = Some(open);
    }
}

pub(crate) fn reconcile(state: &mut ChartAppState, size: [f32; 2]) {
    let next = focused(state);
    let was = state.popup.size;
    let popup = &mut state.popup;
    popup.size = size;
    if let Some(Press::Trigger(old) | Press::Row(old, _)) = &popup.press {
        if next
            .as_ref()
            .is_none_or(|f| f.owner != old.owner || f.menu != old.menu || f.rect != old.rect)
        {
            popup.press = Some(Press::Dismiss);
        }
    }
    let Some(open) = popup.open.as_mut() else {
        return;
    };
    let Some(next) = next.filter(|f| f.owner == open.field.owner && f.list(size)[3] >= f.height)
    else {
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
    let Some(open) = state.popup.open.take() else {
        return;
    };
    let f = &open.field;
    if !f.menu.options[i].disabled && f.selected != Some(i) {
        state
            .capture
            .choose(&f.owner, i, f.menu.options[i].token.clone(), time);
    }
}

fn claims(state: &ChartAppState, event: &E) -> bool {
    let p = &state.popup;
    let open = p.open.is_some();
    match event {
        E::MouseDown(e) => {
            open || (e.button == MouseButton::Left && trigger(state, e.position).is_some())
        }
        E::MouseUp(_) | E::Click(_) | E::DoubleClick(_) => p.press.is_some(),
        E::MouseWheel(e) => p.list().is_some_and(|b| contains(b, e.position)),
        E::CursorMoved(_) => open || p.press.is_some(),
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
                            Key::Named(K::Escape | K::PageUp | K::PageDown) => open,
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
        E::KeyPress(e) if e.traverses_focus() => {
            state.popup.open = None;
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
    let list = state.popup.list();
    match event {
        E::MouseDown(e) => {
            let pos = e.position;
            let mut press = Press::Dismiss;
            if e.button == MouseButton::Left && list.is_some_and(|b| contains(b, pos)) {
                let o = state.popup.open.as_mut().unwrap();
                o.hover = o.field.hit(pos[1] - list.unwrap()[1] + o.scroll);
                let [x, y, w, h] = list.unwrap();
                if pos[0] >= x + w - 10. && o.field.extent > h {
                    let thumb = h * h / o.field.extent;
                    let offset = pos[1] - y - o.scroll * h / o.field.extent;
                    let grab = if (0.0..=thumb).contains(&offset) {
                        offset
                    } else {
                        thumb / 2.
                    };
                    o.scroll =
                        ((pos[1] - y - grab) * o.field.extent / h).clamp(0., o.field.extent - h);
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
                    if previous.is_none_or(|o| o.field.owner != f.owner) {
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
                    o.scroll = ((e.position[1] - b[1] - grab) * o.field.extent / b[3])
                        .clamp(0., (o.field.extent - b[3]).max(0.));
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
                state.popup.open = None;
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

#[async_trait::async_trait]
impl Tool<ChartAppState> for PopupTool {
    type State = ();
    fn install(&self, tool: &mut ToolInstall<'_, ChartAppState, ()>) {
        tool.scene(SCENE, 5);
        tool.stream(
            SCENE,
            EventStreamConfig {
                types: vec![
                    Ty::MouseDown,
                    Ty::MouseUp,
                    Ty::MouseCancel,
                    Ty::Click,
                    Ty::DoubleClick,
                    Ty::MouseWheel,
                    Ty::CursorMoved,
                    Ty::CursorLeft,
                    Ty::KeyPress,
                    Ty::WindowFocused,
                ],
                ..Default::default()
            },
            PopupTool,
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
        let Some(o) = &state.popup.open else {
            return scenes.clear(SCENE);
        };
        let [width, height] = scenes.size();
        let marks = o.field.paint(
            o.field.list(scenes.size()),
            o.scroll,
            o.cursor,
            o.hover,
            state.popup.press.is_some(),
        );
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
}
#[async_trait::async_trait]
impl ToolHandler<ChartAppState, ()> for PopupTool {
    fn disposition(&self, e: &E, state: &ChartAppState, _: &(), _: &SceneTrees<'_>) -> Disposition {
        if claims(state, e) {
            Disposition::Consume
        } else if state.popup.open.is_some()
            && matches!(
                e,
                E::KeyPress(_) | E::CursorLeft | E::MouseCancel(_) | E::WindowFocused(false)
            )
        {
            Disposition::Handle
        } else {
            Disposition::Ignore
        }
    }
    async fn handle(
        &self,
        _: &E,
        _: &mut ChartAppState,
        _: &mut (),
        _: &SceneTrees<'_>,
    ) -> Rebuild {
        Rebuild::scene(SCENE).and_scene(RING_SCENE)
    }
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
        let field = focused(self)?;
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
            visible = field
                .tops
                .partition_point(|t| *t + field.height <= o.scroll)
                ..field.tops.partition_point(|t| *t < o.scroll + height);
        }
        Some(DropdownSnapshot {
            field,
            cursor,
            visible,
        })
    }
}
