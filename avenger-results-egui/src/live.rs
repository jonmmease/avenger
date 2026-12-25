//! The live chart: a chart app that egui hosts in a rectangle, in the result pane, in a table
//! cell, or in a column of charts. egui's input over the rectangle reaches the app as avenger
//! window events, and the app's scenes draw into a texture that egui shows in the rectangle.
//!
//! A chart of a column, [`Place::Column`], lays out at the width of its rectangle and at the
//! height that it needs there, which its host reads and gives it, and it takes the wheel only
//! while a navigation of its chart is active, so that the wheel scrolls the column over another
//! chart.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use arrow::array::ArrayRef;
use avenger_chart_app::ScaleIdentity;

use crate::exec::Exec;
use avenger_app::app::{AvengerApp, Changes};
use avenger_chart::{events::ViewportSubscription, Chart};
use avenger_chart_app::{
    viewport_oscillation_warning, ChartApp, ChartAppState, ChartChange, ChartUpdate, ChartUpdates,
    Layout, SelectionFocus, MAX_SETTLE_PASSES,
};
use avenger_common::cursor::CursorIcon;
use avenger_common::time::Instant;
use avenger_eventstream::window::{Key, MouseButton, NamedKey, WindowEvent, WindowResizeEvent};

use avenger_style::{Cascade, Preferences};
use avenger_typst_label::LabelEngine;
use eframe::{egui, egui_wgpu::RenderState};

use crate::charts::Images;
use crate::gpu::{self, Painter, Texture};
use crate::input;
use crate::links::Events;
use crate::state::{chart_state, ChartState};

/// A host's callback that hears the changes of a chart's gestures.
pub(crate) type OnChange = Arc<dyn Fn(&ChartChange) + Send + Sync>;

/// A host's callback that hears the focus of a chart: the selection that is about to move, or
/// `None` when none is.
pub(crate) type OnFocus = Arc<dyn Fn(Option<&SelectionFocus>) + Send + Sync>;

/// Where a live chart stands, which decides its height and its wheel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// The chart fills its rectangle and takes every wheel event over it.
    Fill,
    /// The chart is one of a column that scrolls: it lays out at the width of its rectangle and
    /// at the height that it needs, [`LiveChart::content_height`], and it takes the wheel only
    /// while a navigation of its chart is active.
    Column,
}

/// What a live chart keeps for the next live chart of its place, as when a column frees a
/// chart that is far from view and builds it again: the views of the scales that a pan or a
/// zoom moved, and the modes that are on. The selections and the variables come back from the
/// charts' links, and the view of a map's projection starts again.
#[derive(Clone, Debug, Default)]
pub struct Kept {
    domains: Vec<(ScaleIdentity, ArrayRef)>,
    modes: Option<Vec<String>>,
}

impl Kept {
    /// Takes the views and the modes of `change`.
    fn record(&mut self, change: &ChartChange) {
        for (identity, domain) in &change.domains {
            match (self.domains.iter_mut()).find(|(known, _)| known == identity) {
                Some((_, known)) => *known = domain.clone(),
                None => self.domains.push((identity.clone(), domain.clone())),
            }
        }
        if let Some(modes) = &change.modes {
            self.modes = Some(modes.clone());
        }
    }
}

/// The callback of a chart's focus, and whether the chart last reported one. A chart that goes
/// away while it holds a focus reports that it holds none, so its host prepares no more for it.
struct Focused {
    on_focus: OnFocus,
    held: Arc<AtomicBool>,
}

impl Drop for Focused {
    fn drop(&mut self) {
        if self.held.swap(false, Ordering::SeqCst) {
            (self.on_focus)(None);
        }
    }
}

/// A chart app in a rectangle of egui.
pub struct LiveChart {
    app: AvengerApp<ChartAppState>,
    updates: ChartUpdates,
    place: Place,
    /// The views and the modes that the chart's changes reported.
    kept: Arc<Mutex<Kept>>,
    /// What takes back the focus of a chart that goes away.
    _focus: Option<Focused>,
    texture: Texture,
    painter: Painter,
    /// Whether the app's scenes changed since the texture drew them.
    dirty: bool,
    /// Whether an image of the scenes was loading when the texture drew them. The app redraws
    /// when it arrives.
    draw: gpu::Draw,
    diagnostics: crate::charts::ImageDiagnostics,
    _images: Arc<avenger_image::ImageCache>,
    /// Whether the app's waker asked for a refresh.
    refresh: Arc<AtomicBool>,
    id: egui::Id,
    input: ChartInput,
    /// Whether the window had the focus at the last frame.
    window_focused: bool,
    cursor: CursorIcon,
    /// The events of the view, which take the rows that the app captures.
    events: Events,
    /// Whether the app captures its events, as the chart last asked it.
    capturing: bool,
    /// Last viewport subscription forwarded to this chart app.
    viewport_subscription: ViewportSubscription,
    /// Follow-up viewport settle passes used since the last settled frame.
    viewport_passes: usize,
    /// Latest display scale forwarded to the chart app.
    pixel_ratio: f32,
    /// Texture dimensions waiting to be applied immediately before the next draw.
    pending_dimensions: Option<avenger_common::canvas::CanvasDimensions>,
}

