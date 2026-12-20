//! The keyboard focus of a chart app: one focus for its chart, which a focusable instance of a
//! component or a widget holds. The widgets tool keeps the focus of the widgets here, through
//! [`Host`], and the capture of the events moves the focus of the instances.

use avenger_chart_eval::{EvaluatedPlot, FocusDefinition, WidgetSpec};
use avenger_widgets::{FocusHost, HostFocus, WidgetFocus};
use std::sync::Arc;

use crate::state::ChartAppState;

/// What holds the keyboard focus of a chart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum KeyboardFocus {
    /// A widget, by its position in the current list.
    Widget(WidgetFocus),
    /// A component or tool, by its qualified id and repeated panel.
    Instance(Instance),
}

pub(crate) use avenger_chart::resolve::Occurrence as Instance;

fn visible([x, y, w, h]: [f32; 4], clip: Option<avenger_layout::Rect>) -> bool {
    w > 0. && h > 0. && clip.is_none_or(|c| c.overlaps(avenger_layout::Rect::new(x, y, w, h)))
}

pub(crate) fn visible_widget(widget: &avenger_chart_eval::EvaluatedWidget) -> bool {
    visible(widget.rect, widget.clip)
}

pub(crate) fn component(b: &avenger_chart_eval::EvaluatedBox) -> Option<Instance> {
    b.component
        .as_ref()
        .filter(|_| visible(b.rect, b.clip))
        .cloned()
}

/// One owner may have visible fragments in multiple facets of the same call.
pub(crate) fn boxes<'a>(
    state: &'a ChartAppState,
    owner: &'a Instance,
) -> impl Iterator<Item = &'a avenger_chart_eval::EvaluatedBox> + Clone {
    state
        .boxes
        .iter()
        .filter(move |b| b.component.as_ref() == Some(owner) && visible(b.rect, b.clip))
}

/// Rebuilt with the layout and shared with hosts predicting queued Tab presses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Stop {
    pub focus: KeyboardFocus,
    pub definition: Option<FocusDefinition>,
    keys: KeyUse,
}

/// The first appearance of an owner fixes its position, even across inner facets.
pub(crate) fn stops(state: &ChartAppState) -> Arc<[Stop]> {
    let dropdowns: std::collections::HashSet<_> = state
        .boxes
        .iter()
        .filter_map(|b| b.dropdown.as_deref())
        .filter(|d| !d.disabled)
        .map(|d| &d.owner)
        .collect();
    let mut ordered = Vec::new();
    for b in state.boxes.iter().filter(|b| !b.delegated) {
        if let Some(owner) = component(b) {
            let keys = if dropdowns.contains(&owner) {
                KeyUse::Dropdown
            } else {
                KeyUse::Navigation
            };
            ordered.push((
                b.traversal,
                Stop {
                    focus: KeyboardFocus::Instance(owner),
                    definition: b.definition.clone(),
                    keys,
                },
            ));
        }
    }
    for plot in &state.plots {
        if plot.input_bounds().is_some() {
            for tool in &plot.focus_tools {
                ordered.push((
                    plot.traversal,
                    Stop {
                        focus: KeyboardFocus::Instance(tool.owner.clone()),
                        definition: Some(tool.definition.clone()),
                        keys: KeyUse::Navigation,
                    },
                ));
            }
        }
    }
    for (widget, w) in state.widgets().iter().enumerate() {
        if visible_widget(w) && state.controls.list.can_focus(widget, state) {
            ordered.push((
                w.traversal,
                Stop {
                    focus: KeyboardFocus::Widget(WidgetFocus {
                        widget,
                        visible: true,
                    }),
                    definition: None,
                    keys: match w.spec {
                        WidgetSpec::TextInput { .. } => KeyUse::Text,
                        WidgetSpec::Slider { .. } | WidgetSpec::RangeSlider { .. } => {
                            KeyUse::Navigation
                        }
                        _ => KeyUse::Other,
                    },
                },
            ));
        }
    }
    ordered.sort_by_key(|(order, _)| *order);
    let mut seen = std::collections::HashSet::new();
    ordered
        .into_iter()
        .filter_map(|(_, stop)| match &stop.focus {
            KeyboardFocus::Instance(owner) if !seen.insert(owner.clone()) => None,
            _ => Some(stop),
        })
        .collect()
}

pub(crate) fn instance_at(plot: &EvaluatedPlot, name: Option<&str>) -> Option<Instance> {
    plot.input_bounds()?;
    if let Some(owner) = name
        .and_then(|name| {
            plot.layers
                .iter()
                .position(|l| l.marks.iter().any(|m| m == name))
        })
        .and_then(|layer| {
            plot.focus_tools
                .iter()
                .rev()
                .find(|t| t.layers.contains(&layer))
        })
    {
        return Some(owner.owner.clone());
    }
    match plot.focus_tools.as_slice() {
        [tool] => Some(tool.owner.clone()),
        _ => None,
    }
}

