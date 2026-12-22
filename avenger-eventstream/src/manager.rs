use crate::scene::{
    ModifiersState, SceneClickEvent, SceneComposedEvent, SceneComposingEvent,
    SceneCursorMovedEvent, SceneDoubleClickEvent, SceneFileChangedEvent, SceneGraphEvent,
    SceneGraphEventType, SceneKeyPressEvent, SceneKeyReleaseEvent, SceneMouseCancelEvent,
    SceneMouseDownEvent, SceneMouseEnterEvent, SceneMouseLeaveEvent, SceneMouseUpEvent,
    SceneMouseWheelEvent, ScenePasteEvent,
};
use crate::stream::{Disposition, EventStream, EventStreamConfig, Rebuild};
use crate::window::{ElementState, Key, MouseButton, NamedKey, WindowEvent, WindowKeyboardInput};
use async_trait::async_trait;
use avenger_common::time::{Duration, Instant};
use avenger_geometry::query::{Query, QueryShape, Relation};
use avenger_geometry::rtree::SceneGraphRTree;
use avenger_scenegraph::marks::mark::MarkInstance;
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::Arc;

/// A handler's view of its scene's hit-testing tree and the trees of the scenes below it.
/// Dereferences to the handler's own tree.
#[derive(Clone, Copy)]
pub struct SceneTrees<'a> {
    trees: &'a [SceneGraphRTree],
    scene: usize,
}

impl<'a> SceneTrees<'a> {
    /// Create a handler's view of `trees` at `scene`. Trees are ordered from bottom to top.
    /// Panics if `scene` is out of bounds.
    pub fn new(trees: &'a [SceneGraphRTree], scene: usize) -> Self {
        assert!(scene < trees.len(), "scene {scene} of {}", trees.len());
        Self { trees, scene }
    }

    /// The handler's scene index, counted from the bottom.
    pub fn scene(&self) -> usize {
        self.scene
    }

    /// Hit-testing trees below the handler's scene, ordered from bottom to top. A tree is stale
    /// when its scene has drawn a newer graph.
    pub fn below(&self) -> &'a [SceneGraphRTree] {
        &self.trees[..self.scene]
    }
}

impl Deref for SceneTrees<'_> {
    type Target = SceneGraphRTree;

    fn deref(&self) -> &SceneGraphRTree {
        &self.trees[self.scene]
    }
}

/// Handles stream events using mutable state borrowed from the caller.
#[async_trait]
pub trait EventStreamHandler<State: Send + Sync + 'static>: Send + Sync {
    /// Decide what the stream does with `event`, which its configuration matches: ignore it,
    /// handle it, or handle and consume it. The handler can use state and scene trees to
    /// decide. Handles every event by default.
    ///
    /// The decision is made when the event arrives, so a debounced stream does not decide again
    /// when its handler runs.
    fn disposition(
        &self,
        _event: &SceneGraphEvent,
        _state: &State,
        _trees: &SceneTrees<'_>,
    ) -> Disposition {
        Disposition::Handle
    }

    /// Handle `event` and return the scenes to rebuild.
    /// `trees` provides the hit-testing trees for this scene and the scenes below it.
    async fn handle(
        &self,
        event: &SceneGraphEvent,
        state: &mut State,
        trees: &SceneTrees<'_>,
    ) -> Rebuild;
}

/// What the dispatch of one window event did: the scenes that its handlers ask to rebuild, and
/// the inputs that the manager offered to the scenes.
#[derive(Clone, Debug, Default)]
pub struct Dispatch {
    pub rebuild: Rebuild,
    /// The inputs, in the order of their dispatch: the event of the window's input, and before
    /// the event of a release, the click or the double click that the release makes.
    pub inputs: Vec<Input>,
}

/// An input that the manager offered to the scenes from the top: the event of an input of the
/// window, or a click or a double click. The events that the manager sends to one scene, as the
/// enter and the leave of a mark, are no inputs.
#[derive(Clone, Debug)]
pub struct Input {
    /// The event, without the mark of a scene.
    pub event: SceneGraphEvent,
    /// The interactive mark of each scene under the pointer, from the bottom scene.
    pub marks: Vec<Option<MarkInstance>>,
    /// Whether each scene hears the input when it reaches the scene: every scene, and for a
    /// click or a double click, the scenes whose press and release have one target.
    pub hears: Vec<bool>,
    /// The lowest scene that the input reached.
    pub lowest: usize,
    /// Whether a stream consumed the input.
    pub consumed: bool,
}

