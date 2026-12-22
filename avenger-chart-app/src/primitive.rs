//! Shared internal host-primitive lifecycle for interactive primitives (`surface`, `listbox`,
//! `text_input`) mounted on `EvaluatedBox` and operating on `KeyboardFocus::Instance`.

use avenger_chart_eval::EvaluatedBox;
use avenger_eventstream::{manager::Input, scene::SceneGraphEvent};
use avenger_geometry::rtree::SceneGraphRTree;

use crate::{focus::KeyUse, state::ChartAppState};

/// Uniform lifecycle hooks implemented by each internal host primitive.
pub(crate) trait HostPrimitive: Sync {
    /// Overlay scene name owned by this primitive, if any.
    fn scene(&self) -> Option<&'static str> {
        None
    }

    /// Whether a handled event should still update CSS hover/active interaction state.
    fn updates_interaction(&self) -> bool {
        false
    }

    /// Keyboard handling mode for a focused box carrying this primitive.
    fn key_use(&self, _box: &EvaluatedBox) -> Option<KeyUse> {
        None
    }

    /// Synchronize mounted primitive state after chart evaluation or error.
    fn reconcile(&self, state: &mut ChartAppState, size: [f32; 2], time: i64);

    /// Handle an input event; return `true` if this primitive handled it.
    fn input(
        &self,
        state: &mut ChartAppState,
        event: &SceneGraphEvent,
        time: i64,
        claimed: bool,
    ) -> bool;
}

struct SurfacePrimitive;
struct ListboxPrimitive;
struct TextInputPrimitive;

impl HostPrimitive for SurfacePrimitive {
    fn scene(&self) -> Option<&'static str> {
        Some(crate::surface::SCENE)
    }

    fn updates_interaction(&self) -> bool {
        true
    }

    fn reconcile(&self, state: &mut ChartAppState, _size: [f32; 2], time: i64) {
        crate::surface::reconcile(state, time);
    }

    fn input(
        &self,
        state: &mut ChartAppState,
        event: &SceneGraphEvent,
        time: i64,
        claimed: bool,
    ) -> bool {
        crate::surface::input(state, event, time, claimed)
    }
}

impl HostPrimitive for ListboxPrimitive {
    fn scene(&self) -> Option<&'static str> {
        Some(crate::surface::SCENE)
    }

    fn key_use(&self, b: &EvaluatedBox) -> Option<KeyUse> {
        b.listbox
            .as_ref()
            .filter(|list| !list.inline)
            .map(|_| KeyUse::Dropdown)
    }

    fn reconcile(&self, state: &mut ChartAppState, size: [f32; 2], time: i64) {
        crate::listbox::reconcile(state, size, time);
    }

    fn input(
        &self,
        state: &mut ChartAppState,
        event: &SceneGraphEvent,
        time: i64,
        claimed: bool,
    ) -> bool {
        crate::listbox::input(state, event, time, claimed)
    }
}

impl HostPrimitive for TextInputPrimitive {
    fn scene(&self) -> Option<&'static str> {
        Some(crate::text_input::SCENE)
    }

    fn updates_interaction(&self) -> bool {
        true
    }

    fn key_use(&self, b: &EvaluatedBox) -> Option<KeyUse> {
        b.text_input.as_ref().map(|_| KeyUse::Text)
    }

    fn reconcile(&self, state: &mut ChartAppState, size: [f32; 2], time: i64) {
        crate::text_input::reconcile(state, size, time);
    }

    fn input(
        &self,
        state: &mut ChartAppState,
        event: &SceneGraphEvent,
        time: i64,
        claimed: bool,
    ) -> bool {
        crate::text_input::input(state, event, time, claimed)
    }
}

/// Ordered registry of all host primitives (surface before listbox before text input).
const PRIMITIVES: &[&dyn HostPrimitive] =
    &[&SurfacePrimitive, &ListboxPrimitive, &TextInputPrimitive];

/// Reconcile every host primitive in registry order after chart evaluation.
pub(crate) fn reconcile_all(state: &mut ChartAppState, size: [f32; 2], time: i64) {
    for primitive in PRIMITIVES {
        primitive.reconcile(state, size, time);
    }
}

/// Determine the keyboard handling mode for a focusable box.
pub(crate) fn key_use(b: &EvaluatedBox) -> KeyUse {
    PRIMITIVES
        .iter()
        .find_map(|primitive| primitive.key_use(b))
        .unwrap_or(KeyUse::Navigation)
}

/// Whether `input` was consumed by any host primitive's overlay scene.
pub(crate) fn claimed_by_any(inputs: &avenger_app::app::Inputs<'_>, input: &Input) -> bool {
    input.consumed
        && PRIMITIVES.iter().any(|primitive| {
            primitive
                .scene()
                .is_some_and(|scene| inputs.scene(scene) == Some(input.lowest))
        })
}

/// Dispatch `input` through all host primitives; returns `true` if a primitive handled it.
pub(crate) fn dispatch_input(
    state: &mut ChartAppState,
    inputs: &avenger_app::app::Inputs<'_>,
    input: &Input,
    tree: &SceneGraphRTree,
) -> bool {
    for primitive in PRIMITIVES {
        let claimed = input.consumed
            && primitive
                .scene()
                .is_some_and(|scene| inputs.scene(scene) == Some(input.lowest));
        if primitive.input(state, &input.event, inputs.time, claimed) {
            if primitive.updates_interaction() {
                state
                    .interaction
                    .input(&input.event, tree, false, state.keyboard.as_ref());
            }
            return true;
        }
    }
    false
}
