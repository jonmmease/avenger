//! Widget drawing, event routing, press ownership and keyboard focus.

use std::sync::Arc;

use async_trait::async_trait;
use avenger_app::app::{Scenes, Tool, ToolHandler, ToolInstall};
use avenger_app::error::AvengerAppError;
use avenger_common::cursor::CursorIcon;
use avenger_eventstream::manager::SceneTrees;
use avenger_eventstream::scene::{SceneGraphEvent, SceneGraphEventType};
use avenger_eventstream::stream::{Disposition, EventStreamConfig, Rebuild};
use avenger_layout::Rect;
use avenger_scenegraph::marks::group::SceneGroup;
use avenger_scenegraph::marks::mark::SceneMark;
use avenger_scenegraph::marks::rect::SceneRectMark;
use avenger_scenegraph::scene_graph::SceneGraph;
use avenger_typst_label::LabelEngine;

use crate::focus::{shows_focus, HostFocus, WidgetFocus};
use crate::widget::{Look, Placed, WidgetContext, WidgetEvent};
use crate::widgets::{Erased, WidgetIndex, WidgetList, Widgets};

/// Per-widget interaction state and cached drawings, plus hover, press ownership and focus
/// for the [`Widgets`] tool.
#[derive(Default)]
pub struct WidgetsState {
    /// The definitions that own the entries, retained until the next update.
    index: WidgetIndex,
    /// One entry per widget, in insertion order.
    entries: Vec<Entry>,
    hovered: Option<usize>,
    /// Last pointer position over the window, used to recompute hover after layout changes.
    pointer: Option<[f32; 2]>,
    /// The widget that holds the current press.
    pressed: Option<usize>,
    /// Whether a press that began outside all enabled widgets is active, such as a chart pan.
    pressed_elsewhere: bool,
    /// The focus of a tool without a [`FocusHost`](crate::FocusHost), which keeps it here.
    focus: Option<WidgetFocus>,
    /// The widget that the latest focus notification went to, without a blur after it.
    delivered: Option<usize>,
    /// The app's label engine, cached on the first update for use in event handlers.
    engine: Option<LabelEngine>,
    /// Whether a delivered event changed a widget's view.
    changed: bool,
}

struct Entry {
    own: Erased,
    drawn: Option<Drawn>,
}

/// A widget's cached marks and the inputs used to draw them.
struct Drawn {
    rect: Rect,
    clip: Option<Rect>,
    look: Look,
    view: Erased,
    marks: Vec<SceneMark>,
}

/// Where an event goes.
#[derive(Clone, Copy, PartialEq)]
enum Route {
    /// Not to the widgets.
    Pass,
    /// Update the tool's hover, press or focus state, then pass the event onward.
    Observe,
    /// Block a pointer event over a disabled widget from reaching lower scenes.
    Block,
    /// To a widget.
    Widget(usize),
    /// A Tab press that moves focus to a widget.
    Tab(usize),
}

impl WidgetsState {
    fn current<State>(&self, list: &WidgetList<State>) -> bool {
        Arc::ptr_eq(&self.index, &list.index)
    }

    /// Move interaction state with each surviving widget. New definitions can change
    /// drawing inputs outside the view, so discard cached marks even for survivors.
    fn reconcile<State>(&mut self, list: &WidgetList<State>) -> bool {
        if self.current(list) {
            return false;
        }
        let mut entries: Vec<_> = self.entries.drain(..).map(Some).collect();
        let mut moved = vec![None; entries.len()];
        self.entries = list
            .widgets
            .iter()
            .enumerate()
            .map(|(index, widget)| {
                let new = &list.index[widget.id()];
                let own = match self.index.get(widget.id()) {
                    Some(old) if new.retains(old) => {
                        moved[old.position] = Some(index);
                        entries[old.position].take().unwrap().own
                    }
                    _ => widget.new_state(),
                };
                Entry { own, drawn: None }
            })
            .collect();
        let remap = |i: usize| moved[i];
        self.focus = self.focus.and_then(|focus| {
            Some(WidgetFocus {
                widget: remap(focus.widget)?,
                ..focus
            })
        });
        self.delivered = self.delivered.and_then(remap);
        let pressed = self.pressed.and_then(remap);
        self.pressed_elsewhere |= self.pressed.is_some() && pressed.is_none();
        self.pressed = pressed;
        self.index = list.index.clone();
        true
    }

