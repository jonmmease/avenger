//! The capture of the events of a chart app: a row of the events of its document for each input
//! of its window, while its host asks for them. A host takes the rows with
//! [`ChartAppState::take_events`] and gives them to the log of its document.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};

use arrow::{
    array::{Array, ArrayRef, AsArray},
    compute::cast,
    datatypes::DataType,
};
use avenger_app::app::Inputs;
use avenger_chart::events::{types, Event, ViewportSubscription};
use avenger_chart::resolve::Identity;
use avenger_chart_eval::{EvaluatedBox, EvaluatedPlot, EvaluatedViewport};
use avenger_eventstream::{
    manager::Input,
    scene::{ModifiersState, SceneGraphEvent},
    window::{Key, KeyId, MouseButton, NamedKey},
};
use avenger_geometry::rtree::SceneGraphRTree;

use crate::{
    focus::{self, KeyboardFocus},
    state::ChartAppState,
    CHART_SCENE,
};

enum Press {
    Plot(Identity),
    Layout(Identity),
    // A target removed during a gesture cannot receive the release, even
    // if it reappears. Nor can a target underneath it take over.
    Cancelled,
}

/// Keep the original input panel even when a reflow removes the target.
struct ActivePress {
    target: Option<Press>,
    button: String,
    panel: Option<Vec<u8>>,
    recipients: BTreeSet<String>,
    session: Option<String>,
}

// One graph can acknowledge events from several chart views together.
static LAST_EDIT: AtomicU64 = AtomicU64::new(0);

/// Last delivered viewport state for one `(panel, id)` element.
#[derive(Clone, PartialEq)]
struct ViewportSnapshot {
    width: f32,
    height: f32,
    plot_area: Option<[f32; 2]>,
    pixel_ratio: f32,
    domain_marks: Vec<Option<String>>,
    domain_texts: Vec<Option<Texts>>,
    settled: bool,
}

const VIEWPORT_THRESHOLD: f32 = 0.5;

/// Maximum follow-up layout/query passes allowed when `type = 'viewport'` events fire
/// before presenting the current frame.
pub const MAX_SETTLE_PASSES: usize = 2;

/// Formats the warning emitted when `MAX_SETTLE_PASSES` is reached with pending viewport IDs.
pub fn viewport_oscillation_warning(ids: &[String]) -> String {
    format!(
        "viewport layout did not settle after {MAX_SETTLE_PASSES} passes for: {}",
        ids.join(", ")
    )
}

fn viewport_layout_changed(prev: &ViewportSnapshot, next: &ViewportSnapshot) -> bool {
    (next.width - prev.width).abs() >= VIEWPORT_THRESHOLD
        || (next.height - prev.height).abs() >= VIEWPORT_THRESHOLD
        || (next.pixel_ratio - prev.pixel_ratio).abs() > f32::EPSILON
        || match (prev.plot_area, next.plot_area) {
            (Some([pw0, ph0]), Some([pw1, ph1])) => {
                (pw1 - pw0).abs() >= VIEWPORT_THRESHOLD || (ph1 - ph0).abs() >= VIEWPORT_THRESHOLD
            }
            (a, b) => a != b,
        }
}

fn viewport_domain_changed(prev: &ViewportSnapshot, next: &ViewportSnapshot) -> bool {
    prev.domain_marks != next.domain_marks || prev.domain_texts != next.domain_texts
}