impl KeyboardFocus {
    pub(crate) fn owner<'a>(&'a self, state: &'a ChartAppState) -> Option<&'a Instance> {
        match self {
            Self::Instance(id) => Some(id),
            Self::Widget(f) => state
                .widgets()
                .get(f.widget)
                .filter(|w| w.delegated)
                .map(|w| &w.occurrence),
        }
    }

    pub(crate) fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Widget(a), Self::Widget(b)) => a.widget == b.widget,
            _ => self == other,
        }
    }

    pub(crate) fn occurrence<'a>(&'a self, state: &'a ChartAppState) -> Option<&'a Instance> {
        match self {
            Self::Instance(id) => Some(id),
            Self::Widget(f) => state.widgets().get(f.widget).map(|w| &w.occurrence),
        }
    }
}

fn position(state: &ChartAppState) -> Option<usize> {
    let focus = state.keyboard.as_ref()?;
    state.stops.iter().position(|s| s.focus.same(focus))
}

fn destination(count: usize, current: Option<usize>, forward: bool) -> Option<usize> {
    match (current, forward) {
        (None, true) => (count > 0).then_some(0),
        (None, false) => count.checked_sub(1),
        (Some(i), true) => (i + 1 < count).then_some(i + 1),
        (Some(i), false) => i.checked_sub(1),
    }
}

pub(crate) fn next(state: &ChartAppState, forward: bool) -> Option<&KeyboardFocus> {
    state
        .stops
        .get(destination(state.stops.len(), position(state), forward)?)
        .map(|s| &s.focus)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyUse {
    Dropdown,
    Text,
    Navigation,
    Other,
}

/// The keys that a chart keeps from its page, so a page stops the browser's own action of each,
/// as the move of the page's focus at the Tab key and the scroll at Space and the arrow keys.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeptKeys {
    /// The Tab key moves the focus to an instance or a widget of the chart.
    pub tab: bool,
    /// Shift and the Tab key move the focus to an instance or a widget of the chart.
    pub shift_tab: bool,
    /// Something in the chart has the keyboard focus, which reads Space and the arrow keys.
    pub focused: bool,
    /// A text editor takes navigation and clipboard shortcuts.
    pub text_input: bool,
    /// The focused control uses Home, End and page navigation keys.
    pub navigation: bool,
    pub dropdown: bool,
    pub expanded: bool,
    stops: Arc<[Stop]>,
    current: Option<usize>,
}

impl KeptKeys {
    fn select(&mut self, current: Option<usize>) {
        self.current = current;
        self.focused = current.is_some();
        let kind = current.map(|i| self.stops[i].keys);
        self.text_input = kind == Some(KeyUse::Text);
        self.dropdown = kind == Some(KeyUse::Dropdown);
        self.navigation = self.dropdown || kind == Some(KeyUse::Navigation);
        self.expanded = false;
        self.tab = destination(self.stops.len(), current, true).is_some();
        self.shift_tab = destination(self.stops.len(), current, false).is_some();
    }

    /// Predict the boundary synchronously while earlier input is still in the web queue.
    pub fn advance(&mut self, forward: bool) {
        self.select(destination(self.stops.len(), self.current, forward));
    }

    /// A blur can still be in the queue when the canvas receives focus again.
    pub fn blur(&mut self) {
        self.select(None);
    }
}

pub(crate) fn kept_keys(state: &ChartAppState) -> KeptKeys {
    let mut keys = KeptKeys {
        stops: state.stops.clone(),
        ..KeptKeys::default()
    };
    keys.select(position(state));
    keys.expanded = state.popup.list().is_some();
    keys
}

/// The focus host of the widgets tool of a chart app, which keeps the focus of the widgets in
/// the app beside the focus of the instances.
pub(crate) struct Host;

impl FocusHost<ChartAppState> for Host {
    fn focus(&self, app: &ChartAppState) -> HostFocus {
        if let Some(widget) = app.capture.widget {
            return widget.map_or(HostFocus::Nothing, HostFocus::Widget);
        }
        match &app.keyboard {
            None => HostFocus::Nothing,
            Some(KeyboardFocus::Widget(focus)) => HostFocus::Widget(*focus),
            Some(KeyboardFocus::Instance(_)) => HostFocus::Elsewhere,
        }
    }

    fn set(&self, app: &mut ChartAppState, focus: Option<WidgetFocus>) {
        // Widget callbacks run during dispatch. Commit the move after logging the input.
        app.capture.widget = Some(focus);
    }

    fn tab_widget(&self, app: &ChartAppState, forward: bool) -> Option<usize> {
        match next(app, forward)? {
            KeyboardFocus::Widget(f) => Some(f.widget),
            KeyboardFocus::Instance(_) => None,
        }
    }

    fn canceled_key(&self, app: &ChartAppState, key: &avenger_eventstream::window::KeyId) -> bool {
        app.capture.canceled(key)
    }
}
