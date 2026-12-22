//! The maps and their modes: the drags that pan in the Pan mode, draw a box in the Box mode,
//! and draw a lasso in the Lasso mode, and toggling tooltips. The tests draw no tiles, since the
//! app has no image cache.

use std::sync::Mutex;

use avenger_chart_app::{ChartAppState, ChartUpdates};
use avenger_common::time::Instant;
use avenger_eventstream::window::{
    ElementState, MouseButton, WindowCursorMoved, WindowEvent, WindowMouseInput,
};
use avenger_selection::Condition;

use super::*;

type App = avenger_app::app::AvengerApp<ChartAppState>;

/// The app of the chart, with its updates handle and each settled change in `heard`.
async fn app(heard: Arc<Mutex<Vec<ChartChange>>>) -> (App, ChartUpdates) {
    let updates = ChartUpdates::new();
    let app = ChartApp::new(chart(), cascade(), engine())
        .size(SIZE)
        .reports(Reports::Settled)
        .updates(&updates)
        .on_change(move |change| heard.lock().unwrap().push(change.clone()))
        .build()
        .await
        .unwrap()
        .with_runtime(tokio::runtime::Handle::current())
        .unwrap();
    (app, updates)
}

/// Sends `events` to the app, apart in time.
async fn send(app: &mut App, events: impl IntoIterator<Item = WindowEvent>) {
    for event in events {
        std::thread::sleep(Duration::from_millis(10));
        app.update(&event, Instant::now()).await;
    }
}

fn moved(at: [f32; 2]) -> WindowEvent {
    WindowEvent::CursorMoved(WindowCursorMoved { position: at })
}

fn mouse(state: ElementState) -> WindowEvent {
    WindowEvent::MouseInput(WindowMouseInput {
        state,
        button: MouseButton::Left,
    })
}

/// A press at the first of `path`, moves through the rest, and a release at the last.
fn drag_through(path: &[[f32; 2]]) -> Vec<WindowEvent> {
    let mut events = vec![moved(path[0]), mouse(ElementState::Pressed)];
    events.extend(path[1..].iter().map(|at| moved(*at)));
    events.push(mouse(ElementState::Released));
    events
}

/// Switches mode `name` to `on` and refreshes the app until it settles.
async fn set_mode(app: &mut App, updates: &ChartUpdates, name: &str, on: bool) {
    updates.set_mode(name, on);
    app.refresh().await;
}

/// The point at the fractions `[x, y]` of the rectangle of the plot `index`.
fn at(app: &App, index: usize, [x, y]: [f32; 2]) -> [f32; 2] {
    let [left, top, width, height] = app.state().plots()[index].rect;
    [left + width * x, top + height * y]
}

/// The clauses of the selection of the earthquakes.
fn quakes(app: &App) -> Vec<avenger_selection::Clause> {
    app.state().evaluator().selections()[QUAKES].clauses.clone()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_maps_start_in_pan_and_tooltips_modes() {
    let (app, _) = app(Arc::default()).await;
    assert_eq!(app.state().plots().len(), 2);
    assert_eq!(app.state().modes(), ["pan", "tooltips"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn toggling_tooltips_updates_the_active_modes() {
    let (mut app, updates) = app(Arc::default()).await;
    set_mode(&mut app, &updates, "tooltips", false).await;
    assert_eq!(app.state().modes(), ["pan"]);
    set_mode(&mut app, &updates, "tooltips", true).await;
    assert_eq!(app.state().modes(), ["pan", "tooltips"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_drag_pans_a_map_in_the_pan_mode_and_draws_a_box_in_the_box_mode() {
    let (mut app, updates) = app(Arc::default()).await;
    let (from, to) = (at(&app, 1, [0.3, 0.3]), at(&app, 1, [0.6, 0.6]));
    send(&mut app, drag_through(&[from, to])).await;
    assert!(app.state().evaluator().projection_view(1).is_some());
    assert!(quakes(&app).is_empty());

    // The next press stands apart from the last release, so it is no double click.
    std::thread::sleep(Duration::from_millis(600));
    set_mode(&mut app, &updates, "box", true).await;
    assert_eq!(app.state().modes(), ["box", "tooltips"]);
    let view = |app: &App| format!("{:?}", app.state().evaluator().projection_view(1));
    let panned = view(&app);
    send(&mut app, drag_through(&[from, to])).await;
    // The box selects ranges of longitude and latitude, and pans nothing.
    let clauses = quakes(&app);
    let [clause] = &clauses[..] else {
        panic!("one clause: {clauses:?}");
    };
    let columns: Vec<&str> = (clause.conditions.iter())
        .flat_map(|condition| condition.columns())
        .collect();
    assert_eq!(columns, ["lon", "lat"]);
    assert_eq!(view(&app), panned);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_drag_draws_a_lasso_in_the_lasso_mode() {
    let (mut app, updates) = app(Arc::default()).await;
    set_mode(&mut app, &updates, "lasso", true).await;
    assert_eq!(app.state().modes(), ["lasso", "tooltips"]);
    let path = [[0.3, 0.3], [0.6, 0.3], [0.6, 0.6], [0.3, 0.6], [0.31, 0.31]]
        .map(|fraction| at(&app, 0, fraction));
    send(&mut app, drag_through(&path)).await;
    let clauses = quakes(&app);
    let [clause] = &clauses[..] else {
        panic!("one clause: {clauses:?}");
    };
    assert!(
        matches!(clause.conditions[..], [Condition::Polygon { .. }]),
        "{:?}",
        clause.conditions
    );
}
