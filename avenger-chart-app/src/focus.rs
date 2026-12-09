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

    /// The Tab key without a focus enters the cycle of the instances, when the chart has a
    /// focusable instance.
    fn tab_elsewhere(&self, app: &ChartAppState) -> bool {
        !app.stops.is_empty()
    }
}
