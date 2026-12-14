//! Reusable interactions installed with `avenger_app::app::AppBuilder::tool`.
//! [`tooltips`] shows data under the pointer, and [`text_selection`] selects and copies the
//! text of labels. [`navigation`] pans and zooms views, and [`brushes`] selects ranges of the
//! dimensions of plots, through each plot's coordinates, and instances.

pub mod brushes;
pub mod navigation;
pub mod text_selection;
pub mod tooltips;

/// How far the pointer can move from a press, in pixels, while the press stays a click: a
/// navigation tool doesn't pan, and a brush treats the release as a click.
const CLICK_DISTANCE: f32 = 4.0;

/// Optional hit test for a tool area. The scene trees are available on input,
/// but not when the host only asks which cursor to display.
pub type AreaHit<State, K> =
    fn(&State, &K, [f32; 2], Option<&avenger_eventstream::manager::SceneTrees<'_>>) -> bool;
