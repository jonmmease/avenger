//! The build of a chart app, which applies the updates and the commands of its handle in the order
//! of their calls, writes the moves of the scales whose domains read a selection, and evaluates
//! the chart at the size of the app, or at its width alone when its host leaves its height free.

use async_trait::async_trait;
use avenger_app::{
    app::{AppBuild, BuiltScene, Inputs, Scene, Scenes},
    error::AvengerAppError,
};
use avenger_chart_eval::EvalError;
use avenger_style::HostInputs;

use crate::{
    events, selections,
    state::{ChartAppState, ChartChange},
    tools,
    updates::Applied,
    CHART_SCENE,
};

pub(crate) struct ChartBuild;

/// How far below the width of the app the width that the chart needs still holds the app at it,
/// in pixels. A host that scrolls gives the app that width rounded up, so the app then stands a
/// little above it.
const NEAR: f32 = 8.0;

/// How far the width that the chart needs falls between two layouts of one chart, in pixels: the
/// measurements of a layout differ a little with its width.
const DRIFT: f32 = 4.0;

/// The width that the chart of `state` needs after an evaluation in an app of the width `width`,
/// while the app is narrower than it or near it, for [`ChartAppState::min_width`].
fn min_width(state: &mut ChartAppState, width: f32) -> Result<Option<f32>, EvalError> {
    let near = |needed: &f32| *needed > width - NEAR;
    // The smallest size takes a solve of the layout, so a chart that fits with room skips it:
    // its layout stays inside the app, and the last width that it needed is not near.
    let fits = !state.evaluator.overflows_width();
    if fits && !state.min_width.as_ref().is_some_and(near) {
        return Ok(None);
    }
    let needed = (state.evaluator.min_size()?)
        .map(|[needed, _]| needed)
        .filter(near);
    // A width that fell by less than the drift is the last one, so a host that holds the app at
    // it does not move the app again.
    Ok(match (needed, state.min_width) {
        (Some(now), Some(before)) if now <= before && before - now < DRIFT => Some(before),
        (needed, _) => needed,
    })
}

pub(crate) fn app_error(error: EvalError) -> AvengerAppError {
    AvengerAppError::InternalError(error.to_string())
}

#[async_trait]
impl AppBuild<ChartAppState> for ChartBuild {
    fn scenes(&self) -> Vec<Scene<ChartAppState>> {
        vec![Scene::new(CHART_SCENE, 0)]
    }

