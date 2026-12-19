//! A widget collection and its layout measurement adapter.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::sync::Arc;

use avenger_common::cursor::CursorIcon;
use avenger_eventstream::scene::SceneGraphEvent;
use avenger_eventstream::stream::{Disposition, Rebuild};
use avenger_layout::{
    Direction, Edges, Layout, Leaf, Measure, Measurement, Rect, Size, Track, VConcat,
};
use avenger_scenegraph::marks::mark::SceneMark;
use avenger_typst_label::LabelEngine;

use crate::focus::FocusHost;
use crate::style::WidgetStyle;
use crate::widget::{Look, Placed, Widget, WidgetContext, WidgetError, WidgetEvent};

type Place<State> = Arc<dyn Fn(&State, &str) -> Option<Rect> + Send + Sync>;

/// Shared with the router so it can recognize the same list in constant time and
/// match widgets on replacement without retaining old controls or their callbacks.
pub(crate) type WidgetIndex = Arc<HashMap<String, Definition>>;

#[derive(Clone)]
pub(crate) struct Definition {
    pub(crate) position: usize,
    kind: TypeId,
    // Cloning or extending the list must not repeat a reset the router has already seen.
    reset: Option<Arc<()>>,
}

impl Definition {
    pub(crate) fn retains(&self, old: &Self) -> bool {
        self.kind == old.kind
            && self.reset.as_ref().is_none_or(|reset| {
                old.reset
                    .as_ref()
                    .is_some_and(|previous| Arc::ptr_eq(reset, previous))
            })
    }
}

/// An ordered collection of controls for [`Widgets::dynamic`]. Build a new list when
/// definitions change. Rectangles are read separately, so moving a control keeps its state.
pub struct WidgetList<State> {
    pub(crate) widgets: Vec<Arc<dyn ErasedWidget<State>>>,
    pub(crate) index: WidgetIndex,
    pub(crate) styles: Vec<Option<Arc<WidgetStyle>>>,
}

impl<State> Clone for WidgetList<State> {
    fn clone(&self) -> Self {
        Self {
            widgets: self.widgets.clone(),
            index: self.index.clone(),
            styles: self.styles.clone(),
        }
    }
}

impl<State> Default for WidgetList<State> {
    fn default() -> Self {
        Self {
            widgets: Vec::new(),
            index: Arc::default(),
            styles: Vec::new(),
        }
    }
}

impl<State> WidgetList<State> {
    /// The position of a widget in drawing and Tab order.
    pub fn index(&self, id: &str) -> Option<usize> {
        self.index.get(id).map(|item| item.position)
    }

    /// Whether a visible control can receive keyboard focus.
    pub fn can_focus(&self, index: usize, app: &State) -> bool {
        let widget = &self.widgets[index];
        widget.focusable() && widget.enabled(app)
    }

    /// Find the new position of a previous focus or press if its control survived.
    pub fn remap(&self, previous: &Self, position: usize) -> Option<usize> {
        let id = previous.widgets.get(position)?.id();
        let new = self.index.get(id)?;
        new.retains(&previous.index[id]).then_some(new.position)
    }

    /// Add a widget that inherits the tool style. Panics for duplicate ids.
    pub fn push(&mut self, widget: impl Widget<State>) {
        self.insert(widget, None);
    }

    /// Add a widget with its own style. Panics for duplicate ids.
    pub fn push_styled(&mut self, widget: impl Widget<State>, style: WidgetStyle) {
        self.insert(widget, Some(Arc::new(style)));
    }

    /// Discard interaction state when a new widget reuses an id for a different purpose.
    /// Call this after pushing the replacement into the new list. Panics for an unknown id.
    pub fn reset(&mut self, id: &str) {
        Arc::make_mut(&mut self.index)
            .get_mut(id)
            .expect("unknown widget")
            .reset = Some(Arc::new(()));
    }

    fn insert<W: Widget<State>>(&mut self, widget: W, style: Option<Arc<WidgetStyle>>) {
        let id = widget.id().to_string();
        assert!(
            !self.index.contains_key(&id),
            "two widgets are named {id:?}"
        );
        Arc::make_mut(&mut self.index).insert(
            id,
            Definition {
                position: self.widgets.len(),
                kind: TypeId::of::<W>(),
                reset: None,
            },
        );
        self.widgets.push(Arc::new(widget));
        self.styles.push(style);
    }
}

