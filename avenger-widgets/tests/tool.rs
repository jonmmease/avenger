//! Routing, press capture, focus and redrawing, tested with probe widgets and a chart scene
//! that record their events.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use avenger_app::app::{AppBuild, AvengerApp, Scene, Scenes};
use avenger_app::error::AvengerAppError;
use avenger_common::cursor::CursorIcon;
use avenger_common::time::Instant;
use avenger_eventstream::manager::{EventStreamHandler, SceneTrees};
use avenger_eventstream::scene::{SceneGraphEvent, SceneGraphEventType};
use avenger_eventstream::stream::{Disposition, EventStreamConfig, Rebuild};
use avenger_eventstream::window::{
    ElementState, Key, MouseButton, NamedKey, WindowCursorMoved, WindowEvent, WindowKeyboardInput,
    WindowMouseInput,
};
use avenger_layout::{Direction, Rect};
use avenger_scenegraph::marks::mark::SceneMark;
use avenger_scenegraph::marks::rect::SceneRectMark;
use avenger_scenegraph::scene_graph::SceneGraph;
use avenger_typst_label::{bundled_label_engine, LabelError};
use avenger_widgets::{
    Look, Placed, Widget, WidgetContext, WidgetError, WidgetEvent, WidgetList, Widgets,
};

const CHART: &str = "chart";
const CONTROLS: &str = "controls";

#[derive(Default)]
struct State {
    controls: WidgetList<State>,
    /// Each probe's rectangle, by id. A probe without one is absent.
    rects: HashMap<String, Rect>,
    clip: Option<Rect>,
    /// What each probe shows, by id. A negative value fails to draw.
    values: HashMap<String, i32>,
    disabled: HashSet<String>,
    /// Events received by the chart's stream.
    heard: Vec<String>,
}

/// A probe's received events, draw count and last rendered look.
#[derive(Default)]
struct Log {
    events: Vec<String>,
    draws: usize,
    look: Look,
}

/// A widget that records its events and draws, consumes the K key, shows a value from app state,
/// and copies the last text pasted into it.
struct Probe {
    id: String,
    log: Arc<Mutex<Log>>,
    focusable: bool,
    clear_on_click: bool,
    replace_on_blur: bool,
}

impl Probe {
    fn new(id: &str) -> (Self, Arc<Mutex<Log>>) {
        let log = Arc::new(Mutex::new(Log::default()));
        let probe = Self {
            id: id.to_string(),
            log: log.clone(),
            focusable: true,
            clear_on_click: false,
            replace_on_blur: false,
        };
        (probe, log)
    }
}

/// A short name for `event`, for the logs.
fn name(event: &SceneGraphEvent) -> String {
    match event {
        SceneGraphEvent::MouseDown(_) => "press".into(),
        SceneGraphEvent::MouseUp(_) => "release".into(),
        SceneGraphEvent::Click(_) => "click".into(),
        SceneGraphEvent::CursorMoved(_) => "move".into(),
        SceneGraphEvent::KeyPress(press) => format!("key {:?}", press.key),
        SceneGraphEvent::KeyRelease(release) => format!("key up {:?}", release.key),
        SceneGraphEvent::Paste(paste) => format!("paste {}", paste.text),
        other => format!("{other:?}"),
    }
}

impl Widget<State> for Probe {
    type State = String;
    /// The value from app state, and the text pasted into the probe.
    type View = (i32, String);

    fn id(&self) -> &str {
        &self.id
    }

    fn max_content(&self, _direction: Direction, _cx: &WidgetContext<'_>) -> f32 {
        20.0
    }

    fn view(&self, app: &State, own: &String) -> (i32, String) {
        let value = app.values.get(&self.id).copied().unwrap_or(0);
        (value, own.clone())
    }