/// A stream that [`EventStreamManager::register_handler`] registered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamId(usize);

/// Dispatches events to scenes from top to bottom, and within each scene to its
/// streams in registration order. Consumption stops further delivery, except that
/// the scene owning a press still receives its pointer events. Without a press, an
/// interactive hit stops pointer events at that scene. Key, window, and file events
/// continue until consumed.
///
/// The lowest scene reached by a press owns it. Later pointer events are offered to
/// that scene and those above it. Clicks require matching press and release targets.
/// See [`Self::dispatch_event`] for cancellation and hover behavior.
///
/// Each dispatch borrows handler state from the caller. The manager retains only
/// stream and input-tracking state.
pub struct EventStreamManager<State: Send + Sync + 'static> {
    /// Event streams and their scene indices, in registration order.
    streams: Vec<EventStream<State>>,
    /// Hovered marks indexed by scene, limited to scenes reached by the pointer.
    current_marks: Vec<Option<MarkInstance>>,
    /// Time, position, button, and consecutive count of the last press.
    last_press: Option<(Instant, [f32; 2], MouseButton, u32)>,
    double_click_threshold: Duration,
    // Double-click distance threshold (e.g., 5 pixels)
    double_click_distance: f32,
    // Track current cursor position
    current_cursor_position: Option<[f32; 2]>,
    /// The press that the pointer holds, until its release.
    press: Option<Press>,
    modifiers: ModifiersState,
}

#[derive(Clone)]
struct Press {
    button: MouseButton,
    /// A release must match a target in the same scene to produce a click.
    click_targets: Vec<Option<MarkInstance>>,
    /// The lowest scene reached by the press, stopped by consumption, an interactive hit,
    /// or the bottom of the stack. It continues to receive pointer events even if a higher
    /// scene consumes them.
    owner: usize,
    /// How many presses in a row the press makes. The click that ends the second makes a double
    /// click.
    count: u32,
}

impl<State: Send + Sync + 'static> Default for EventStreamManager<State> {
    fn default() -> Self {
        Self::new()
    }
}

