//! A component draws one ring around its box. A tool draws a ring on each host plot.

use avenger_app::{
    app::{Scenes, Tool, ToolHandler, ToolInstall},
    error::AvengerAppError,
};
use avenger_chart_eval::FocusRing;
use avenger_color::ColorOrGradient;
use avenger_eventstream::{
    manager::SceneTrees,
    scene::{SceneGraphEvent, SceneGraphEventType},
    stream::{EventStreamConfig, Rebuild},
};
use avenger_scenegraph::{
    marks::{mark::SceneMark, rect::SceneRectMark},
    scene_graph::SceneGraph,
};

use crate::{focus::KeyboardFocus, state::ChartAppState, CHART_SCENE, RING_SCENE};

/// The tool of the focus rings, on a scene above the widgets, so it hears the presses and the
/// keys that the widgets take.
pub(crate) struct Rings;

type Ring = ([f32; 4], FocusRing, Option<avenger_layout::Rect>);

/// The rings that the scene draws: each component or tool rectangle with its ring, and the last
/// scene size drawn (`None` before the scene has been initialized).
#[derive(Default)]
pub(crate) struct Drawn {
    rings: Vec<Ring>,
    size: Option<[f32; 2]>,
}

#[async_trait::async_trait]
impl Tool<ChartAppState> for Rings {
    type State = Drawn;

    fn install(&self, tool: &mut ToolInstall<'_, ChartAppState, Drawn>) {
        tool.scene(RING_SCENE, 4);
        // The capture of the events moves the focus after the handlers, and the scene draws
        // the focus after the capture.
        let moves = EventStreamConfig {
            types: vec![
                SceneGraphEventType::MouseDown,
                SceneGraphEventType::KeyPress,
                SceneGraphEventType::WindowFocused,
            ],
            ..Default::default()
        };
        tool.stream(RING_SCENE, moves, Moves);
    }

    async fn update(
        &self,
        app: &ChartAppState,
        drawn: &mut Drawn,
        scenes: &mut Scenes<'_>,
    ) -> Result<(), AvengerAppError> {
        let requested = scenes.requested(RING_SCENE);
        if !requested && !scenes.changed(CHART_SCENE) {
            return Ok(());
        }
        let rings = rings(app);
        let size = scenes.size();
        if !requested && drawn.size == Some(size) && rings == drawn.rings {
            return Ok(());
        }
        let [width, height] = size;
        let marks = rings
            .iter()
            .map(|(rect, ring, clip)| mark(*rect, ring, *clip))
            .collect();
        let scene = SceneGraph {
            marks,
            width,
            height,
            origin: [0.0; 2],
        };
        scenes.set(RING_SCENE, scene.into())?;
        drawn.rings = rings;
        drawn.size = Some(size);
        Ok(())
    }
}

/// A press, a key, or a change of the window's focus, which can move the keyboard focus.
struct Moves;

#[async_trait::async_trait]
impl ToolHandler<ChartAppState, Drawn> for Moves {
    async fn handle(
        &self,
        _event: &SceneGraphEvent,
        _state: &mut ChartAppState,
        _drawn: &mut Drawn,
        _trees: &SceneTrees<'_>,
    ) -> Rebuild {
        Rebuild::scene(RING_SCENE)
    }
}

/// The rings of `state`: around each plot that holds a layer with a ring of the instance that has
/// visible focus.
fn rings(state: &ChartAppState) -> Vec<Ring> {
    let Some(id) = state
        .keyboard
        .as_ref()
        .filter(|f| match f {
            KeyboardFocus::Instance(_) => state.visible,
            KeyboardFocus::Widget(f) => f.visible,
        })
        .and_then(|f| f.owner(state))
    else {
        return Vec::new();
    };
    let paint = |mut ring: FocusRing| {
        if let Some(c) = state.interaction.outline(id) {
            ring.color = c;
        }
        ring
    };
    // Components own box rings. Only tools need the layer lookup below.
    let mut boxes = crate::focus::boxes(state, id).peekable();
    if state.popup.showing(id) {
        return Vec::new();
    }
    if let Some(field) = crate::listbox::field(state, id).filter(|f| !f.inline) {
        return boxes
            .filter_map(|b| {
                b.ring.map(|mut ring| {
                    ring.offset = -ring.width;
                    (field.rect, paint(ring), b.clip)
                })
            })
            .collect();
    }
    if boxes.peek().is_some() {
        return boxes
            .filter_map(|b| b.ring.map(|ring| (b.rect, paint(ring), b.clip)))
            .collect();
    }
    state
        .plots
        .iter()
        .filter_map(|plot| {
            plot.input_bounds()?;
            let ring = plot
                .focus_tools
                .iter()
                .find(|tool| &tool.owner == id)?
                .ring?;
            Some((plot.rect, paint(ring), plot.clip))
        })
        .collect()
}

/// The ring `ring` outside the rectangle `rect`, which takes no hits.
fn mark(
    [x, y, width, height]: [f32; 4],
    ring: &FocusRing,
    clip: Option<avenger_layout::Rect>,
) -> SceneMark {
    let out = ring.offset + ring.width / 2.0;
    let ring_width = (width + 2.0 * out).max(0.0);
    let ring_height = (height + 2.0 * out).max(0.0);
    let rx = x + (width - ring_width) / 2.0;
    let ry = y + (height - ring_height) / 2.0;
    let rect = SceneRectMark {
        name: "focus_ring".to_string(),
        x: rx.into(),
        y: ry.into(),
        width: Some(ring_width.into()),
        height: Some(ring_height.into()),
        fill: ColorOrGradient::Color([0.0; 4]).into(),
        stroke: ColorOrGradient::Color(ring.color).into(),
        stroke_width: ring.width.into(),
        corner_radius: out.max(0.0).into(),
        interactive: Some(false),
        ..Default::default()
    };
    avenger_geometry::place_mark(rect.into(), 0, clip)
}