/// The rows of the events that a chart app captures, and what the capture holds between inputs.
#[derive(Default)]
pub(crate) struct Capture {
    /// Whether the host asked for the rows.
    pub(crate) on: bool,
    pub(crate) composing: bool,
    edited: bool,
    /// Static viewport subscription derived from the document's SQL.
    pub(crate) viewport_subscription: ViewportSubscription,
    /// Last emitted viewport state per `(panel, qualified_id)`.
    last_viewports: HashMap<(Option<Vec<u8>>, String), ViewportSnapshot>,
    /// Whether any queued `type = 'viewport'` row requires layout settle (mount, size, plot_area,
    /// or pixel_ratio change) as opposed to a domain-only `navigate()` change.
    pending_viewport_settle: bool,
    /// Plots whose navigation gesture settled since the last `reconcile_viewports`.
    settled_plots: Vec<Identity>,
    /// The rows that the host has not taken.
    rows: Vec<Event>,
    /// Follow the pressed item through reordering and reflow.
    press: Option<ActivePress>,
    /// Visible tools in this view, including listeners on empty plot space.
    visible: BTreeSet<String>,
    /// Whether the pointer is over the chart, as the last input of the pointer tells.
    over: bool,
    /// Keys pressed since the current owner took focus.
    held: std::collections::HashSet<KeyId>,
}

impl Capture {
    pub(crate) fn set_viewport_subscription(&mut self, subscription: ViewportSubscription) {
        if !subscription.is_active() {
            self.last_viewports.clear();
            self.pending_viewport_settle = false;
            self.settled_plots.clear();
        }
        self.viewport_subscription = subscription;
    }

    pub(crate) fn mark_settled_plot(&mut self, identity: Identity) {
        if !self.settled_plots.contains(&identity) {
            self.settled_plots.push(identity);
        }
    }

    pub(crate) fn has_pending_viewports(&self) -> bool {
        self.rows.iter().any(|row| row.ty == types::VIEWPORT)
    }

    pub(crate) fn has_pending_viewport_settle(&self) -> bool {
        self.pending_viewport_settle && self.has_pending_viewports()
    }

    pub(crate) fn pending_viewport_ids(&self) -> Vec<String> {
        let mut ids = BTreeSet::new();
        for row in &self.rows {
            if row.ty == types::VIEWPORT {
                if let Some(id) = &row.mark_id {
                    ids.insert(id.clone());
                }
            }
        }
        ids.into_iter().collect()
    }

    pub(crate) fn take_viewport_events(&mut self) -> Vec<Event> {
        let mut taken = Vec::new();
        let mut keep = Vec::with_capacity(self.rows.len());
        for row in std::mem::take(&mut self.rows) {
            if row.ty == types::VIEWPORT {
                taken.push(row);
            } else {
                keep.push(row);
            }
        }
        self.rows = keep;
        self.pending_viewport_settle = false;
        taken
    }

    pub(crate) fn drop_pending_viewports(&mut self) -> Vec<String> {
        let ids = self.pending_viewport_ids();
        self.rows.retain(|row| row.ty != types::VIEWPORT);
        self.pending_viewport_settle = false;
        ids
    }

    pub(crate) fn reconcile(
        &mut self,
        plots: &[EvaluatedPlot],
        boxes: &[EvaluatedBox],
        viewports: &[EvaluatedViewport],
        pixel_ratio: f32,
        time: impl Fn() -> i64,
    ) {
        self.visible.clear();
        self.visible.extend(
            plots
                .iter()
                .filter(|p| p.input_bounds().is_some())
                .flat_map(|p| p.visible_tools.iter().cloned()),
        );
        self.reconcile_viewports(plots, viewports, pixel_ratio, &time);
        let Some(press) = &mut self.press else { return };
        let present = match &press.target {
            Some(Press::Plot(id)) => plots
                .iter()
                .any(|p| &p.identity == id && p.input_bounds().is_some()),
            Some(Press::Layout(id)) => boxes.iter().any(|b| b.target.as_ref() == Some(id)),
            Some(Press::Cancelled) => false,
            None => true,
        };
        if !present {
            press.target = Some(Press::Cancelled);
        }
        self.cancel_tools(!present, time);
    }

