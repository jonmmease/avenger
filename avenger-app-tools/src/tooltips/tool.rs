//! Displays tooltips for instances found under the pointer.

use std::sync::Arc;

use async_trait::async_trait;
use avenger_app::app::{Scenes, Tool, ToolHandler, ToolInstall};
use avenger_app::error::AvengerAppError;
use avenger_eventstream::manager::SceneTrees;
use avenger_eventstream::scene::{SceneGraphEvent, SceneGraphEventType};
use avenger_eventstream::stream::{EventStreamConfig, Rebuild};
use avenger_geometry::data::Datum;
use avenger_scenegraph::marks::group::SceneGroup;
use avenger_scenegraph::marks::mark::SceneMark;
use avenger_scenegraph::scene_graph::SceneGraph;
use avenger_typst_label::LabelEngine;

use super::content::{fields_of, resolve_column, value, TooltipContent, TooltipField};
use super::draw::{
    at_pointer, highlight, instance_color, lay_out_card, place_card, Placement, TooltipCard,
    TooltipStyle,
};
use super::error::AvengerTooltipError;
use super::target::{InstanceTarget, TooltipAnchor};

/// Stable identity of a hovered mark instance within a scene revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HitKey {
    pub scene_index: usize,
    pub target_index: usize,
    pub mark_path: Vec<usize>,
    pub instance_index: usize,
}

/// Borrowed data for the winning hovered mark instance passed to a [`TooltipPresenter`].
pub struct TooltipHit<'a> {
    pub key: HitKey,
    pub target: &'a InstanceTarget,
    pub mark_name: &'a str,
    pub datum: &'a Datum,
    pub swatch: Option<[f32; 4]>,
    pub style: &'a TooltipStyle,
    pub bounds: [f32; 4],
    pub engine: &'a LabelEngine,
}

impl TooltipHit<'_> {
    /// Resolve the title, swatch, and formatted field rows for this hit.
    pub fn content(&self) -> Result<TooltipContent, AvengerTooltipError> {
        content(
            self.target,
            self.mark_name,
            self.datum,
            self.swatch,
            self.engine,
        )
    }
}

/// Builds a tooltip card body and surface style for a hovered mark instance.
pub trait TooltipPresenter<State>: Send + Sync + 'static {
    fn present(
        &self,
        app: &State,
        hit: &TooltipHit<'_>,
    ) -> Result<Option<TooltipCard>, AvengerTooltipError>;
}

/// Default pure-scenegraph presenter that lays out a tooltip title, swatch, and key/value rows
/// without depending on `avenger-chart-eval`.
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultTablePresenter;

impl<State> TooltipPresenter<State> for DefaultTablePresenter {
    fn present(
        &self,
        _app: &State,
        hit: &TooltipHit<'_>,
    ) -> Result<Option<TooltipCard>, AvengerTooltipError> {
        let content = hit.content()?;
        Ok(Some(lay_out_card(&content, hit.style, hit.engine)?))
    }
}

/// The targets of a tooltip tool, from the app state.
type Targets<State> = Arc<dyn Fn(&State) -> Vec<InstanceTarget> + Send + Sync>;

/// Displays a tooltip and outline for the first target that finds an instance.
///
/// Targets search lower scenes from top to bottom and skip stale trees. The tooltip
/// scene updates when requested or when a lower data scene changes. Its marks are
/// noninteractive, so the tooltip does not block input to lower scenes.
pub struct Tooltips<State> {
    scene: String,
    z: i32,
    targets: Targets<State>,
    style: Style<State>,
    presenter: Arc<dyn TooltipPresenter<State>>,
    suppressed: fn(&State) -> bool,
    refresh_when: fn(&State) -> bool,
    on_clear: Option<Arc<dyn Fn(&State) + Send + Sync>>,
}

/// The style of the tooltips from the app's state.
type Style<State> = Arc<dyn Fn(&State) -> TooltipStyle + Send + Sync>;

impl<State> Clone for Tooltips<State> {
    fn clone(&self) -> Self {
        Self {
            scene: self.scene.clone(),
            z: self.z,
            targets: self.targets.clone(),
            style: self.style.clone(),
            presenter: self.presenter.clone(),
            suppressed: self.suppressed,
            refresh_when: self.refresh_when,
            on_clear: self.on_clear.clone(),
        }
    }
}

