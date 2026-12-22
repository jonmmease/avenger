//! Chart widgets edit string variables or render controlled text fields. The evaluator prepares
//! a shared spec for all copies of a widget and draws it in one place.

use arrow::{
    array::{new_null_array, ArrayRef},
    compute::cast,
    datatypes::DataType,
};
use avenger_chart::{
    proto::{self, widget},
    resolve::{Resolved, WidgetGroup, WidgetSite},
    Chart,
};
use avenger_eventstream::{
    scene::SceneGraphEvent,
    stream::{Disposition, Rebuild},
};
use avenger_guides::GuideSide;
use avenger_layout::{Direction, Measurement, Rect};
use avenger_scenegraph::marks::mark::SceneMark;
use avenger_style::{ComputedStyle, ComputedStyles, NodeId, Property};
use avenger_typst_label::LabelEngine;
use avenger_widgets::{
    Look, Paint, Palette, Placed, Text, TextInput, TextInputState, TextInputView, TextStyle,
    Widget, WidgetContext, WidgetError, WidgetEvent, WidgetStyle,
};

use crate::{
    guides::text_color,
    marks::{font_family, font_style, font_weight},
    style::{inline::WidgetNodes, number as style_number},
    EvalError, EvalWarning,
};

/// What a widget is.
#[derive(Clone, Debug, PartialEq)]
pub enum WidgetSpec {
    TextInput {
        value: Option<String>,
        placeholder: String,
        initial_text: Option<String>,
        autofocus: bool,
        submit: bool,
        clear: bool,
        submissions: Option<String>,
    },
}

/// The value displayed by a widget.
#[derive(Clone, Debug, PartialEq)]
pub enum WidgetValue {
    Text(String),
    Submit(String),
}

/// What a widget writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WidgetTarget {
    /// The value of the chart's variable `variable`, a scalar of `data_type`.
    Variable {
        variable: String,
        data_type: DataType,
    },
    /// The owning SQL expression receives the editor's semantic events.
    Controlled,
}

/// A widget of an evaluation: its identity, what it writes, its title, its spec, its style, and
/// the rectangle of its drawing in the scene. The declarations of a widget on several plots are
/// one widget, which draws once in the guide area of the node that holds the plots, and the
/// widget of a leaf draws in the leaf's cell.
#[derive(Clone, Debug)]
pub struct EvaluatedWidget {
    pub in_panel: bool,
    pub delegated: bool,
    /// Inner text placement. The widget rectangle includes the frame and padding.
    pub editor: Option<EditorLine>,
    pub occurrence: avenger_chart::resolve::Occurrence,
    pub traversal: usize,
    /// The id of the widget.
    pub id: String,
    pub target: WidgetTarget,
    /// The title, or empty for a widget without one: a widget's `Title`, Typst markup unless its
    /// syntax is plain, or as plain text the name of a variable.
    pub title: Text,
    pub spec: WidgetSpec,
    pub style: WidgetStyle,
    /// The side of the plot or the concat that the widget stands on. A leaf stands on no side.
    pub side: GuideSide,
    /// The path of the widget leaf whose cell the widget draws in, such as
    /// `root.concat.children[0].widget`, or `None` for a widget that draws in a guide area.
    pub leaf: Option<String>,
    /// The left, top, width, and height of its drawing.
    pub rect: [f32; 4],
    pub clip: Option<Rect>,
}

impl EvaluatedWidget {
    /// The name of the variable, or None for a controlled editor.
    pub fn variable(&self) -> Option<&str> {
        match &self.target {
            WidgetTarget::Variable { variable, .. } => Some(variable),
            WidgetTarget::Controlled => None,
        }
    }

    pub(crate) fn value(&self, variable: Option<&ArrayRef>) -> WidgetValue {
        match (&self.target, &self.spec) {
            (WidgetTarget::Variable { data_type, .. }, spec) => {
                let null = new_null_array(data_type, 1);
                spec.variable_value(variable.unwrap_or(&null))
            }
            (WidgetTarget::Controlled, WidgetSpec::TextInput { value, .. }) => {
                WidgetValue::Text(value.clone().unwrap_or_default())
            }
        }
    }