    async fn build(
        &self,
        state: &mut ChartAppState,
        scenes: &mut Scenes<'_>,
    ) -> Result<(), AvengerAppError> {
        let mut rebuild_chart = false;
        for applied in state.updates.take() {
            if !matches!(
                applied,
                Applied::CaptureEvents(_) | Applied::ViewportSubscription(_)
            ) {
                rebuild_chart = true;
            }
            match applied {
                Applied::Chart(update, editors) => {
                    state.install(*update).map_err(app_error)?;
                    state.edit_revision = editors.revision();
                    crate::surface::acknowledge(state, scenes.time());
                }
                Applied::Styles(cascade) => state.evaluator.set_cascade(cascade),
                Applied::Mode(mode, on) => state.evaluator.set_mode(mode, on),
                Applied::Selection(name, selection) => state.set_selection(&name, selection),
                Applied::Clauses(name, clauses) => state.set_clauses(&name, clauses),
                Applied::ModesOn(names) => state.set_modes_on(&names),
                Applied::Views(views) => {
                    for (identity, domain) in views {
                        state.evaluator.set_scale_view(&identity, domain);
                    }
                }
                Applied::ResetViews => {
                    state.evaluator.clear_scale_views();
                    state.refit_at_home();
                    state.navigating = false;
                }
                Applied::RefitLayout => state.evaluator.refit_layout(),
                Applied::Preferences(preferences) => state.preferences = preferences,
                Applied::CaptureEvents(on) => state.capture.set(on),
                Applied::ViewportSubscription(sub) => state.capture.set_viewport_subscription(sub),
                Applied::PixelRatio(ratio) => state.pixel_ratio = ratio,
            }
        }
        tools::write_moved(state, None);
        state.report(ChartChange::default());
        if let Some(reply) = state.updates.take_tooltip_reply() {
            let mut async_state = state
                .tooltip_async
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if reply.generation == async_state.generation {
                async_state.ready = Some(reply);
                async_state.dirty = true;
            }
        }
        if !rebuild_chart && !scenes.requested(CHART_SCENE) {
            state.interaction.paint(scenes, state.keyboard.as_ref());
            return Ok(());
        }
        let navigating = std::mem::take(&mut state.navigating);
        let size = scenes.size();
        let resized = state.last_size != Some(size);
        state.last_size = Some(size);
        let settled = !navigating || rebuild_chart || resized;
        let [width, height] = size;
        // Under a free height, the chart lays out at the height that it needs at the width.
        let host = HostInputs {
            width: Some(width),
            height: (!state.free_height).then_some(height),
            preferences: state.preferences.clone(),
            theme: None,
        };
        let panel = state.form.request(size);
        let result = match &panel {
            Some(panel) => state.evaluator.evaluate_popup(&host, panel),
            None => state.evaluator.evaluate(&host),
        };
        let mut evaluated = match result {
            Ok(result) => result,
            Err(error @ EvalError::InvalidLayout(_)) => {
                // Keep the chart and its data, but never dispatch into a previous
                // breakpoint while the current layout is invalid.
                state.interaction = Default::default();
                state.plots.clear();
                state.boxes.clear();
                state.popup = Default::default();
                state.form = Default::default();
                state.text_inputs = Default::default();
                crate::focus::reconcile(state, scenes.time());
                state
                    .capture
                    .reconcile(&[], &[], &[], state.pixel_ratio, || scenes.time());
                selections::refocus(state);
                crate::primitive::reconcile_all(state, scenes.size(), scenes.time());
                state.content_size = None;
                state.min_width = None;
                state.warnings = vec![avenger_chart_eval::EvalWarning::NotDrawn {
                    path: "root".into(),
                    reason: error.to_string(),
                }];
                scenes.clear(CHART_SCENE)?;
                return Err(app_error(error));
            }
            Err(error) => return Err(app_error(error)),
        };
        state.content_size = match state.free_height {
            true => Some([evaluated.scene.width, evaluated.scene.height]),
            false => (state.evaluator).content_size(&host).map_err(app_error)?,
        };
        state.min_width = min_width(state, width).map_err(app_error)?;
        state.plots = evaluated.plots;
        state.boxes = evaluated.boxes;
        // Deliver blur to the previous recipients before retiring a hidden tool.
        state.form.frame = evaluated.panel;
        crate::focus::reconcile(state, scenes.time());
        state.capture.reconcile(
            &state.plots,
            &state.boxes,
            &evaluated.viewports,
            state.pixel_ratio,
            || scenes.time(),
        );
        let written = tools::sync_viewport_selections(state, settled);
        if chart_reads_selections(state.chart(), &written) {
            evaluated = match &panel {
                Some(panel) => state.evaluator.evaluate_popup(&host, panel),
                None => state.evaluator.evaluate(&host),
            }
            .map_err(app_error)?;
            state.content_size = match state.free_height {
                true => Some([evaluated.scene.width, evaluated.scene.height]),
                false => (state.evaluator).content_size(&host).map_err(app_error)?,
            };
            state.min_width = min_width(state, width).map_err(app_error)?;
            state.plots = evaluated.plots;
            state.boxes = evaluated.boxes;
            state.form.frame = evaluated.panel;
        }
        state.warnings = evaluated.warnings;
        selections::refocus(state);
        crate::primitive::reconcile_all(state, scenes.size(), scenes.time());
        scenes.set(
            CHART_SCENE,
            BuiltScene {
                scene: evaluated.scene,
                data: evaluated.data,
            },
        )?;
        state.interaction.install(evaluated.interaction, scenes);
        state.interaction.paint(scenes, state.keyboard.as_ref());
        Ok(())
    }

    fn needs_paint(&self, state: &ChartAppState) -> bool {
        state.updates.has_tooltip_reply()
            || state
                .tooltip_async
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .dirty
            || state.interaction.dirty
            || state.interaction.recheck
    }

    fn cursor(&self, state: &ChartAppState) -> Option<avenger_common::cursor::CursorIcon> {
        state.interaction.cursor()
    }

    fn advance(&self, state: &mut ChartAppState, instant: avenger_common::time::Instant) {
        state.now = instant;
    }

    fn dispatched(&self, state: &mut ChartAppState, inputs: &Inputs<'_>) {
        events::capture(state, inputs);
    }
}

fn predicate_reads_any(predicate: &avenger_chart::proto::Predicate, names: &[String]) -> bool {
    use avenger_chart::proto::predicate::Predicate;
    match predicate.predicate.as_ref() {
        Some(Predicate::Selected(sel)) => names.iter().any(|n| n == &sel.selection),
        Some(Predicate::All(list) | Predicate::Any(list)) => list
            .predicates
            .iter()
            .any(|inner| predicate_reads_any(inner, names)),
        Some(Predicate::Negate(inner)) => predicate_reads_any(inner, names),
        None => false,
    }
}

fn chart_reads_selections(chart: &avenger_chart::Chart, names: &[String]) -> bool {
    if names.is_empty() {
        return false;
    }
    let resolved = chart.resolve();
    resolved.scales.iter().any(|group| {
        matches!(
            &group.spec.domain,
            Some(avenger_chart::proto::scale::Domain::Selection(sel))
                if names.iter().any(|n| n == &sel.selection)
        )
    }) || resolved.tree.layers.iter().any(|layer| {
        layer.layer.mark().is_some_and(|mark| {
            mark.encodings().any(|(_, enc)| {
                enc.conditional.iter().any(|cond| {
                    cond.predicate
                        .as_ref()
                        .is_some_and(|p| predicate_reads_any(p, names))
                })
            })
        })
    })
}