/// A tool that draws a set of widgets in its own scene and routes pointer and key events to
/// them.
///
/// The app measures widgets through [`measure`](Widgets::measure). The `place` closure reads
/// their rectangles from app state. A widget without a rectangle is hidden. Widgets draw in
/// insertion order, so later widgets receive pointer events where rectangles overlap. Tab
/// visits widgets in insertion order within one tool. Keep the app's widgets in a single tool
/// for keyboard traversal.
///
/// Clones share widget definitions. Keep a clone for layout measurements and install the
/// original as a tool.
pub struct Widgets<State> {
    pub(crate) scene: String,
    pub(crate) z: i32,
    pub(crate) style: Arc<WidgetStyle>,
    pub(crate) place: Place<State>,
    pub(crate) clip: fn(&State, &str) -> Option<Rect>,
    fixed: WidgetList<State>,
    dynamic: Option<fn(&State) -> &WidgetList<State>>,
    /// The app that keeps the focus, or `None` for a tool that keeps it in its own state.
    pub(crate) host: Option<Arc<dyn FocusHost<State>>>,
}

impl<State> Widgets<State> {
    pub(crate) fn list<'a>(&'a self, app: &'a State) -> &'a WidgetList<State> {
        self.dynamic.map_or(&self.fixed, |get| get(app))
    }

    pub(crate) fn widget<'a>(
        &'a self,
        app: &'a State,
        index: usize,
    ) -> &'a Arc<dyn ErasedWidget<State>> {
        &self.list(app).widgets[index]
    }

    pub(crate) fn style_at<'a>(&'a self, app: &'a State, index: usize) -> &'a Arc<WidgetStyle> {
        self.list(app).styles[index].as_ref().unwrap_or(&self.style)
    }

    /// Whether app state places the widget at `index`.
    pub(crate) fn shown(&self, index: usize, app: &State) -> bool {
        (self.place)(app, self.widget(app, index).id()).is_some()
    }
}

impl<State> Clone for Widgets<State> {
    fn clone(&self) -> Self {
        Self {
            scene: self.scene.clone(),
            z: self.z,
            style: self.style.clone(),
            place: self.place.clone(),
            clip: self.clip,
            fixed: self.fixed.clone(),
            dynamic: self.dynamic,
            host: self.host.clone(),
        }
    }
}