    /// The scalar that the widget sets its variable to for `value`, or `None` for a controlled
    /// editor or an incompatible value.
    pub fn scalar_for(&self, value: &WidgetValue) -> Option<ArrayRef> {
        let WidgetTarget::Variable { data_type, .. } = &self.target else {
            return None;
        };
        self.spec.scalar(value, data_type)
    }
}

impl WidgetSpec {
    /// Map the stored variable to the control without assigning a default.
    pub fn variable_value(&self, scalar: &ArrayRef) -> WidgetValue {
        match self {
            Self::TextInput { .. } => WidgetValue::Text(
                arrow::util::display::array_value_to_string(scalar, 0).unwrap_or_default(),
            ),
        }
    }

    /// The scalar of `data_type`, the type of the widget's variable, that the widget sets for
    /// `value`.
    pub fn scalar(&self, value: &WidgetValue, data_type: &DataType) -> Option<ArrayRef> {
        match (self, value) {
            (Self::TextInput { .. }, WidgetValue::Text(text) | WidgetValue::Submit(text)) => cast(
                &arrow::array::StringArray::from(vec![text.as_str()]),
                data_type,
            )
            .ok(),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Controls

/// A solved line within an editor frame. Changes to paint or geometry
/// invalidate the cached view without replacing the control or its draft.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EditorLine {
    rect: Rect,
    node: NodeId,
    color: [f32; 4],
    background: Option<[f32; 4]>,
}
impl EditorLine {
    pub(crate) fn new(rect: Rect, node: NodeId, styles: &ComputedStyles) -> Self {
        let style = &styles[node];
        Self {
            rect,
            node,
            color: text_color(style),
            background: style.color(Property::Background).filter(|c| c[3] > 0.),
        }
    }

    pub(crate) fn styled(self, styles: &ComputedStyles) -> Self {
        Self::new(self.rect, self.node, styles)
    }
    fn placed(self, p: &Placed) -> Placed {
        Placed {
            rect: self.rect,
            look: p.look,
        }
    }
}
type ReadLine<State> = Box<dyn Fn(&State) -> EditorLine + Send + Sync>;

/// The avenger-widgets control of a widget's spec, over a value that `State` holds: the
/// evaluator draws one over the value alone, and an app one over its own state.
pub enum Control<State> {
    TextInput(TextInput<State>, Option<ReadLine<State>>),
}

/// The interaction state of a [`Control`].
#[derive(Debug, Default)]
pub enum ControlState {
    #[default]
    None,
    TextInput(TextInputState),
}

/// What a [`Control`] shows.
#[derive(Debug, PartialEq)]
pub enum ControlView {
    TextInput(TextInputView, Option<EditorLine>),
}

impl<State: Send + Sync + 'static> Control<State> {
    /// The control of `widget`, named by its owner and titled by its title, without a title when
    /// its title is empty. It reads its value from the state with `read`, writes edits with
    /// `write`, and calls `settle` on Enter. Returning `None` rejects the submission without
    /// clearing its draft.
    pub fn new<R: Into<Option<Rebuild>>>(
        widget: &EvaluatedWidget,
        read: impl Fn(&State) -> WidgetValue + Send + Sync + 'static,
        write: impl Fn(&mut State, WidgetValue) -> Rebuild + Send + Sync + 'static,
        settle: impl Fn(&mut State, WidgetValue) -> R + Send + Sync + 'static,
    ) -> Self {
        let (id, title, spec) = (widget.id.as_str(), &widget.title, &widget.spec);
        let WidgetSpec::TextInput {
            value,
            placeholder,
            initial_text,
            autofocus: _,
            submit,
            clear,
            submissions,
        } = spec;
        let mut input = TextInput::new(id)
            .placeholder(placeholder)
            .value(move |state| match read(state) {
                WidgetValue::Text(value) => value,
                WidgetValue::Submit(value) => value,
            });
        if !title.source().is_empty() {
            input = input.label(title.clone());
        }
        if *submit {
            input = input.defer_edits(*clear);
            if let Some(seed) = initial_text {
                input = input.initial_text(seed);
            }
        } else {
            input = input.on_change(move |state, text| write(state, WidgetValue::Text(text)));
        }
        if *submit || submissions.is_some() || value.is_some() {
            input = input.on_submit(move |state, text| settle(state, WidgetValue::Submit(text)));
        }
        Self::TextInput(input, None)
    }

    fn fit_state(&self, own: &mut ControlState) {
        if !matches!(own, ControlState::TextInput(_)) {
            *own = ControlState::TextInput(Default::default());
        }
    }
}

impl<State: Send + Sync + 'static> Widget<State> for Control<State> {
    type State = ControlState;
    type View = ControlView;