#[derive(Debug, Clone)]
struct RetainedTooltip {
    key: HitKey,
    size: [f32; 2],
    pointer_offset: [f32; 2],
    placed_origin: [f32; 2],
    style: TooltipStyle,
    viewport: [f32; 2],
}

/// The pointer position and retained card metadata kept between tooltip updates.
#[derive(Debug, Default)]
pub struct TooltipState {
    pointer: Option<[f32; 2]>,
    retained: Option<RetainedTooltip>,
}

impl<State: 'static> Tooltips<State> {
    /// Create a tooltip tool with scene name `scene`, z-order `z`, and no targets.
    pub fn new(scene: &str, z: i32) -> Self {
        Self {
            scene: scene.to_string(),
            z,
            targets: Arc::new(|_| Vec::new()),
            style: Arc::new(|_| TooltipStyle::default()),
            presenter: Arc::new(DefaultTablePresenter),
            suppressed: |_| false,
            refresh_when: |_| false,
            on_clear: None,
        }
    }

    /// Replace the presenter used to lay out tooltip cards for new hits.
    pub fn presenter(mut self, presenter: impl TooltipPresenter<State>) -> Self {
        self.presenter = Arc::new(presenter);
        self
    }

    /// Set the targets in search order.
    pub fn over(self, targets: impl IntoIterator<Item = InstanceTarget>) -> Self {
        let targets: Vec<InstanceTarget> = targets.into_iter().collect();
        self.targets(move |_| targets.clone())
    }

    /// Set the targets in search order from the app state, which the tool reads on each update,
    /// so that an app whose marks change, such as an app that swaps its charts, describes the
    /// marks that it draws.
    pub fn targets(
        mut self,
        targets: impl Fn(&State) -> Vec<InstanceTarget> + Send + Sync + 'static,
    ) -> Self {
        self.targets = Arc::new(targets);
        self
    }

    /// Hide the tooltip and forget its pointer while another surface owns hover.
    /// A fresh pointer move resumes targeting once the surface closes.
    pub fn suppress_when(mut self, suppressed: fn(&State) -> bool) -> Self {
        self.suppressed = suppressed;
        self
    }

    /// Re-run the tooltip presenter when `refresh_when` returns true (for example when an async
    /// tooltip reply arrives).
    pub fn refresh_when(mut self, refresh_when: fn(&State) -> bool) -> Self {
        self.refresh_when = refresh_when;
        self
    }

    /// Called whenever the tooltip is cleared (pointer left, missed, or suppressed).
    pub fn on_clear(mut self, on_clear: impl Fn(&State) + Send + Sync + 'static) -> Self {
        self.on_clear = Some(Arc::new(on_clear));
        self
    }

    /// Set the tooltip box and outline style.
    pub fn with_style(self, style: TooltipStyle) -> Self {
        self.style_of(move |_| style.clone())
    }

    /// Set the tooltip box and outline style from the app state, which the tool reads on each
    /// update, so that an app whose surface changes, such as from light to dark, restyles its
    /// tooltips.
    pub fn style_of(
        mut self,
        style: impl Fn(&State) -> TooltipStyle + Send + Sync + 'static,
    ) -> Self {
        self.style = Arc::new(style);
        self
    }

    /// Update or translate the tooltip for the winning hit at `pointer`.
    #[allow(clippy::too_many_arguments)]
    fn apply_hit(
        &self,
        app: &State,
        own: &mut TooltipState,
        targets: &[InstanceTarget],
        style: &TooltipStyle,
        scenes: &mut Scenes<'_>,
        pointer: [f32; 2],
        bounds: [f32; 4],
        must_clear: bool,
    ) -> Result<(), AvengerAppError> {
        enum Action {
            None,
            Hide,
            Clear,
            Move([f32; 2]),
            Set(RetainedTooltip, SceneGraph),
        }
        let viewport = [bounds[2], bounds[3]];
        let action = 'pick: {
            let engine = scenes.text_engine();
            for (target_index, target) in targets.iter().enumerate() {
                for (scene_index, below) in scenes.below(&self.scene).enumerate() {
                    if !below.is_current() {
                        continue;
                    }
                    let tree = below.tree();
                    let Some(instance) = target.find(tree, pointer) else {
                        continue;
                    };
                    let mark = &instance.mark_instance;
                    let Some(datum) = tree.datum(mark) else {
                        continue;
                    };
                    let key = HitKey {
                        scene_index,
                        target_index,
                        mark_path: mark.mark_path.clone(),
                        instance_index: mark.instance_index.unwrap_or(0),
                    };
                    if let Some(retained) = own.retained.as_mut().filter(|r| r.key == key) {
                        if target.anchor == TooltipAnchor::Data {
                            break 'pick Action::None;
                        }
                        let new_origin =
                            at_pointer(pointer, retained.size, bounds, retained.pointer_offset);
                        if new_origin == retained.placed_origin {
                            break 'pick Action::None;
                        }
                        retained.placed_origin = new_origin;
                        break 'pick Action::Move(new_origin);
                    }
                    let swatch = (target.swatch)
                        .then(|| instance_color(mark, below.graph()))
                        .flatten();
                    let hit = TooltipHit {
                        key: key.clone(),
                        target,
                        mark_name: &mark.name,
                        datum: &datum,
                        swatch,
                        style,
                        bounds,
                        engine,
                    };
                    let card = match self.presenter.present(app, &hit) {
                        Ok(Some(card)) => card,
                        Ok(None) => break 'pick Action::Hide,
                        Err(e) => {
                            log::warn!("Failed to draw a tooltip: {e}");
                            break 'pick Action::Hide;
                        }
                    };
                    let placement = match target.anchor {
                        TooltipAnchor::Data => {
                            let envelope = instance.envelope();
                            let [[left, top], [right, bottom]] =
                                [envelope.lower(), envelope.upper()];
                            Placement::Beside([left, top, right, bottom])
                        }
                        TooltipAnchor::Pointer => Placement::AtPointer(pointer),
                    };
                    let mut marks: Vec<SceneMark> = Vec::new();
                    if let Some(outline) = highlight(instance, tree.clip(&mark.mark_path), style) {
                        marks.push(outline.into());
                    }
                    let pointer_offset = card.surface.pointer_offset;
                    let size = card.size;
                    let (card_group, placed_origin) = place_card(&card, placement, bounds);
                    marks.push(card_group.into());
                    let tooltips = SceneGroup {
                        name: "tooltips".to_string(),
                        interactive: Some(false),
                        marks,
                        ..Default::default()
                    };
                    let retained = RetainedTooltip {
                        key,
                        size,
                        pointer_offset,
                        placed_origin,
                        style: style.clone(),
                        viewport,
                    };
                    let scene = SceneGraph {
                        marks: vec![tooltips.into()],
                        width: viewport[0],
                        height: viewport[1],
                        origin: [0.0; 2],
                    };
                    break 'pick Action::Set(retained, scene);
                }
            }
            Action::Clear
        };
        match action {
            Action::None => {
                if scenes.requested(&self.scene) {
                    scenes.keep(&self.scene);
                }
                Ok(())
            }
            Action::Hide => {
                if own.retained.take().is_some() || must_clear {
                    scenes.clear(&self.scene)?;
                } else if scenes.requested(&self.scene) {
                    scenes.keep(&self.scene);
                }
                Ok(())
            }
            Action::Clear => {
                if own.retained.take().is_some() || must_clear {
                    scenes.clear(&self.scene)?;
                } else if scenes.requested(&self.scene) {
                    scenes.keep(&self.scene);
                }
                if let Some(cb) = &self.on_clear {
                    cb(app);
                }
                Ok(())
            }
            Action::Move(new_origin) => {
                let graph = scenes.paint(&self.scene);
                if let Some(SceneMark::Group(root)) = graph
                    .marks
                    .iter_mut()
                    .find(|m| matches!(m, SceneMark::Group(g) if g.name == "tooltips"))
                {
                    if let Some(SceneMark::Group(card)) = root
                        .marks
                        .iter_mut()
                        .find(|m| matches!(m, SceneMark::Group(g) if g.name == "tooltip"))
                    {
                        card.origin = new_origin;
                    }
                }
                Ok(())
            }
            Action::Set(retained, scene) => {
                own.retained = Some(retained);
                scenes.set(&self.scene, scene.into())
            }
        }
    }
}

