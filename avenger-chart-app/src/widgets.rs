//! The widgets of the last chart evaluation, in drawing and Tab order.

use avenger_chart_eval::{Control, EvaluatedWidget, WidgetValue, Written};
use avenger_eventstream::stream::Rebuild;
use avenger_layout::Rect;
use avenger_widgets::{WidgetList, Widgets};

use crate::{
    focus::KeyboardFocus,
    state::{ChartAppState, ChartChange},
    BRUSH_SCENE, CHART_SCENE, TOOLTIP_SCENE, WIDGET_SCENE,
};

#[derive(Default)]
pub(crate) struct WidgetControls {
    pub(crate) widgets: Vec<EvaluatedWidget>,
    list: WidgetList<ChartAppState>,
    drag_start: Option<(String, arrow::array::ArrayRef)>,
    editors: crate::updates::Editors,
    pub(crate) pending: Option<crate::updates::Editors>,
}

impl WidgetControls {
    pub(crate) fn new(editors: crate::updates::Editors) -> Self {
        Self {
            editors,
            ..Self::default()
        }
    }

    /// Keep the controls across layout and value changes. On a new definition, keep
    /// interaction state only for the same widget writing to the same target.
    pub(crate) fn set(
        &mut self,
        widgets: Vec<EvaluatedWidget>,
        keyboard: &mut Option<KeyboardFocus>,
        host_focused: bool,
    ) {
        let old_editors = self
            .pending
            .take()
            .map(|next| std::mem::replace(&mut self.editors, next));
        let appeared = |id: &str| {
            old_editors
                .as_ref()
                .is_some_and(|old| old.generation(id) != self.editors.generation(id))
        };
        let unchanged = self.widgets.len() == widgets.len()
            && self.widgets.iter().zip(&widgets).all(|(a, b)| {
                a.id == b.id
                    && !appeared(&a.id)
                    && a.target == b.target
                    && a.spec == b.spec
                    && a.title == b.title
                    && a.style == b.style
                    && a.side == b.side
                    && a.leaf == b.leaf
            });
        let old = std::mem::replace(&mut self.widgets, widgets);
        if unchanged {
            if matches!(keyboard, Some(KeyboardFocus::Widget(focus)) if !crate::focus::visible_widget(&self.widgets[focus.widget]))
            {
                *keyboard = None;
            }
            return;
        }

        let mut list = WidgetList::default();
        for (index, widget) in self.widgets.iter().enumerate() {
            list.push_styled(control(index, widget), widget.style.clone());
            if let Some(i) = self.list.index(&widget.id) {
                if appeared(&widget.id) || !same_binding(&old[i], widget) {
                    list.reset(&widget.id);
                }
            }
        }
        if let Some(KeyboardFocus::Widget(focus)) = keyboard {
            match list
                .remap(&self.list, focus.widget)
                .filter(|&i| crate::focus::visible_widget(&self.widgets[i]))
            {
                Some(i) => focus.widget = i,
                None => *keyboard = None,
            }
        }
        self.list = list;
        if !host_focused || matches!(keyboard, Some(KeyboardFocus::Widget(_))) {
            return;
        }
        if let Some(widget) = self.widgets.iter().position(|w| {
            matches!(
                w.spec,
                avenger_chart_eval::WidgetSpec::TextInput {
                    autofocus: true,
                    ..
                }
            ) && w.rect[2] > 0.
                && w.rect[3] > 0.
                && crate::focus::visible_widget(w)
                && appeared(&w.id)
        }) {
            *keyboard = Some(KeyboardFocus::Widget(avenger_widgets::WidgetFocus {
                widget,
                visible: true,
            }));
        }
    }
}

fn same_binding(a: &EvaluatedWidget, b: &EvaluatedWidget) -> bool {
    use avenger_chart_eval::WidgetSpec::{ModeGroup, ModeToggle};

    // All mode controls share WidgetTarget::Modes. Their specs name the actual modes.
    a.target == b.target
        && match (&a.spec, &b.spec) {
            (ModeToggle { mode: a }, ModeToggle { mode: b }) => a == b,
            (ModeGroup { modes: a, .. }, ModeGroup { modes: b, .. }) => a == b,
            (a, b) => std::mem::discriminant(a) == std::mem::discriminant(b),
        }
}

