//! A form popup lifts an ordinary chart subtree. Its lifetime follows the
//! trigger occurrence, independently of focus moving between the parts.
use crate::{
    events::move_focus,
    focus::{Instance, KeyboardFocus},
    state::ChartAppState,
    CHART_SCENE, RING_SCENE,
};
use avenger_app::{
    app::{Scenes, Tool, ToolHandler, ToolInstall},
    error::AvengerAppError,
};
use avenger_chart::events::types;
use avenger_chart_eval::{EvaluatedBox, PanelFrame, PanelRequest};
use avenger_eventstream::{
    manager::SceneTrees,
    scene::{SceneGraphEvent as E, SceneGraphEventType as Ty},
    stream::{Disposition, EventStreamConfig, Rebuild},
    window::{Key, MouseButton, NamedKey as K},
};

#[derive(Default)]
pub(crate) struct Form {
    open: Option<Open>,
    pub frame: Option<PanelFrame>,
    press: Option<Press>,
    serial: u64,
}
struct Open {
    trigger: Instance,
    ticket: String,
    scroll: f32,
    entering: bool,
}
enum Press {
    Action(Instance, [f32; 4]),
    Dismiss,
}

impl Form {
    pub fn ticket(&mut self, time: i64) -> String {
        self.serial += 1;
        format!("{time}-{}", self.serial)
    }
    pub fn request(&self, viewport: [f32; 2]) -> Option<PanelRequest> {
        let open = self.open.as_ref()?;
        Some(PanelRequest {
            owner: open.trigger.clone(),
            viewport,
            scroll: open.scroll,
        })
    }
    pub fn session(&self) -> Option<String> {
        self.open.as_ref().map(|o| o.ticket.clone())
    }
    pub fn session_for(&self, event: &E) -> Option<String> {
        if matches!(event, E::KeyPress(_) | E::KeyRelease(_))
            || event.position().is_some_and(|at| self.contains(at))
        {
            self.session()
        } else {
            None
        }
    }
    pub fn bounds(&self) -> Option<[f32; 4]> {
        let r = self.frame?.rect;
        Some([r.x, r.y, r.width, r.height])
    }
    pub fn is_open(&self) -> bool {
        self.open.is_some()
    }
    pub fn covers(&self, at: [f32; 2], order: usize) -> bool {
        self.frame
            .is_some_and(|f| order < f.layer && self.contains(at))
    }
    pub fn contains(&self, [x, y]: [f32; 2]) -> bool {
        self.frame.is_some_and(|f| {
            x >= f.rect.x && y >= f.rect.y && x < f.rect.right() && y < f.rect.bottom()
        })
    }
    pub fn observes(&self, event: &E) -> bool {
        self.open.is_some()
            && match event {
                E::KeyPress(e) => e.traverses_focus(),
                E::WindowFocused(false) | E::MouseCancel(_) => true,
                _ => false,
            }
    }
}
fn action<'a>(state: &'a ChartAppState, id: &Instance) -> Option<&'a EvaluatedBox> {
    state.boxes.iter().find(|b| {
        b.action.as_ref().is_some_and(|a| !a.disabled) && b.component.as_ref() == Some(id)
    })
}
fn hit(state: &ChartAppState, at: [f32; 2]) -> Option<&EvaluatedBox> {
    state
        .boxes
        .iter()
        .filter(|b| {
            b.action.as_ref().is_some_and(|a| !a.disabled)
                && b.contains(at)
                && !state.form.covers(at, b.order)
        })
        .max_by_key(|b| (b.order, b.traversal))
}
fn focused(state: &ChartAppState) -> Option<&Instance> {
    let KeyboardFocus::Instance(id) = state.keyboard.as_ref()? else {
        return None;
    };
    action(state, id).map(|_| id)
}
fn claims(state: &ChartAppState, event: &E) -> bool {
    let form = &state.form;
    if state.popup.is_open() {
        return false;
    }
    match event {
        E::MouseDown(e) => {
            (form.is_open() && !form.contains(e.position))
                || (e.button == MouseButton::Left && hit(state, e.position).is_some())
        }
        E::MouseUp(_) | E::Click(_) | E::DoubleClick(_) => form.press.is_some(),
        E::MouseWheel(e) => form.contains(e.position) && !crate::listbox::claims(state, event),
        E::KeyPress(e) => match e.key {
            Key::Named(K::Escape) => {
                (form.open.is_some() || form.press.is_some()) && !state.capture.composing
            }
            Key::Named(K::Enter | K::Space) | Key::Character(' ') => {
                e.modifiers.allows_tab() && focused(state).is_some()
            }
            _ => false,
        },
        _ => false,
    }
}
fn dismiss(state: &mut ChartAppState, time: i64, restore: bool) {
    if let Some(o) = state.form.open.take() {
        state
            .capture
            .action(&o.trigger, types::POPUP_CLOSE, Some(o.ticket), time);
        state.form.frame = None;
        if restore && action(state, &o.trigger).is_some() {
            move_focus(state, Some(KeyboardFocus::Instance(o.trigger)), None, time);
        }
    }
}
/// An acknowledgement can arrive after the user has already dismissed
/// this opening and started a new draft in the same form.
pub(crate) fn acknowledge(state: &mut ChartAppState, time: i64) {
    let Some(open) = &state.form.open else { return };
    let tree = state.chart().tree();
    let accepted = tree.boxes.iter().any(|item| {
        let avenger_chart::proto::node::Node::Layout(layout) = item.node else {
            return false;
        };
        layout
            .action
            .as_ref()
            .and_then(|a| a.close_session.as_ref())
            == Some(&open.ticket)
            && item.action_owner(&tree).as_ref() == Some(&open.trigger)
    });
    if accepted {
        dismiss(state, time, true);
    }
}