    fn look(&self, widget: usize, enabled: bool, focus: Option<WidgetFocus>) -> Look {
        let focus = focus.filter(|focus| focus.widget == widget);
        Look {
            enabled,
            hovered: enabled && self.hovered == Some(widget),
            pressed: enabled && self.pressed == Some(widget),
            focused: enabled && focus.is_some(),
            focus_visible: enabled && focus.is_some_and(|focus| focus.visible),
        }
    }

    /// Where and how the tool drew `widget`.
    fn placed(&self, widget: usize, enabled: bool, focus: Option<WidgetFocus>) -> Placed {
        let rect =
            (self.entries[widget].drawn.as_ref()).map_or(Rect::default(), |drawn| drawn.rect);
        Placed {
            rect,
            look: self.look(widget, enabled, focus),
        }
    }

    /// The topmost drawn widget containing `point`. Skip widgets that app state has hidden
    /// before the next update removes their drawings.
    fn topmost<State>(
        &self,
        widgets: &Widgets<State>,
        app: &State,
        point: [f32; 2],
    ) -> Option<usize> {
        if !self.current(widgets.list(app)) {
            return None;
        }
        (self.entries.iter().enumerate().rev())
            .find(|(index, entry)| {
                let holds = (entry.drawn.as_ref()).is_some_and(|drawn| {
                    drawn.rect.contains(point) && drawn.clip.is_none_or(|r| r.contains(point))
                });
                holds && widgets.shown(*index, app)
            })
            .map(|(index, _)| index)
    }

    /// The topmost drawn widget at `point`, if that widget is enabled.
    fn hover_at<State>(
        &self,
        widgets: &Widgets<State>,
        app: &State,
        point: [f32; 2],
    ) -> Option<usize> {
        self.topmost(widgets, app, point)
            .filter(|&widget| widgets.widget(app, widget).enabled(app))
    }

    /// Resolve hover against the next drawing's `rects`. During a press, only its owner can be
    /// hovered. A press that began elsewhere suppresses hover. Otherwise, select the topmost
    /// enabled widget under the pointer.
    fn hover_in<State>(
        &self,
        widgets: &Widgets<State>,
        app: &State,
        rects: &[Option<Rect>],
    ) -> Option<usize> {
        let pointer = self.pointer?;
        let holds = |index: usize| {
            rects[index].is_some_and(|rect| rect.contains(pointer))
                && (widgets.clip)(app, widgets.widget(app, index).id())
                    .is_none_or(|r| r.contains(pointer))
        };
        match self.pressed {
            Some(pressed) => holds(pressed).then_some(pressed),
            None if self.pressed_elsewhere => None,
            None => (0..rects.len())
                .rev()
                .find(|&index| holds(index) && widgets.widget(app, index).enabled(app)),
        }
    }

    /// Find the next or previous Tab stop after `focus`. Without focus, start at the first or
    /// last stop.
    fn next_stop<State>(
        &self,
        widgets: &Widgets<State>,
        app: &State,
        forward: bool,
        focus: Option<WidgetFocus>,
    ) -> Option<usize> {
        let current = focus.map(|focus| focus.widget);
        let mut stops = (0..self.entries.len()).filter(|&index| {
            let widget = widgets.widget(app, index);
            self.entries[index].drawn.as_ref().is_some_and(|drawn| {
                drawn.rect.width > 0.
                    && drawn.rect.height > 0.
                    && drawn.clip.is_none_or(|clip| clip.overlaps(drawn.rect))
            }) && widget.focusable()
                && widget.enabled(app)
        });
        if forward {
            stops.find(|&stop| current.is_none_or(|current| stop > current))
        } else {
            stops
                .rev()
                .find(|&stop| current.is_none_or(|current| stop < current))
        }
    }

