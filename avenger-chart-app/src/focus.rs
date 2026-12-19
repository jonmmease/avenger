//! The keyboard focus of a chart app: one focus for its chart, which a focusable instance of a
//! component or a widget holds. The widgets tool keeps the focus of the widgets here, through
//! [`Host`], and the capture of the events moves the focus of the instances.

use avenger_chart_eval::EvaluatedPlot;
use avenger_widgets::{FocusHost, HostFocus, WidgetFocus};

use crate::state::ChartAppState;

/// What holds the keyboard focus of a chart.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum KeyboardFocus {
    /// A widget, by its position in the current list.
    Widget(WidgetFocus),
    /// A focusable instance of a component, by its id.
    Instance(Instance),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Instance {
    pub id: String,
    pub panel: Option<Vec<u8>>,
}

fn visible([x, y, w, h]: [f32; 4], clip: Option<avenger_layout::Rect>) -> bool {
    clip.is_none_or(|c| c.overlaps(avenger_layout::Rect::new(x, y, w, h)))
}

pub(crate) fn visible_widget(widget: &avenger_chart_eval::EvaluatedWidget) -> bool {
    visible(widget.rect, widget.clip)
}

pub(crate) fn component(b: &avenger_chart_eval::EvaluatedBox) -> Option<Instance> {
    if !visible(b.rect, b.clip) {
        return None;
    }
    Some(Instance {
        id: b.component.clone()?,
        panel: b.repeated.then(|| b.panel.clone()),
    })
}

/// One stop per component and panel, in composition order.
pub(crate) fn stops(
    plots: &[EvaluatedPlot],
    boxes: &[avenger_chart_eval::EvaluatedBox],
) -> Vec<Instance> {
    let mut stops = Vec::new();
    let mut add = |target| {
        if !stops.contains(&target) {
            stops.push(target);
        }
    };
    let mut views = boxes.iter().peekable();
    for (index, plot) in plots.iter().enumerate() {
        while let Some(view) = views.next_if(|b| b.plots_before <= index) {
            if let Some(target) = component(view) {
                add(target);
            }
        }
        if plot.input_bounds().is_none() {
            continue;
        }
        for layer in plot.layers.iter().filter(|layer| layer.focusable) {
            let target = Instance {
                id: layer.component.clone(),
                panel: layer.repeated.then(|| plot.identity.panel_key()),
            };
            add(target);
        }
    }
    views.filter_map(component).for_each(add);
    stops
}

pub(crate) fn instance_at(
    plots: &[EvaluatedPlot],
    name: Option<&str>,
    plot: Option<usize>,
) -> Option<Instance> {
    let drawing = name.and_then(|name| {
        plots
            .iter()
            .enumerate()
            .filter(|(i, _)| plot.is_none_or(|at| at == *i))
            .find_map(|(_, p)| {
                p.layers
                    .iter()
                    .find(|l| l.focusable && l.marks.iter().any(|m| m == name))
                    .map(|l| (p, l))
            })
    });
    let holding = || {
        let p = plots.get(plot?)?;
        Some((p, p.layers.iter().find(|l| l.focusable)?))
    };
    let (plot, layer) = drawing.or_else(holding)?;
    plot.input_bounds()?;
    Some(Instance {
        id: layer.component.clone(),
        panel: layer.repeated.then(|| plot.identity.panel_key()),
    })
}

/// The id of what has the focus: the instance's id, or the widget's id.
pub(crate) fn focused_id(state: &ChartAppState) -> Option<String> {
    id_of(state, state.keyboard.as_ref()?)
}

/// The id of what `focus` holds: the instance's id, or the widget's id.
pub(crate) fn id_of(state: &ChartAppState, focus: &KeyboardFocus) -> Option<String> {
    match focus {
        KeyboardFocus::Instance(id) => Some(id.id.clone()),
        KeyboardFocus::Widget(focus) => state
            .widgets()
            .get(focus.widget)
            .map(|widget| widget.id.clone()),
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
    /// A text editor takes navigation and clipboard shortcuts.
    pub text_input: bool,
    /// Escape restores a draft and keeps keyboard focus.
    pub revert: bool,
}

/// The keys that the chart of `state` keeps from its page. The Tab key moves through one cycle
/// of the focusable instances followed by the widgets: forward enters the instances then the
/// widgets, and backward enters the widgets then the instances. Every widget that draws is a stop
/// of the widgets tool.
pub(crate) fn kept_keys(state: &ChartAppState) -> KeptKeys {
    let stops = &state.stops;
    let widgets = state.widgets();
    let has_widgets = widgets.iter().any(visible_widget);
    let next = |forward: bool| match &state.keyboard {
        None => !stops.is_empty() || has_widgets,
        Some(KeyboardFocus::Instance(id)) => {
            let at = stops.iter().position(|stop| stop == id);
            at.is_some_and(|at| match forward {
                true => at + 1 < stops.len() || has_widgets,
                false => at > 0,
            })
        }
        Some(KeyboardFocus::Widget(focus)) => match forward {
            true => widgets.iter().skip(focus.widget + 1).any(visible_widget),
            false => widgets.iter().take(focus.widget).any(visible_widget) || !stops.is_empty(),
        },
    };
    let editor = match &state.keyboard {
        Some(KeyboardFocus::Widget(focus)) => {
            state
                .widgets()
                .get(focus.widget)
                .and_then(|widget| match widget.spec {
                    avenger_chart_eval::WidgetSpec::TextInput { submit, .. } => Some(submit),
                    _ => None,
                })
        }
        _ => None,
    };
    KeptKeys {
        tab: next(true),
        shift_tab: next(false),
        focused: state.keyboard.is_some(),
        text_input: editor.is_some(),
        revert: editor == Some(true),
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
        let has_widgets = app.widgets().iter().any(visible_widget);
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
