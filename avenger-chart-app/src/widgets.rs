//! The widgets of the last chart evaluation, in drawing and Tab order.

use avenger_chart_eval::{Control, EvaluatedWidget, WidgetValue};
use avenger_eventstream::stream::Rebuild;
use avenger_layout::Rect;
use avenger_widgets::{WidgetList, Widgets};

use crate::{
    focus::KeyboardFocus,
    state::{ChartAppState, ChartChange},
    BRUSH_SCENE, TOOLTIP_SCENE, WIDGET_SCENE,
};

#[derive(Default)]
pub(crate) struct WidgetControls {
    pub(crate) widgets: Vec<EvaluatedWidget>,
    pub(crate) list: WidgetList<ChartAppState>,
    unsettled: Option<String>,
    drag_start: Option<(String, arrow::array::ArrayRef)>,
    editors: crate::updates::Editors,
    drafts: std::collections::HashMap<String, (u64, String)>,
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
    ) -> Option<crate::updates::Editors> {
        let old_editors = self
            .pending
            .take()
            .map(|next| std::mem::replace(&mut self.editors, next));
        let appeared = |id: &str| {
            old_editors
                .as_ref()
                .is_some_and(|old| old.generation(id) != self.editors.generation(id))
        };
        self.drafts.retain(|id, (revision, _)| {
            !appeared(id)
                && widgets.iter().any(|w| &w.id == id)
                && *revision > self.editors.revision()
        });
        let unchanged = self.widgets.len() == widgets.len()
            && self.widgets.iter().zip(&widgets).all(|(a, b)| {
                a.id == b.id
                    && !appeared(&a.id)
                    && a.editor.is_some() == b.editor.is_some()
                    && a.target == b.target
                    && a.spec == b.spec
                    && a.title == b.title
                    && a.style == b.style
                    && a.side == b.side
                    && a.leaf == b.leaf
            });
        let old = std::mem::replace(&mut self.widgets, widgets);
        if unchanged {
            return None;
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
            // Remapping a surviving widget changes its index, never the owner of a held key.
            match list.remap(&self.list, focus.widget) {
                Some(i) => focus.widget = i,
                None => *keyboard = None,
            }
        }
        self.list = list;
        old_editors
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

/// Bind the control to the variable or modes of the chart.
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
    let control = match control {
        Control::TextInput(input, _) if widget.editor.is_some() => Control::TextInput(
            input,
            Some(Box::new(move |state: &ChartAppState| {
                let line = state.widgets()[index].editor.expect("mounted editor");
                state.interaction.editor(line)
            })),
        ),
        other => other,
    };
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
    /// Remap surviving bindings before considering a new editor for autofocus.
    pub(crate) fn reconcile_controls(&mut self, widgets: Vec<EvaluatedWidget>, time: i64) {
        let had_widget = matches!(self.keyboard, Some(KeyboardFocus::Widget(_)));
        // Resolve the old index before replacing the list.
        let previous = self.keyboard.as_ref().and_then(|f| f.owner(self)).cloned();
        let old_editors = self.controls.set(widgets, &mut self.keyboard);
        self.capture.observe_edit(self.controls.editors.revision());
        let stops = crate::focus::stops(self);
        let next = self.keyboard.clone().filter(|focus| {
            let Some(next) = stops.iter().find(|s| s.focus.same(focus)) else {
                return false;
            };
            // Native bindings were already reconciled by controls.set above.
            had_widget
                || self
                    .stops
                    .iter()
                    .any(|old| old.focus.same(focus) && old.definition == next.definition)
        });
        self.stops = stops;
        if had_widget && next.is_none() {
            if self.keyboard.is_none() {
                if let Some(owner) = previous {
                    self.interaction.blur();
                    crate::events::focus_row(
                        self,
                        avenger_chart::events::types::BLUR,
                        owner,
                        None,
                        time,
                    );
                }
            }
            // A retired widget no longer has a binding to notify on the next input.
            self.capture.disarm();
            if let Some(name) = self.controls.unsettled.take() {
                self.touch_variable(&name);
                self.report(ChartChange {
                    settled: true,
                    ..Default::default()
                });
            }
        }
        let next = next.or_else(|| {
            let old = old_editors.filter(|_| self.host_focused)?;
            self.stops
                .iter()
                .map(|s| &s.focus)
                .find(|stop| {
                    let KeyboardFocus::Widget(f) = stop else {
                        return false;
                    };
                    let w = &self.widgets()[f.widget];
                    matches!(
                        w.spec,
                        avenger_chart_eval::WidgetSpec::TextInput {
                            autofocus: true,
                            ..
                        }
                    ) && old.generation(&w.id) != self.controls.editors.generation(&w.id)
                })
                .cloned()
        });
        crate::events::move_focus(self, next, None, time);
    }

    /// The widgets of the last evaluation, with the rectangles of their drawings.
    pub fn widgets(&self) -> &[EvaluatedWidget] {
        &self.controls.widgets
    }

    /// The value of the widget `index`, from its variable, or the chart's modes.
    fn widget_value(&self, index: usize) -> WidgetValue {
        let widget = &self.controls.widgets[index];
        if let Some((_, text)) = self.controls.drafts.get(&widget.id) {
            return WidgetValue::Text(text.clone());
        }
        self.evaluator.widget_value(widget)
    }

    /// Update variables or modes and report whether the gesture has settled.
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
        if widget.target == avenger_chart_eval::WidgetTarget::Controlled {
            use avenger_chart::events::{types, Event};
            let (ty, text, edit_revision) = match value {
                WidgetValue::Text(text) => {
                    let revision = self.capture.next_edit();
                    self.controls
                        .drafts
                        .insert(widget.id, (revision, text.clone()));
                    (types::INPUT, text, revision)
                }
                WidgetValue::Submit(text) => (types::SUBMIT, text, self.capture.next_edit()),
                _ => return None,
            };
            self.capture.edits.push(Event {
                ty: ty.into(),
                mark_id: Some(widget.occurrence.id),
                panel: widget.occurrence.panel,
                key_texts: vec![Some(text)],
                popup_session: widget.in_panel.then(|| self.form.session()).flatten(),
                tool_recipients: Some(vec![]),
                edit_revision,
                ..Default::default()
            });
            return Some(Rebuild::none());
        }
        let on = |state: &Self| -> Vec<String> {
            state.modes().into_iter().map(str::to_string).collect()
        };
        let before = on(self);
        let slider = matches!(value, WidgetValue::Number(_) | WidgetValue::Range(_));
        // Slider changes have already been applied. Rewriting the displayed
        // position here would replace a restored NULL with a concrete value.
        let written = if let (true, Some(name)) = (settled && slider, widget.variable()) {
            self.controls.drag_start = None;
            // Reconciliation can finish a clipped slider before the tool has
            // a chance to deliver its deferred blur.
            if self.controls.unsettled.as_deref() != Some(name) {
                return Some(Rebuild::none());
            }
            Some(vec![name.to_owned()])
        } else {
            self.evaluator.write_widget(&widget, &value)
        };
        let modes = match &written {
            Some(names) => {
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
        if slider {
            self.controls.unsettled = widget.variable().filter(|_| !settled).map(str::to_owned);
        }
        let turned = modes.is_some();
        self.report(ChartChange {
            settled: settled || !slider,
            modes,
            ..ChartChange::default()
        });
        Some(if turned {
            Rebuild::scene(BRUSH_SCENE).and_scene(TOOLTIP_SCENE)
        } else {
            Rebuild::none()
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
    .with_clip(|state, id| {
        let widget = &state.widgets()[state.controls.list.index(id)?];
        if state.form.frame.is_some() && !widget.in_panel {
            return Some(Rect::default());
        }
        widget.clip
    })
    .with_focus_host(crate::focus::Host)
}
