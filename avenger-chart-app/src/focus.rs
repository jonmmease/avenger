//! The keyboard focus of a chart app: one focus for its chart, which a focusable instance of a
//! component or a widget holds. The widgets tool keeps the focus of the widgets here, through
//! [`Host`], and the capture of the events moves the focus of the instances.

use avenger_chart_eval::{EvaluatedPlot, FocusDefinition};
use std::sync::Arc;

use crate::state::ChartAppState;

/// What holds the keyboard focus of a chart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum KeyboardFocus {
    /// A component, layout primitive, or tool, by its qualified id and repeated panel.
    Instance(Instance),
}

pub(crate) use avenger_chart::resolve::Occurrence as Instance;

fn visible([x, y, w, h]: [f32; 4], clip: Option<avenger_layout::Rect>) -> bool {
    w > 0. && h > 0. && clip.is_none_or(|c| c.overlaps(avenger_layout::Rect::new(x, y, w, h)))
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
    let mut ordered = Vec::new();
    for b in state.boxes.iter().filter(|b| !b.delegated) {
        if let Some(owner) = component(b) {
            let keys = if b.text_input.is_some() {
                KeyUse::Text
            } else if b.listbox.as_ref().is_some_and(|list| !list.inline) {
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
    ordered.sort_by_key(|(order, _)| *order);
    let mut seen = std::collections::HashSet::new();
    ordered
        .into_iter()
        .filter_map(|(_, stop)| {
            let KeyboardFocus::Instance(owner) = &stop.focus;
            seen.insert(owner.clone()).then_some(stop)
        })
        .collect()
}

pub(crate) fn reconcile(state: &mut ChartAppState, time: i64) {
    let stops = stops(state);
    let next = state.keyboard.clone().filter(|focus| {
        let Some(next) = stops.iter().find(|s| s.focus.same(focus)) else {
            return false;
        };
        state
            .stops
            .iter()
            .any(|old| old.focus.same(focus) && old.definition == next.definition)
    });
    state.stops = stops;
    crate::events::move_focus(state, next, None, time);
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
    pub(crate) fn owner<'a>(&'a self, _state: &'a ChartAppState) -> Option<&'a Instance> {
        let Self::Instance(id) = self;
        Some(id)
    }

    pub(crate) fn same(&self, other: &Self) -> bool {
        self == other
    }

    pub(crate) fn occurrence<'a>(&'a self, _state: &'a ChartAppState) -> Option<&'a Instance> {
        let Self::Instance(id) = self;
        Some(id)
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
    keys.expanded = state.popup.is_open();
    keys
}