    fn reconcile_viewports(
        &mut self,
        plots: &[EvaluatedPlot],
        viewports: &[EvaluatedViewport],
        pixel_ratio: f32,
        time: &impl Fn() -> i64,
    ) {
        let settled_plots = std::mem::take(&mut self.settled_plots);
        if !self.on || !self.viewport_subscription.is_active() {
            return;
        }
        self.last_viewports.retain(|(panel, id), _| {
            self.viewport_subscription.watches(id)
                && viewports
                    .iter()
                    .any(|vp| vp.panel == *panel && vp.id == *id)
        });
        let ts = time();
        for vp in viewports {
            if !self.viewport_subscription.watches(&vp.id) {
                continue;
            }
            let plot_settled = vp
                .plot_index
                .and_then(|i| plots.get(i))
                .is_some_and(|plot| settled_plots.contains(&plot.identity));
            let (domain_marks, domain_texts, plot_facets, facet_texts) =
                match vp.plot_index.and_then(|i| plots.get(i)) {
                    Some(plot) => {
                        let (dm, dt) = domains(plot);
                        let pf = plot
                            .facets
                            .iter()
                            .map(|facet| Some(facet.id.clone()))
                            .collect();
                        let ft = plot
                            .facets
                            .iter()
                            .map(|facet| {
                                let value = plot.identity.partition.get(&facet.column)?;
                                text(value, 0)
                            })
                            .collect();
                        (dm, dt, pf, ft)
                    }
                    None => (Vec::new(), Vec::new(), Vec::new(), Vec::new()),
                };
            let mut snapshot = ViewportSnapshot {
                width: vp.width,
                height: vp.height,
                plot_area: vp.plot_area,
                pixel_ratio,
                domain_marks,
                domain_texts,
                settled: false,
            };
            let key = (vp.panel.clone(), vp.id.clone());
            let (layout_changed, domain_changed, prev_settled) = match self.last_viewports.get(&key)
            {
                None => (true, false, false),
                Some(prev) => (
                    viewport_layout_changed(prev, &snapshot),
                    viewport_domain_changed(prev, &snapshot),
                    prev.settled,
                ),
            };
            let settled = layout_changed || plot_settled;
            let settled_changed = plot_settled && !prev_settled;
            if !layout_changed && !domain_changed && !settled_changed {
                continue;
            }
            if layout_changed {
                self.pending_viewport_settle = true;
            }
            snapshot.settled = settled;
            self.last_viewports.insert(key, snapshot.clone());
            let (plot_w, plot_h) = match vp.plot_area {
                Some([w, h]) => (Some(w as f64), Some(h as f64)),
                None => (None, None),
            };
            self.push(Event {
                ts,
                ty: types::VIEWPORT.into(),
                mark_id: Some(vp.id.clone()),
                panel: vp.panel.clone(),
                plot_facets,
                facet_texts,
                domain_marks: snapshot.domain_marks,
                domain_texts: snapshot.domain_texts,
                size_marks: vec![Some(vp.id.clone())],
                size_widths: vec![Some(vp.width as f64)],
                size_heights: vec![Some(vp.height as f64)],
                plot_widths: vec![plot_w],
                plot_heights: vec![plot_h],
                pixel_ratio: Some(pixel_ratio as f64),
                settled,
                tool_recipients: Some(vec![]),
                ..Default::default()
            });
        }
    }

    fn cancel_tools(&mut self, all: bool, time: impl Fn() -> i64) {
        let Some(press) = &mut self.press else { return };
        press.recipients.retain(|key| {
            if !all && self.visible.contains(key) {
                return true;
            }
            self.rows.push(Event {
                ty: types::MOUSE_CANCEL.into(),
                ts: time(),
                button: Some(press.button.clone()),
                panel: press.panel.clone(),
                cancel_tool: Some(key.clone()),
                ..Default::default()
            });
            false
        });
    }

    pub(crate) fn canceled(&self, id: &KeyId) -> bool {
        !self.held.contains(id)
    }

    pub(crate) fn disarm(&mut self) {
        self.composing = false;
        self.held.clear();
    }