    fn id(&self) -> &str {
        let Self::TextInput(inner, _) = self;
        Widget::<State>::id(inner)
    }

    fn max_content(&self, direction: Direction, cx: &WidgetContext<'_>) -> f32 {
        let Self::TextInput(inner, _) = self;
        inner.max_content(direction, cx)
    }

    fn height(&self, width: f32, cx: &WidgetContext<'_>) -> Measurement {
        let Self::TextInput(inner, _) = self;
        inner.height(width, cx)
    }

    fn width(&self, height: f32, cx: &WidgetContext<'_>) -> Measurement {
        let Self::TextInput(inner, _) = self;
        inner.width(height, cx)
    }

    fn sync(&self, app: &State, own: &mut ControlState) {
        self.fit_state(own);
        let (Self::TextInput(inner, _), ControlState::TextInput(state)) = (self, own) else {
            unreachable!("fit_state initializes TextInput state");
        };
        inner.sync(app, state)
    }

    fn sync_focus(&self, own: &mut ControlState, focused: bool) -> bool {
        let Self::TextInput(inner, _) = self;
        match own {
            ControlState::TextInput(state) => inner.sync_focus(state, focused),
            ControlState::None => inner.sync_focus(&mut Default::default(), focused),
        }
    }

    fn view(&self, app: &State, own: &ControlState) -> ControlView {
        let Self::TextInput(inner, read) = self;
        let view = match own {
            ControlState::TextInput(own) => inner.view(app, own),
            ControlState::None => inner.view(app, &Default::default()),
        };
        ControlView::TextInput(view, read.as_ref().map(|f| f(app)))
    }

    fn draw(
        &self,
        view: &ControlView,
        placed: &Placed,
        cx: &WidgetContext<'_>,
    ) -> Result<Vec<SceneMark>, WidgetError> {
        let (Self::TextInput(inner, _), ControlView::TextInput(view, line)) = (self, view);
        let Some(line) = line else {
            return inner.draw(view, placed, cx);
        };
        let mut style = cx.style.clone();
        style.label.color = line.color;
        style.background = line.background.unwrap_or(style.background);
        let cx = WidgetContext {
            style: &style,
            ..*cx
        };
        let marks = inner.draw(view, &line.placed(placed), &cx)?;
        // An explicit short frame can leave less than a line of text.
        let Rect {
            x,
            y,
            width,
            height,
        } = line.rect;
        Ok(vec![avenger_scenegraph::marks::group::SceneGroup {
            clip: avenger_scenegraph::marks::group::Clip::Rect {
                x,
                y,
                width,
                height,
            },
            marks,
            ..Default::default()
        }
        .into()])
    }

    fn disposition(
        &self,
        event: &SceneGraphEvent,
        placed: &Placed,
        app: &State,
        own: &ControlState,
    ) -> Disposition {
        let Self::TextInput(inner, _) = self;
        match own {
            ControlState::TextInput(own) => inner.disposition(event, placed, app, own),
            ControlState::None => inner.disposition(event, placed, app, &Default::default()),
        }
    }

    fn cursor(&self, look: Look, own: &ControlState) -> Option<avenger_common::cursor::CursorIcon> {
        let Self::TextInput(input, _) = self;
        match own {
            ControlState::TextInput(state) => input.cursor(look, state),
            ControlState::None => input.cursor(look, &Default::default()),
        }
    }