impl LiveChart {
    /// The app of `chart` at `size`, in logical pixels, whose scenes `state` draws. The app
    /// builds at `size` rounded to whole physical pixels, the size that [`LiveChart::show`] gives
    /// it, so that its first scenes draw at their final size. A chart of a column builds at the
    /// width of `size`, and tells the height that it needs there once it builds.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        chart: Chart,
        cascade: Arc<Cascade>,
        preferences: Preferences,
        engine: LabelEngine,
        images: &Images,
        size: [f32; 2],
        place: Place,
        id: egui::Id,
        runtime: &Exec,
        ctx: &egui::Context,
        state: &RenderState,
        on_change: Option<OnChange>,
        on_focus: Option<OnFocus>,
        on_tooltip_request: Option<crate::links::HostTooltipRequest>,
        events: &Events,
    ) -> Result<Self, String> {
        let dimensions = gpu::dimensions(egui::vec2(size[0], size[1]), ctx.pixels_per_point());
        let viewport_subscription = events.viewport_subscription();
        let updates = ChartUpdates::new();
        // The first build draws at the reader's preferences.
        updates.set_preferences(preferences);
        let kept = Arc::new(Mutex::new(Kept::default()));
        let cache = images.live_cache();
        let app = ChartApp::new(chart, cascade, engine)
            .images((*cache).clone())
            .size(dimensions.size)
            .free_height(place == Place::Column)
            .pixel_ratio(ctx.pixels_per_point())
            .viewport_subscription(viewport_subscription.clone())
            .updates(&updates);
        let app = {
            let kept = kept.clone();
            app.on_change(move |change| {
                if let Ok(mut kept) = kept.lock() {
                    kept.record(change);
                }
                if let Some(on_change) = &on_change {
                    on_change(change);
                }
            })
        };
        let focus = on_focus.map(|on_focus| Focused {
            on_focus,
            held: Arc::new(AtomicBool::new(false)),
        });
        let app = match &focus {
            Some(Focused { on_focus, held }) => {
                let (on_focus, held) = (on_focus.clone(), held.clone());
                app.on_focus(move |focus| {
                    held.store(focus.is_some(), Ordering::SeqCst);
                    on_focus(focus);
                })
            }
            None => app,
        };
        let app = match on_tooltip_request {
            Some(host) => {
                let updates = updates.clone();
                app.on_tooltip_request(move |req| host(id, req, updates.clone()))
            }
            None => app,
        };
        let app = app.build();
        let app = runtime.block_on(app).map_err(|error| error.to_string())?;
        #[cfg(not(target_arch = "wasm32"))]
        let app = app
            .with_runtime(runtime.handle())
            .map_err(|error| error.to_string())?;
        let refresh = Arc::new(AtomicBool::new(false));
        {
            let (refresh, ctx) = (refresh.clone(), ctx.clone());
            app.waker().set_notify(move || {
                refresh.store(true, Ordering::SeqCst);
                ctx.request_repaint();
            });
        }
        Ok(Self {
            texture: Texture::new(state, dimensions),
            painter: Painter::new(state, app.images()),
            cursor: app.cursor(),
            app,
            updates,
            place,
            kept,
            _focus: focus,
            dirty: true,
            draw: gpu::Draw::default(),
            diagnostics: images.diagnostics.clone(),
            _images: cache,
            refresh,
            id,
            input: ChartInput::default(),
            window_focused: true,
            events: events.clone(),
            capturing: false,
            viewport_subscription,
            viewport_passes: 0,
            pixel_ratio: ctx.pixels_per_point(),
            pending_dimensions: None,
        })
    }

    /// The id of the chart in egui.
    pub fn id(&self) -> egui::Id {
        self.id
    }

    /// Sets the clauses of the selection `name`, as another chart's brush wrote them. The chart
    /// reports no change.
    pub fn set_clauses(&self, name: &str, clauses: Vec<avenger_selection::Clause>) {
        self.updates.set_clauses(name, clauses);
    }

    /// Replaces the chart with `chart`, keeping the views of pans and zooms and the clauses of
    /// the selections, as a chart update does by default. With `Layout::Hold`, the new chart
    /// holds the layout of the chart before it, as after a gesture of the reader ran its queries
    /// again, and with `Layout::Refit` it lays out at the sizes of its content, as a new version
    /// of the chart does.
    pub fn set_chart(&self, chart: Chart, layout: Layout) {
        self.updates.send(ChartUpdate::new(chart).layout(layout));
    }

    /// Restyles the chart for a new theme: the cascade of its background and the reader's
    /// preferences, keeping the chart, its views, and its selections.
    pub fn restyle(&self, cascade: Arc<Cascade>, preferences: Preferences) {
        self.updates.send(ChartUpdate::styles(cascade));
        self.updates.set_preferences(preferences);
    }

    /// Whether the chart waits for work: a refresh, a redraw, an image that loads, or an update of
    /// its chart.
    pub fn busy(&self) -> bool {
        self.dirty
            || self.draw.loading
            || self.refresh.load(Ordering::SeqCst)
            || self.updates.pending()
    }

    /// The state of the chart: its selections, widgets, scales' domains, and modes, as text.
    pub fn state(&self) -> ChartState {
        chart_state(self.app.state())
    }

    /// The height that the chart of a column needs at its width, in logical pixels, which its
    /// host gives its rectangle. `None` for a chart that fills its rectangle.
    pub fn content_height(&self) -> Option<f32> {
        match self.place {
            Place::Column => self.app.state().content_size().map(|[_, height]| height),
            Place::Fill => None,
        }
    }

    /// Lays the chart of a column out at the width `width`, and gives its texture the height
    /// that the chart needs there, so that the frame that follows draws the chart at its new
    /// size. A host calls it before it places the chart, when its width can have changed.
    pub fn fit(&mut self, ui: &egui::Ui, width: f32, _state: &RenderState, runtime: &Exec) {
        let size = |chart: &Self| {
            let height = (chart.content_height()).unwrap_or(chart.app.size()[1]);
            egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, height))
        };
        // A resize can install a pending chart before show creates this frame's
        // response. Check the same window and widget focus as Response::has_focus.
        let focused = ui.input(|i| i.focused) && ui.memory(|m| m.has_focus(self.id));
        self.app.state_mut().set_host_focused(focused);
        // The app lays out at the width, and then tells the height of its texture.
        self.resize(ui, size(self), runtime);
        self.resize(ui, size(self), runtime);
    }

    /// The smallest width at which the chart lays out inside its rectangle, when the rectangle
    /// is narrower than it or near it, as [`ChartAppState::min_width`] tells.
    pub fn min_width(&self) -> Option<f32> {
        self.app.state().min_width()
    }

    /// The views and the modes of the chart, for the next live chart of its place.
    pub fn kept(&self) -> Kept {
        self.kept
            .lock()
            .map(|kept| kept.clone())
            .unwrap_or_default()
    }

    /// Gives the chart the views and the modes of `kept`, as the live chart before it left them.
    pub fn restore(&self, kept: &Kept) {
        if let Ok(mut own) = self.kept.lock() {
            *own = kept.clone();
        }
        if !kept.domains.is_empty() {
            self.updates.set_views(kept.domains.clone());
        }
        if let Some(modes) = &kept.modes {
            self.updates.set_modes_on(modes.clone());
        }
    }

    /// Whether a wheel over the chart is the chart's: always for a chart that fills its
    /// rectangle, and while a navigation is active for a chart of a column.
    fn takes_wheel(&self) -> bool {
        self.place == Place::Fill || self.app.state().navigates()
    }

    /// Releases the chart's texture.
    pub fn free(self, state: &RenderState) {
        self.texture.free(state);
    }

    /// Shows the chart in `rect`, sends it the input of this frame, and draws its scenes when
    /// they change. Wheel input that the chart takes goes to the chart only. While the view
    /// captures the events of its charts, the rows of this frame's input go to the events of
    /// the view. With `settle`, the chart first waits until that time for a new chart of its
    /// own that prepares, so this frame shows it. Returns whether the chart has the focus.
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        rect: egui::Rect,
        state: &RenderState,
        runtime: &Exec,
        settle: Option<std::time::Instant>,
    ) -> bool {
        let response = ui.interact(rect, self.id, egui::Sense::click_and_drag());
        if response.clicked() || response.drag_started() {
            response.request_focus();
        }
        let focused = response.has_focus();
        self.app.state_mut().set_host_focused(focused);
        // The chart hears keys while it has the focus, or while the pointer is over it and no
        // other widget has the focus.
        let on_top = response.hovered();
        let keyboard = focused
            || (on_top && self.input.hovered && ui.memory(|memory| memory.focused().is_none()));
        // The app starts or stops its capture at the refresh of this frame.
        let capture = self.events.capture();
        if capture != self.capturing {
            self.capturing = capture;
            self.updates.capture_events(capture);
        }
        let viewport_subscription = self.events.viewport_subscription();
        if viewport_subscription != self.viewport_subscription {
            self.viewport_subscription = viewport_subscription.clone();
            self.updates
                .set_viewport_subscription(viewport_subscription);
        }
        self.resize(ui, rect, runtime);
        // A press or a wheel over a widget on top of the chart, such as a cell's expand button
        // or row edge, is the widget's, not the chart's.
        let had_focus = self.app.state().has_focus();
        let frame = self.events(ui, rect, keyboard, on_top);
        let mut events = frame.events.iter().enumerate().peekable();
        for (at, cut) in frame.clipboard {
            while events.peek().is_some_and(|(i, _)| *i < at) {
                self.update(events.next().unwrap().1, runtime);
            }
            let text = self.app.copy_text();
            if !text.is_empty() {
                ui.ctx().copy_text(text.to_owned());
                if cut && self.app.text_entry().is_some() {
                    self.update(&WindowEvent::Paste(String::new()), runtime);
                }
            }
        }
        for (_, event) in events {
            self.update(event, runtime);
        }
        // A chart that arrived as this frame started prepares in about the time that the frame
        // takes to come here, so without the wait it shows a frame late or not at all.
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(deadline) = settle {
            self.updates.settle(deadline);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = settle;
        let applied_refresh = self.refresh.swap(false, Ordering::SeqCst);
        if applied_refresh {
            let changes = runtime.block_on(self.app.refresh());
            self.apply(&changes);
        }
        if keyboard {
            if let Some([x, y, w, h]) = self.app.text_entry() {
                let cursor_rect =
                    egui::Rect::from_min_size(rect.min + egui::vec2(x, y), egui::vec2(w, h));
                ui.ctx().output_mut(|out| {
                    out.ime = Some(egui::output::IMEOutput { rect, cursor_rect })
                });
            }
        }
        // The key release may go to a different widget or window.
        if !self.window_focused || !self.input.listening(keyboard, on_top) {
            self.clear_modifiers();
        }
        self.keep_keys(
            ui,
            &response,
            keyboard,
            had_focus,
            frame.tab_pressed,
            runtime,
        );
        // When layout/mount/pixel_ratio viewport events are pending (and the user is not actively
        // dragging inside the plot), push them immediately and defer uploading the frame texture
        // until follow-up passes settle or MAX_SETTLE_PASSES is reached. Domain-only updates from
        // `navigate()` paint immediately and deliver without counting against the settle cap.
        let mut defer_paint = false;
        if self.viewport_subscription.is_active() {
            if self.app.state().has_pending_viewport_settle() && self.input.pressed.is_empty() {
                if self.viewport_passes < MAX_SETTLE_PASSES {
                    let vp_rows = self.app.state_mut().take_viewport_events();
                    if !vp_rows.is_empty() {
                        self.viewport_passes += 1;
                        self.events.push(vp_rows);
                        ui.ctx().request_repaint();
                        defer_paint = true;
                    }
                } else {
                    let ids = self.app.state_mut().drop_pending_viewports();
                    eprintln!("warning: {}", viewport_oscillation_warning(&ids));
                    self.viewport_passes = 0;
                }
            } else if applied_refresh || !self.input.pressed.is_empty() {
                self.viewport_passes = 0;
            }
        }
        // One take in each frame, so the moves of the frame make one row.
        let rows = self.app.state_mut().take_events();
        if !rows.is_empty() {
            self.events.push(rows);
        }
        if self.dirty && !defer_paint {
            if let Some(dimensions) = self.pending_dimensions.take() {
                self.texture.resize(state, dimensions);
            }
            let app = &self.app;
            let scenes = app.scenes().iter().map(|scene| scene.as_ref());
            self.draw = self
                .painter
                .draw(state, &self.texture, scenes, app.text_engine());
            self.dirty = false;
        }
        self.diagnostics.show(&self.draw.failures);
        ui.painter().image(
            self.texture.id,
            rect,
            self.texture.uv(),
            egui::Color32::WHITE,
        );
        if self.input.hovered || !self.input.pressed.is_empty() {
            ui.ctx().set_cursor_icon(input::cursor(self.cursor));
        }
        focused
    }

    /// Keeps from egui the keys that the chart reads, after the keys of this frame. Without the
    /// filter, egui moves its focus to another widget on the Tab key and on the arrow keys, and
    /// gives it up on Escape, before the chart hears them. The chart keeps the Tab key while the
    /// key moves the focus inside the chart, as a page keeps it, Escape always, and the arrow
    /// keys while something in the chart has the focus. A key that gave the focus to something in
    /// the chart while the pointer was over the chart gives the chart the focus of egui too, and
    /// the chart that loses the focus of egui ends its own, as a canvas that a page blurs does.
    fn keep_keys(
        &mut self,
        ui: &egui::Ui,
        response: &egui::Response,
        keyboard: bool,
        had_focus: bool,
        tab_pressed: Option<bool>,
        runtime: &Exec,
    ) {
        if response.lost_focus() {
            self.update(&WindowEvent::WindowFocused(false), runtime);
            return;
        }
        let kept = self.app.state().kept_keys();
        if response.has_focus() {
            if let Some(shift) = tab_pressed {
                if had_focus && !kept.focused {
                    let direction = if shift {
                        egui::FocusDirection::Previous
                    } else {
                        egui::FocusDirection::Next
                    };
                    ui.memory_mut(|memory| memory.move_focus(direction));
                    return;
                }
            }
        }
        if !response.has_focus() {
            if keyboard && kept.focused {
                response.request_focus();
            } else {
                return;
            }
        }
        // Keep Tab whenever either direction stays inside the chart so a Shift pressed in the same
        // frame as Tab is never judged against the previous frame's modifiers. If a Tab press exits
        // the chart's focus cycle, the branch above hands egui's focus to the next or previous widget.
        let filter = egui::EventFilter {
            tab: kept.tab || kept.shift_tab,
            horizontal_arrows: kept.focused,
            vertical_arrows: kept.focused,
            escape: true,
        };
        ui.memory_mut(|memory| memory.set_focus_lock_filter(self.id, filter));
    }

    /// Resizes the app to `rect` when its size changes, so that the frame draws the scenes that
    /// the app builds at the new size.
    fn resize(&mut self, ui: &egui::Ui, rect: egui::Rect, runtime: &Exec) {
        let scale = ui.ctx().pixels_per_point();
        let dimensions = gpu::dimensions(rect.size(), scale);
        let size = dimensions.size;
        if size == self.app.size() && scale == self.pixel_ratio {
            return;
        }
        self.viewport_passes = 0;
        if scale != self.pixel_ratio {
            self.pixel_ratio = scale;
            self.updates.set_pixel_ratio(scale);
        }
        // Defer GPU texture reallocation until we actually paint so a skipped/deferred frame
        // keeps showing the previous rendered image instead of flashing a blank target.
        self.pending_dimensions = Some(dimensions);
        // The app builds its scenes at the new size in the update, so this frame draws them.
        self.update(
            &WindowEvent::WindowResize(WindowResizeEvent { size }),
            runtime,
        );
        // The texture's size changed, so it draws again even when no scene changed.
        self.dirty = true;
    }

    fn clear_modifiers(&mut self) {
        self.input.modifiers = egui::Modifiers::NONE;
        self.app.set_modifiers(Default::default());
    }

    /// The avenger events of this frame's egui input.
    fn events(
        &mut self,
        ui: &mut egui::Ui,
        rect: egui::Rect,
        keyboard: bool,
        on_top: bool,
    ) -> InputFrame {
        let (raw, modifiers, window_focused) =
            ui.input(|input| (input.events.clone(), input.modifiers, input.focused));
        let lost_focus = self.window_focused && !window_focused;
        self.window_focused = window_focused;
        if lost_focus {
            self.input.pressed.clear();
            self.clear_modifiers();
        }
        let modifiers = if window_focused {
            modifiers
        } else {
            egui::Modifiers::NONE
        };
        let popup = self.app.state().popup_bounds().is_some_and(|[x, y, w, h]| {
            ui.input(|i| i.pointer.hover_pos()).is_some_and(|p| {
                egui::Rect::from_min_size(rect.min + egui::vec2(x, y), egui::vec2(w, h)).contains(p)
            })
        });
        let takes_wheel = on_top && (popup || self.takes_wheel());
        let mut frame = self
            .input
            .translate(raw, modifiers, rect, keyboard, on_top, takes_wheel);
        if lost_focus {
            frame.events.insert(0, WindowEvent::WindowFocused(false));
            for (at, _) in &mut frame.clipboard {
                *at += 1;
            }
        }
        if self.input.hovered && takes_wheel {
            // The scroll of egui under the pointer is the chart's: the table under a live cell
            // and the column around a chart do not scroll with the chart's wheel. egui spreads
            // a turn of the wheel over the frames after it, so each frame clears its part.
            ui.input_mut(|input| {
                input.smooth_scroll_delta = egui::Vec2::ZERO;
                input.raw_scroll_delta = egui::Vec2::ZERO;
            });
        }
        frame
    }

    fn update(&mut self, event: &WindowEvent, runtime: &Exec) -> Changes {
        let changes = runtime.block_on(self.app.update(event, Instant::now()));
        self.apply(&changes);
        changes
    }

    fn apply(&mut self, changes: &Changes) {
        if !changes.scenes.is_empty() || changes.redraw {
            self.dirty = true;
        }
        if let Some(cursor) = changes.cursor {
            self.cursor = cursor;
        }
    }
}