fn activate(state: &mut ChartAppState, id: Instance, time: i64) {
    let Some(b) = action(state, &id) else { return };
    if !b.action.as_ref().is_some_and(|a| a.popup) {
        state
            .capture
            .action(&id, types::ACTIVATE, state.form.session(), time);
        return;
    }
    if state.form.open.is_some() {
        dismiss(state, time, true);
        return;
    }
    let ticket = state.form.ticket(time);
    state
        .capture
        .action(&id, types::POPUP_OPEN, Some(ticket.clone()), time);
    state.form.open = Some(Open {
        trigger: id,
        ticket,
        scroll: 0.,
        entering: true,
    });
}
pub(crate) fn input(state: &mut ChartAppState, event: &E, time: i64, claimed: bool) -> bool {
    if matches!(event, E::WindowFocused(false) | E::MouseCancel(_)) {
        state.form.press = None;
        dismiss(state, time, false);
        return false;
    }
    if !claimed || !claims(state, event) {
        return false;
    }
    match event {
        E::MouseDown(e) => {
            let mut press = Press::Dismiss;
            if state.form.open.is_some() && !state.form.contains(e.position) {
                dismiss(state, time, true);
            } else if let Some((id, rect)) =
                hit(state, e.position).and_then(|b| Some((b.component.clone()?, b.rect)))
            {
                move_focus(state, Some(KeyboardFocus::Instance(id.clone())), None, time);
                state.visible = false;
                press = Press::Action(id, rect);
            }
            state.form.press = Some(press);
        }
        E::MouseUp(e) if e.button == MouseButton::Left => {
            if let Some(Press::Action(id, rect)) = state.form.press.take() {
                if hit(state, e.position)
                    .is_some_and(|b| b.component.as_ref() == Some(&id) && b.rect == rect)
                {
                    activate(state, id, time);
                }
            }
        }
        E::MouseUp(_) if matches!(state.form.press, Some(Press::Dismiss)) => {
            state.form.press = None;
        }
        E::KeyPress(e) if !e.repeat => {
            // A keyboard activation supersedes a held pointer press. Still
            // consume its release so it cannot click through the panel.
            if state.form.press.is_some() {
                state.form.press = Some(Press::Dismiss);
            }
            state.visible = true;
            if e.key == Key::Named(K::Escape) {
                dismiss(state, time, true)
            } else if let Some(id) = focused(state).cloned() {
                activate(state, id, time);
            }
        }
        E::MouseWheel(e) => {
            if let (Some(o), Some(frame)) = (&mut state.form.open, state.form.frame) {
                o.scroll =
                    (o.scroll - e.delta.notches()[1] as f32 * 36.).clamp(0., frame.max_scroll);
            }
        }
        _ => {}
    }
    true
}

