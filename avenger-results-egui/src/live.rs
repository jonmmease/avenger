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
use avenger_chart::Chart;
use avenger_chart_app::{
    ChartApp, ChartAppState, ChartChange, ChartUpdate, ChartUpdates, Layout, SelectionFocus,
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
    /// Whether the pointer is over the chart, as the app last heard.
    hovered: bool,
    /// The buttons pressed over the chart and not yet released, which hold the pointer's events
    /// for the chart until their release.
    pressed: Vec<MouseButton>,
    /// Whether the window had the focus at the last frame.
    window_focused: bool,
    modifiers: egui::Modifiers,
    cursor: CursorIcon,
    /// The events of the view, which take the rows that the app captures.
    events: Events,
    /// Whether the app captures its events, as the chart last asked it.
    capturing: bool,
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
        events: &Events,
    ) -> Result<Self, String> {
        let dimensions = gpu::dimensions(egui::vec2(size[0], size[1]), ctx.pixels_per_point());
        let updates = ChartUpdates::new();
        // The first build draws at the reader's preferences.
        updates.set_preferences(preferences);
        let kept = Arc::new(Mutex::new(Kept::default()));
        let cache = images.live_cache();
        let app = ChartApp::new(chart, cascade, engine)
            .images((*cache).clone())
            .size(dimensions.size)
            .free_height(place == Place::Column)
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
            hovered: false,
            pressed: Vec::new(),
            window_focused: true,
            modifiers: egui::Modifiers::NONE,
            events: events.clone(),
            capturing: false,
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

    /// Sets the variable `name` to `value`, as another chart's widget set it. A chart that does
    /// not declare the variable, or declares it in another type, sets nothing. The chart reports
    /// no change.
    pub fn set_variable(&self, name: &str, value: arrow::array::ArrayRef) {
        self.updates.set_variable(name, value);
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
    pub fn fit(&mut self, ui: &egui::Ui, width: f32, state: &RenderState, runtime: &Exec) {
        let size = |chart: &Self| {
            let height = (chart.content_height()).unwrap_or(chart.app.size()[1]);
            egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, height))
        };
        // The app lays out at the width, and then tells the height of its texture.
        self.resize(ui, size(self), state, runtime);
        self.resize(ui, size(self), state, runtime);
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
        // The chart hears keys while it has the focus, or while the pointer is over it and no
        // other widget has the focus.
        let keyboard = focused || (self.hovered && ui.memory(|memory| memory.focused().is_none()));
        // The app starts or stops its capture at the refresh of this frame.
        let capture = self.events.capture();
        if capture != self.capturing {
            self.capturing = capture;
            self.updates.capture_events(capture);
        }
        self.resize(ui, rect, state, runtime);
        // A press or a wheel over a widget on top of the chart, such as a cell's expand button
        // or row edge, is the widget's, not the chart's.
        let on_top = response.hovered();
        let had_focus = self.app.state().kept_keys().focused;
        let events = self.events(ui, rect, keyboard, on_top);
        let mut tab_pressed = None;
        for event in &events {
            if let WindowEvent::KeyboardInput(input) = event {
                if input.state == avenger_eventstream::window::ElementState::Pressed
                    && input.key == Key::Named(NamedKey::Tab)
                {
                    tab_pressed = Some(self.modifiers.shift);
                }
            }
            self.update(event, runtime);
        }
        self.keep_keys(ui, &response, keyboard, had_focus, tab_pressed, runtime);
        // A chart that arrived as this frame started prepares in about the time that the frame
        // takes to come here, so without the wait it shows a frame late or not at all.
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(deadline) = settle {
            self.updates.settle(deadline);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = settle;
        if self.refresh.swap(false, Ordering::SeqCst) {
            let changes = runtime.block_on(self.app.refresh());
            self.apply(&changes);
        }
        // One take in each frame, so the moves of the frame make one row.
        let rows = self.app.state_mut().take_events();
        if !rows.is_empty() {
            self.events.push(rows);
        }
        if self.dirty {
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
        if self.hovered || !self.pressed.is_empty() {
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
    fn resize(&mut self, ui: &egui::Ui, rect: egui::Rect, state: &RenderState, runtime: &Exec) {
        let scale = ui.ctx().pixels_per_point();
        let dimensions = gpu::dimensions(rect.size(), scale);
        let size = dimensions.size;
        if size == self.app.size() && scale == self.texture.requested.scale {
            return;
        }
        self.texture.resize(state, dimensions);
        // The app builds its scenes at the new size in the update, so this frame draws them.
        self.update(
            &WindowEvent::WindowResize(WindowResizeEvent { size }),
            runtime,
        );
        // The texture's size changed, so it draws again even when no scene changed.
        self.dirty = true;
    }

    /// The avenger events of this frame's egui input.
    fn events(
        &mut self,
        ui: &mut egui::Ui,
        rect: egui::Rect,
        keyboard: bool,
        on_top: bool,
    ) -> Vec<WindowEvent> {
        let mut events = Vec::new();
        let (raw, modifiers, window_focused) =
            ui.input(|input| (input.events.clone(), input.modifiers, input.focused));
        // The window that loses the focus ends the presses and the focus of the chart, as a
        // canvas that a page blurs does.
        if self.window_focused && !window_focused {
            self.pressed.clear();
            events.push(WindowEvent::WindowFocused(false));
        }
        self.window_focused = window_focused;
        if keyboard || self.hovered {
            for event in input::modifier_events(self.modifiers, modifiers) {
                events.push(event);
            }
            self.modifiers = modifiers;
        }
        let local = |position: egui::Pos2| position - rect.min;
        for event in raw {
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
                    ..
                } => {
                    let button = input::button(button);
                    if pressed && on_top && rect.contains(pos) {
                        self.pressed.push(button);
                        events.push(input::cursor_moved(local(pos)));
                        events.push(input::mouse_input(button, true));
                    } else if !pressed && self.pressed.contains(&button) {
                        self.pressed.retain(|held| *held != button);
                        events.push(input::cursor_moved(local(pos)));
                        events.push(input::mouse_input(button, false));
                        if !rect.contains(pos) && self.hovered && self.pressed.is_empty() {
                            self.hovered = false;
                            events.push(WindowEvent::CursorLeft);
                        }
                    }
                }
                egui::Event::MouseWheel { unit, delta, .. }
                    if self.hovered && on_top && self.takes_wheel() =>
                {
                    events.push(input::wheel(unit, delta));
                }
                egui::Event::Key { key, pressed, .. } if keyboard => {
                    if let Some(named) = input::named_key(key) {
                        events.push(input::key_event(Key::Named(named), pressed, None));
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
                egui::Event::Paste(text) if keyboard => {
                    events.push(WindowEvent::Paste(text));
                }
                egui::Event::Copy | egui::Event::Cut if keyboard => {
                    let text = self.app.copy_text();
                    if !text.is_empty() {
                        ui.ctx().copy_text(text.to_string());
                    }
                }
                _ => {}
            }
        }
        if self.hovered && on_top && self.takes_wheel() {
            // The scroll of egui under the pointer is the chart's: the table under a live cell
            // and the column around a chart do not scroll with the chart's wheel. egui spreads
            // a turn of the wheel over the frames after it, so each frame clears its part.
            ui.input_mut(|input| {
                input.smooth_scroll_delta = egui::Vec2::ZERO;
                input.raw_scroll_delta = egui::Vec2::ZERO;
            });
        }
        events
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