impl<State: Send + Sync + 'static> Widgets<State> {
    /// Create an empty tool with scene name `scene` and z-order `z`. The `place` closure reads
    /// each widget's rectangle from app state by id, in scene coordinates. Return `None` to
    /// hide a widget.
    pub fn new(
        scene: &str,
        z: i32,
        place: impl Fn(&State, &str) -> Option<Rect> + Send + Sync + 'static,
    ) -> Self {
        Self {
            scene: scene.to_string(),
            z,
            style: Arc::new(WidgetStyle::default()),
            place: Arc::new(place),
            clip: |_, _| None,
            fixed: WidgetList::default(),
            dynamic: None,
            host: None,
        }
    }

    /// Read the current widget list from app state. Request a rebuild after replacing it.
    /// Only the final list at each update participates in reconciliation. Widgets
    /// with the same id and concrete type keep focus, presses and private state unless
    /// [`WidgetList::reset`] marks a replacement. A [`FocusHost`] owns its focus index
    /// and can update it with [`WidgetList::remap`].
    pub fn dynamic(
        scene: &str,
        z: i32,
        list: fn(&State) -> &WidgetList<State>,
        place: impl Fn(&State, &str) -> Option<Rect> + Send + Sync + 'static,
    ) -> Self {
        Self {
            dynamic: Some(list),
            ..Self::new(scene, z, place)
        }
    }

    /// Limit drawing and pointer hits without changing the widget's layout.
    pub fn with_clip(mut self, clip: fn(&State, &str) -> Option<Rect>) -> Self {
        self.clip = clip;
        self
    }

    /// Keep the focus in the app through `host`, so the widgets share one focus with the app's
    /// other parts. Without a host, the tool keeps the focus of its widgets itself.
    pub fn with_focus_host(mut self, host: impl FocusHost<State> + 'static) -> Self {
        self.host = Some(Arc::new(host));
        self
    }

    /// Add `widget` above the existing widgets.
    ///
    /// # Panics
    ///
    /// Panics on a dynamic tool or if another widget has the same id.
    pub fn with(mut self, widget: impl Widget<State>) -> Self {
        assert!(self.dynamic.is_none(), "add dynamic widgets to their list");
        self.fixed.push(widget);
        self
    }

    /// Set how the widgets look. Defaults to [`WidgetStyle::default`].
    pub fn with_style(mut self, style: WidgetStyle) -> Self {
        self.style = Arc::new(style);
        self
    }

    /// Build a column named `container` for the group box `id`, with its padding and a title
    /// leaf above `children`. Rows use their content's height, and the title sets the minimum
    /// column width. The column uses a separate layout table to preserve padding when nested.
    /// Place the group box in the container's region.
    ///
    /// # Panics
    ///
    /// Panics if no widget has the given `id`.
    pub fn group_box_layout<Id>(
        &self,
        id: &str,
        container: Id,
        engine: &LabelEngine,
        children: impl IntoIterator<Item = Layout<Id>>,
    ) -> VConcat<Id> {
        let widget = self
            .find(id)
            .unwrap_or_else(|| panic!("no widget is named {id:?}"));
        let cx = WidgetContext {
            engine,
            style: &self.style,
        };
        let title = Size::new(
            widget.max_content(Direction::Horizontal, &cx),
            widget.max_content(Direction::Vertical, &cx),
        );
        let title = Leaf::new().min_size(title).max_content(title);
        VConcat::new(std::iter::once(Layout::from(title)).chain(children))
            .id(container)
            .padding(widget.padding(&self.style))
            .tracks(Track::auto())
            .share(false)
    }

    /// Create a layout measurement adapter that looks up fixed widgets by id.
    pub fn measure<'a>(&'a self, engine: &'a LabelEngine) -> WidgetMeasure<'a, State> {
        WidgetMeasure {
            widgets: self,
            cx: WidgetContext {
                engine,
                style: &self.style,
            },
        }
    }

    pub(crate) fn find(&self, id: &str) -> Option<&dyn ErasedWidget<State>> {
        let index = self.fixed.index(id)?;
        Some(&*self.fixed.widgets[index])
    }
}

/// Layout measurements for widgets by id. Unknown ids return `None`.
pub struct WidgetMeasure<'a, State> {
    widgets: &'a Widgets<State>,
    cx: WidgetContext<'a>,
}

impl<State: Send + Sync + 'static> Measure<String> for WidgetMeasure<'_, State> {
    fn height(&mut self, id: &String, width: f32) -> Option<Measurement> {
        Some(self.widgets.find(id)?.height(width, &self.cx))
    }

    fn width(&mut self, id: &String, height: f32) -> Option<Measurement> {
        Some(self.widgets.find(id)?.width(height, &self.cx))
    }

    fn max_content(&mut self, id: &String, direction: Direction) -> Option<f32> {
        Some(self.widgets.find(id)?.max_content(direction, &self.cx))
    }
}

/// Interaction state or a view, with its type erased.
pub(crate) type Erased = Box<dyn Any + Send + Sync>;