    fn copy_text<'a>(&self, view: &'a ControlView) -> Option<&'a str> {
        let (Self::TextInput(inner, _), ControlView::TextInput(view, _)) = (self, view);
        inner.copy_text(view)
    }

    fn text_entry(
        &self,
        view: &ControlView,
        placed: &Placed,
        cx: &WidgetContext<'_>,
    ) -> Option<[f32; 4]> {
        let (Self::TextInput(inner, _), ControlView::TextInput(view, line)) = (self, view);
        let at = line.map(|l| l.placed(placed));
        inner.text_entry(view, at.as_ref().unwrap_or(placed), cx)
    }

    fn event(
        &self,
        event: WidgetEvent<'_>,
        placed: &Placed,
        cx: &WidgetContext<'_>,
        app: &mut State,
        own: &mut ControlState,
    ) -> Rebuild {
        self.fit_state(own);
        let Self::TextInput(inner, read) = self;
        let at = read.as_ref().map(|read| read(app).placed(placed));
        let placed = at.as_ref().unwrap_or(placed);
        let ControlState::TextInput(state) = own else {
            unreachable!("fit_state initializes TextInput state");
        };
        inner.event(event, placed, cx, app, state)
    }
}

// ---------------------------------------------------------------------------------------------
// Preparing and drawing

/// The style of a widget from the computed styles of its nodes: the font and the color of its
/// title, its `accent-color` when not `auto`, and from the outline of the `widget`, the focus
/// ring that it draws while it has keyboard focus. The rest starts from the light or the dark
/// widget style, by the reader's color scheme.
pub(crate) fn widget_style(styles: &ComputedStyles, nodes: &WidgetNodes) -> WidgetStyle {
    let own = own_widget_style(styles);
    let text = |node: NodeId| {
        let style = &styles[node];
        TextStyle {
            font_family: font_family(style),
            font_size: style.font_size(),
            font_weight: font_weight(style),
            font_style: font_style(style),
            color: text_color(style),
        }
    };
    let mut widget = WidgetStyle {
        title: text(nodes.title),
        label: text(nodes.widget),
        readout: text(nodes.widget),
        ..own
    };
    if let Some(accent) = styles[nodes.widget].color(Property::AccentColor) {
        widget.accent = Palette::shaded(
            Paint {
                fill: accent,
                border: accent,
                foreground: widget.accent.normal.foreground,
            },
            shade(accent, 0.85),
            shade(accent, 0.72),
            widget.background,
        );
    }
    let ring = focus_ring(&styles[nodes.widget], &widget);
    widget.focus_width = ring.width;
    widget.focus_offset = ring.offset;
    widget.focus_color = ring.color;
    widget
}

/// A focus ring: its width, its offset outside what it surrounds, and its color.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FocusRing {
    pub width: f32,
    pub offset: f32,
    pub color: [f32; 4],
}

/// The focus ring of the outline of `style`, from the ring of `own`, a widget style: `auto`
/// keeps its style and its color, and `outline-style: none` gives a ring of no width.
pub(crate) fn focus_ring(style: &ComputedStyle, own: &WidgetStyle) -> FocusRing {
    FocusRing {
        width: match style.keyword(Property::OutlineStyle) {
            Some("none") => 0.0,
            _ => (style.number(Property::OutlineWidth)).unwrap_or(own.focus_width),
        },
        offset: (style.number(Property::OutlineOffset)).unwrap_or(own.focus_offset),
        color: style
            .color(Property::OutlineColor)
            .unwrap_or(own.focus_color),
    }
}

/// The widget style of the reader's color scheme, whose focus ring the ring of a focusable
/// instance of a component takes.
pub(crate) fn own_widget_style(styles: &ComputedStyles) -> WidgetStyle {
    match styles.preferences().color_scheme {
        avenger_style::ColorScheme::Light => WidgetStyle::default(),
        avenger_style::ColorScheme::Dark => WidgetStyle::dark(),
    }
}

/// `color` darkened by `amount`, as the hovered and the pressed paints of a widget's part shade its
/// fill.
fn shade([r, g, b, a]: [f32; 4], amount: f32) -> [f32; 4] {
    [r * amount, g * amount, b * amount, a]
}

/// Where a prepared widget draws.
pub(crate) enum WidgetPlace {
    /// The guide area of the node that holds the plots that declare it, by the node's path.
    Guide { owner: String },
    /// The cell of a widget leaf, by its position in `Tree::leaves`.
    Leaf(usize),
}