/// The state the chart keeps between frames of egui input.
#[derive(Default)]
struct ChartInput {
    /// Whether the pointer is over the chart, as the app last heard.
    hovered: bool,
    /// The buttons pressed over the chart and not yet released, which hold the pointer's events
    /// for the chart until their release.
    pressed: Vec<MouseButton>,
    /// Keep the typed character until egui sends the matching key release.
    typed: std::collections::HashMap<egui::Key, Key>,
    modifiers: egui::Modifiers,
}

struct InputFrame {
    events: Vec<WindowEvent>,
    tab_pressed: Option<bool>,
    clipboard: Vec<(usize, bool)>,
}

impl ChartInput {
    fn listening(&self, keyboard: bool, on_top: bool) -> bool {
        keyboard || (self.hovered && on_top) || !self.pressed.is_empty()
    }

    // Only accepted inputs can set modifiers. Moves carry no snapshot, so leading moves
    // use the first accepted snapshot, or the frame's when there is none.
    fn sync(&mut self, events: &mut Vec<WindowEvent>, next: egui::Modifiers) {
        if self.modifiers != next {
            let leading_moves = events.iter().all(|event| {
                matches!(
                    event,
                    WindowEvent::CursorEntered | WindowEvent::CursorMoved(_)
                )
            });
            let at = if leading_moves { 0 } else { events.len() };
            events.splice(at..at, input::modifier_events(self.modifiers, next));
            self.modifiers = next;
        }
    }