    fn draw(
        &self,
        (value, _): &(i32, String),
        placed: &Placed,
        _cx: &WidgetContext<'_>,
    ) -> Result<Vec<SceneMark>, WidgetError> {
        let mut log = self.log.lock().unwrap();
        log.draws += 1;
        log.look = placed.look;
        if *value < 0 {
            return Err(LabelError::InvalidWidth { width: -1.0 }.into());
        }
        let r = placed.rect;
        let mark = SceneRectMark {
            x: r.x.into(),
            y: r.y.into(),
            width: Some(r.width.into()),
            height: Some(r.height.into()),
            ..Default::default()
        };
        Ok(vec![mark.into()])
    }

    fn enabled(&self, app: &State) -> bool {
        !app.disabled.contains(&self.id)
    }

    fn focusable(&self) -> bool {
        self.focusable
    }

    fn disposition(
        &self,
        event: &SceneGraphEvent,
        _placed: &Placed,
        _app: &State,
        _own: &String,
    ) -> Disposition {
        match event {
            SceneGraphEvent::KeyPress(press) if press.key == Key::Character('k') => {
                Disposition::Consume
            }
            SceneGraphEvent::KeyPress(_) | SceneGraphEvent::KeyRelease(_) => Disposition::Ignore,
            _ => Disposition::Consume,
        }
    }

    fn event(
        &self,
        event: WidgetEvent<'_>,
        _placed: &Placed,
        _cx: &WidgetContext<'_>,
        app: &mut State,
        own: &mut String,
    ) -> Rebuild {
        if let WidgetEvent::Input(SceneGraphEvent::Paste(paste)) = event {
            own.clone_from(&paste.text);
        }
        if self.replace_on_blur && matches!(event, WidgetEvent::Blur) {
            app.controls = WidgetList::default();
            app.controls.push(
                avenger_widgets::Button::new("b").on_press(|app: &mut State| {
                    app.heard.push("activated".into());
                    Rebuild::none()
                }),
            );
        }
        if self.clear_on_click && matches!(event, WidgetEvent::Input(SceneGraphEvent::Click(_))) {
            app.controls = WidgetList::default();
        }
        let event = match event {
            WidgetEvent::Input(event) => name(event),
            WidgetEvent::Focus => "focus".into(),
            WidgetEvent::Blur => "blur".into(),
            WidgetEvent::Cancel => "cancel".into(),
        };
        self.log.lock().unwrap().events.push(event);
        Rebuild::none()
    }

    fn cursor(&self, _look: Look, _own: &String) -> Option<CursorIcon> {
        Some(CursorIcon::Pointer)
    }

    fn copy_text<'a>(&self, (_, pasted): &'a (i32, String)) -> Option<&'a str> {
        (!pasted.is_empty()).then_some(pasted.as_str())
    }
}

/// Draws a chart that covers the window, with a stream that records presses, releases, moves and
/// keys. The R key redraws the chart, and the V key changes probe A's value.
struct Chart;

#[async_trait]
impl AppBuild<State> for Chart {
    fn scenes(&self) -> Vec<Scene<State>> {
        let heard = EventStreamConfig {
            types: vec![
                SceneGraphEventType::MouseDown,
                SceneGraphEventType::MouseUp,
                SceneGraphEventType::CursorMoved,
                SceneGraphEventType::KeyPress,
                SceneGraphEventType::Paste,
            ],
            ..Default::default()
        };
        vec![Scene::new(CHART, 0).stream(heard, Heard)]
    }

    async fn build(
        &self,
        _state: &mut State,
        scenes: &mut Scenes<'_>,
    ) -> Result<(), AvengerAppError> {
        if scenes.requested(CHART) {
            let background = SceneRectMark {
                width: Some(200.0.into()),
                height: Some(200.0.into()),
                ..Default::default()
            };
            let scene = SceneGraph {
                marks: vec![background.into()],
                width: 200.0,
                height: 200.0,
                origin: [0.0; 2],
            };
            scenes.set(CHART, scene.into())?;
        }
        Ok(())
    }
}

struct Heard;