/// A widget prepared without a size in one place: its evaluated form without rectangles, where it
/// stands, its measure, and its control over its value alone.
pub(crate) struct PreparedWidget {
    pub(crate) group: usize,
    pub(crate) evaluated: EvaluatedWidget,
    pub(crate) place: WidgetPlace,
    pub(crate) side: GuideSide,
    /// The gap between the widget and what stands inside it.
    pub(crate) offset: f32,
    /// The computed `width` of the widget, or `None` for `auto`.
    pub(crate) width: Option<f32>,
    /// The preferred width of the widget, its `width` or the width of its content, and the
    /// height that it needs at that width.
    pub(crate) preferred: [f32; 2],
    control: Control<WidgetValue>,
}

/// What preparing the widgets reads.
pub(crate) struct WidgetInputs<'a> {
    pub(crate) chart: &'a Chart,
    pub(crate) resolved: &'a Resolved<'a>,
    pub(crate) styles: &'a ComputedStyles,
    /// The nodes of each widget, by its position in `Resolved::widgets`.
    pub(crate) nodes: &'a [WidgetNodes],
    pub(crate) engine: &'a LabelEngine,
}

/// The spec of `group`, or the reason that the widget does not draw.
fn spec(group: &WidgetGroup) -> Result<WidgetSpec, String> {
    let kind = (group.widget.kind.as_ref()).ok_or("the widget has no kind")?;
    let widget::Kind::TextInput(input) = kind;
    Ok(WidgetSpec::TextInput {
        value: input.value.clone(),
        placeholder: input.placeholder.clone(),
        initial_text: input.initial_text.clone(),
        autofocus: input.autofocus(),
        submit: input.update() == proto::TextInputUpdate::Submit,
        clear: input.clear_on_submit(),
        submissions: input.submissions.clone(),
    })
}

/// The widgets of a chart in each place that they draw in. A widget whose node is hidden does not
/// draw there.
pub(crate) fn widgets(
    inputs: &WidgetInputs,
    warnings: &mut Vec<EvalWarning>,
) -> Vec<PreparedWidget> {
    let tree = &inputs.resolved.tree;
    let mut prepared = Vec::new();
    for (index, group) in inputs.resolved.widgets.iter().enumerate() {
        // The one place of the widget: the guide area of the node that holds its plots, or the
        // cell of its leaf.
        let place = match group.members[0].site {
            WidgetSite::Leaf(leaf) => WidgetPlace::Leaf(leaf),
            WidgetSite::Plot(_) => WidgetPlace::Guide {
                owner: group.owner.clone(),
            },
        };
        let nodes = &inputs.nodes[index];
        if inputs.styles[nodes.widget].is_hidden() {
            continue;
        }
        let variable = group.widget.variable().and_then(|name| {
            let mut declared = inputs.chart.variables().iter();
            let declared = declared.find(|variable| variable.name == *name)?;
            let initial = declared.initial.as_ref()?;
            Some((name, inputs.chart.value(initial).data_type().clone()))
        });
        let spec = match spec(group) {
            Ok(spec) => spec,
            Err(reason) => {
                let member = &group.members[0];
                warnings.push(EvalWarning::NotDrawn {
                    path: tree.widget_path(member.site, member.index),
                    reason,
                });
                continue;
            }
        };
        let target = match variable {
            Some((variable, data_type)) => WidgetTarget::Variable {
                variable: variable.to_string(),
                data_type,
            },
            None => WidgetTarget::Controlled,
        };
        let style = &inputs.styles[nodes.widget];
        let declared = group.widget.title.as_ref();
        let title = match (crate::guides::authored(declared), &target) {
            // The enclosing component already presents the caption.
            _ if group.delegated || inputs.styles[nodes.title].is_hidden() => Text::plain(""),
            (Some(title), _) => Text::new(
                title.text.as_str(),
                crate::guides::title_syntax(Some(title)),
            ),
            (None, WidgetTarget::Variable { variable, .. }) => Text::plain(variable.as_str()),
            (None, WidgetTarget::Controlled) => Text::plain(""),
        };
        let side = crate::guides::side(style);
        let mut appearance = widget_style(inputs.styles, nodes);
        if group.delegated {
            appearance.focus_width = 0.;
            appearance.border_width = 0.;
            appearance.button_padding = [0.; 2];
            appearance.neutral.normal.fill = [0.; 4];
            appearance.neutral.normal.border = [0.; 4];
        }
        let evaluated = EvaluatedWidget {
            in_panel: false,
            delegated: group.delegated,
            editor: None,
            occurrence: group.occurrence.clone(),
            traversal: group.traversal,
            id: group.id.clone(),
            target: target.clone(),
            title,
            spec: spec.clone(),
            style: appearance,
            side,
            leaf: match &place {
                WidgetPlace::Leaf(leaf) => Some(tree.leaves[*leaf].path.clone()),
                WidgetPlace::Guide { .. } => None,
            },
            rect: [0.0; 4],
            clip: None,
        };
        let control = Control::new(
            &evaluated,
            WidgetValue::clone,
            |_, _| Rebuild::none(),
            |_, _| Rebuild::none(),
        );
        let cx = WidgetContext {
            engine: inputs.engine,
            style: &evaluated.style,
        };
        let width = style.number(Property::Width);
        let preferred = width.unwrap_or_else(|| control.max_content(Direction::Horizontal, &cx));
        prepared.push(PreparedWidget {
            group: index,
            place,
            side,
            offset: style_number(style, Property::Offset),
            width,
            preferred: [preferred, control.height(preferred, &cx).size],
            control,
            evaluated,
        });
    }
    prepared
}