    fn translate(
        &mut self,
        raw: Vec<egui::Event>,
        modifiers: egui::Modifiers,
        rect: egui::Rect,
        keyboard: bool,
        on_top: bool,
        takes_wheel: bool,
    ) -> InputFrame {
        let mut events = Vec::new();
        let mut tab_pressed = None;
        let mut clipboard = Vec::new();
        let local = |position: egui::Pos2| position - rect.min;
        if !keyboard {
            self.typed.clear();
        }
        let mut raw = raw.into_iter().peekable();
        while let Some(event) = raw.next() {
            match event {
                egui::Event::PointerMoved(position) => {
                    let inside = rect.contains(position);
                    if inside && !self.hovered {
                        self.hovered = true;
                        events.push(WindowEvent::CursorEntered);
                    }
                    if inside || !self.pressed.is_empty() {
                        events.push(input::cursor_moved(local(position)));
                    }
                    if !inside && self.hovered && self.pressed.is_empty() {
                        self.hovered = false;
                        events.push(WindowEvent::CursorLeft);
                    }
                }
                egui::Event::PointerGone => {
                    if self.hovered && self.pressed.is_empty() {
                        self.hovered = false;
                        events.push(WindowEvent::CursorLeft);
                    }
                }
                egui::Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers: at_input,
                } => {
                    let button = input::button(button);
                    if pressed && on_top && rect.contains(pos) {
                        self.sync(&mut events, at_input);
                        self.pressed.push(button);
                        events.push(input::cursor_moved(local(pos)));
                        events.push(input::mouse_input(button, true));
                    } else if !pressed && self.pressed.contains(&button) {
                        self.sync(&mut events, at_input);
                        self.pressed.retain(|held| *held != button);
                        events.push(input::cursor_moved(local(pos)));
                        events.push(input::mouse_input(button, false));
                        if !rect.contains(pos) && self.hovered && self.pressed.is_empty() {
                            self.hovered = false;
                            events.push(WindowEvent::CursorLeft);
                        }
                    }
                }
                egui::Event::MouseWheel {
                    unit,
                    delta,
                    modifiers: at_input,
                } if self.hovered && takes_wheel => {
                    self.sync(&mut events, at_input);
                    events.push(input::wheel(unit, delta));
                }
                egui::Event::Key {
                    key,
                    physical_key,
                    pressed,
                    repeat,
                    modifiers: at_input,
                    ..
                } if keyboard => {
                    self.sync(&mut events, at_input);
                    let physical = physical_key.unwrap_or(key);
                    let push_key = |events: &mut Vec<WindowEvent>, logical, text| {
                        let mut event = input::keyboard(logical, pressed, text, repeat);
                        if let (Some(code), WindowEvent::KeyboardInput(k)) =
                            (physical_key, &mut event)
                        {
                            k.physical = Some(format!("{code:?}").into());
                        }
                        events.push(event);
                    };
                    if !pressed {
                        if let Some(typed) = self.typed.remove(&physical) {
                            push_key(&mut events, typed, None);
                            continue;
                        }
                    }
                    let named = input::named_key(key);
                    if named == Some(NamedKey::Tab)
                        && pressed
                        && !(at_input.ctrl || at_input.mac_cmd || at_input.alt)
                    {
                        tab_pressed = Some(at_input.shift);
                    }
                    // egui sends the text after the key. Pair them so auto-repeat
                    // cannot become a fresh press and release in another control.
                    if pressed && (named.is_none() || named == Some(NamedKey::Space)) {
                        if let Some(egui::Event::Text(text)) = raw.peek() {
                            if let Some(c) =
                                text.chars().next().filter(|c| c.len_utf8() == text.len())
                            {
                                let typed = if c == ' ' {
                                    Key::Named(NamedKey::Space)
                                } else {
                                    Key::Character(c)
                                };
                                self.typed.insert(physical, typed);
                                push_key(&mut events, typed, Some(text.clone()));
                                raw.next();
                                continue;
                            }
                        }
                    }
                    if key == egui::Key::A && (at_input.mac_cmd || (at_input.ctrl && !at_input.alt))
                    {
                        push_key(&mut events, Key::Character('a'), None);
                    }
                    if let Some(named) = named {
                        push_key(&mut events, Key::Named(named), None);
                    }
                }
                egui::Event::Text(text) if keyboard => {
                    for c in text.chars() {
                        // The space bar is a named key with its text, as in a window of winit
                        // and in a page, so a row of the events names it `Space` in each.
                        let key = match c {
                            ' ' => Key::Named(NamedKey::Space),
                            c => Key::Character(c),
                        };
                        events.push(input::key_event(key, true, Some(c.to_string())));
                        events.push(input::key_event(key, false, None));
                    }
                }
                egui::Event::Ime(ime) if keyboard => {
                    use avenger_eventstream::window::WindowComposing;
                    match ime {
                        egui::ImeEvent::Commit(text) => events.push(WindowEvent::Composed(text)),
                        egui::ImeEvent::Preedit(text) => {
                            events.push(WindowEvent::Composing(WindowComposing {
                                cursor: Some(text.len()..text.len()),
                                text,
                            }))
                        }
                        egui::ImeEvent::Disabled => {
                            events.push(WindowEvent::Composing(WindowComposing {
                                text: String::new(),
                                cursor: None,
                            }))
                        }
                        egui::ImeEvent::Enabled => {}
                    }
                }
                egui::Event::Paste(text) if keyboard => {
                    events.push(WindowEvent::Paste(text));
                }
                egui::Event::Copy | egui::Event::Cut if keyboard => {
                    clipboard.push((events.len(), matches!(event, egui::Event::Cut)));
                }
                _ => {}
            }
        }
        if self.listening(keyboard, on_top) {
            self.sync(&mut events, modifiers);
        }
        InputFrame {
            events,
            tab_pressed,
            clipboard,
        }
    }
}