/// A widget, with the types of its state and view erased.
pub(crate) trait ErasedWidget<State>: Send + Sync {
    fn id(&self) -> &str;
    fn new_state(&self) -> Erased;
    fn max_content(&self, direction: Direction, cx: &WidgetContext<'_>) -> f32;
    fn height(&self, width: f32, cx: &WidgetContext<'_>) -> Measurement;
    fn width(&self, height: f32, cx: &WidgetContext<'_>) -> Measurement;
    fn padding(&self, style: &WidgetStyle) -> Edges;
    fn sync(&self, app: &State, own: &mut Erased);
    fn sync_focus(&self, state: &mut Erased, focused: bool) -> bool;
    fn view(&self, app: &State, own: &Erased) -> Erased;
    fn same_view(&self, view: &Erased, other: &Erased) -> bool;
    fn draw(
        &self,
        view: &Erased,
        placed: &Placed,
        cx: &WidgetContext<'_>,
    ) -> Result<Vec<SceneMark>, WidgetError>;
    fn enabled(&self, app: &State) -> bool;
    fn focusable(&self) -> bool;
    fn disposition(
        &self,
        event: &SceneGraphEvent,
        placed: &Placed,
        app: &State,
        own: &Erased,
    ) -> Disposition;
    fn event(
        &self,
        event: WidgetEvent<'_>,
        placed: &Placed,
        cx: &WidgetContext<'_>,
        app: &mut State,
        own: &mut Erased,
    ) -> Rebuild;
    fn cursor(&self, look: Look, own: &Erased) -> Option<CursorIcon>;
    fn copy_text<'a>(&self, view: &'a Erased) -> Option<&'a str>;
    fn text_entry(
        &self,
        view: &Erased,
        placed: &Placed,
        cx: &WidgetContext<'_>,
    ) -> Option<[f32; 4]>;
}

fn own<W: Widget<State>, State>(own: &Erased) -> &W::State {
    own.downcast_ref().expect("a widget's state has its type")
}

fn view<W: Widget<State>, State>(view: &Erased) -> &W::View {
    view.downcast_ref().expect("a widget's view has its type")
}

impl<State, W: Widget<State>> ErasedWidget<State> for W {
    fn id(&self) -> &str {
        Widget::id(self)
    }

    fn new_state(&self) -> Erased {
        Box::new(W::State::default())
    }

    fn max_content(&self, direction: Direction, cx: &WidgetContext<'_>) -> f32 {
        Widget::max_content(self, direction, cx)
    }

    fn height(&self, width: f32, cx: &WidgetContext<'_>) -> Measurement {
        Widget::height(self, width, cx)
    }

    fn width(&self, height: f32, cx: &WidgetContext<'_>) -> Measurement {
        Widget::width(self, height, cx)
    }

    fn padding(&self, style: &WidgetStyle) -> Edges {
        Widget::padding(self, style)
    }

    fn sync(&self, app: &State, state: &mut Erased) {
        let state = state.downcast_mut().expect("a widget's state has its type");
        Widget::sync(self, app, state)
    }

    fn sync_focus(&self, state: &mut Erased, focused: bool) -> bool {
        Widget::sync_focus(
            self,
            state.downcast_mut().expect("a widget's state has its type"),
            focused,
        )
    }

    fn view(&self, app: &State, state: &Erased) -> Erased {
        Box::new(Widget::view(self, app, own::<W, State>(state)))
    }

    fn same_view(&self, a: &Erased, b: &Erased) -> bool {
        view::<W, State>(a) == view::<W, State>(b)
    }

    fn draw(
        &self,
        drawn: &Erased,
        placed: &Placed,
        cx: &WidgetContext<'_>,
    ) -> Result<Vec<SceneMark>, WidgetError> {
        Widget::draw(self, view::<W, State>(drawn), placed, cx)
    }

    fn enabled(&self, app: &State) -> bool {
        Widget::enabled(self, app)
    }

    fn focusable(&self) -> bool {
        Widget::focusable(self)
    }

    fn disposition(
        &self,
        event: &SceneGraphEvent,
        placed: &Placed,
        app: &State,
        state: &Erased,
    ) -> Disposition {
        Widget::disposition(self, event, placed, app, own::<W, State>(state))
    }

    fn event(
        &self,
        event: WidgetEvent<'_>,
        placed: &Placed,
        cx: &WidgetContext<'_>,
        app: &mut State,
        state: &mut Erased,
    ) -> Rebuild {
        let state = state.downcast_mut().expect("a widget's state has its type");
        Widget::event(self, event, placed, cx, app, state)
    }

    fn cursor(&self, look: Look, state: &Erased) -> Option<CursorIcon> {
        Widget::cursor(self, look, own::<W, State>(state))
    }

    fn copy_text<'a>(&self, drawn: &'a Erased) -> Option<&'a str> {
        Widget::copy_text(self, view::<W, State>(drawn))
    }

    fn text_entry(
        &self,
        drawn: &Erased,
        placed: &Placed,
        cx: &WidgetContext<'_>,
    ) -> Option<[f32; 4]> {
        Widget::text_entry(self, view::<W, State>(drawn), placed, cx)
    }
}