/// The control of the widget `index` of the app, which reads its value from the widget's clause,
/// its variable, or the chart's modes, and writes its clause, its variable, or the modes.
fn control(index: usize, widget: &EvaluatedWidget) -> Control<ChartAppState> {
    let control = Control::new(
        widget,
        move |state: &ChartAppState| state.widget_value(index),
        move |state: &mut ChartAppState, value| {
            state
                .write_widget(index, value, false)
                .unwrap_or_else(Rebuild::none)
        },
        move |state: &mut ChartAppState, value| state.write_widget(index, value, true),
    );
    let Some(name) = widget.variable() else {
        return control;
    };
    let name = name.to_owned();
    let save = move |state: &mut ChartAppState| {
        state.controls.drag_start = state
            .evaluator
            .variables()
            .get(&name)
            .map(|v| (name.clone(), v.clone()));
    };
    let restore = move |state: &mut ChartAppState| {
        if let Some((name, start)) = state.controls.drag_start.take() {
            if state.controls.widgets[index].variable() == Some(&name)
                && state.evaluator.set_variable(&name, start)
            {
                state.touch_variable(&name);
                state.report(ChartChange::default());
            }
        }
        Rebuild::none()
    };
    match control {
        Control::Slider(slider) => Control::Slider(slider.drag_restore(save, restore)),
        Control::Range(slider) => Control::Range(slider.drag_restore(save, restore)),
        other => other,
    }
}

impl ChartAppState {
    /// The widgets of the last evaluation, with the rectangles of their drawings.
    pub fn widgets(&self) -> &[EvaluatedWidget] {
        &self.controls.widgets
    }

    /// The value of the widget `index`, from its clause, its variable, or the chart's modes.
    fn widget_value(&self, index: usize) -> WidgetValue {
        self.evaluator.widget_value(&self.controls.widgets[index])
    }

    /// Writes `value` of the widget `index`: its clause to its selection, the value of its
    /// variable, or the chart's modes. Reports the selection, the variable, or the modes that are
    /// on, as settled when `settled` holds or the widget is not a slider, whose gesture settles at
    /// its end.
    fn write_widget(&mut self, index: usize, value: WidgetValue, settled: bool) -> Option<Rebuild> {
        let widget = self.controls.widgets[index].clone();
        // Reject input from an editor that a pending chart already retired.
        if matches!(value, WidgetValue::Submit(_) | WidgetValue::Text(_))
            && !self
                .updates
                .current_editor(&widget.id, &self.controls.editors)
        {
            return None;
        }
        let on = |state: &Self| -> Vec<String> {
            state.modes().into_iter().map(str::to_string).collect()
        };
        let before = on(self);
        let slider = matches!(value, WidgetValue::Number(_) | WidgetValue::Range(_));
        // Slider changes have already been applied. Rewriting the displayed
        // position here would replace a restored NULL with a concrete value.
        let written = if let (true, Some(name)) = (settled && slider, widget.variable()) {
            Some(Written::Variables(vec![name.to_owned()]))
        } else {
            self.evaluator.write_widget(&widget, &value)
        };
        let modes = match &written {
            Some(Written::Selection(name)) => {
                self.touch(name);
                None
            }
            Some(Written::Variables(names)) => {
                if names.is_empty() {
                    return Some(Rebuild::none());
                }
                for name in names {
                    self.touch_variable(name);
                }
                None
            }
            None if matches!(value, WidgetValue::Submit(_) | WidgetValue::Text(_)) => return None,
            None => Some(on(self)).filter(|after| *after != before),
        };
        let turned = modes.is_some();
        self.report(ChartChange {
            settled: settled || !slider,
            modes,
            ..ChartChange::default()
        });
        Some(match (turned, written) {
            // New modes change the tools that are active: the handles of the boxes and the
            // tooltips that show.
            (true, _) => Rebuild::scene(BRUSH_SCENE).and_scene(TOOLTIP_SCENE),
            // Nothing in the chart reads a variable, so only the widgets draw again.
            (false, Some(Written::Variables(_))) => Rebuild::none(),
            (false, _) => Rebuild::scene(CHART_SCENE),
        })
    }
}

/// The tool reads the latest controls and their evaluated rectangles.
pub(crate) fn widgets() -> Widgets<ChartAppState> {
    Widgets::dynamic(
        WIDGET_SCENE,
        3,
        |state: &ChartAppState| &state.controls.list,
        |state, id| {
            let index = state.controls.list.index(id)?;
            let [x, y, width, height] = state.widgets()[index].rect;
            Some(Rect::new(x, y, width, height))
        },
    )
    .with_clip(|state, id| state.widgets()[state.controls.list.index(id)?].clip)
    .with_focus_host(crate::focus::Host)
}