#[cfg(test)]
mod input_tests {
    use super::*;
    use egui::{Event, Modifiers};

    #[test]
    fn text_editing_preserves_cut_order_and_composition() {
        let mut input = ChartInput::default();
        let raw = vec![
            Event::Key {
                key: egui::Key::A,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::CTRL,
            },
            Event::Cut,
            Event::Ime(egui::ImeEvent::Preedit("é".into())),
            Event::Ime(egui::ImeEvent::Commit("é".into())),
        ];
        let frame = input.translate(raw, Modifiers::CTRL, RECT, true, true, true);
        assert_eq!(frame.clipboard, [(2, true)]);
        assert_eq!(
            frame.events[1],
            input::key_event(Key::Character('a'), true, None)
        );
        assert!(matches!(&frame.events[2],WindowEvent::Composing(preedit) if preedit.text=="é"));
        assert_eq!(frame.events[3], WindowEvent::Composed("é".into()));
    }

    fn turn(modifiers: Modifiers) -> Event {
        Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(25.0, -50.0),
            modifiers,
        }
    }

    fn key(key: egui::Key) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::SHIFT,
        }
    }

    #[test]
    fn space_and_character_repeats_keep_their_real_release() {
        for (egui_key, text, key) in [
            (egui::Key::Space, " ", Key::Named(NamedKey::Space)),
            (egui::Key::A, "a", Key::Character('a')),
        ] {
            let mut input = ChartInput::default();
            let event = |pressed, repeat| Event::Key {
                key: egui_key,
                physical_key: None,
                pressed,
                repeat,
                modifiers: Modifiers::NONE,
            };
            let raw = vec![
                event(true, false),
                Event::Text(text.into()),
                event(true, true),
                Event::Text(text.into()),
            ];
            let frame = input.translate(raw, Modifiers::NONE, RECT, true, true, true);
            assert_eq!(
                frame.events,
                [
                    input::keyboard(key, true, Some(text.into()), false),
                    input::keyboard(key, true, Some(text.into()), true)
                ]
            );
            let release = input.translate(
                vec![event(false, false)],
                Modifiers::NONE,
                RECT,
                true,
                true,
                true,
            );
            assert_eq!(release.events, [input::key_event(key, false, None)]);
        }
    }

    fn shift(pressed: bool) -> WindowEvent {
        input::key_event(Key::Named(NamedKey::Shift), pressed, None)
    }

    const RECT: egui::Rect = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(100., 100.));

    #[test]
    fn a_shift_between_wheel_inputs_only_modifies_the_second() {
        let mut input = ChartInput::default();
        let raw = vec![
            Event::PointerMoved(egui::Pos2::ZERO),
            turn(Modifiers::NONE),
            turn(Modifiers::SHIFT),
        ];
        let frame = input.translate(raw, Modifiers::SHIFT, RECT, false, true, true);
        let scroll = input::wheel(egui::MouseWheelUnit::Point, egui::vec2(25.0, -50.0));
        assert_eq!(
            frame.events,
            [
                WindowEvent::CursorEntered,
                input::cursor_moved(egui::Vec2::ZERO),
                scroll.clone(),
                shift(true),
                scroll.clone(),
            ]
        );
        let held = vec![turn(Modifiers::SHIFT)];
        assert_eq!(
            input
                .translate(held, Modifiers::SHIFT, RECT, true, true, true)
                .events,
            [scroll]
        );
    }

    #[test]
    fn a_chart_ignores_modifiers_of_other_widgets_and_the_scrolling_column() {
        let mut input = ChartInput::default();
        let raw = vec![
            Event::PointerButton {
                pos: egui::pos2(-10.0, -10.0),
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Modifiers::SHIFT,
            },
            Event::PointerMoved(egui::Pos2::ZERO),
            key(egui::Key::A),
            Event::Text("A".into()),
            turn(Modifiers::SHIFT),
        ];
        let frame = input.translate(raw, Modifiers::NONE, RECT, false, true, false);
        assert_eq!(
            frame.events,
            [
                WindowEvent::CursorEntered,
                input::cursor_moved(egui::Vec2::ZERO)
            ]
        );
        let covered = vec![turn(Modifiers::SHIFT)];
        assert!(input
            .translate(covered, Modifiers::SHIFT, RECT, false, false, false)
            .events
            .is_empty());
    }

    #[test]
    fn shift_tab_does_not_modify_earlier_text() {
        let raw = vec![Event::Text("a".into()), key(egui::Key::Tab)];
        let frame = ChartInput::default().translate(raw, Modifiers::NONE, RECT, true, true, true);
        assert_eq!(frame.tab_pressed, Some(true));
        assert_eq!(
            &frame.events[2..],
            [
                shift(true),
                input::key_event(Key::Named(NamedKey::Tab), true, None),
                shift(false),
            ]
        );
    }
}
