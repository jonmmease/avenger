//! The keyboard focus of a chart app: one focus for its chart, which a focusable instance of a
//! component or a widget holds. The widgets tool keeps the focus of the widgets here, through
//! [`Host`], and the capture of the events moves the focus of the instances.

use avenger_chart_eval::EvaluatedPlot;
use avenger_widgets::{FocusHost, HostFocus, WidgetFocus};

use crate::state::ChartAppState;

/// What holds the keyboard focus of a chart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum KeyboardFocus {
    /// A widget, by its slot in the widgets tool.
    Widget(WidgetFocus),
    /// A focusable instance of a component, by its id.
    Instance(String),
}

/// The ids of the focusable instances of `plots`, in the order of the chart's composition, each
/// once: an instance of a grouped call or of several cells is one stop.
pub(crate) fn stops(plots: &[EvaluatedPlot]) -> Vec<String> {
    let mut stops: Vec<String> = Vec::new();
    let layers = plots.iter().flat_map(|plot| &plot.layers);
    for layer in layers.filter(|layer| layer.focusable) {
        if !stops.contains(&layer.component) {
            stops.push(layer.component.clone());
        }
    }
    stops
}

/// The focusable instance whose marks draw the mark `name`, or whose layer is in the plot at
/// `plot`, for a press there.
pub(crate) fn instance_at(
    plots: &[EvaluatedPlot],
    name: Option<&str>,
    plot: Option<usize>,
) -> Option<String> {
    let focusable = |layer: &&avenger_chart_eval::EvaluatedLayer| layer.focusable;
    let drawing = name.and_then(|name| {
        let layers = plots.iter().flat_map(|plot| &plot.layers);
        (layers.filter(focusable)).find(|layer| layer.marks.iter().any(|mark| mark == name))
    });
    let holding = || {
        let plot = plots.get(plot?)?;
        plot.layers.iter().find(focusable)
    };
    drawing
        .or_else(holding)
        .map(|layer| layer.component.clone())
}

/// The id of what has the focus: the instance's id, or the widget's id.
pub(crate) fn focused_id(state: &ChartAppState) -> Option<String> {
    id_of(state, state.keyboard.as_ref()?)
}

/// The id of what `focus` holds: the instance's id, or the widget's id.
pub(crate) fn id_of(state: &ChartAppState, focus: &KeyboardFocus) -> Option<String> {
    match focus {
        KeyboardFocus::Instance(id) => Some(id.clone()),
        KeyboardFocus::Widget(focus) => state.slot_widget_id(focus.widget),
    }
}

/// The keys that a chart keeps from its page, so a page stops the browser's own action of each,
/// as the move of the page's focus at the Tab key and the scroll at Space and the arrow keys.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeptKeys {
    /// The Tab key moves the focus to an instance or a widget of the chart.
    pub tab: bool,
    /// Shift and the Tab key move the focus to an instance or a widget of the chart.
    pub shift_tab: bool,
    /// Something in the chart has the keyboard focus, which reads Space and the arrow keys.
    pub focused: bool,
}

/// The keys that the chart of `state` keeps from its page. The Tab key moves through one cycle
/// of the focusable instances followed by the widgets: forward enters the instances then the
/// widgets, and backward enters the widgets then the instances. Every widget that draws is a stop
/// of the widgets tool.
pub(crate) fn kept_keys(state: &ChartAppState) -> KeptKeys {
    let stops = &state.stops;
    let widgets = state.controls.stops();
    let next = |forward: bool| match &state.keyboard {
        None => !stops.is_empty() || widgets > 0,
        Some(KeyboardFocus::Instance(id)) => {
            let at = stops.iter().position(|stop| stop == id);
            at.is_some_and(|at| match forward {
                true => at + 1 < stops.len() || widgets > 0,
                false => at > 0,
            })
        }
        Some(KeyboardFocus::Widget(focus)) => match forward {
            true => focus.widget + 1 < widgets,
            false => focus.widget > 0 || !stops.is_empty(),
        },
    };
    KeptKeys {
        tab: next(true),
        shift_tab: next(false),
        focused: state.keyboard.is_some(),
    }
}

/// The focus host of the widgets tool of a chart app, which keeps the focus of the widgets in
/// the app beside the focus of the instances.
pub(crate) struct Host;

impl FocusHost<ChartAppState> for Host {
    fn focus(&self, app: &ChartAppState) -> HostFocus {
        match &app.keyboard {
            None => HostFocus::Nothing,
            Some(KeyboardFocus::Widget(focus)) => HostFocus::Widget(*focus),
            Some(KeyboardFocus::Instance(_)) => HostFocus::Elsewhere,
        }
    }

    fn set(&self, app: &mut ChartAppState, focus: Option<WidgetFocus>) {
        app.keyboard = focus.map(KeyboardFocus::Widget);
    }

    /// The Tab cycle puts focusable instances before widgets: forward from nothing enters the
    /// instances first, forward from the last instance hands off to the widgets, and backward
    /// from nothing enters the widgets first.
    fn tab_elsewhere(&self, app: &ChartAppState, forward: bool) -> bool {
        let has_widgets = app.controls.stops() > 0;
        match (&app.keyboard, forward) {
            (None, true) => !app.stops.is_empty(),
            (None, false) => !has_widgets && !app.stops.is_empty(),
            (Some(KeyboardFocus::Instance(id)), true) => {
                let at_last = app.stops.last().is_some_and(|last| last == id);
                !(at_last && has_widgets)
            }
            (Some(KeyboardFocus::Instance(_)), false) => true,
            (Some(KeyboardFocus::Widget(_)), _) => false,
        }
    }
}
