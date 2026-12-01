//! The build of a chart app, which applies the updates and the commands of its handle in the order
//! of their calls, writes the moves of the scales whose domains read a selection, and evaluates
//! the chart at the size of the app, or at its width alone when its host leaves its height free.

use async_trait::async_trait;
use avenger_app::{
    app::{AppBuild, BuiltScene, Scene, Scenes},
    error::AvengerAppError,
};
use avenger_chart_eval::EvalError;
use avenger_style::HostInputs;

use crate::{
    selections,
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
fn min_width(state: &ChartAppState, width: f32) -> Result<Option<f32>, EvalError> {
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

/// How far the height of the app stands from the height that the chart needs when a host gave the
/// app that height, in pixels: a host rounds the height to its pixels.
const FOLLOWED: f32 = 1.0;

/// Whether the size `given` that a build gives the evaluator of `state` is another size than
/// `last`, the size of the build before it, for which the layout refits: a strip that wraps takes
/// another thickness at another length. A size that the chart asked for is not another size. A
/// host that scrolls holds the app at the width that the chart needs, and a host of a chart of
/// widgets alone gives the app the height of its content. Those sizes grow when a strip grows, and
/// a refit at them would shrink the other strips.
fn resized(state: &ChartAppState, last: (f32, Option<f32>), given: (f32, Option<f32>)) -> bool {
    let (width, height) = given;
    let asked_width =
        (state.min_width).is_some_and(|needed| width >= needed - FOLLOWED && width - needed < NEAR);
    let asked_height = (height.zip(state.content_size))
        .is_some_and(|(height, [_, needed])| (height - needed).abs() < FOLLOWED);
    (width != last.0 && !asked_width) || (height != last.1 && !asked_height)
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
        for applied in state.updates.take() {
            match applied {
                Applied::Chart(update) => state.install(*update).map_err(app_error)?,
                Applied::Styles(cascade) => state.evaluator.set_cascade(cascade),
                Applied::Mode(mode, on) => state.evaluator.set_mode(mode, on),
                Applied::Selection(name, selection) => state.set_selection(&name, selection),
                Applied::Clauses(name, clauses) => state.set_clauses(&name, clauses),
                Applied::Variable(name, value) => {
                    state.evaluator.set_variable(&name, value);
                }
                Applied::ModesOn(names) => state.set_modes_on(&names),
                Applied::Views(views) => {
                    for (identity, domain) in views {
                        state.evaluator.set_scale_view(&identity, domain);
                    }
                }
                Applied::ResetViews => {
                    state.evaluator.clear_scale_views();
                    state.refit_at_home();
                }
                Applied::RefitLayout => state.evaluator.refit_layout(),
                Applied::Preferences(preferences) => state.preferences = preferences,
            }
        }
        tools::write_moved(state, None);
        state.report(ChartChange::default());
        if !scenes.requested(CHART_SCENE) {
            return Ok(());
        }
        let [width, height] = scenes.size();
        let given = (width, (!state.free_height).then_some(height));
        if state.given.is_some_and(|last| resized(state, last, given)) {
            state.evaluator.refit_layout();
        }
        state.given = Some(given);
        // Under a free height, the chart lays out at the height that it needs at the width.
        let host = HostInputs {
            width: Some(width),
            height: (!state.free_height).then_some(height),
            preferences: state.preferences.clone(),
            theme: None,
        };
        let evaluated = (state.evaluator).evaluate(&host).map_err(app_error)?;
        state.content_size = match state.free_height {
            true => Some([evaluated.scene.width, evaluated.scene.height]),
            false => (state.evaluator).content_size(&host).map_err(app_error)?,
        };
        state.min_width = min_width(state, width).map_err(app_error)?;
        state.plots = evaluated.plots;
        state.warnings = evaluated.warnings;
        state.controls.set(evaluated.widgets);
        selections::refocus(state);
        scenes.set(
            CHART_SCENE,
            BuiltScene {
                scene: evaluated.scene,
                data: evaluated.data,
            },
        )
    }
}