    /// Where `event` goes, while `focus` holds the app's focus.
    fn route<State>(
        &self,
        widgets: &Widgets<State>,
        event: &SceneGraphEvent,
        app: &State,
        focus: HostFocus,
    ) -> Route {
        use SceneGraphEvent::*;
        let widget_focus = focus.widget();
        let held = match event {
            KeyPress(p) if p.repeat && !p.traverses_focus() => Some(&p.id),
            KeyRelease(p) => Some(&p.id),
            _ => None,
        };
        if let (Some(key), Some(host)) = (held, &widgets.host) {
            if host.canceled_key(app, key) {
                return Route::Pass;
            }
        }
        match event {
            KeyPress(press) if press.traverses_focus() => {
                let forward = !press.modifiers.shift;
                let destination = match &widgets.host {
                    Some(host) => host.tab_widget(app, forward),
                    None => self.next_stop(widgets, app, forward, widget_focus),
                };
                match destination {
                    Some(stop) => Route::Tab(stop),
                    None if widget_focus.is_some() => Route::Observe,
                    None => Route::Pass,
                }
            }
            KeyPress(_) | KeyRelease(_) | Paste(_) | Composed(_) | Composing(_) => {
                match widget_focus {
                    Some(focus) => Route::Widget(focus.widget),
                    None => Route::Pass,
                }
            }
            // A press that a scene above took ends the focus, as a press outside every widget
            // does.
            MouseDownAbove(_) if widget_focus.is_some() => Route::Observe,
            MouseCancel(_) => match self.pressed {
                Some(widget) => Route::Widget(widget),
                None if self.pressed_elsewhere => Route::Observe,
                None => Route::Pass,
            },
            CursorLeft | WindowFocused(false) => Route::Observe,
            CursorMoved(_) | MouseDown(_) | MouseUp(_) | Click(_) | DoubleClick(_)
            | MouseWheel(_) => {
                if let Some(widget) = self.pressed {
                    return Route::Widget(widget);
                }
                if self.pressed_elsewhere {
                    return match event {
                        MouseUp(_) => Route::Observe,
                        _ => Route::Pass,
                    };
                }
                let Some(position) = event.position() else {
                    return Route::Pass;
                };
                match self.topmost(widgets, app, position) {
                    Some(widget) if widgets.widget(app, widget).enabled(app) => {
                        Route::Widget(widget)
                    }
                    Some(_) => Route::Block,
                    None => match event {
                        CursorMoved(_) | MouseDown(_) => Route::Observe,
                        _ => Route::Pass,
                    },
                }
            }
            _ => Route::Pass,
        }
    }
}

/// Whether the tool tracks hover or presses from `event` even when its widget ignores it.
fn tracked(event: &SceneGraphEvent) -> bool {
    matches!(
        event,
        SceneGraphEvent::CursorMoved(_)
            | SceneGraphEvent::MouseDown(_)
            | SceneGraphEvent::MouseUp(_)
    )
}

/// What holds the focus of `widgets`: what the app's host says, or the tool's own focus.
fn host_focus<State>(widgets: &Widgets<State>, app: &State, own: &WidgetsState) -> HostFocus {
    match &widgets.host {
        Some(host) => match host.focus(app) {
            HostFocus::Widget(focus) if focus.widget >= own.entries.len() => HostFocus::Nothing,
            focus => focus,
        },
        None => own.focus.map_or(HostFocus::Nothing, HostFocus::Widget),
    }
}

/// The focus of a widget of `widgets`.
fn focus_of<State>(
    widgets: &Widgets<State>,
    app: &State,
    own: &WidgetsState,
) -> Option<WidgetFocus> {
    host_focus(widgets, app, own).widget()
}

/// Routes the tool's events to its widgets.
struct Router<State> {
    widgets: Widgets<State>,
}