/// What a tooltip of `datum` shows for `target`: its title field's value, and a row for each of
/// its fields.
fn content(
    target: &InstanceTarget,
    mark: &str,
    datum: &Datum,
    swatch: Option<[f32; 4]>,
    engine: &LabelEngine,
) -> Result<TooltipContent, AvengerTooltipError> {
    let title = match &target.title {
        Some(field) => {
            let resolved = TooltipField {
                column: resolve_column(&target.aliases, mark, &field.column).to_string(),
                ..field.clone()
            };
            Some(value(datum, &resolved, target.values.as_ref(), engine)?)
        }
        None => None,
    };
    let rows = fields_of(
        target.fields.as_deref(),
        &target.titles,
        &target.aliases,
        &target.external_names,
        &target.excluded_columns,
        mark,
        datum,
    )
    .iter()
    .map(|field| {
        let text = value(datum, field, target.values.as_ref(), engine)?;
        Ok((field.title().to_string(), text))
    })
    .collect::<Result<_, AvengerTooltipError>>()?;
    Ok(TooltipContent {
        title,
        swatch,
        rows,
    })
}

#[async_trait]
impl<State: Send + Sync + 'static> Tool<State> for Tooltips<State> {
    type State = TooltipState;

    fn install(&self, tool: &mut ToolInstall<'_, State, TooltipState>) {
        let follow = EventStreamConfig {
            types: vec![
                SceneGraphEventType::CursorMoved,
                SceneGraphEventType::CursorLeft,
            ],
            ..Default::default()
        };
        tool.scene(&self.scene, self.z)
            .stream(&self.scene, follow, self.clone());
    }

    /// Update the tooltip when requested or when a lower data scene changes.
    /// Hit-test positions already include scene origins, so the tooltip scene uses a zero
    /// origin. Formatting errors, such as a missing data column, are logged and hide the tooltip.
    async fn update(
        &self,
        app: &State,
        own: &mut TooltipState,
        scenes: &mut Scenes<'_>,
    ) -> Result<(), AvengerAppError> {
        // A popup can open from the keyboard without changing any lower scene.
        if (self.suppressed)(app) {
            if own.pointer.take().is_some() || own.retained.take().is_some() {
                scenes.clear(&self.scene)?;
            } else if scenes.requested(&self.scene) {
                scenes.keep(&self.scene);
            }
            if let Some(cb) = &self.on_clear {
                cb(app);
            }
            return Ok(());
        }
        let refresh = (self.refresh_when)(app);
        let below_changed = scenes.below(&self.scene).enumerate().any(|(i, below)| {
            below.changed()
                && (!below.tree().data().is_empty()
                    || own
                        .retained
                        .as_ref()
                        .is_some_and(|r| r.key.scene_index == i))
        });
        if !scenes.requested(&self.scene) && !below_changed && !refresh {
            return Ok(());
        }
        let style = (self.style)(app);
        let [width, height] = scenes.size();
        let had_visible = own.retained.is_some();
        if below_changed
            || refresh
            || own
                .retained
                .as_ref()
                .is_some_and(|r| r.viewport != [width, height] || r.style != style)
        {
            own.retained = None;
        }
        let must_clear = had_visible || scenes.requested_tree(&self.scene);
        let Some(pointer) = own.pointer else {
            if own.retained.take().is_some() || must_clear {
                scenes.clear(&self.scene)?;
            } else if scenes.requested(&self.scene) {
                scenes.keep(&self.scene);
            }
            if let Some(cb) = &self.on_clear {
                cb(app);
            }
            return Ok(());
        };
        let targets = (self.targets)(app);
        self.apply_hit(
            app,
            own,
            &targets,
            &style,
            scenes,
            pointer,
            [0.0, 0.0, width, height],
            must_clear,
        )
    }
}

/// Tracks pointer changes and requests tooltip updates.
/// Ignoring repeated positions avoids scheduling a redundant render before a wheel
/// event, which the host could then drop while that render is pending.
#[async_trait]
impl<State: Send + Sync + 'static> ToolHandler<State, TooltipState> for Tooltips<State> {
    async fn handle(
        &self,
        event: &SceneGraphEvent,
        app: &mut State,
        own: &mut TooltipState,
        _trees: &SceneTrees<'_>,
    ) -> Rebuild {
        let position = event.position();
        if (self.suppressed)(app) || own.pointer == position {
            return Rebuild::none();
        }
        own.pointer = position;
        Rebuild::scene(&self.scene)
    }
}