#[async_trait]
impl EventStreamHandler<State> for Heard {
    async fn handle(
        &self,
        event: &SceneGraphEvent,
        state: &mut State,
        _: &SceneTrees<'_>,
    ) -> Rebuild {
        if let SceneGraphEvent::KeyPress(press) = event {
            match press.key {
                Key::Character('r') => return Rebuild::scene(CHART),
                Key::Character('v') => {
                    *state.values.entry("a".to_string()).or_default() += 1;
                    return Rebuild::scene(CHART);
                }
                _ => {}
            }
        }
        state.heard.push(name(event));
        Rebuild::none()
    }
}

/// Probes A, B and C stacked down the left of a 200 by 200 window, from y = 10, 40 and 70.
struct Fixture {
    app: AvengerApp<State>,
    logs: HashMap<&'static str, Arc<Mutex<Log>>>,
}

const A: [f32; 2] = [20.0, 20.0];
const B: [f32; 2] = [20.0, 50.0];
const C: [f32; 2] = [20.0, 80.0];
const OUTSIDE: [f32; 2] = [150.0, 150.0];

async fn fixture_with(state: State, unfocusable: &[&str]) -> Result<Fixture, AvengerAppError> {
    let mut widgets = Widgets::new(CONTROLS, 10, |s: &State, id| s.rects.get(id).copied())
        .with_clip(|s, _| s.clip);
    let mut logs = HashMap::new();
    for id in ["a", "b", "c"] {
        let (mut probe, log) = Probe::new(id);
        probe.focusable = !unfocusable.contains(&id);
        widgets = widgets.with(probe);
        logs.insert(id, log);
    }
    let app = AvengerApp::builder(state, Chart, bundled_label_engine())
        .size([200.0, 200.0])
        .tool(widgets)
        .build()
        .await?;
    Ok(Fixture { app, logs })
}

fn placed() -> State {
    let mut state = State::default();
    for (id, y) in [("a", 10.0), ("b", 40.0), ("c", 70.0)] {
        state
            .rects
            .insert(id.to_string(), Rect::new(10.0, y, 50.0, 20.0));
    }
    state
}

async fn fixture() -> Fixture {
    fixture_with(placed(), &[]).await.unwrap()
}

impl Fixture {
    async fn send(&mut self, events: impl IntoIterator<Item = WindowEvent>) -> Vec<usize> {
        let mut scenes = Vec::new();
        for event in events {
            scenes.extend(self.app.update(&event, Instant::now()).await.scenes);
        }
        scenes
    }

    /// Take the events that probe `id` received.
    fn events(&self, id: &str) -> Vec<String> {
        std::mem::take(&mut self.logs[id].lock().unwrap().events)
    }

    fn draws(&self, id: &str) -> usize {
        self.logs[id].lock().unwrap().draws
    }

    /// Take the chart's recorded events, leaving its log empty.
    fn heard(&mut self) -> Vec<String> {
        std::mem::take(&mut self.app.state_mut().heard)
    }

    /// Clear every log.
    fn forget(&mut self) {
        for id in ["a", "b", "c"] {
            self.events(id);
        }
        self.heard();
    }

    /// The look that probe `id` last drew with.
    fn look(&self, id: &str) -> Look {
        self.logs[id].lock().unwrap().look
    }
}

fn moved(position: [f32; 2]) -> WindowEvent {
    WindowEvent::CursorMoved(WindowCursorMoved { position })
}

fn left(state: ElementState) -> WindowEvent {
    WindowEvent::MouseInput(WindowMouseInput {
        state,
        button: MouseButton::Left,
    })
}

fn press_at(at: [f32; 2]) -> Vec<WindowEvent> {
    vec![moved(at), left(ElementState::Pressed)]
}

fn release() -> WindowEvent {
    left(ElementState::Released)
}

fn key(key: Key, state: ElementState) -> WindowEvent {
    WindowEvent::KeyboardInput(WindowKeyboardInput {
        physical: None,
        repeat: false,
        key,
        state,
        text: None,
    })
}

/// A press and release of `key`.
fn tap(pressed: Key) -> Vec<WindowEvent> {
    vec![
        key(pressed, ElementState::Pressed),
        key(pressed, ElementState::Released),
    ]
}