impl PreparedWidget {
    /// The path of the node that holds the plots of the widget's group, or `None` for a widget
    /// of a leaf.
    pub(crate) fn owner(&self) -> Option<&str> {
        match &self.place {
            WidgetPlace::Guide { owner, .. } => Some(owner),
            WidgetPlace::Leaf(_) => None,
        }
    }

    /// The length of the widget along its side and its thickness across it, in a guide area: its
    /// preferred width and the height that it needs at that width.
    pub(crate) fn extent(&self) -> [f32; 2] {
        let [width, height] = self.preferred;
        match self.side.is_vertical() {
            true => [height, width],
            false => [width, height],
        }
    }

    /// The height that the widget needs at `width`, as the measure of its control gives it.
    pub(crate) fn height(&self, engine: &LabelEngine, width: f32) -> Measurement {
        let style = &self.evaluated.style;
        self.control.height(width, &WidgetContext { engine, style })
    }

    /// The least width of the widget at `height`, as the measure of its control gives it.
    pub(crate) fn min_width(&self, engine: &LabelEngine, height: f32) -> Measurement {
        let style = &self.evaluated.style;
        self.control.width(height, &WidgetContext { engine, style })
    }

    /// The marks of the widget at `value` in `slot`, with the rectangle that it draws in. A leaf
    /// draws at the size of `slot`, its box. A widget of a guide area draws from the start of
    /// `slot`, its slab's rectangle past its offset, along its side, and never longer than its
    /// preferred length.
    pub(crate) fn draw(
        &self,
        engine: &LabelEngine,
        value: &WidgetValue,
        slot: [f32; 4],
        in_box: bool,
        editor: Option<EditorLine>,
    ) -> Result<(Vec<SceneMark>, [f32; 4]), EvalError> {
        let cx = WidgetContext {
            engine,
            style: &self.evaluated.style,
        };
        let [x, y, width, height] = slot;
        let [length, _] = self.extent();
        let rect = if in_box {
            slot
        } else if self.side.is_vertical() {
            [x, y, width, height.min(length)]
        } else {
            [x, y, width.min(length), height]
        };
        let placed = Placed {
            rect: Rect::new(rect[0], rect[1], rect[2], rect[3]),
            look: Look {
                enabled: true,
                ..Look::default()
            },
        };
        let mut view = self.control.view(value, &ControlState::None);
        let ControlView::TextInput(_, line) = &mut view;
        *line = editor;
        let marks = (self.control.draw(&view, &placed, &cx))
            .map_err(|error| EvalError::Unsupported(format!("a widget that draws: {error}")))?;
        Ok((marks, rect))
    }
}