fn inside(state: &ChartAppState, stop: &KeyboardFocus, frame: PanelFrame) -> bool {
    match stop {
        KeyboardFocus::Instance(id) => {
            state
                .boxes
                .iter()
                .any(|b| b.order >= frame.layer && b.component.as_ref() == Some(id))
                || state
                    .plots
                    .iter()
                    .any(|p| p.order >= frame.layer && p.focus_tools.iter().any(|t| &t.owner == id))
        }
        KeyboardFocus::Widget(w) => state.widgets()[w.widget].in_panel,
    }
}

pub(crate) fn after_inputs(state: &mut ChartAppState, time: i64, tab: bool) {
    let Some(frame) = state.form.frame else {
        return;
    };
    if let Some(focus) = state.keyboard.as_ref() {
        if !inside(state, focus, frame) {
            if tab
                || !state
                    .form
                    .open
                    .as_ref()
                    .is_some_and(|o| focus.owner(state) == Some(&o.trigger))
            {
                dismiss(state, time, false);
            }
            return;
        }
        // A keyboard move reveals an offscreen stop. Scrolling with the wheel
        // must not pull the previous stop back into view.
        if tab {
            let rect = match focus {
                KeyboardFocus::Widget(w) => Some(state.widgets()[w.widget].rect),
                KeyboardFocus::Instance(id) => state
                    .boxes
                    .iter()
                    .find(|b| b.component.as_ref() == Some(id))
                    .map(|b| b.rect)
                    .or_else(|| {
                        state
                            .plots
                            .iter()
                            .find(|p| p.focus_tools.iter().any(|t| &t.owner == id))
                            .map(|p| p.rect)
                    }),
            };
            if let (Some([_, y, _, h]), Some(o)) = (rect, &mut state.form.open) {
                let delta = if y < frame.rect.y {
                    y - frame.rect.y
                } else {
                    (y + h - frame.rect.bottom()).max(0.)
                };
                o.scroll = (frame.scroll + delta).clamp(0., frame.max_scroll);
            }
        }
    } else if tab {
        dismiss(state, time, false)
    }
}
pub(crate) fn reconcile(state: &mut ChartAppState, time: i64) {
    if let Some(Press::Action(id, rect)) = &state.form.press {
        if action(state, id).is_none_or(|b| b.rect != *rect) {
            state.form.press = Some(Press::Dismiss)
        }
    }
    let Some(o) = state.form.open.as_mut() else {
        return;
    };
    let Some(frame) = state.form.frame else {
        dismiss(state, time, false);
        return;
    };
    if o.entering {
        o.entering = false;
        if let Some(first) = state
            .stops
            .iter()
            .map(|stop| &stop.focus)
            .find(|stop| inside(state, stop, frame))
            .cloned()
        {
            move_focus(state, Some(first), Some("Tab".into()), time);
        }
    }
}

/// One top-level stream arbitrates the existing select and regular popups.
/// Dispatch before lower tools, then apply the claimed input in event order.
pub(crate) const SCENE: &str = "popup";
pub(crate) struct PopupTool;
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
        crate::listbox::paint(state, scenes)
    }
}
#[async_trait::async_trait]
impl ToolHandler<ChartAppState, ()> for PopupTool {
    fn disposition(&self, e: &E, state: &ChartAppState, _: &(), _: &SceneTrees<'_>) -> Disposition {
        if claims(state, e) || crate::listbox::claims(state, e) {
            Disposition::Consume
        } else if state.form.observes(e)
            || state.popup.list().is_some()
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
        event: &E,
        state: &mut ChartAppState,
        _: &mut (),
        _: &SceneTrees<'_>,
    ) -> Rebuild {
        let redraw = Rebuild::scene(SCENE).and_scene(RING_SCENE);
        if claims(state, event) || state.form.observes(event) {
            // Opening, closing or scrolling moves live marks and their hit targets.
            redraw.and_tree(CHART_SCENE)
        } else {
            redraw
        }
    }
}