const TAB: Key = Key::Named(NamedKey::Tab);
const SHIFT: Key = Key::Named(NamedKey::Shift);

#[test]
fn viewport_clip_limits_widget_hits_without_moving_the_control() {
    pollster::block_on(async {
        let mut state = placed();
        state.clip = Some(Rect::new(30., 0., 50., 100.));
        let mut f = fixture_with(state, &[]).await.unwrap();
        f.send(press_at([15., 15.])).await;
        f.send([release()]).await;
        assert!(f.events("a").is_empty());
        assert!(f.heard().contains(&"press".to_string()));
        f.send(press_at([35., 15.])).await;
        f.send([release()]).await;
        assert!(f.events("a").contains(&"click".to_string()));
    });
}

#[test]
fn tab_skips_a_control_outside_the_viewport() {
    pollster::block_on(async {
        let mut state = placed();
        state.clip = Some(Rect::new(0., 45., 100., 40.));
        let mut f = fixture_with(state, &[]).await.unwrap();
        f.send(tap(TAB)).await;
        assert!(f.events("a").is_empty());
        assert_eq!(f.events("b"), ["focus"]);
    });
}

#[test]
fn a_press_on_a_probe_reaches_only_the_probe() {
    pollster::block_on(async {
        let mut f = fixture().await;
        f.send(press_at(A)).await;
        f.send([moved([30.0, 22.0]), release()]).await;
        // The manager sends a release's click before the release.
        let events = ["move", "focus", "press", "move", "click", "release"];
        assert_eq!(f.events("a"), events);
        assert!(f.heard().is_empty());
    });
}

#[test]
fn a_probe_keeps_its_drag_outside_it() {
    pollster::block_on(async {
        let mut f = fixture().await;
        f.send(press_at(A)).await;
        f.forget();
        f.send([moved(B), moved(OUTSIDE), release()]).await;
        assert_eq!(f.events("a"), ["move", "move", "release"]);
        assert!(f.events("b").is_empty());
        assert!(!f.look("b").hovered);
        assert!(f.heard().is_empty());
    });
}

#[test]
fn a_chart_press_moving_over_a_probe_leaves_it_alone() {
    pollster::block_on(async {
        let mut f = fixture().await;
        f.send(press_at(OUTSIDE)).await;
        f.forget();
        f.send([moved(A)]).await;
        assert!(!f.look("a").hovered);
        assert_eq!(f.app.cursor(), CursorIcon::Default);
        f.send([release()]).await;
        assert!(f.events("a").is_empty());
        assert_eq!(f.heard(), ["move", "release"]);
    });
}

#[test]
fn keys_reach_the_focused_probe_and_the_rest_reach_the_chart() {
    pollster::block_on(async {
        let mut f = fixture().await;
        f.send(press_at(B)).await;
        f.send([release()]).await;
        f.forget();
        f.send(tap(Key::Character('k'))).await;
        f.send(tap(Key::Character('x'))).await;
        assert_eq!(f.events("b"), ["key Character('k')"]);
        assert_eq!(f.heard(), ["key Character('x')"]);
    });
}

/// A paste reaches the focused probe, whose pasted text becomes the app's copy text, and goes on
/// to the chart when no probe has focus.
#[test]
fn a_paste_reaches_the_focused_probe() {
    pollster::block_on(async {
        let mut f = fixture().await;
        f.send([WindowEvent::Paste("unfocused".to_string())]).await;
        assert_eq!(f.heard(), ["paste unfocused"]);

        f.send(tap(TAB)).await;
        f.send([WindowEvent::Paste("pasted".to_string())]).await;
        assert_eq!(f.events("a"), ["focus", "paste pasted"]);
        assert!(f.heard().is_empty());
        assert_eq!(f.app.copy_text(), "pasted");
    });
}