impl<State: Send + Sync + 'static> EventStreamManager<State> {
    /// Create a manager with no registered event streams.
    pub fn new() -> Self {
        Self {
            streams: Vec::new(),
            current_marks: Vec::new(),
            last_press: None,
            double_click_threshold: Duration::from_millis(500),
            double_click_distance: 5.0,
            current_cursor_position: None,
            press: None,
            modifiers: ModifiersState::default(),
        }
    }

    /// Append a handler with `config` to `scene`, indexed from the bottom, and return the
    /// stream's id.
    pub fn register_handler(
        &mut self,
        scene: usize,
        config: EventStreamConfig,
        handler: Arc<dyn EventStreamHandler<State>>,
    ) -> StreamId {
        self.streams.push(EventStream::new(scene, config, handler));
        StreamId(self.streams.len() - 1)
    }

    /// End `stream`'s burst at once, as when its handler must finish its work early, and return
    /// the burst's last event if the handler hasn't seen it. The caller delivers the event.
    pub fn settle_now(&mut self, stream: StreamId) -> Option<SceneGraphEvent> {
        self.streams[stream.0].settle()
    }

    /// Set the host's modifier snapshot without synthesizing key presses.
    pub fn set_modifiers(&mut self, modifiers: ModifiersState) {
        self.modifiers = modifiers;
    }

    fn update_modifiers(&mut self, input: &WindowKeyboardInput) {
        match (input.key, input.state) {
            (Key::Named(NamedKey::Shift), ElementState::Pressed) => self.modifiers.shift = true,
            (Key::Named(NamedKey::Shift), ElementState::Released) => self.modifiers.shift = false,
            (Key::Named(NamedKey::Control), ElementState::Pressed) => self.modifiers.control = true,
            (Key::Named(NamedKey::Control), ElementState::Released) => {
                self.modifiers.control = false
            }
            (Key::Named(NamedKey::Alt), ElementState::Pressed) => self.modifiers.alt = true,
            (Key::Named(NamedKey::Alt), ElementState::Released) => self.modifiers.alt = false,
            (Key::Named(NamedKey::Super), ElementState::Pressed) => self.modifiers.meta = true,
            (Key::Named(NamedKey::Super), ElementState::Released) => self.modifiers.meta = false,
            _ => {}
        }
    }

    /// Get all file paths that are watched by registered event streams
    pub fn get_watched_files(&self) -> Vec<PathBuf> {
        self.streams
            .iter()
            .flat_map(|stream| {
                stream
                    .config
                    .types
                    .iter()
                    .filter_map(|t| match t {
                        SceneGraphEventType::FileChanged(file_path) => Some(file_path.clone()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    /// Dispatch `event` using `trees` in bottom-to-top order. Return the merged rebuild requests
    /// of the handlers, and the inputs that the scenes were offered.
    ///
    /// Focus loss during a press sends `MouseCancel` to the owner and scenes above it.
    ///
    /// Each scene tracks hover using its own tree. Without a press, scenes below the
    /// topmost interactive hit have no hovered mark. During a press, only the owner and
    /// scenes above it track hovered marks.
    pub async fn dispatch_event(
        &mut self,
        event: &WindowEvent,
        state: &mut State,
        trees: &[SceneGraphRTree],
        instant: Instant,
    ) -> Dispatch {
        let mut dispatch = Dispatch::default();
        // Update modifier state based on keyboard events
        if let WindowEvent::KeyboardInput(input) = event {
            self.update_modifiers(input);
            if input.state == ElementState::Pressed && input.key == Key::Named(NamedKey::Escape) {
                if let Some(press) = &mut self.press {
                    // Cancel the click, but keep routing the drag and release to their owner.
                    press.click_targets.clear();
                    self.last_press = None;
                }
            }
        }
        if let Some(position) = event.position() {
            self.current_cursor_position = Some(position);
        }
        let position = self.current_cursor_position;
        let marks: Vec<Option<MarkInstance>> = (trees.iter())
            .map(|tree| position.and_then(|position| mark_at(tree, position)))
            .collect();
        let modifiers = self.modifiers;
        // The pointer events during a press go to its owner and the scenes above it.
        let owner = self.press.as_ref().map(|press| press.owner);

        let scene_event = match event {
            WindowEvent::MouseInput(input) => {
                let Some(position) = position else {
                    return dispatch;
                };
                match input.state {
                    ElementState::Pressed => {
                        let count = self.press_count(position, input.button, instant);
                        let press = SceneMouseDownEvent {
                            position,
                            button: input.button,
                            mark_instance: None,
                            modifiers,
                            count,
                        };
                        let down = SceneGraphEvent::MouseDown(press.clone());
                        let owner = self
                            .dispatch_from_top(
                                &down,
                                &marks,
                                None,
                                None,
                                state,
                                trees,
                                instant,
                                &mut dispatch,
                            )
                            .await;
                        // The scenes below the press's owner hear that a scene above took it.
                        let above = SceneGraphEvent::MouseDownAbove(press);
                        for scene in (0..owner).rev() {
                            let above = above.with_mark(marks[scene].clone());
                            self.dispatch_in_scene(
                                scene,
                                &above,
                                state,
                                trees,
                                instant,
                                &mut dispatch.rebuild,
                            )
                            .await;
                        }
                        self.press = Some(Press {
                            button: input.button,
                            click_targets: marks.clone(),
                            owner,
                            count,
                        });
                        None
                    }
                    ElementState::Released => {
                        let press = self.press.take();
                        if let Some(press) =
                            press.as_ref().filter(|press| press.button == input.button)
                        {
                            // Only matching press and release targets produce clicks.
                            let same: Vec<bool> = (press.click_targets.iter().zip(&marks))
                                .map(|(down, up)| down == up)
                                .collect();
                            if same.iter().skip(press.owner).any(|same| *same) {
                                self.click(
                                    position,
                                    input.button,
                                    press.count,
                                    &marks,
                                    &same,
                                    owner,
                                    state,
                                    trees,
                                    instant,
                                    &mut dispatch,
                                )
                                .await;
                            }
                        }
                        Some(SceneGraphEvent::MouseUp(SceneMouseUpEvent {
                            position,
                            button: input.button,
                            mark_instance: None,
                            modifiers,
                        }))
                    }
                }
            }
            WindowEvent::CursorMoved(e) => {
                self.track_marks(
                    e.position,
                    &marks,
                    owner,
                    state,
                    trees,
                    instant,
                    &mut dispatch.rebuild,
                )
                .await;
                Some(SceneGraphEvent::CursorMoved(SceneCursorMovedEvent {
                    position: e.position,
                    mark_instance: None,
                    modifiers,
                }))
            }
            WindowEvent::MouseWheel(e) => position.map(|position| {
                SceneGraphEvent::MouseWheel(SceneMouseWheelEvent {
                    position,
                    delta: e.delta,
                    mark_instance: None,
                    modifiers,
                })
            }),
            // Keys reach the scenes whether or not the pointer has entered the window.
            WindowEvent::KeyboardInput(e) => Some(if e.state == ElementState::Pressed {
                SceneGraphEvent::KeyPress(SceneKeyPressEvent {
                    id: e.id(),
                    repeat: e.repeat,
                    position,
                    key: e.key,
                    text: e.text.clone(),
                    mark_instance: None,
                    modifiers,
                })
            } else {
                SceneGraphEvent::KeyRelease(SceneKeyReleaseEvent {
                    id: e.id(),
                    position,
                    key: e.key,
                    mark_instance: None,
                    modifiers,
                })
            }),
            // A touch moves the mark under the pointer, though it has no scene event of its own.
            WindowEvent::Touch(e) => {
                self.track_marks(
                    e.position,
                    &marks,
                    owner,
                    state,
                    trees,
                    instant,
                    &mut dispatch.rebuild,
                )
                .await;
                None
            }
            WindowEvent::CursorLeft => {
                let position = position.unwrap_or_default();
                let none = vec![None; trees.len()];
                let rebuild = &mut dispatch.rebuild;
                self.track_marks(position, &none, owner, state, trees, instant, rebuild)
                    .await;
                Some(SceneGraphEvent::CursorLeft)
            }
            WindowEvent::WindowResize(e) => Some(SceneGraphEvent::WindowResize(e.clone())),
            WindowEvent::WindowMoved(e) => Some(SceneGraphEvent::WindowMoved(e.clone())),
            WindowEvent::MouseCancel => {
                let cancel = self.press_cancel();
                self.press = None;
                cancel.map(SceneGraphEvent::MouseCancel)
            }
            WindowEvent::WindowFocused(focused) => {
                // Focus loss may prevent delivery of the release, so cancel the active press.
                if let Some(cancel) = self.press_cancel().filter(|_| !*focused) {
                    self.press = None;
                    let cancel = SceneGraphEvent::MouseCancel(cancel);
                    self.dispatch_from_top(
                        &cancel,
                        &marks,
                        None,
                        owner,
                        state,
                        trees,
                        instant,
                        &mut dispatch,
                    )
                    .await;
                }
                Some(SceneGraphEvent::WindowFocused(*focused))
            }
            WindowEvent::Paste(text) => Some(SceneGraphEvent::Paste(ScenePasteEvent {
                position,
                text: text.clone(),
            })),
            WindowEvent::Composed(text) => Some(SceneGraphEvent::Composed(SceneComposedEvent {
                position,
                text: text.clone(),
            })),
            WindowEvent::Composing(composing) => {
                Some(SceneGraphEvent::Composing(SceneComposingEvent {
                    position,
                    text: composing.text.clone(),
                    cursor: composing.cursor.clone(),
                }))
            }
            WindowEvent::WindowCloseRequested => Some(SceneGraphEvent::WindowCloseRequested),
            WindowEvent::FileChanged(e) => {
                Some(SceneGraphEvent::FileChanged(SceneFileChangedEvent {
                    file_path: e.file_path.clone(),
                    error: e.error.clone(),
                }))
            }
            _ => None,
        };
        if let Some(scene_event) = scene_event {
            self.dispatch_from_top(
                &scene_event,
                &marks,
                None,
                owner,
                state,
                trees,
                instant,
                &mut dispatch,
            )
            .await;
        }
        dispatch
    }

    /// When the earliest wake is due: the earliest time that a debounced stream's burst settles,
    /// for the host's timer. Dispatch the wakes then with
    /// [`EventStreamManager::dispatch_due_wakes`].
    pub fn next_wake(&self) -> Option<Instant> {
        self.streams
            .iter()
            .filter_map(EventStream::settles_at)
            .min()
    }

    /// The cancellation of the current press, at the pointer's last position, or `None` without
    /// a press.
    pub fn press_cancel(&self) -> Option<SceneMouseCancelEvent> {
        let press = self.press.as_ref()?;
        Some(SceneMouseCancelEvent {
            position: self.current_cursor_position.unwrap_or_default(),
            button: press.button,
            mark_instance: None,
            modifiers: self.modifiers,
        })
    }

    /// Dispatch debounced events due at `now`, earliest first.
    /// Each handler receives the last event in its burst and its scene view of `trees`.
    /// Return the merged rebuild requests.
    pub async fn dispatch_due_wakes(
        &mut self,
        state: &mut State,
        trees: &[SceneGraphRTree],
        now: Instant,
    ) -> Rebuild {
        let mut due: Vec<(Instant, usize)> = self
            .streams
            .iter()
            .enumerate()
            .filter(|(_, stream)| stream.scene < trees.len())
            .filter_map(|(index, stream)| Some((stream.settles_at()?, index)))
            .filter(|(settles_at, _)| *settles_at <= now)
            .collect();
        due.sort();
        let mut rebuild = Rebuild::none();
        for (_, index) in due {
            let stream = &mut self.streams[index];
            if let Some(event) = stream.settle() {
                stream.last_handled_time = Some(now);
                let view = SceneTrees::new(trees, stream.scene);
                let named = (stream.handler).handle(&event, state, &view).await;
                rebuild.merge(named);
            }
        }
        rebuild
    }

    /// Dispatch from top to bottom with each scene's target mark and return the lowest
    /// scene reached. `only` filters delivery, but excluded scenes can still block pointer
    /// events with an interactive hit. The event joins the inputs of `dispatch`.
    ///
    /// Consumption stops delivery. Without a press, an interactive hit also stops pointer
    /// events. With `owner`, pointer events are offered down to that scene, which receives
    /// them even if a higher scene consumes them. Other events ignore `owner`.
    #[allow(clippy::too_many_arguments)]
    async fn dispatch_from_top(
        &mut self,
        event: &SceneGraphEvent,
        marks: &[Option<MarkInstance>],
        only: Option<&[bool]>,
        owner: Option<usize>,
        state: &mut State,
        trees: &[SceneGraphRTree],
        instant: Instant,
        dispatch: &mut Dispatch,
    ) -> usize {
        let input = event;
        let rebuild = &mut dispatch.rebuild;
        let owner = owner.filter(|_| event.is_pointer());
        let blocks = owner.is_none() && event.is_pointer();
        let hears = |scene: usize| only.is_none_or(|only| only[scene]);
        let mut lowest = trees.len().saturating_sub(1);
        let mut consumed = false;
        for scene in (owner.unwrap_or(0)..trees.len()).rev() {
            lowest = scene;
            let event = event.with_mark(marks[scene].clone());
            if hears(scene)
                && self
                    .dispatch_in_scene(scene, &event, state, trees, instant, rebuild)
                    .await
            {
                consumed = true;
                // A stream above the owner that consumes the event keeps it from the scenes
                // between them, but the owner still hears it, so its gesture goes on.
                if let Some(owner) = owner.filter(|owner| *owner < scene && hears(*owner)) {
                    let event = event.with_mark(marks[owner].clone());
                    self.dispatch_in_scene(owner, &event, state, trees, instant, rebuild)
                        .await;
                    lowest = owner;
                }
                break;
            }
            if blocks && marks[scene].is_some() {
                break;
            }
        }
        dispatch.inputs.push(Input {
            event: input.clone(),
            marks: marks.to_vec(),
            hears: (0..trees.len()).map(hears).collect(),
            lowest,
            consumed,
        });
        lowest
    }

    /// Dispatch `event` to streams in registration order within `scene`.
    /// Return whether a stream consumed the event.
    async fn dispatch_in_scene(
        &mut self,
        scene: usize,
        event: &SceneGraphEvent,
        state: &mut State,
        trees: &[SceneGraphRTree],
        instant: Instant,
        rebuild: &mut Rebuild,
    ) -> bool {
        let view = SceneTrees::new(trees, scene);
        for stream in self
            .streams
            .iter_mut()
            .filter(|stream| stream.scene == scene)
        {
            if !stream.matches(event, instant) {
                continue;
            }
            let disposition = stream.handler.disposition(event, state, &view);
            if disposition == Disposition::Ignore {
                continue;
            }
            // A debounced stream takes the event into its burst, and handles it later unless
            // it's a burst's first event that the stream handles at once.
            if stream.debounce(event, instant).unwrap_or(true) {
                stream.last_handled_time = Some(instant);
                let named = (stream.handler).handle(event, state, &view).await;
                rebuild.merge(named);
            }
            if disposition == Disposition::Consume {
                return true;
            }
        }
        false
    }

    /// Compare each scene's hovered mark with its previous mark. Send `MouseLeave`
    /// for the old mark and `MouseEnter` for the new mark when they differ.
    /// Without a press, scenes below the topmost interactive hit have no hovered mark. During a
    /// press, the owner and the scenes above it keep theirs, and the scenes below it have none.
    #[allow(clippy::too_many_arguments)]
    async fn track_marks(
        &mut self,
        position: [f32; 2],
        marks: &[Option<MarkInstance>],
        owner: Option<usize>,
        state: &mut State,
        trees: &[SceneGraphRTree],
        instant: Instant,
        rebuild: &mut Rebuild,
    ) {
        self.current_marks.resize(trees.len(), None);
        let reached =
            owner.unwrap_or_else(|| (marks.iter()).rposition(Option::is_some).unwrap_or(0));
        let modifiers = self.modifiers;
        for scene in (0..trees.len()).rev() {
            let current = if scene >= reached {
                marks[scene].clone()
            } else {
                None
            };
            if self.current_marks[scene] == current {
                continue;
            }
            if let Some(mark_instance) = self.current_marks[scene].take() {
                let leave = SceneGraphEvent::MouseLeave(SceneMouseLeaveEvent {
                    position,
                    mark_instance,
                    modifiers,
                });
                self.dispatch_in_scene(scene, &leave, state, trees, instant, rebuild)
                    .await;
            }
            if let Some(mark_instance) = current.clone() {
                let enter = SceneGraphEvent::MouseEnter(SceneMouseEnterEvent {
                    position,
                    mark_instance,
                    modifiers,
                });
                self.dispatch_in_scene(scene, &enter, state, trees, instant, rebuild)
                    .await;
            }
            self.current_marks[scene] = current;
        }
    }

    /// Dispatch a click to scenes marked by `same`, as a browser does: every release on the mark
    /// of its press clicks, and a left click whose press made the second press in a row, `count`,
    /// is followed by a double click.
    #[allow(clippy::too_many_arguments)]
    async fn click(
        &mut self,
        position: [f32; 2],
        button: MouseButton,
        count: u32,
        marks: &[Option<MarkInstance>],
        same: &[bool],
        owner: Option<usize>,
        state: &mut State,
        trees: &[SceneGraphRTree],
        instant: Instant,
        dispatch: &mut Dispatch,
    ) {
        let modifiers = self.modifiers;
        let click = SceneGraphEvent::Click(SceneClickEvent {
            position,
            button,
            mark_instance: None,
            modifiers,
        });
        let double = (button == MouseButton::Left && count == 2).then_some(
            SceneGraphEvent::DoubleClick(SceneDoubleClickEvent {
                position,
                mark_instance: None,
                modifiers,
            }),
        );
        for event in std::iter::once(click).chain(double) {
            self.dispatch_from_top(
                &event,
                marks,
                Some(same),
                owner,
                state,
                trees,
                instant,
                dispatch,
            )
            .await;
        }
    }

    /// Count consecutive presses of `button` within the double-click time and distance
    /// thresholds. Reset to 1 when the button changes or either threshold is exceeded.
    fn press_count(&mut self, position: [f32; 2], button: MouseButton, instant: Instant) -> u32 {
        let count = match self.last_press {
            Some((time, at, pressed, count))
                if pressed == button
                    && instant.duration_since(time) <= self.double_click_threshold
                    && (position[0] - at[0]).hypot(position[1] - at[1])
                        <= self.double_click_distance =>
            {
                count + 1
            }
            _ => 1,
        };
        self.last_press = Some((instant, position, button, count));
        count
    }

    pub fn modifiers(&self) -> ModifiersState {
        self.modifiers
    }
}

/// The topmost interactive mark of `tree` at `position`.
fn mark_at(tree: &SceneGraphRTree, position: [f32; 2]) -> Option<MarkInstance> {
    let topmost = Query::new(QueryShape::Point(position), Relation::Intersects).limit(1);
    (tree.query(&topmost).first()).map(|instance| instance.mark_instance.clone())
}