impl<State: Send + Sync + 'static> Router<State> {
    fn current(&self, app: &State, own: &WidgetsState) -> bool {
        own.current(self.widgets.list(app))
    }

    fn host_focus(&self, app: &State, own: &WidgetsState) -> HostFocus {
        host_focus(&self.widgets, app, own)
    }

    fn focus_of(&self, app: &State, own: &WidgetsState) -> Option<WidgetFocus> {
        focus_of(&self.widgets, app, own)
    }

    /// The focus of a widget that a press gave, which `event`, a key that shows the focus, shows.
    fn hidden_focus(
        &self,
        event: &SceneGraphEvent,
        app: &State,
        own: &WidgetsState,
    ) -> Option<WidgetFocus> {
        let SceneGraphEvent::KeyPress(press) = event else {
            return None;
        };
        if press.repeat
            && !press.traverses_focus()
            && self
                .widgets
                .host
                .as_ref()
                .is_some_and(|h| h.canceled_key(app, &press.id))
        {
            return None;
        }
        let focus = self.focus_of(app, own).filter(|focus| !focus.visible)?;
        shows_focus(&press.key).then_some(focus)
    }

    /// Moves the focus to `focus`, in the app's host or in the tool's own state.
    fn set_focus(&self, app: &mut State, own: &mut WidgetsState, focus: Option<WidgetFocus>) {
        match &self.widgets.host {
            Some(host) => host.set(app, focus),
            None => own.focus = focus,
        }
    }

    /// Whether `widget` is still shown and enabled.
    fn alive(&self, widget: usize, app: &State) -> bool {
        self.widgets.shown(widget, app) && self.widgets.widget(app, widget).enabled(app)
    }

    /// Whether the pressed or focused widget became hidden or disabled, or the app moved the
    /// focus away from the widget that has it, which needs notification.
    fn stale(&self, app: &State, own: &WidgetsState) -> bool {
        let pressed = own.pressed.is_some_and(|widget| !self.alive(widget, app));
        let focus = self.focus_of(app, own);
        pressed
            || focus.is_some_and(|focus| !self.alive(focus.widget, app))
            || own.delivered != focus.map(|focus| focus.widget)
    }

    /// Deliver `event` to `widget`, and note whether it changed the widget's view.
    fn deliver(
        &self,
        widget: usize,
        event: WidgetEvent<'_>,
        engine: &LabelEngine,
        app: &mut State,
        own: &mut WidgetsState,
    ) -> Rebuild {
        // An earlier callback in the same event can replace the controls.
        if !self.current(app, own) {
            return Rebuild::tree(&self.widgets.scene);
        }
        let erased = self.widgets.widget(app, widget).clone();
        let placed = own.placed(widget, erased.enabled(app), self.focus_of(app, own));
        let style = self.widgets.style_at(app, widget).clone();
        let cx = WidgetContext {
            engine,
            style: &style,
        };
        match event {
            WidgetEvent::Focus => own.delivered = Some(widget),
            WidgetEvent::Blur => own.delivered = None,
            _ => {}
        }
        let state = &mut own.entries[widget].own;
        let before = erased.view(app, state);
        let rebuild = erased.event(event, &placed, &cx, app, state);
        own.changed |= !self.current(app, own)
            || !erased.same_view(&before, &erased.view(app, &own.entries[widget].own));
        rebuild
    }

    /// A callback replaced the controls mid-event. End a release even if the
    /// matching control moved. Its old hit region is no longer valid.
    fn interrupted(
        &self,
        event: &SceneGraphEvent,
        engine: &LabelEngine,
        app: &mut State,
        own: &mut WidgetsState,
    ) -> Rebuild {
        let mut rebuild = Rebuild::tree(&self.widgets.scene);
        if matches!(
            event,
            SceneGraphEvent::MouseUp(_) | SceneGraphEvent::MouseCancel(_)
        ) {
            own.reconcile(self.widgets.list(app));
            own.pressed_elsewhere = false;
            own.hovered = None;
            if let Some(widget) = own.pressed.take() {
                rebuild.merge(self.deliver(widget, WidgetEvent::Cancel, engine, app, own));
            }
        }
        rebuild
    }

    /// Move focus to `widget`, sending blur and focus notifications as needed.
    fn focus(
        &self,
        widget: usize,
        visible: bool,
        engine: &LabelEngine,
        app: &mut State,
        own: &mut WidgetsState,
    ) -> Rebuild {
        let next = Some(WidgetFocus { widget, visible });
        if self
            .focus_of(app, own)
            .is_some_and(|focus| focus.widget == widget)
        {
            self.set_focus(app, own, next);
            return Rebuild::none();
        }
        let mut rebuild = self.blur(engine, app, own);
        if self.current(app, own) {
            self.set_focus(app, own, next);
            rebuild.merge(self.deliver(widget, WidgetEvent::Focus, engine, app, own));
        }
        rebuild
    }

    /// Clear focus and notify the previously focused widget.
    fn blur(&self, engine: &LabelEngine, app: &mut State, own: &mut WidgetsState) -> Rebuild {
        match self.focus_of(app, own) {
            Some(focus) => {
                self.set_focus(app, own, None);
                self.deliver(focus.widget, WidgetEvent::Blur, engine, app, own)
            }
            None => Rebuild::none(),
        }
    }
}