#[test]
fn tab_visits_the_stops_in_order() {
    pollster::block_on(async {
        let mut f = fixture().await;
        f.send(tap(TAB)).await;
        f.send(tap(TAB)).await;
        assert_eq!(f.events("a"), ["focus", "blur"]);
        assert_eq!(f.events("b"), ["focus"]);
        f.send(tap(TAB)).await;
        assert_eq!(f.events("b"), ["blur"]);
        assert_eq!(f.events("c"), ["focus"]);
        assert!(f.heard().is_empty());

        // Past the last stop, focus clears and the Tab goes on to the chart.
        f.send(tap(TAB)).await;
        assert_eq!(f.events("c"), ["blur"]);
        assert_eq!(f.heard(), ["key Named(Tab)"]);

        f.send([key(SHIFT, ElementState::Pressed)]).await;
        f.send(tap(TAB)).await;
        assert_eq!(f.events("c"), ["focus"]);
    });
}

#[test]
fn tab_skips_unplaced_disabled_and_unfocusable_probes() {
    pollster::block_on(async {
        let mut state = placed();
        state.rects.remove("a");
        state.disabled.insert("b".to_string());
        let mut f = fixture_with(state, &["c"]).await.unwrap();
        f.send(tap(TAB)).await;
        for id in ["a", "b", "c"] {
            assert!(f.events(id).is_empty());
        }
        assert_eq!(f.heard(), ["key Named(Tab)"]);
    });
}

#[test]
#[should_panic(expected = "two widgets are named \"a\"")]
fn two_widgets_cannot_share_a_name() {
    let _ = Widgets::<State>::new(CONTROLS, 10, |_, _| None)
        .with(Probe::new("a").0)
        .with(Probe::new("a").0);
}

#[test]
fn the_focus_shows_from_the_tab_key_or_a_key_after_a_press() {
    pollster::block_on(async {
        let mut f = fixture().await;
        f.send(press_at(A)).await;
        f.send([release()]).await;
        assert!(f.look("a").focused);
        assert!(!f.look("a").focus_visible);
        // A modifier keeps the focus of a press hidden, and another key shows it.
        f.send(tap(SHIFT)).await;
        assert!(!f.look("a").focus_visible);
        f.send(tap(Key::Character('x'))).await;
        assert!(f.look("a").focus_visible);
        // The Tab key shows the focus that it gives.
        f.send(press_at(A)).await;
        f.send([release()]).await;
        f.send(tap(TAB)).await;
        assert!(f.look("b").focus_visible);
    });
}

#[test]
fn a_press_outside_the_probes_blurs_and_reaches_the_chart() {
    pollster::block_on(async {
        let mut f = fixture().await;
        f.send(press_at(A)).await;
        f.send([release()]).await;
        f.forget();
        f.send(press_at(OUTSIDE)).await;
        assert_eq!(f.events("a"), ["blur"]);
        assert_eq!(f.heard(), ["move", "press"]);
    });
}

#[test]
fn a_probe_that_disappears_gets_cancel_and_blur_with_the_next_event() {
    pollster::block_on(async {
        let mut f = fixture().await;
        f.send(press_at(A)).await;
        f.forget();
        f.app.state_mut().rects.remove("a");
        f.send([moved([20.0, 21.0])]).await;
        assert_eq!(f.events("a"), ["cancel", "blur"]);
        f.send([release()]).await;

        f.send(press_at(B)).await;
        f.send([release()]).await;
        f.forget();
        f.app.state_mut().disabled.insert("b".to_string());
        f.send(tap(Key::Character('x'))).await;
        assert_eq!(f.events("b"), ["blur"]);
        assert_eq!(f.heard(), ["key Character('x')"]);
    });
}

#[test]
fn only_changed_probes_draw_again() {
    pollster::block_on(async {
        let mut f = fixture().await;
        let controls = f.app.scenes().len() - 1;
        let draws = |f: &Fixture| ["a", "b", "c"].map(|id| f.draws(id));
        let before = draws(&f);

        // A chart rebuild that changes no probe's view, rectangle or look draws nothing.
        let scenes = f.send(tap(Key::Character('r'))).await;
        assert!(!scenes.contains(&controls));
        assert_eq!(draws(&f), before);

        // A value change from the chart's handler draws only the probe that shows it.
        let scenes = f.send(tap(Key::Character('v'))).await;
        assert!(scenes.contains(&controls));
        assert_eq!(draws(&f), [before[0] + 1, before[1], before[2]]);
    });
}