    fn key(&mut self, event: &SceneGraphEvent) -> bool {
        match event {
            SceneGraphEvent::KeyPress(p) if p.traverses_focus() => false,
            SceneGraphEvent::KeyPress(p) if p.repeat => self.canceled(&p.id),
            SceneGraphEvent::KeyPress(p) => {
                self.held.insert(p.id.clone());
                false
            }
            SceneGraphEvent::KeyRelease(p) => !self.held.remove(&p.id),
            _ => false,
        }
    }

    /// Starts or stops the capture. The rows that the host has not taken stay.
    pub(crate) fn set(&mut self, on: bool) {
        self.on = on;
        if !on {
            self.press = None;
        }
    }

    /// The rows since the last call, in the order of their inputs.
    pub(crate) fn take(&mut self) -> Vec<Event> {
        self.pending_viewport_settle = false;
        std::mem::take(&mut self.rows)
    }

    pub(crate) fn activate_row(
        &mut self,
        owner: &crate::focus::Instance,
        token: String,
        popup_session: Option<String>,
        ts: i64,
    ) {
        self.semantic(owner, types::ACTIVATE, popup_session, Some(token), ts)
    }
    pub(crate) fn action(
        &mut self,
        id: &crate::focus::Instance,
        kind: &str,
        session: Option<String>,
        ts: i64,
    ) {
        self.semantic(id, kind, session, None, ts)
    }
    pub(crate) fn next_edit(&mut self) -> u64 {
        self.edited = true;
        LAST_EDIT.fetch_add(1, Ordering::Relaxed).saturating_add(1)
    }

    fn semantic(
        &mut self,
        id: &crate::focus::Instance,
        kind: &str,
        popup_session: Option<String>,
        token: Option<String>,
        ts: i64,
    ) {
        if self.on {
            // A button can replace a draft with the very same text as an
            // older edit. Order its result independently of the text.
            let edit_revision = if self.edited { self.next_edit() } else { 0 };
            self.push(Event {
                edit_revision,
                ts,
                ty: kind.to_owned(),
                mark_id: Some(id.id.clone()),
                panel: id.panel.clone(),
                key_texts: token.into_iter().map(Some).collect(),
                popup_session,
                tool_recipients: Some(vec![]),
                ..Default::default()
            });
        }
    }