#[async_trait]
impl<State: Send + Sync + 'static> ToolHandler<State, WidgetsState> for Router<State> {
    fn disposition(
        &self,
        event: &SceneGraphEvent,
        app: &State,
        own: &WidgetsState,
        _trees: &SceneTrees<'_>,
    ) -> Disposition {
        if !self.current(app, own) {
            // Click runs before MouseUp and may replace the list. Still end the press.
            return match event {
                SceneGraphEvent::MouseUp(_) | SceneGraphEvent::MouseCancel(_)
                    if own.pressed.is_some() =>
                {
                    Disposition::Consume
                }
                SceneGraphEvent::MouseUp(_) | SceneGraphEvent::MouseCancel(_)
                    if own.pressed_elsewhere =>
                {
                    Disposition::Handle
                }
                _ => Disposition::Ignore,
            };
        }
        let focus = self.host_focus(app, own);
        let disposition = match own.route(&self.widgets, event, app, focus) {
            Route::Pass => Disposition::Ignore,
            Route::Observe => Disposition::Handle,
            Route::Block | Route::Tab(_) => Disposition::Consume,
            Route::Widget(_) if matches!(event, SceneGraphEvent::MouseCancel(_)) => {
                Disposition::Handle
            }
            Route::Widget(widget) => {
                let erased = self.widgets.widget(app, widget);
                let placed = own.placed(widget, erased.enabled(app), self.focus_of(app, own));
                match erased.disposition(event, &placed, app, &own.entries[widget].own) {
                    Disposition::Ignore if tracked(event) => Disposition::Handle,
                    disposition => disposition,
                }
            }
        };
        // The handler tells a widget that lost its rectangle or became disabled that it lost
        // its press or focus, even when the event is for no widget, and shows the focus that a
        // press gave at a key that the widget ignores.
        match disposition {
            Disposition::Ignore if self.stale(app, own) => Disposition::Handle,
            Disposition::Ignore if self.hidden_focus(event, app, own).is_some() => {
                Disposition::Handle
            }
            disposition => disposition,
        }
    }

    async fn handle(
        &self,
        event: &SceneGraphEvent,
        app: &mut State,
        own: &mut WidgetsState,
        _trees: &SceneTrees<'_>,
    ) -> Rebuild {
        let Some(engine) = own.engine.clone() else {
            return Rebuild::none();
        };
        let engine = &engine;
        if !self.current(app, own) {
            return self.interrupted(event, engine, app, own);
        }
        let before = (own.hovered, own.pressed, self.focus_of(app, own));
        own.changed = false;
        match event {
            SceneGraphEvent::CursorLeft => own.pointer = None,
            event => own.pointer = event.position().or(own.pointer),
        }
        let mut rebuild = Rebuild::none();

        // A widget that lost its rectangle or became disabled loses its press and focus, here,
        // because only handlers can change app state.
        if let Some(widget) = own.pressed.filter(|&widget| !self.alive(widget, app)) {
            rebuild.merge(self.deliver(widget, WidgetEvent::Cancel, engine, app, own));
            own.pressed = None;
        }
        if !self.current(app, own) {
            rebuild.merge(self.interrupted(event, engine, app, own));
            return rebuild;
        }
        if (self.focus_of(app, own)).is_some_and(|focus| !self.alive(focus.widget, app)) {
            rebuild.merge(self.blur(engine, app, own));
        }
        // The widget that the app took the focus from hears its blur.
        let focus = self.focus_of(app, own).map(|focus| focus.widget);
        if let Some(widget) = own.delivered.filter(|widget| Some(*widget) != focus) {
            rebuild.merge(self.deliver(widget, WidgetEvent::Blur, engine, app, own));
        }
        if !self.current(app, own) {
            rebuild.merge(self.interrupted(event, engine, app, own));
            return rebuild;
        }
        // A host can also assign focus directly when it replaces the controls.
        if let Some(focus) = self
            .focus_of(app, own)
            .filter(|focus| own.delivered != Some(focus.widget))
        {
            rebuild.merge(self.deliver(focus.widget, WidgetEvent::Focus, engine, app, own));
            if !self.current(app, own) {
                rebuild.merge(self.interrupted(event, engine, app, own));
                return rebuild;
            }
        }
        // A key shows the focus that a press gave, so the widget draws its ring.
        if let Some(focus) = self.hidden_focus(event, app, own) {
            let visible = WidgetFocus {
                visible: true,
                ..focus
            };
            self.set_focus(app, own, Some(visible));
        }

        use SceneGraphEvent::*;
        let focus = self.host_focus(app, own);
        match own.route(&self.widgets, event, app, focus) {
            Route::Pass => {}
            Route::Tab(widget) => rebuild.merge(self.focus(widget, true, engine, app, own)),
            Route::Observe | Route::Block => match event {
                MouseDown(_) => {
                    rebuild.merge(self.blur(engine, app, own));
                    own.pressed_elsewhere = true;
                    own.hovered = None;
                }
                MouseUp(up) => {
                    own.pressed_elsewhere = false;
                    own.hovered = own.hover_at(&self.widgets, app, up.position);
                }
                MouseCancel(_) => own.pressed_elsewhere = false,
                MouseDownAbove(_) => rebuild.merge(self.blur(engine, app, own)),
                KeyPress(_) => rebuild.merge(self.blur(engine, app, own)),
                // The focused widget loses a key held across the change, and its focus.
                WindowFocused(false) => {
                    if let Some(focus) = self.focus_of(app, own) {
                        let cancel = WidgetEvent::Cancel;
                        rebuild.merge(self.deliver(focus.widget, cancel, engine, app, own));
                    }
                    if self.current(app, own) {
                        rebuild.merge(self.blur(engine, app, own));
                    } else {
                        self.set_focus(app, own, None);
                    }
                }
                _ => own.hovered = None,
            },
            Route::Widget(widget) if matches!(event, MouseCancel(_)) => {
                rebuild.merge(self.deliver(widget, WidgetEvent::Cancel, engine, app, own));
                own.pressed = None;
            }
            Route::Widget(widget) => {
                let erased = self.widgets.widget(app, widget);
                let placed = own.placed(widget, erased.enabled(app), self.focus_of(app, own));
                let wanted = erased.disposition(event, &placed, app, &own.entries[widget].own)
                    != Disposition::Ignore;
                let input = WidgetEvent::Input(event);
                match event {
                    MouseDown(_) if wanted => {
                        if erased.focusable() {
                            rebuild.merge(self.focus(widget, false, engine, app, own));
                        } else {
                            rebuild.merge(self.blur(engine, app, own));
                        }
                        if self.current(app, own) {
                            own.pressed = Some(widget);
                            own.hovered = Some(widget);
                            rebuild.merge(self.deliver(widget, input, engine, app, own));
                        } else {
                            own.pressed_elsewhere = true;
                            own.hovered = None;
                        }
                    }
                    MouseDown(_) => {
                        rebuild.merge(self.blur(engine, app, own));
                        own.pressed_elsewhere = true;
                        own.hovered = None;
                    }
                    MouseUp(up) => {
                        if wanted {
                            rebuild.merge(self.deliver(widget, input, engine, app, own));
                        }
                        own.pressed = None;
                        own.hovered = own.hover_at(&self.widgets, app, up.position);
                    }
                    CursorMoved(moved) => {
                        own.hovered = match own.pressed {
                            Some(_) => (placed.rect.contains(moved.position)
                                && (self.widgets.clip)(app, self.widgets.widget(app, widget).id())
                                    .is_none_or(|r| r.contains(moved.position)))
                            .then_some(widget),
                            None => Some(widget),
                        };
                        if wanted {
                            rebuild.merge(self.deliver(widget, input, engine, app, own));
                        }
                    }
                    _ if wanted => rebuild.merge(self.deliver(widget, input, engine, app, own)),
                    _ => {}
                }
            }
        }

        if own.changed || (own.hovered, own.pressed, self.focus_of(app, own)) != before {
            rebuild.merge(Rebuild::tree(&self.widgets.scene));
        }
        rebuild
    }
}