#[test]
fn the_hovered_probes_cursor_is_the_apps() {
    pollster::block_on(async {
        let mut f = fixture().await;
        f.send([moved(C)]).await;
        assert_eq!(f.app.cursor(), CursorIcon::Pointer);
        f.send([moved(OUTSIDE)]).await;
        assert_eq!(f.app.cursor(), CursorIcon::Default);
    });
}

/// Hover follows layout changes under a stationary pointer.
#[test]
fn the_hover_follows_probes_that_move_under_a_still_pointer() {
    pollster::block_on(async {
        let mut f = fixture().await;
        f.send([moved(A)]).await;
        assert!(f.look("a").hovered);
        let rects = &mut f.app.state_mut().rects;
        let (a, b) = (rects["a"], rects["b"]);
        rects.insert("a".to_string(), b);
        rects.insert("b".to_string(), a);
        f.send(tap(Key::Character('r'))).await;
        assert!(!f.look("a").hovered);
        assert!(f.look("b").hovered);
    });
}

#[test]
fn a_probe_that_fails_to_draw_fails_the_first_build() {
    pollster::block_on(async {
        let mut state = placed();
        state.values.insert("b".to_string(), -1);
        let error = fixture_with(state, &[]).await.err().unwrap();
        assert!(error.to_string().contains("widget \"b\" failed to draw"));
    });
}

#[test]
fn a_probe_that_fails_later_draws_nothing_and_the_others_stay() {
    pollster::block_on(async {
        let mut f = fixture().await;
        let controls = f.app.scenes().len() - 1;
        f.app.state_mut().values.insert("a".to_string(), -2);
        f.send(tap(Key::Character('v'))).await;
        let drawn = [
            ("a".to_string(), 1),
            ("b".to_string(), 2),
            ("c".to_string(), 2),
        ];
        assert_eq!(groups(&f, controls), drawn);

        // It tries again only when its view changes.
        let failed = f.draws("a");
        f.send(tap(Key::Character('r'))).await;
        assert_eq!(f.draws("a"), failed);
    });
}

/// Widget group names and mark counts in scene `index`, including each group's backing box.
fn groups(f: &Fixture, index: usize) -> Vec<(String, usize)> {
    (f.app.scenes()[index].marks.iter())
        .filter_map(|mark| match mark {
            SceneMark::Group(group) => Some((group.name.clone(), group.marks.len())),
            _ => None,
        })
        .collect()
}

async fn dynamic_app(controls: WidgetList<State>) -> AvengerApp<State> {
    let widgets = Widgets::dynamic(
        CONTROLS,
        10,
        |s: &State| &s.controls,
        |s, id| s.rects.get(id).copied(),
    );
    let mut state = placed();
    state.controls = controls;
    AvengerApp::builder(state, Chart, bundled_label_engine())
        .size([200.0, 200.0])
        .tool(widgets)
        .build()
        .await
        .unwrap()
}

#[test]
fn resetting_a_widget_only_affects_the_next_reconciliation() {
    pollster::block_on(async {
        let mut controls = WidgetList::default();
        controls.push(Probe::new("a").0);
        let mut app = dynamic_app(controls).await;
        async fn paste(app: &mut AvengerApp<State>, text: &str) {
            app.update(&key(TAB, ElementState::Pressed), Instant::now())
                .await;
            app.update(&WindowEvent::Paste(text.into()), Instant::now())
                .await;
            assert_eq!(app.copy_text(), text);
        }
        paste(&mut app, "old").await;
        app.state_mut().controls.reset("a");
        app.waker().request(avenger_app::waker::Refresh::Rebuild);
        app.refresh().await;
        assert_eq!(app.copy_text(), "");
        paste(&mut app, "new").await;

        app.state_mut().controls.push(Probe::new("b").0);
        app.waker().request(avenger_app::waker::Refresh::Rebuild);
        app.refresh().await;
        assert_eq!(app.copy_text(), "new");
    });
}