    /// Combine adjacent moves or wheel inputs, and coalesce `viewport` rows per `(panel, mark_id)`,
    /// before the host takes them.
    pub(crate) fn push(&mut self, mut row: Event) {
        if row.ty == types::VIEWPORT {
            if let Some(prev) = self.rows.iter_mut().find(|prev| {
                prev.ty == types::VIEWPORT && prev.panel == row.panel && prev.mark_id == row.mark_id
            }) {
                *prev = row;
                return;
            }
            self.rows.push(row);
            return;
        }
        if let Some(last) = self.rows.last_mut().filter(|last| {
            last.ty == row.ty
                && last.panel == row.panel
                && last.focused == row.focused
                && last.focus_panel == row.focus_panel
                && last.tool_recipients == row.tool_recipients
        }) {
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
    let ordered = others.chain(inputs.inputs.iter().filter(click));
    for input in ordered {
        let claimed = crate::primitive::claimed_by_any(inputs, input);
        // Preserve real window inputs for document listeners, but never expose
        // marks or tool recipients underneath a host primitive overlay.
        if claimed && state.capture.on {
            if input.event.position().is_some() {
                state.capture.over = true;
            }
            if let Some(mut raw) = window_row(state, input, scene, inputs.time) {
                raw.popup_session = state
                    .form
                    .session_for(&input.event)
                    .or_else(|| state.popup.session());
                raw.tool_recipients = Some(Vec::new());
                if let Some(id) = state.keyboard.as_ref().and_then(|f| f.occurrence(state)) {
                    raw.focused = Some(id.id.clone());
                    raw.focus_panel = id.panel.clone();
                }
                state.capture.push(raw);
            }
        }
        if crate::primitive::dispatch_input(state, inputs, input, tree) {
            continue;
        }
        let before = state.keyboard.as_ref();
        match &input.event {
            SceneGraphEvent::CursorLeft => state.capture.over = false,
            SceneGraphEvent::MouseDown(_) => {
                // The dispatcher tracks one press. A new button replaces the old one.
                state.capture.cancel_tools(true, || inputs.time);
                state.capture.press = None;
                state.capture.over = true;
            }
            SceneGraphEvent::CursorMoved(_) | SceneGraphEvent::MouseWheel(_) => {
                state.capture.over = true
            }
            SceneGraphEvent::WindowFocused(false) => {
                // The dispatcher usually sends MouseCancel first.
                if !released {
                    state.capture.cancel_tools(true, || inputs.time);
                }
                released = true;
            }
            _ => {}
        }
        let editing = matches!(&before, Some(KeyboardFocus::Instance(id))
            if state.boxes.iter().any(|b| b.text_input.as_ref().is_some_and(|f| &f.owner == id)));
        state.interaction.input(&input.event, tree, false, before);
        let capture = &mut state.capture;
        let mut ime = false;
        match &input.event {
            SceneGraphEvent::Composing(event) => {
                capture.composing = !event.text.is_empty() && editing;
            }
            SceneGraphEvent::Composed(_)
            | SceneGraphEvent::Paste(_)
            | SceneGraphEvent::MouseDown(_)
            | SceneGraphEvent::WindowFocused(false) => capture.composing = false,
            SceneGraphEvent::KeyPress(key) if key.traverses_focus() => {
                capture.composing = false;
            }
            SceneGraphEvent::KeyPress(key)
                if matches!(key.key, Key::Named(NamedKey::Enter | NamedKey::Escape))
                    && editing
                    && capture.composing =>
            {
                // Candidate acceptance/cancellation belongs to the IME. The
                // editor ignores it too. Do not deliver a second action to SQL.
                ime = true;
            }
            _ => {}
        }
        let canceled = if ime {
            true
        } else {
            state.capture.key(&input.event)
        };
        let focused = before.and_then(|focus| focus.occurrence(state));
        if state.capture.on && !ime {
            if let Some((mut row, plot)) = row(state, input, scene, tree, inputs.time, false) {
                // A key row holds the domains of every plot of the instance that has the focus,
                // whose private parts can stand in plots of their own.
                let key = [types::KEY_PRESS, types::KEY_RELEASE].contains(&row.ty.as_str());
                row.focused = focused.map(|id| id.id.clone());
                row.focus_panel = focused.and_then(|id| id.panel.clone());
                row.canceled_key = canceled;
                if let (true, Some(KeyboardFocus::Instance(id))) = (key, before) {
                    row.domain_marks.clear();
                    row.domain_texts.clear();
                    let boxes = focus::boxes(state, id).collect::<Vec<_>>();
                    let layers = |plot: &&EvaluatedPlot| {
                        plot.input_bounds().is_some()
                            && (boxes.iter().any(|b| within(&plot.path, &b.path))
                                || plot.focus_tools.iter().any(|t| &t.owner == id))
                    };
                    for plot in state.plots.iter().filter(layers) {
                        let (marks, texts) = domains(plot);
                        row.domain_marks.extend(marks);
                        row.domain_texts.extend(texts);
                    }
                }
                if matches!(input.event, SceneGraphEvent::MouseDown(_)) {
                    let target = match plot {
                        Some(i) => Some(Press::Plot(state.plots[i].identity.clone())),
                        None if row.mark_id.is_some() => input
                            .event
                            .position()
                            .and_then(|at| layout_at(state, at))
                            .and_then(|b| b.target.clone())
                            .map(Press::Layout),
                        None => None,
                    };
                    state.capture.press = Some(ActivePress {
                        target,
                        session: state.form.session_for(&input.event),
                        button: row.button.clone().expect("a press has a button"),
                        panel: row.panel.clone(),
                        recipients: state.capture.visible.clone(),
                    });
                    released = false;
                }
                let press = state.capture.press.as_ref();
                let recipients = match row.ty.as_str() {
                    types::MOUSE_UP | types::MOUSE_CANCEL | types::CLICK | types::DOUBLE_CLICK => {
                        let matching = press.filter(|p| Some(&p.button) == row.button.as_ref());
                        // A late release of the previous button cannot end the current drag.
                        released |= matching.is_some()
                            && matches!(row.ty.as_str(), types::MOUSE_UP | types::MOUSE_CANCEL);
                        matching.map(|p| &p.recipients)
                    }
                    types::CURSOR_MOVED | types::CURSOR_LEFT if press.is_some() => {
                        press.map(|p| &p.recipients)
                    }
                    _ => Some(&state.capture.visible),
                };
                row.tool_recipients = Some(recipients.into_iter().flatten().cloned().collect());
                row.popup_session = press.filter(|_| row.key.is_none()).map_or_else(
                    || state.form.session_for(&input.event),
                    |p| p.session.clone(),
                );
                state.capture.push(row);
            }
        }
        let (next, key) = match &input.event {
            SceneGraphEvent::MouseDown(down) => {
                let hit =
                    (input.marks.get(scene).and_then(Option::as_ref)).map(|hit| hit.name.as_str());
                (Some(pointer_focus(state, down.position, hit)), None)
            }
            SceneGraphEvent::KeyPress(press) if press.traverses_focus() => (
                Some(focus::next(state, !press.modifiers.shift).cloned()),
                Some("Tab".to_string()),
            ),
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
            if !canceled && matches!(state.keyboard, Some(KeyboardFocus::Instance(_))) {
                state.visible |= !matches!(
                    press.key,
                    Key::Named(
                        NamedKey::Shift | NamedKey::Control | NamedKey::Alt | NamedKey::Super,
                    )
                );
            }
        }
    }
    crate::surface::after_inputs(
        state,
        inputs.time,
        inputs
            .inputs
            .iter()
            .any(|i| matches!(&i.event,SceneGraphEvent::KeyPress(k) if k.traverses_focus())),
    );
    crate::listbox::sync(state, inputs.time);
    crate::text_input::sync_focus(state);
    if released {
        state.capture.press = None;
    }
}

fn pointer_focus(state: &ChartAppState, at: [f32; 2], hit: Option<&str>) -> Option<KeyboardFocus> {
    let (plot, button) = targets(state, at, hit);
    // An overflowing button or foreground mark still belongs to
    // its component, even outside the component's base box.
    let ancestor = |path: &str| {
        state
            .boxes
            .iter()
            .rev()
            .filter(|parent| within(path, &parent.path))
            .find_map(focus::component)
    };
    // A positioned label can sit over its host without having a mark.
    let label = state
        .boxes
        .iter()
        .filter(|b| b.component.is_some() && !state.form.covers(at, b.order) && b.contains(at))
        .max_by_key(|b| (b.order, b.traversal));
    let plot = plot.map(|i| &state.plots[i]);
    let target = button
        .map(|b| (&b.path, b.order))
        .or_else(|| plot.map(|p| (&p.path, p.order)));
    let label = label
        .filter(|b| target.is_none_or(|(path, order)| within(&b.path, path) || b.order > order));
    let id = label.and_then(focus::component).or_else(|| {
        if let Some(button) = button {
            return ancestor(&button.path);
        }
        let p = plot?;
        focus::instance_at(p, hit).or_else(|| ancestor(&p.path))
    })?;
    Some(KeyboardFocus::Instance(id))
}

/// Log the two sides of a handoff only after the triggering input.
pub(crate) fn move_focus(
    state: &mut ChartAppState,
    next: Option<KeyboardFocus>,
    key: Option<String>,
    ts: i64,
) {
    let old = std::mem::replace(&mut state.keyboard, next);
    if old
        .as_ref()
        .zip(state.keyboard.as_ref())
        .is_some_and(|(a, b)| a.same(b))
        || (old.is_none() && state.keyboard.is_none())
    {
        return;
    }
    state.capture.disarm();
    state.interaction.blur();
    let instance =
        |focus: &Option<KeyboardFocus>| focus.as_ref().and_then(|f| f.owner(state)).cloned();
    let before = instance(&old);
    let after = instance(&state.keyboard);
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
pub(crate) fn focus_row(
    state: &mut ChartAppState,
    ty: &str,
    id: focus::Instance,
    key: Option<String>,
    ts: i64,
) {
    if state.capture.on {
        let focused = state.keyboard.as_ref().and_then(|f| f.occurrence(state));
        state.capture.push(Event {
            ts,
            ty: ty.to_string(),
            key,
            mark_id: Some(id.id),
            panel: id.panel,
            focus_panel: focused.and_then(|f| f.panel.clone()),
            tool_recipients: Some(state.capture.visible.iter().cloned().collect()),
            focused: focused.map(|f| f.id.clone()),
            ..Default::default()
        });
    }
}

fn within(path: &str, parent: &str) -> bool {
    path == parent
        || path
            .strip_prefix(parent)
            .is_some_and(|rest| rest.starts_with('.'))
}

/// Pick the top interactive plot, including empty space between its marks.
fn plot_under(state: &ChartAppState, at: [f32; 2]) -> Option<usize> {
    state
        .plots
        .iter()
        .enumerate()
        .filter(|(_, plot)| {
            !state.form.covers(at, plot.order)
                && !plot.pass_through
                && plot.input_bounds().is_some_and(|[low, high]| {
                    (0..2).all(|i| (low[i]..=high[i]).contains(&(at[i] - plot.rect[i])))
                })
        })
        .max_by_key(|(_, plot)| plot.order)
        .map(|(i, _)| i)
}

/// An interactive plot above a mark owns the pointer even between its marks.
fn targets<'a>(
    state: &'a ChartAppState,
    at: [f32; 2],
    name: Option<&str>,
) -> (Option<usize>, Option<&'a EvaluatedBox>) {
    let drawn = name.and_then(|name| {
        state.plots.iter().rposition(|plot| {
            !state.form.covers(at, plot.order)
                && plot
                    .layers
                    .iter()
                    .any(|layer| layer.marks.iter().any(|n| n == name))
        })
    });
    let under = plot_under(state, at);
    let plot = match (drawn, under) {
        (Some(i), Some(j)) if state.plots[i].order < state.plots[j].order => Some(j),
        _ => drawn.or(under),
    };
    // A decorative child belongs to its layout, even when an earlier
    // positioned item has advanced the paint order between parent and child.
    let button = layout_at(state, at).filter(|b| {
        plot.is_none_or(|i| {
            let p = &state.plots[i];
            b.order > p.order || (drawn != Some(i) && within(&p.path, &b.path))
        })
    });
    (plot, button)
}

/// A tool uses the full plot as the projection origin. Only the visible part
/// can start a gesture. Captured drags keep their original owner when they
/// cross a positioned control.
pub(crate) fn tool_hit(
    state: &ChartAppState,
    owner: &Identity,
    at: [f32; 2],
    trees: &avenger_eventstream::manager::SceneTrees<'_>,
) -> bool {
    use avenger_geometry::query::{Query, QueryShape, Relation};
    let Some((index, plot)) = state.tool_plot(owner) else {
        return false;
    };
    if !plot
        .input_bounds()
        .is_some_and(|[lo, hi]| (0..2).all(|i| (lo[i]..=hi[i]).contains(&(at[i] - plot.rect[i]))))
    {
        return false;
    }
    // A mark in an adjacent guide can extend into the host even when
    // neither plot has positioned children.
    if state.boxes.is_empty() && state.plots.len() == 1 {
        return true;
    }
    let tree = trees.below().first().unwrap_or(trees);
    let query = Query::new(QueryShape::Point(at), Relation::Intersects).limit(1);
    let hits = tree.query(&query);
    let name = hits.first().map(|h| h.mark_instance.name.as_str());
    matches!(targets(state, at, name), (Some(i), None) if i == index)
}

fn layout_at(state: &ChartAppState, at: [f32; 2]) -> Option<&EvaluatedBox> {
    state
        .boxes
        .iter()
        // A hosted editor shields the plot, including under its caption.
        .filter(|b| {
            !state.form.covers(at, b.order) && (b.target.is_some() || b.delegated) && b.contains(at)
        })
        .max_by_key(|b| b.order)
}

fn window_row(state: &ChartAppState, input: &Input, scene: usize, time: i64) -> Option<Event> {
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
    Some(event)
}

fn row(
    state: &ChartAppState,
    input: &Input,
    scene: usize,
    tree: &SceneGraphRTree,
    time: i64,
    on_widget: bool,
) -> Option<(Event, Option<usize>)> {
    let mut event = window_row(state, input, scene, time)?;
    let at = input.event.position().filter(|_| state.capture.over);
    let (press, layout) = match state.capture.press.as_ref().and_then(|p| p.target.as_ref()) {
        Some(Press::Plot(id)) => (Some(id), None),
        Some(Press::Layout(id)) => (None, Some(id)),
        Some(Press::Cancelled) if event.key.is_none() => {
            return (!matches!(
                input.event,
                SceneGraphEvent::Click(_) | SceneGraphEvent::DoubleClick(_)
            ))
            .then_some((event, None));
        }
        _ => (None, None),
    };
    let Some(at) = at else {
        return Some((event, None));
    };
    // The plot of the press that the pointer holds, the plot that draws the instance under the
    // pointer, which can reach past the plot's rectangle, as a symbol at its edge does, or the
    // plot under the pointer.
    let plots = &state.plots;
    let hit = input.marks.get(scene).and_then(Option::as_ref);
    let (plot, button) = targets(state, at, hit.map(|h| h.name.as_str()));
    if event.key.is_none()
        && press.is_none()
        && layout.is_none()
        && button.is_some_and(|b| b.delegated)
    {
        event.consumed = true;
        return Some((event, None));
    }
    let under = button.filter(|_| !on_widget && !event.consumed);
    // The event stream knows that both ends are on the chart background.
    // A click also requires the same layout occurrence at both ends.
    if matches!(
        input.event,
        SceneGraphEvent::Click(_) | SceneGraphEvent::DoubleClick(_)
    ) && under.and_then(|b| b.target.as_ref()) != layout
    {
        return None;
    }
    let target = if let Some(held) = layout {
        let Some(b) = state.boxes.iter().find(|b| b.target.as_ref() == Some(held)) else {
            return Some((event, None));
        };
        Some(b)
    } else if press.is_none() {
        under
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
    let held = press.and_then(|id| plots.iter().position(|p| &p.identity == id));
    let Some(index) = held.or(plot) else {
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
    event.panel = Some(
        plot.panel
            .clone()
            .unwrap_or_else(|| plot.identity.panel_key()),
    );
    event.plot_marks = plot
        .layers
        .iter()
        .filter(|layer| !layer.suppressed)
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
    event.inverted_texts = plot
        .layers
        .iter()
        .filter(|layer| !layer.suppressed)
        .flat_map(|layer| {
            let position = layer.coords.projection().pointer_position(local);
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
    let marks = plot
        .layers
        .iter()
        .filter(|layer| !layer.suppressed)
        .map(|layer| layer.identity.given_id().map(String::from))
        .collect();
    let texts = plot
        .layers
        .iter()
        .filter(|layer| !layer.suppressed)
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
pub(super) fn key_name(key: Key) -> String {
    match key {
        Key::Named(named) => named.to_string(),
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