#[async_trait]
impl<State: Send + Sync + 'static> Tool<State> for Widgets<State> {
    type State = WidgetsState;

    fn install(&self, tool: &mut ToolInstall<'_, State, WidgetsState>) {
        let events = EventStreamConfig {
            types: vec![
                SceneGraphEventType::CursorMoved,
                SceneGraphEventType::CursorLeft,
                SceneGraphEventType::MouseDown,
                SceneGraphEventType::MouseDownAbove,
                SceneGraphEventType::MouseUp,
                SceneGraphEventType::MouseCancel,
                SceneGraphEventType::Click,
                SceneGraphEventType::DoubleClick,
                SceneGraphEventType::MouseWheel,
                SceneGraphEventType::KeyPress,
                SceneGraphEventType::KeyRelease,
                SceneGraphEventType::Paste,
                SceneGraphEventType::Composed,
                SceneGraphEventType::Composing,
                SceneGraphEventType::WindowFocused,
            ],
            ..Default::default()
        };
        let router = Router {
            widgets: self.clone(),
        };
        tool.scene(&self.scene, self.z)
            .stream(&self.scene, events, router);
    }

    /// Redraw widgets whose view, rectangle or look changed. Replace the scene when a widget
    /// changes, appears or disappears, or when a rebuild was requested. Failed drawings remain
    /// empty until their inputs change. Return the first error after updating the scene.
    async fn update(
        &self,
        app: &State,
        own: &mut WidgetsState,
        scenes: &mut Scenes<'_>,
    ) -> Result<(), AvengerAppError> {
        let engine = scenes.text_engine();
        own.engine.get_or_insert_with(|| engine.clone());
        let list = self.list(app);
        let mut changed = own.reconcile(list);
        let rects: Vec<Option<Rect>> = (list.widgets.iter())
            .map(|widget| (self.place)(app, widget.id()))
            .collect();
        // The widgets can move under a still pointer, as when the window resizes.
        own.hovered = own.hover_in(self, app, &rects);
        let focus = focus_of(self, app, own).map(|f| f.widget);
        if let Some(previous) = own.delivered.filter(|previous| Some(*previous) != focus) {
            if list.widgets[previous].sync_focus(&mut own.entries[previous].own, false) {
                own.delivered = None;
            }
        }
        let mut failure = None;
        for (index, widget) in list.widgets.iter().enumerate() {
            widget.sync(app, &mut own.entries[index].own);
            if focus == Some(index)
                && own.delivered.is_none()
                && rects[index].is_some()
                && widget.enabled(app)
                && widget.sync_focus(&mut own.entries[index].own, true)
            {
                own.delivered = Some(index);
            }
            let Some(rect) = rects[index] else {
                changed |= own.entries[index].drawn.take().is_some();
                continue;
            };
            let look = own.look(index, widget.enabled(app), focus_of(self, app, own));
            let entry = &mut own.entries[index];
            let view = widget.view(app, &entry.own);
            let clip = (self.clip)(app, widget.id());
            let same = (entry.drawn.as_ref()).is_some_and(|drawn| {
                drawn.rect == rect
                    && drawn.clip == clip
                    && drawn.look == look
                    && widget.same_view(&drawn.view, &view)
            });
            if same {
                continue;
            }
            let cx = WidgetContext {
                engine,
                style: self.style_at(app, index),
            };
            let marks = match widget.draw(&view, &Placed { rect, look }, &cx) {
                Ok(marks) => marks,
                Err(error) => {
                    failure
                        .get_or_insert(format!("widget {:?} failed to draw: {error}", widget.id()));
                    Vec::new()
                }
            };
            entry.drawn = Some(Drawn {
                rect,
                clip,
                look,
                view,
                marks,
            });
            changed = true;
        }
        if changed || scenes.requested(&self.scene) {
            let marks = (own.entries.iter().zip(&list.widgets))
                .filter_map(|(entry, widget)| {
                    let drawn = entry.drawn.as_ref()?;
                    Some(avenger_geometry::place_mark(
                        group(widget.id(), drawn).into(),
                        0,
                        drawn.clip,
                    ))
                })
                .collect();
            let [width, height] = scenes.size();
            let scene = SceneGraph {
                marks,
                width,
                height,
                origin: [0.0; 2],
            };
            scenes.set(&self.scene, scene.into())?;
        }
        match failure {
            Some(failure) => Err(AvengerAppError::InvalidApp(failure)),
            None => Ok(()),
        }
    }

    /// The focused widget's copy text in its latest drawing.
    fn copy_text<'a>(&'a self, app: &'a State, own: &'a WidgetsState) -> Option<&'a str> {
        let widget = focus_of(self, app, own)?.widget;
        if !own.current(self.list(app)) {
            return None;
        }
        let drawn = own.entries[widget].drawn.as_ref()?;
        self.widget(app, widget).copy_text(&drawn.view)
    }

    /// The focused widget's caret area in its latest drawing, if it takes typed text.
    fn text_entry(&self, app: &State, own: &WidgetsState) -> Option<[f32; 4]> {
        let widget = focus_of(self, app, own)?.widget;
        if !own.current(self.list(app)) {
            return None;
        }
        let drawn = own.entries[widget].drawn.as_ref()?;
        let cx = WidgetContext {
            engine: own.engine.as_ref()?,
            style: self.style_at(app, widget),
        };
        let placed = Placed {
            rect: drawn.rect,
            look: drawn.look,
        };
        let caret = self
            .widget(app, widget)
            .text_entry(&drawn.view, &placed, &cx)?;
        let Some(clip) = drawn.clip else {
            return Some(caret);
        };
        let [x, y, w, h] = caret;
        let visible = clip.intersection(Rect::new(x, y, w, h));
        (visible.width > 0. && visible.height > 0.).then_some([
            visible.x,
            visible.y,
            visible.width,
            visible.height,
        ])
    }

    fn cursor(&self, app: &State, own: &WidgetsState) -> Option<CursorIcon> {
        let widget = own.pressed.or(own.hovered)?;
        if !own.current(self.list(app)) {
            return None;
        }
        let look = own.look(widget, true, focus_of(self, app, own));
        self.widget(app, widget)
            .cursor(look, &own.entries[widget].own)
    }
}

/// Place widget marks over an invisible rectangle that blocks hits to lower scenes.
fn group(id: &str, drawn: &Drawn) -> SceneGroup {
    let Rect {
        x,
        y,
        width,
        height,
    } = drawn.rect;
    let backing = SceneRectMark {
        name: "widget".to_string(),
        x: x.into(),
        y: y.into(),
        width: Some(width.into()),
        height: Some(height.into()),
        ..Default::default()
    };
    let mut marks = vec![backing.into()];
    marks.extend(drawn.marks.iter().cloned());
    SceneGroup {
        name: id.to_string(),
        interactive: Some(true),
        marks,
        ..Default::default()
    }
}