#[test]
fn replacing_controls_on_blur_does_not_press_the_new_button() {
    pollster::block_on(async {
        let mut controls = WidgetList::default();
        let (mut first, _) = Probe::new("a");
        first.replace_on_blur = true;
        controls.push(first);
        controls.push(avenger_widgets::Button::new("b"));
        let mut app = dynamic_app(controls).await;
        for event in tap(TAB).into_iter().chain(press_at(B)).chain([release()]) {
            app.update(&event, Instant::now()).await;
        }
        assert_eq!(app.scene(CONTROLS).unwrap().marks.len(), 1);
        assert!(!app.state().heard.iter().any(|s| s == "activated"));
        for event in press_at(B).into_iter().chain([release()]) {
            app.update(&event, Instant::now()).await;
        }
        assert!(app.state().heard.iter().any(|s| s == "activated"));
    });
}

#[test]
fn clearing_the_list_on_click_does_not_capture_the_next_press() {
    pollster::block_on(async {
        let mut controls = WidgetList::default();
        let (mut first, _) = Probe::new("a");
        first.clear_on_click = true;
        controls.push(first);
        let mut app = dynamic_app(controls).await;
        for event in press_at(A).into_iter().chain([release()]) {
            app.update(&event, Instant::now()).await;
        }
        assert!(app.scene(CONTROLS).unwrap().marks.is_empty());
        let (next, log) = Probe::new("b");
        app.state_mut().controls.push(next);
        app.waker().request(avenger_app::waker::Refresh::Rebuild);
        app.refresh().await;
        for event in press_at(B) {
            app.update(&event, Instant::now()).await;
        }
        assert!(log.lock().unwrap().look.pressed);
    });
}

#[test]
fn a_dynamic_list_keeps_a_press_and_private_state_by_id() {
    pollster::block_on(async {
        let list = |ids: &[&str]| {
            let mut list = WidgetList::default();
            let mut logs = Vec::new();
            for id in ids {
                let (probe, log) = Probe::new(id);
                list.push(probe);
                logs.push(log);
            }
            (list, logs)
        };
        let mut app = dynamic_app(list(&["a", "b"]).0).await;
        for event in press_at(A) {
            app.update(&event, Instant::now()).await;
        }
        app.update(&WindowEvent::Paste("draft".into()), Instant::now())
            .await;
        assert_eq!(app.copy_text(), "draft");
        let (controls, logs) = list(&["c", "b", "a"]);
        app.state_mut().controls = controls;
        app.waker().request(avenger_app::waker::Refresh::Rebuild);
        app.refresh().await;
        assert_eq!(app.copy_text(), "draft");
        assert!(logs[2].lock().unwrap().look.pressed);
        app.update(&release(), Instant::now()).await;
        assert!(logs[2]
            .lock()
            .unwrap()
            .events
            .iter()
            .any(|event| event == "release"));

        // The same id with a different concrete type cannot inherit the probe's String.
        let mut buttons = WidgetList::default();
        buttons.push(avenger_widgets::Button::new("a").on_press(|s: &mut State| {
            s.controls = WidgetList::default();
            Rebuild::none()
        }));
        app.state_mut().controls = buttons;
        app.waker().request(avenger_app::waker::Refresh::Rebuild);
        app.refresh().await;
        assert_eq!(app.copy_text(), "");
        assert_eq!(app.scene(CONTROLS).unwrap().marks.len(), 1);

        // Removing the button in its own release handler must also clear its drawing.
        for event in press_at(A).into_iter().chain([release()]) {
            app.update(&event, Instant::now()).await;
        }
        assert!(app.scene(CONTROLS).unwrap().marks.is_empty());
        assert_eq!(app.copy_text(), "");
        app.state_mut().controls = list(&["a"]).0;
        app.waker().request(avenger_app::waker::Refresh::Rebuild);
        app.refresh().await;
        assert_eq!(app.copy_text(), "");
    });
}
