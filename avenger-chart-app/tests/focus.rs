//! The keyboard focus of the instances of components in a chart app: the Tab key moves it
//! through the focusable instances in the order of the chart, a press on an instance gives it
//! the focus, a press beside every instance ends it, and the rows of the events tell where it is.

mod support;

use arrow::array::RecordBatch;
use avenger_app::app::AvengerApp;
use avenger_chart::{
    events::{types, Event},
    prelude::*,
};
use avenger_chart_app::{ChartAppState, ChartUpdate, RING_SCENE, WIDGET_SCENE};
use avenger_eventstream::window::{ElementState, Key, NamedKey, WindowEvent, WindowKeyboardInput};
use avenger_scenegraph::marks::mark::SceneMark;

use support::*;

/// An app of `chart` that captures its events.
async fn capturing(chart: Chart) -> AvengerApp<ChartAppState> {
    let (mut app, updates, _) = app(chart).await;
    updates.capture_events(true);
    app.refresh().await;
    app
}

fn press(key: Key) -> WindowEvent {
    key_event(key, ElementState::Pressed, false)
}

fn key_event(key: Key, state: ElementState, repeat: bool) -> WindowEvent {
    WindowEvent::KeyboardInput(WindowKeyboardInput {
        physical: None,
        repeat,
        key,
        state,
        text: None,
    })
}

fn tab() -> WindowEvent {
    press(Key::Named(NamedKey::Tab))
}

/// The type, the `mark_id`, and the `focused` of each focus, blur, and key press of `app` since
/// the last call.
async fn moves(
    app: &mut AvengerApp<ChartAppState>,
    inputs: impl IntoIterator<Item = WindowEvent>,
) -> Vec<(String, Option<String>, Option<String>)> {
    send(app, inputs).await;
    let rows: Vec<Event> = app.state_mut().take_events();
    (rows.into_iter())
        .filter(|row| {
            [types::FOCUS, types::BLUR, types::KEY_PRESS].contains(&row.ty.as_str())
                && row.key.as_deref() != Some("Shift")
        })
        .map(|row| (row.ty, row.mark_id, row.focused))
        .collect()
}

fn row(
    ty: &str,
    mark_id: Option<&str>,
    focused: Option<&str>,
) -> (String, Option<String>, Option<String>) {
    (
        ty.to_string(),
        mark_id.map(String::from),
        focused.map(String::from),
    )
}

/// The symbols of `cars` with the `id` `points`, as the view of the instance `id`, focusable or
/// not.
fn instance(cars: RecordBatch, id: &str, focusable: bool) -> Chart {
    let layer =
        CartesianLayer::symbol(cars, SymbolMark::builder().x("weight").y("mpg")).id("points");
    let chart = Chart::builder(Plot::cartesian([layer]))
        .build()
        .unwrap()
        .with_scope(id, avenger_chart::proto::ScopeKind::Component);
    if focusable {
        chart.focusable()
    } else {
        chart
    }
}

/// A column of the charts `charts`.
fn column(charts: impl IntoIterator<Item = Chart>) -> Chart {
    let children: Vec<NodeBuilder> = charts.into_iter().map(NodeBuilder::from).collect();
    Chart::builder(Concat::new(Direction::Column).children(children))
        .build()
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_tab_key_moves_the_focus_through_the_instances_in_the_order_of_the_chart() {
    let cars = cars();
    let chart = column([
        instance(cars.clone(), "first", true),
        instance(cars.clone(), "plain", false),
        instance(cars, "second", true),
    ]);
    let mut app = capturing(chart).await;
    assert_eq!(
        moves(&mut app, [tab()]).await,
        [
            row(types::KEY_PRESS, None, None),
            row(types::FOCUS, Some("first"), Some("first")),
        ]
    );
    // The key of a focus row is the key that moved it.
    send(&mut app, [tab()]).await;
    let rows = app.state_mut().take_events();
    let focus = rows.iter().find(|row| row.ty == types::FOCUS).unwrap();
    assert_eq!(focus.key.as_deref(), Some("Tab"));
    assert_eq!(focus.mark_id.as_deref(), Some("second"));
    let blur = rows.iter().find(|row| row.ty == types::BLUR).unwrap();
    assert_eq!(blur.mark_id.as_deref(), Some("first"));
    // A key row holds the instance that had the focus before it, and the Tab key past the last
    // instance ends the focus.
    assert_eq!(
        moves(&mut app, [press(Key::Character('a')), tab()]).await,
        [
            row(types::KEY_PRESS, None, Some("second")),
            row(types::KEY_PRESS, None, Some("second")),
            row(types::BLUR, Some("second"), None),
        ]
    );
    // Shift and the Tab key go back, from the last instance.
    let shift = Key::Named(NamedKey::Shift);
    let back = moves(
        &mut app,
        [
            press(shift),
            tab(),
            key_event(shift, ElementState::Released, false),
        ],
    )
    .await;
    assert_eq!(
        back,
        [
            row(types::KEY_PRESS, None, None),
            row(types::FOCUS, Some("second"), Some("second")),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_panels_of_one_instance_are_one_stop() {
    let kind = avenger_chart::proto::ScopeKind::Component;
    let chart = |repeat| {
        let panels = Node::partitions(&cars(), "origin", PartitionOrder::Ascending, |cell| {
            let chart = Chart::builder(Plot::cartesian([CartesianLayer::symbol(
                cell,
                SymbolMark::builder().x("weight").y("mpg"),
            )
            .id("points")]))
            .build()?;
            Ok(if repeat {
                chart
                    .with_panel_scope("panels", kind, &["origin".into()])
                    .focusable()
            } else {
                chart
            })
        })
        .unwrap();
        Chart::builder(
            Concat::new(Direction::Row)
                .facet("origin")
                .children(panels)
                .id("origins"),
        )
        .build()
        .unwrap()
    };
    let mut repeated = capturing(chart(true)).await;
    send(&mut repeated, [tab(), tab(), tab()]).await;
    let rows = repeated.state_mut().take_events();
    let panels = |ty: &str| {
        rows.iter()
            .filter(|e| e.ty == ty)
            .filter_map(|e| {
                if ty == types::BLUR {
                    e.panel.clone()
                } else {
                    e.focus_panel.clone()
                }
            })
            .collect::<Vec<_>>()
    };
    let keys = panels(types::KEY_PRESS);
    let expected = repeated
        .state()
        .plots()
        .iter()
        .take(2)
        .map(|p| p.identity.panel_key())
        .collect::<Vec<_>>();
    assert_eq!(keys, expected);
    assert_eq!(panels(types::BLUR), expected);
    assert_eq!(&panels(types::FOCUS)[..2], expected);
    // There was no pointer position during the keyboard transitions.
    assert!(rows
        .iter()
        .filter(|row| row.ty == types::KEY_PRESS)
        .all(|row| row.panel.is_none()));
    let blur = rows.iter().find(|e| e.ty == types::BLUR).unwrap();
    assert_eq!(blur.panel.as_ref(), Some(&keys[0]));
    assert_eq!(blur.focus_panel.as_ref(), Some(&keys[1]));
    assert_ne!(keys[0], keys[1]);
    let mut app = capturing(chart(false).with_scope("panels", kind).focusable()).await;
    assert!(app.state().plots().len() > 1);
    assert_eq!(
        moves(&mut app, [tab(), tab()]).await,
        [
            row(types::KEY_PRESS, None, None),
            row(types::FOCUS, Some("panels"), Some("panels")),
            row(types::KEY_PRESS, None, Some("panels")),
            row(types::BLUR, Some("panels"), None),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_press_gives_the_focus_to_a_focusable_instance_and_a_press_beside_it_ends_it() {
    let cars = cars();
    let chart = column([
        instance(cars.clone(), "first", true),
        instance(cars, "plain", false),
    ]);
    let mut app = capturing(chart).await;
    let first = center(&app, 0);
    let plain = center(&app, 1);
    let click = |at: [f32; 2]| {
        [
            moved(at),
            mouse(ElementState::Pressed),
            mouse(ElementState::Released),
        ]
    };
    // A press in the plot of a focusable instance, on its marks or not.
    assert_eq!(
        moves(&mut app, click(first)).await,
        [row(types::FOCUS, Some("first"), Some("first"))]
    );
    // A press on an instance that is not focusable takes the focus from the instance.
    assert_eq!(
        moves(&mut app, click(plain)).await,
        [row(types::BLUR, Some("first"), None)]
    );
    // The window that loses the focus ends it too.
    moves(&mut app, click(first)).await;
    assert_eq!(
        moves(&mut app, [WindowEvent::WindowFocused(false)]).await,
        [row(types::BLUR, Some("first"), None)]
    );
}

/// The position of the text `text` in the scene of the widgets.
fn label_at(app: &AvengerApp<ChartAppState>, text: &str) -> [f32; 2] {
    fn find(marks: &[SceneMark], origin: [f32; 2], text: &str) -> Option<[f32; 2]> {
        marks.iter().find_map(|mark| match mark {
            SceneMark::Group(group) => find(
                &group.marks,
                [origin[0] + group.origin[0], origin[1] + group.origin[1]],
                text,
            ),
            SceneMark::Text(mark) if mark.text.as_vec(1, None)[0] == text => {
                let [x, y] = [mark.x.as_vec(1, None)[0], mark.y.as_vec(1, None)[0]];
                Some([origin[0] + x, origin[1] + y])
            }
            _ => None,
        })
    }
    let scene = app.scene(WIDGET_SCENE).unwrap();
    find(&scene.marks, scene.origin, text).expect("the label")
}

#[tokio::test(flavor = "multi_thread")]
async fn the_focus_moves_between_an_instance_and_the_widgets() {
    let origins = cars().column_by_name("origin").unwrap().clone();
    let radio = Widget::radio(
        RadioWidget::new(
            "origin",
            WidgetDomain::summary(WidgetSummaryDomain::new(Value::list(origins))),
        )
        .clear_label("All"),
    )
    .id("origin");
    let filtered = CartesianLayer::symbol(cars(), SymbolMark::builder().x("weight").y("mpg"));
    let children = vec![
        NodeBuilder::from(instance(cars(), "first", true)),
        NodeBuilder::from(Plot::cartesian([filtered]).widgets(vec![radio])),
    ];
    let chart = Chart::builder(Concat::new(Direction::Column).children(children))
        .variables([Variable::new("origin", "Japan")])
        .selections([Selection::new("filter", SelectionResolution::Intersect)])
        .build()
        .unwrap();
    let mut app = capturing(chart).await;
    // Without a focus, the Tab key enters the instances first.
    assert_eq!(
        moves(&mut app, [tab()]).await,
        [
            row(types::KEY_PRESS, None, None),
            row(types::FOCUS, Some("first"), Some("first")),
        ]
    );
    // Forward Tab from the last instance hands off to the first widget, blurring the instance.
    assert_eq!(
        moves(&mut app, [tab()]).await,
        [
            row(types::KEY_PRESS, None, Some("first")),
            row(types::BLUR, Some("first"), Some("origin")),
        ]
    );
    // Backward Shift+Tab from the first widget returns focus to the last instance.
    let shift_tab = [
        press(Key::Named(NamedKey::Shift)),
        tab(),
        key_event(Key::Named(NamedKey::Shift), ElementState::Released, false),
    ];
    assert_eq!(
        moves(&mut app, shift_tab.clone()).await,
        [
            row(types::KEY_PRESS, None, Some("origin")),
            row(types::FOCUS, Some("first"), Some("first")),
        ]
    );
    // A click on a widget takes the focus from the instance, and the rows tell the widget's id.
    let japan = label_at(&app, "Japan");
    let click = [
        moved(japan),
        mouse(ElementState::Pressed),
        mouse(ElementState::Released),
    ];
    assert_eq!(
        moves(&mut app, click).await,
        [row(types::BLUR, Some("first"), Some("origin"))]
    );
    // Forward Tab past the last widget leaves the chart.
    assert_eq!(
        moves(&mut app, [tab()]).await,
        [row(types::KEY_PRESS, None, Some("origin"))]
    );
    // Backward Shift+Tab from nothing enters the last widget first, then moves back to instances.
    assert_eq!(
        moves(&mut app, shift_tab.clone()).await,
        [row(types::KEY_PRESS, None, None)]
    );
    assert_eq!(
        moves(&mut app, shift_tab).await,
        [
            row(types::KEY_PRESS, None, Some("origin")),
            row(types::FOCUS, Some("first"), Some("first")),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn window_blur_clears_focus_before_a_later_key_in_the_same_batch() {
    let cars = cars();
    let chart = instance(cars, "first", true);
    let mut app = capturing(chart).await;
    send(&mut app, [tab()]).await;
    let _ = app.state_mut().take_events();
    assert_eq!(
        moves(
            &mut app,
            [
                WindowEvent::WindowFocused(false),
                press(Key::Character('a'))
            ],
        )
        .await,
        [
            row(types::BLUR, Some("first"), None),
            row(types::KEY_PRESS, None, None),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn negative_outline_offset_clamps_ring_dimensions_and_corner_radius() {
    let cars = cars();
    let chart = instance(cars, "first", true);
    let (mut app, updates, _) = app(chart).await;
    send(&mut app, [tab()]).await;
    let css = "component#first:focus-visible { outline: 2 solid red; outline-offset: -500; }";
    updates.send(ChartUpdate::styles(cascade_with(css)));
    app.refresh().await;
    let scene = app.scene(RING_SCENE).unwrap();
    assert_eq!(scene.marks.len(), 1);
    let SceneMark::Rect(rect) = &scene.marks[0] else {
        panic!("expected rect mark");
    };
    assert!(rect.width.as_ref().unwrap().as_vec(1, None)[0] >= 0.0);
    assert!(rect.height.as_ref().unwrap().as_vec(1, None)[0] >= 0.0);
    assert!(rect.corner_radius.as_vec(1, None)[0] >= 0.0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_row_holds_the_domains_of_the_plot_of_the_focused_instance() {
    let cars = cars();
    let chart = column([
        instance(cars.clone(), "plain", false),
        instance(cars, "first", true),
    ]);
    let mut app = capturing(chart).await;
    // The pointer stands over the plot of the other instance.
    let plain = center(&app, 0);
    send(&mut app, [moved(plain), tab(), press(Key::Character('a'))]).await;
    let rows = app.state_mut().take_events();
    let key = rows.last().unwrap();
    assert_eq!(key.key.as_deref(), Some("a"));
    assert_eq!(key.plot_marks, [Some("plain.points".to_string())]);
    assert_eq!(key.domain_marks, [Some("first.points".to_string())]);
    assert_eq!(key.domain_texts.len(), 2);
    // A key without a focus holds the domains of the plot under the pointer.
    let tab = rows
        .iter()
        .find(|row| row.key.as_deref() == Some("Tab"))
        .unwrap();
    assert_eq!(tab.domain_marks, [Some("plain.points".to_string())]);
}

/// The left, top, width, height, and stroke width of each focus ring of `app`, in its highest
/// scene.
fn rings(app: &AvengerApp<ChartAppState>) -> Vec<[f32; 5]> {
    let scene = app.scene(RING_SCENE).unwrap();
    scene
        .marks
        .iter()
        // A ring clipped to its host is inside a group at the origin.
        .flat_map(|mark| match mark {
            SceneMark::Group(group) => group.marks.as_slice(),
            _ => std::slice::from_ref(mark),
        })
        .filter_map(|mark| match mark {
            SceneMark::Rect(rect) => Some([
                rect.x.as_vec(1, None)[0],
                rect.y.as_vec(1, None)[0],
                rect.width.as_ref().unwrap().as_vec(1, None)[0],
                rect.height.as_ref().unwrap().as_vec(1, None)[0],
                rect.stroke_width.as_vec(1, None)[0],
            ]),
            _ => None,
        })
        .collect()
}

fn assert_component_ring(app: &AvengerApp<ChartAppState>, first: usize, count: usize, width: f32) {
    let drawn = rings(app);
    let [[x, y, w, h, stroke]] = drawn.as_slice() else {
        panic!("expected one component ring: {drawn:?}")
    };
    assert_eq!(*stroke, width);
    for plot in &app.state().plots()[first..first + count] {
        let [px, py, pw, ph] = plot.rect;
        assert!(*x < px && *y < py && x + w > px + pw && y + h > py + ph);
    }
}

/// The ring of `width` around the plot at `plot`, `offset` outside it, as [`rings`] gives it.
fn ring(app: &AvengerApp<ChartAppState>, plot: usize, width: f32, offset: f32) -> [f32; 5] {
    let [x, y, w, h] = app.state().plots()[plot].rect;
    let out = offset + width / 2.0;
    [x - out, y - out, w + 2.0 * out, h + 2.0 * out, width]
}

#[tokio::test(flavor = "multi_thread")]
async fn an_instance_has_a_ring_while_the_tab_key_or_a_key_after_a_press_shows_its_focus() {
    let cars = cars();
    let chart = column([
        instance(cars.clone(), "first", true),
        instance(cars.clone(), "second", true),
        instance(cars, "own", true).own_focus_ring(),
    ]);
    let (mut app, updates, _) = app(chart).await;
    assert_eq!(rings(&app), Vec::<[f32; 5]>::new());
    // The Tab key shows the focus that it gives, with the outline of the widgets' ring.
    send(&mut app, [tab()]).await;
    assert_component_ring(&app, 0, 1, 2.0);
    // A press on the instance that has the focus hides it.
    let first = center(&app, 0);
    let click = [
        moved(first),
        mouse(ElementState::Pressed),
        mouse(ElementState::Released),
    ];
    send(&mut app, click.clone()).await;
    assert_eq!(rings(&app), Vec::<[f32; 5]>::new());
    send(&mut app, [tab()]).await;
    assert_component_ring(&app, 1, 1, 2.0);
    // An instance whose view draws its own ring has none of the chart.
    send(&mut app, [tab()]).await;
    assert_eq!(rings(&app), Vec::<[f32; 5]>::new());
    // A press gives the focus without its ring, and a modifier keeps it hidden.
    send(&mut app, [press(Key::Character('A'))]).await;
    send(&mut app, click).await;
    // A canceled repeat cannot reveal the new owner's ring, even after a Shift change.
    let mut repeat = press(Key::Character('a'));
    if let WindowEvent::KeyboardInput(event) = &mut repeat {
        event.repeat = true;
    }
    send(&mut app, [repeat, press(Key::Named(NamedKey::Shift))]).await;
    assert_eq!(rings(&app), Vec::<[f32; 5]>::new());
    // Another key shows it.
    send(&mut app, [press(Key::Character('a'))]).await;
    assert_component_ring(&app, 0, 1, 2.0);
    // The outline of the instance's `component` styles its ring.
    let css = "component#first:focus-visible { outline: 4 solid red; outline-offset: 1; }";
    updates.send(ChartUpdate::styles(cascade_with(css)));
    app.refresh().await;
    assert_component_ring(&app, 0, 1, 4.0);
    let css = "component:focus-visible { outline-style: none; }";
    updates.send(ChartUpdate::styles(cascade_with(css)));
    app.refresh().await;
    assert_eq!(rings(&app), Vec::<[f32; 5]>::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn clicking_below_the_plot_focuses_the_whole_mixed_component() {
    use avenger_chart::proto::{ScopeKind, TextBox};
    let chart = column([
        instance(cars(), "plot", false),
        Chart::builder(TextBox::new("Frame")).build().unwrap(),
    ])
    .with_scope("player", ScopeKind::Component)
    .focusable();
    let mut app = capturing(chart).await;
    let [x, y, w, h] = app.state().plots()[0].rect;
    send(
        &mut app,
        [
            moved([x + w / 2., y + h + 4.]),
            mouse(ElementState::Pressed),
            mouse(ElementState::Released),
        ],
    )
    .await;
    assert!(app
        .state_mut()
        .take_events()
        .iter()
        .any(|e| e.ty == types::FOCUS && e.mark_id.as_deref() == Some("player")));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_parent_precedes_its_focusable_part_and_each_owns_its_ring() {
    let cars = cars();
    let parts = column([
        instance(cars.clone(), "lo", true).own_focus_ring(),
        instance(cars.clone(), "hi", false),
    ])
    .with_scope("range", avenger_chart::proto::ScopeKind::Component)
    .focusable();
    let chart = column([parts, instance(cars, "after", true)]);
    let (mut app, updates, _) = app(chart).await;
    updates.capture_events(true);
    app.refresh().await;
    // The parent has its own stop before the low knob.
    assert_eq!(
        moves(&mut app, [tab()]).await,
        [
            row(types::KEY_PRESS, None, None),
            row(types::FOCUS, Some("range"), Some("range"))
        ]
    );
    assert_component_ring(&app, 0, 2, 2.0);
    assert_eq!(
        moves(&mut app, [tab()]).await,
        [
            row(types::KEY_PRESS, None, Some("range")),
            row(types::BLUR, Some("range"), Some("range.lo")),
            row(types::FOCUS, Some("range.lo"), Some("range.lo"))
        ]
    );
    assert!(rings(&app).is_empty(), "the low knob draws its own ring");
    let rows = moves(&mut app, [tab()]).await;
    assert!(rows.contains(&row(types::FOCUS, Some("after"), Some("after"))));
    // Reenter the parent with its own outline style.
    send(
        &mut app,
        [
            press(Key::Named(NamedKey::Tab)),
            press(Key::Named(NamedKey::Tab)),
        ],
    )
    .await;
    let css = "component#range:focus-visible { outline: 4 solid red; outline-offset: 1; }";
    updates.send(ChartUpdate::styles(cascade_with(css)));
    app.refresh().await;
    assert_component_ring(&app, 0, 2, 4.0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_row_holds_the_domains_of_every_plot_of_an_instance_with_private_parts() {
    let cars = cars();
    let parts = column([
        instance(cars.clone(), "lo", false),
        instance(cars, "hi", false),
    ])
    .with_scope("range", avenger_chart::proto::ScopeKind::Component)
    .focusable();
    let mut app = capturing(parts).await;
    send(&mut app, [tab(), press(Key::Character('a'))]).await;
    let rows = app.state_mut().take_events();
    let key = rows.last().unwrap();
    assert_eq!(key.key.as_deref(), Some("a"));
    assert_eq!(
        key.domain_marks,
        [
            Some("range.lo.points".to_string()),
            Some("range.hi.points".to_string())
        ]
    );
    assert_eq!(key.domain_texts.len(), 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_focusable_tool_draws_a_ring_styled_by_tool_focus_visible() {
    let cars = cars();
    let host = CartesianLayer::symbol(cars.clone(), SymbolMark::builder().x("weight").y("mpg"));
    let overlay = Chart::builder(Plot::cartesian([CartesianLayer::symbol(
        cars,
        SymbolMark::builder().x("weight").y("mpg"),
    )
    .id("dot")]))
    .build()
    .unwrap()
    .with_scope("mean", avenger_chart::proto::ScopeKind::Tool)
    .fitting_no_scale()
    .focusable();
    let chart = Chart::builder(Plot::overlay([
        NodeBuilder::from(Plot::cartesian([host])),
        NodeBuilder::from(overlay),
    ]))
    .build()
    .unwrap();
    let (mut app, updates, _) = app(chart).await;
    updates.capture_events(true);
    app.refresh().await;
    assert_eq!(
        moves(&mut app, [tab()]).await,
        [
            row(types::KEY_PRESS, None, None),
            row(types::FOCUS, Some("mean"), Some("mean")),
        ]
    );
    assert_eq!(rings(&app), [ring(&app, 0, 2.0, 2.0)]);
    let css = "\
        tool#mean:focus-visible { outline: 4 solid red; outline-offset: 1; }\n\
        component#mean:focus-visible { outline: 1 solid blue; outline-offset: 9; }\n\
    ";
    updates.send(ChartUpdate::styles(cascade_with(css)));
    app.refresh().await;
    assert_eq!(rings(&app), [ring(&app, 0, 4.0, 1.0)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn hiding_a_tool_cancels_only_its_drag_and_blurs_it_once() {
    let overlay = |id: &str| {
        Chart::builder(Plot::cartesian([CartesianLayer::symbol(
            cars(),
            SymbolMark::builder().x("weight").y("mpg"),
        )
        .id("probe")]))
        .build()
        .unwrap()
        .with_scope(id, avenger_chart::proto::ScopeKind::Tool)
        .fitting_no_scale()
        .focusable()
    };
    let host =
        CartesianLayer::symbol(cars(), SymbolMark::builder().x("weight").y("mpg")).id("host");
    let chart = Chart::builder(Plot::overlay([
        NodeBuilder::from(Plot::cartesian([host])),
        NodeBuilder::from(overlay("first")),
        NodeBuilder::from(overlay("second")),
    ]))
    .build()
    .unwrap();
    let (mut app, updates, _) = app(chart).await;
    updates.capture_events(true);
    updates.send(ChartUpdate::styles(cascade_with(
        "@container (width < 400px) { tool#first { display: none; } }
         tool#second > mark { display: none; }",
    )));
    app.refresh().await;
    let resize = |width| {
        WindowEvent::WindowResize(avenger_eventstream::window::WindowResizeEvent {
            size: [width, SIZE[1]],
        })
    };
    let at = center(&app, 0);
    send(
        &mut app,
        [
            moved(at),
            mouse(ElementState::Pressed),
            // Two eligible tools share the empty plot. Tab selects the first.
            tab(),
        ],
    )
    .await;
    assert_eq!(rings(&app).len(), 1);
    send(&mut app, [resize(390.)]).await;
    assert!(rings(&app).is_empty());
    send(&mut app, [resize(380.)]).await;
    let plot = &app.state().plots()[0];
    assert_eq!(plot.layers.len(), 3);
    assert!(plot.layers[1].suppressed && plot.layers[1].marks.is_empty());
    assert!(!plot.layers[2].suppressed && plot.layers[2].marks.is_empty());
    let narrow = center(&app, 0);
    send(&mut app, [moved(narrow)]).await;
    send(&mut app, [resize(400.)]).await;
    send(&mut app, [mouse(ElementState::Released)]).await;
    let rows = app.state_mut().take_events();
    let events = |ty: &str| rows.iter().filter(|r| r.ty == ty).collect::<Vec<_>>();
    assert_eq!(events(types::MOUSE_CANCEL).len(), 1);
    assert_eq!(
        events(types::MOUSE_CANCEL)[0].cancel_tool.as_deref(),
        Some("first")
    );
    assert_eq!(events(types::BLUR).len(), 1);
    assert_eq!(events(types::BLUR)[0].mark_id.as_deref(), Some("first"));
    assert_eq!(
        events(types::BLUR)[0].tool_recipients.as_ref().unwrap(),
        &["first", "second"]
    );
    let motion = events(types::CURSOR_MOVED).pop().unwrap();
    assert_eq!(
        motion.plot_marks,
        [Some("host".into()), Some("second.probe".into())]
    );
    assert_eq!(motion.domain_marks, motion.plot_marks);
    assert_eq!(motion.inverted_texts.len(), 4);
    assert_eq!(motion.domain_texts.len(), 4);
    assert_eq!(
        events(types::MOUSE_DOWN)[0]
            .tool_recipients
            .as_ref()
            .unwrap(),
        &["first", "second"]
    );
    assert_eq!(
        events(types::MOUSE_UP)[0].tool_recipients.as_ref().unwrap(),
        &["second"]
    );
    assert!(rings(&app).is_empty());
    assert!(!app.state().plots()[0].layers[1].marks.is_empty());
    assert!(moves(&mut app, [tab()]).await.contains(&row(
        types::FOCUS,
        Some("first"),
        Some("first")
    )));

    // A second button supersedes the first press. Its later release
    // cannot reach a newly visible tool.
    use avenger_eventstream::window::{MouseButton, WindowMouseInput};
    let right = |state| {
        WindowEvent::MouseInput(WindowMouseInput {
            state,
            button: MouseButton::Right,
        })
    };
    for left_first in [false, true] {
        let mut releases = [right(ElementState::Released), mouse(ElementState::Released)];
        if left_first {
            releases.reverse();
        }
        send(
            &mut app,
            [mouse(ElementState::Pressed), right(ElementState::Pressed)],
        )
        .await;
        send(&mut app, releases).await;
        let rows = app.state_mut().take_events();
        let recipients = |button: &str| {
            rows.iter()
                .find(|r| r.ty == types::MOUSE_UP && r.button.as_deref() == Some(button))
                .unwrap()
                .tool_recipients
                .as_ref()
                .unwrap()
        };
        assert!(recipients("left").is_empty());
        assert_eq!(recipients("right"), &["first", "second"]);
    }
    send(
        &mut app,
        [
            mouse(ElementState::Pressed),
            WindowEvent::WindowFocused(false),
        ],
    )
    .await;
    let rows = app.state_mut().take_events();
    let cancelled = rows
        .iter()
        .filter(|r| r.ty == types::MOUSE_CANCEL)
        .collect::<Vec<_>>();
    assert_eq!(cancelled.len(), 1);
    assert_eq!(
        cancelled[0].tool_recipients.as_ref().unwrap(),
        &["first", "second"]
    );
}

fn editor() -> Chart {
    use avenger_chart::proto::{FlexDirection, Focus, Layout, Scope, ScopeKind, TextBox};
    let line = Widget::text_input(TextInputWidget::builder().variable("query")).id("line");
    Chart::builder(
        Layout::builder()
            .flex_direction(FlexDirection::Column)
            .children([
                NodeBuilder::from(TextBox::new("Search")),
                Layout::builder()
                    .id("editor")
                    .flex_direction(FlexDirection::Column)
                    .children([WidgetNode::new(line)])
                    .into(),
            ]),
    )
    .variables([Variable::new("query", "initial")])
    .build()
    .unwrap()
    .with_instance_scope(
        ScopeKind::Component,
        &Scope {
            id: "field".into(),
            focus: Focus::Delegated as i32,
            ..Default::default()
        },
    )
    .with_scope("form", ScopeKind::Component)
}

#[tokio::test(flavor = "multi_thread")]
async fn text_input_delegates_one_stop_and_keeps_the_public_focus_id() {
    let sibling = instance(cars(), "next", true);
    let (mut app, updates, _) = app(column([editor(), sibling.clone()])).await;
    updates.capture_events(true);
    app.refresh().await;
    let owner = Some("form.field");
    let field = &app.state().widgets()[0];
    assert_eq!(field.id, "form.field.line");
    let [x, y, _, _] = field.rect;
    let caption = [x + 6., y - 6.];
    assert_eq!(
        moves(&mut app, [tab()]).await.last(),
        Some(&row(types::FOCUS, owner, owner))
    );
    assert!(app.text_entry().is_some());
    assert_eq!(rings(&app).len(), 1);
    assert!(rings(&app)[0][1] < caption[1]);
    let rows = moves(&mut app, [tab()]).await;
    assert_eq!(
        rows.last(),
        Some(&row(types::FOCUS, Some("next"), Some("next")))
    );
    assert!(app.text_entry().is_none());
    let rows = moves(
        &mut app,
        [
            moved(caption),
            mouse(ElementState::Pressed),
            mouse(ElementState::Released),
        ],
    )
    .await;
    assert_eq!(rows.last(), Some(&row(types::FOCUS, owner, owner)));
    assert!(app.text_entry().is_some());
    assert!(rings(&app).is_empty());
    updates.send(sibling);
    refresh_until(&mut app, |app| app.state().widgets().is_empty()).await;
    let rows = app.state_mut().take_events();
    assert!(
        rows.iter()
            .any(|e| e.ty == types::BLUR && e.mark_id.as_deref() == owner),
        "{rows:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn layout_component_has_one_focus_ring_without_a_plot() {
    use avenger_chart::proto::{Layout, ScopeKind, TextBox};
    let view = Chart::builder(
        Layout::builder()
            .gap(6.)
            .padding(4.)
            .children([TextBox::new("check"), TextBox::new("label")]),
    )
    .build()
    .unwrap()
    .with_scope("choice", ScopeKind::Component)
    .focusable();
    let mut app = capturing(view).await;
    send(&mut app, [tab()]).await;
    let rings = rings(&app);
    assert_eq!(rings.len(), 1);
    // A root row wraps its label height, including the focus ring.
    assert!(rings[0][3] < 60., "{rings:?}");
    let rows = app.state_mut().take_events();
    assert!(
        rows.iter()
            .any(|r| r.ty == types::FOCUS && r.mark_id.as_deref() == Some("choice")),
        "{rows:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn layout_tab_order_includes_a_plotless_concat_after_a_plot() {
    use avenger_chart::proto::{ScopeKind, TextBox};
    let last = Chart::builder(
        Concat::new(Direction::Row).children([TextBox::new("a"), TextBox::new("b")]),
    )
    .build()
    .unwrap()
    .with_scope("last", ScopeKind::Component)
    .focusable();
    assert!(last.instances().contains("last"));
    let mut app = capturing(column([instance(cars(), "first", true), last])).await;
    for id in ["first", "last"] {
        let rows = moves(&mut app, [tab()]).await;
        assert!(
            rows.contains(&row(types::FOCUS, Some(id), Some(id))),
            "{rows:?}"
        );
        assert_eq!(rings(&app).len(), 1);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_inline_guide_keeps_the_tab_stops_of_its_children() {
    for floating in [false, true] {
        toolbar_focus(floating).await;
    }
}

async fn toolbar_focus(floating: bool) {
    use avenger_chart::proto::{Layout, LayoutItem, ScopeKind, Side, TextBox};
    let label = |id: &str| {
        Chart::builder(TextBox::new(id))
            .build()
            .unwrap()
            .with_scope(id, ScopeKind::Component)
            .focusable()
    };
    let swatch = Chart::builder(
        Plot::cartesian([CartesianLayer::symbol(
            cars(),
            SymbolMark::builder().x("weight"),
        )])
        .width(20.)
        .height(20.),
    )
    .build()
    .unwrap();
    let mut toolbar =
        Chart::builder(Layout::builder().children([label("first"), label("second"), swatch]))
            .build()
            .unwrap()
            .as_guide(Side::Bottom)
            .unwrap();
    let host = Plot::cartesian([CartesianLayer::symbol(
        cars(),
        SymbolMark::builder().x("weight"),
    )]);
    if floating {
        toolbar = toolbar
            .with_control_item(LayoutItem {
                position: "absolute".into(),
                position_area: "center".into(),
                ..Default::default()
            })
            .unwrap();
    }
    let chart =
        Chart::builder(host.overlay([toolbar, label("third").as_guide(Side::Bottom).unwrap()]))
            .build()
            .unwrap();
    let mut app = capturing(chart.clone()).await;
    let mut first = None;
    for id in ["first", "second", "third"] {
        let rows = moves(&mut app, [tab()]).await;
        assert!(
            rows.contains(&row(types::FOCUS, Some(id), Some(id))),
            "{rows:?}"
        );
        assert_eq!(rings(&app).len(), 1);
        let [x, y, w, h, _] = rings(&app)[0];
        first.get_or_insert([x + w / 2., y + h / 2.]);
    }
    let mut app = capturing(chart.with_scope("outer", ScopeKind::Component).focusable()).await;
    let rows = moves(
        &mut app,
        [
            moved(first.unwrap()),
            mouse(ElementState::Pressed),
            mouse(ElementState::Released),
            press(Key::Named(NamedKey::End)),
        ],
    )
    .await;
    assert!(
        rows.contains(&row(types::FOCUS, Some("outer.first"), Some("outer.first"))),
        "{rows:?}"
    );
    assert_eq!(rings(&app).len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn layout_reserved_blanks_are_not_tab_stops() {
    use avenger_chart::proto::{Empty, Layout, LayoutItem, NodeBuilder, ScopeKind, TextBox, Track};
    let button = |id: &str| {
        Chart::builder(Layout::builder().padding(4.).children([TextBox::new(id)]))
            .build()
            .unwrap()
            .with_scope(id, ScopeKind::Component)
            .focusable()
    };
    let view = Chart::builder(
        Layout::builder()
            .gap(8.)
            .classes(["buttons"])
            .grid_template_columns(vec![Track::builder(); 3])
            .children([
                NodeBuilder::from(button("back")).item(LayoutItem::builder().row(1).column(3)),
                NodeBuilder::from(Empty::builder()).item(
                    LayoutItem::builder()
                        .flex_basis(64.)
                        .flex_shrink(0.)
                        .reserve(true),
                ),
                NodeBuilder::from(button("next")),
            ]),
    )
    .build()
    .unwrap();
    use avenger_chart_app::{ChartApp, ChartUpdates};
    let updates = ChartUpdates::new();
    let css = ".buttons {display:grid}
        @container (width < 600px) {.buttons {display:flex;flex-direction:column}}
        @container (width < 400px) {.buttons {display:grid;grid-template-columns:1fr !important}}";
    let mut app = ChartApp::new(view, cascade_with(css), engine())
        .size([600., 160.])
        .updates(&updates)
        .build()
        .await
        .unwrap()
        .with_runtime(tokio::runtime::Handle::current())
        .unwrap();
    updates.capture_events(true);
    app.refresh().await;
    let resize = |width| {
        WindowEvent::WindowResize(avenger_eventstream::window::WindowResizeEvent {
            size: [width, 160.],
        })
    };
    // Placement is reversed on screen. Tab still follows source order.
    for (width, id) in [(600., "back"), (599., "next")] {
        send(&mut app, [resize(width)]).await;
        let rows = moves(&mut app, [tab()]).await;
        assert!(
            rows.contains(&row(types::FOCUS, Some(id), Some(id))),
            "{rows:?}"
        );
    }
    // A focused instance cannot receive keys while its grid is invalid.
    let keys = moves(&mut app, [resize(350.), press(Key::Character('a'))]).await;
    assert!(
        keys.contains(&row(types::KEY_PRESS, None, None)),
        "{keys:?}"
    );
    let restored = moves(&mut app, [resize(600.), tab()]).await;
    assert!(
        restored.contains(&row(types::FOCUS, Some("back"), Some("back"))),
        "{restored:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_component_receives_focus_through_its_foreground_mark() {
    use avenger_chart::proto::{Layout, LayoutItem, ScopeKind};
    let plot = |id: &str| {
        Plot::canvas([
            CanvasLayer::rect(cars().slice(0, 1), CanvasRectMark::builder())
                .interactive(true)
                .id(id),
        ])
    };
    let chart = Chart::builder(
        Layout::builder().children([
            NodeBuilder::from(plot("base")).item(LayoutItem::builder().flex_grow(1.)),
            NodeBuilder::from(plot("front")).item(
                LayoutItem::builder()
                    .position("absolute")
                    .left("0")
                    .top("0")
                    .bottom("0")
                    .right("0"),
            ),
        ]),
    )
    .build()
    .unwrap()
    .with_scope("player", ScopeKind::Component)
    .focusable();
    let mut app = capturing(chart).await;
    let [x, y, w, h] = app.state().plots()[0].rect;
    send(
        &mut app,
        [
            moved([x + w / 2., y + h / 2.]),
            mouse(ElementState::Pressed),
            mouse(ElementState::Released),
        ],
    )
    .await;
    let rows = app.state_mut().take_events();
    assert!(
        rows.iter()
            .any(|r| r.ty == types::FOCUS && r.mark_id.as_deref() == Some("player")),
        "{rows:?}"
    );
    assert!(
        rows.iter()
            .any(|r| r.ty == types::CLICK && r.mark_id.as_deref() == Some("player.front")),
        "{rows:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hosted_label_and_slider_each_get_one_focus_stop() {
    use avenger_chart::proto::{Layout, ScopeKind, Side, TextBox};
    let host = Plot::cartesian([CartesianLayer::symbol(
        cars(),
        SymbolMark::builder().x("weight"),
    )]);
    let own = |view: Chart, id: &str| {
        view.with_scope(id, ScopeKind::Component)
            .focusable()
            .as_guide(Side::Bottom)
            .unwrap()
    };
    let label = own(
        Chart::builder(Layout::builder().children([TextBox::new("check")]))
            .build()
            .unwrap(),
        "check",
    );
    let slider = own(
        Chart::builder(
            Layout::builder().children([
                NodeBuilder::from(TextBox::new("Frame")),
                Plot::cartesian([CartesianLayer::symbol(
                    cars(),
                    SymbolMark::builder().x("weight"),
                )])
                .width(120.)
                .height(24.)
                .into(),
            ]),
        )
        .build()
        .unwrap(),
        "slider",
    );
    let chart = Chart::builder(host.overlay([label, slider]))
        .build()
        .unwrap();
    let mut app = capturing(chart.clone()).await;
    let mut label_center = None;
    for id in ["check", "slider"] {
        let rows = moves(&mut app, [tab(), press(Key::Named(NamedKey::End))]).await;
        assert!(
            rows.contains(&row(types::FOCUS, Some(id), Some(id))),
            "{rows:?}"
        );
        assert!(
            rows.iter()
                .any(|(ty, _, focus)| ty == types::KEY_PRESS && focus.as_deref() == Some(id)),
            "{rows:?}"
        );
        assert_eq!(rings(&app).len(), 1);
        if id == "check" {
            let [x, y, w, h, _] = rings(&app)[0];
            label_center = Some([x + w / 2., y + h / 2.]);
        }
    }
    // A direct label hit takes precedence over the enclosing component.
    let mut app = capturing(chart.with_scope("player", ScopeKind::Component).focusable()).await;
    let rows = moves(
        &mut app,
        [
            moved(label_center.unwrap()),
            mouse(ElementState::Pressed),
            mouse(ElementState::Released),
        ],
    )
    .await;
    assert!(
        rows.contains(&row(
            types::FOCUS,
            Some("player.check"),
            Some("player.check")
        )),
        "{rows:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn tab_interleaves_sql_and_widgets_in_both_directions() {
    let controls = |id: &str| {
        let weights = cars().column_by_name("weight").unwrap().clone();
        let slider = Widget::slider(
            SliderWidget::new(
                id,
                WidgetDomain::summary(WidgetSummaryDomain::new(Value::list(weights))),
            )
            .step(100.),
        )
        .id(id);
        NodeBuilder::from(
            Plot::cartesian([CartesianLayer::symbol(
                cars(),
                SymbolMark::builder().x("weight"),
            )])
            .widgets(vec![slider]),
        )
    };
    let chart = Chart::builder(Concat::new(Direction::Column).children([
        NodeBuilder::from(instance(cars(), "first", true)),
        controls("a"),
        NodeBuilder::from(instance(cars(), "second", true)),
        // A shared slider keeps its first position, even when traversing in reverse.
        controls("a"),
        controls("b"),
    ]))
    .variables([Variable::new("a", 1800.), Variable::new("b", 1800.)])
    .build()
    .unwrap();
    let mut app = capturing(chart).await;
    let mut prediction = app.state().kept_keys();
    assert!(prediction.tab && prediction.shift_tab && !prediction.focused);
    for (i, id) in ["first", "a", "second", "b"].iter().enumerate() {
        assert!(prediction.tab);
        prediction.advance(true);
        let right = Key::Named(NamedKey::ArrowRight);
        send(&mut app, [tab()]).await;
        if i > 0 {
            // Holding an arrow through Tab cannot step the next slider or
            // activate the next SQL control. The script still observes the repeat.
            let mut repeated = press(right);
            if let WindowEvent::KeyboardInput(event) = &mut repeated {
                event.repeat = true;
            }
            send(&mut app, [repeated]).await;
            let events = app.state_mut().take_events();
            assert!(events.last().unwrap().canceled_key);
        }
        send(&mut app, [press(right)]).await;
        let events = app.state_mut().take_events();
        let last = events.last().unwrap();
        assert_eq!(last.focused.as_deref(), Some(*id));
        assert!(!last.canceled_key);
        if let Some(widget) = app.state().widgets().iter().find(|w| w.id == *id) {
            assert_eq!(
                app.state().evaluator().widget_value(widget),
                avenger_chart_app::WidgetValue::Number(1900.)
            );
        }
        let keys = app.state().kept_keys();
        assert_eq!(keys.tab, i != 3);
        assert_eq!(keys.shift_tab, i != 0);
        assert_eq!(keys, prediction);
    }
    send(&mut app, [WindowEvent::WindowFocused(false)]).await;
    prediction.blur();
    assert_eq!(prediction, app.state().kept_keys());
    send(
        &mut app,
        [
            WindowEvent::WindowFocused(true),
            press(Key::Named(NamedKey::Shift)),
            tab(),
        ],
    )
    .await;
    prediction.advance(false);
    assert_eq!(prediction, app.state().kept_keys());
    for id in ["second", "a", "first"] {
        send(&mut app, [tab(), press(Key::Character('a'))]).await;
        let events = app.state_mut().take_events();
        assert_eq!(events.last().unwrap().focused.as_deref(), Some(id));
    }
    send(&mut app, [tab()]).await;
    let keys = app.state().kept_keys();
    assert!(keys.tab && keys.shift_tab && !keys.focused);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shifted_key_keeps_its_press_when_the_character_changes() {
    let mut app = capturing(instance(cars(), "a", true)).await;
    let digit = |c, state, repeat| {
        WindowEvent::KeyboardInput(WindowKeyboardInput {
            physical: Some("Digit1".into()),
            state,
            repeat,
            key: Key::Character(c),
            text: None,
        })
    };
    use ElementState::{Pressed, Released};
    send(
        &mut app,
        [
            tab(),
            digit('!', Pressed, false),
            digit('1', Pressed, true),
            digit('1', Released, false),
        ],
    )
    .await;
    let events = app.state_mut().take_events();
    let keys: Vec<_> = events
        .iter()
        .filter(|e| e.focused.as_deref() == Some("a") && e.ty.starts_with("key_"))
        .map(|e| (e.key.as_deref().unwrap(), e.canceled_key))
        .collect();
    assert_eq!(keys, [("!", false), ("1", false), ("1", false)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn replacing_a_definition_under_the_same_id_ends_the_press() {
    use avenger_chart::proto::{Scope, ScopeKind};
    let button = |module: &str| {
        instance(cars(), "label", false)
            .with_instance_scope(
                ScopeKind::Component,
                &Scope {
                    id: "action".into(),
                    module: Some(module.into()),
                    type_name: "button".into(),
                    ..Default::default()
                },
            )
            .focusable()
    };
    let (mut app, updates, _) = app(button("edit")).await;
    updates.capture_events(true);
    app.refresh().await;
    let space = Key::Named(NamedKey::Space);
    send(&mut app, [tab(), press(space)]).await;
    assert!(app.state().has_focus());
    app.state_mut().take_events();
    let replacement = button("delete");
    updates.send(replacement.clone());
    refresh_until(&mut app, |app| app.state().chart() == &replacement).await;
    assert!(!app.state().has_focus());
    assert_eq!(
        app.state_mut()
            .take_events()
            .iter()
            .filter(|e| e.ty == types::BLUR)
            .count(),
        1
    );
    send(
        &mut app,
        [tab(), key_event(space, ElementState::Released, false)],
    )
    .await;
    assert!(app.state_mut().take_events().last().unwrap().canceled_key);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_press_cannot_transfer_or_rearm_when_its_owner_returns() {
    let mut app = capturing(column([
        instance(cars(), "a", true),
        instance(cars(), "b", true),
    ]))
    .await;
    let space = |state, repeat| key_event(Key::Named(NamedKey::Space), state, repeat);
    use ElementState::{Pressed, Released};
    send(
        &mut app,
        [
            tab(),
            space(Pressed, false),
            space(Pressed, true),
            tab(),
            space(Pressed, true),
            tab(),
            tab(),
            space(Released, false),
            space(Pressed, false),
            space(Released, false),
            // The release of a press that happened outside the chart is also inert.
            space(Released, false),
        ],
    )
    .await;
    let flags: Vec<_> = app
        .state_mut()
        .take_events()
        .into_iter()
        .filter(|e| e.key.as_deref() == Some("Space"))
        .map(|e| e.canceled_key)
        .collect();
    assert_eq!(flags, [false, false, true, true, false, false, true]);
}

#[tokio::test(flavor = "multi_thread")]
async fn pointer_cancellation_keeps_keyboard_focus() {
    let mut app = capturing(instance(cars(), "a", true)).await;
    let at = center(&app, 0);
    let rows = moves(
        &mut app,
        [
            moved(at),
            mouse(ElementState::Pressed),
            WindowEvent::MouseCancel,
            press(Key::Named(NamedKey::Escape)),
            WindowEvent::WindowFocused(false),
        ],
    )
    .await;
    assert_eq!(
        rows,
        [
            row(types::FOCUS, Some("a"), Some("a")),
            row(types::KEY_PRESS, None, Some("a")),
            row(types::BLUR, Some("a"), None)
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn autofocus_waits_for_the_previous_owner_to_disappear() {
    for (keep, host) in [(true, true), (false, true), (false, false)] {
        let button = instance(cars(), "button", true);
        let (mut app, updates, _) = app(button.clone()).await;
        updates.capture_events(true);
        app.refresh().await;
        app.state_mut().set_host_focused(host);
        if host {
            send(&mut app, [tab()]).await;
        }
        app.state_mut().take_events();
        let editor =
            Widget::text_input(TextInputWidget::builder().variable("name").autofocus(true))
                .id("editor");
        let mut children = vec![];
        if keep {
            children.push(NodeBuilder::from(button));
        }
        children.push(WidgetNode::new(editor).into());
        let chart = Chart::builder(Concat::new(Direction::Column).children(children))
            .variables([Variable::new("name", "")])
            .build()
            .unwrap();
        updates.send(chart);
        refresh_until(&mut app, |a| !a.state().widgets().is_empty()).await;
        let keys = app.state().kept_keys();
        assert_eq!(keys.focused, host);
        assert_eq!(keys.text_input, !keep && host);
        if keep {
            let mut queued = keys;
            queued.advance(true);
            assert!(queued.text_input && !queued.navigation && !queued.tab);
            queued.blur();
            assert!(!queued.focused && !queued.text_input);
            queued.advance(false);
            assert!(queued.text_input);
        }
        let rows = app.state_mut().take_events();
        if !keep && host {
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].ty, types::BLUR);
            assert_eq!(rows[0].focused.as_deref(), Some("editor"));
        } else {
            assert!(rows.is_empty(), "{rows:?}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_repeated_tool_and_a_tool_inside_a_repeated_component_span_inner_facets() {
    use avenger_chart::proto::ScopeKind;
    for nested in [false, true] {
        let keys = ["origin".to_string()];
        let by_origin = Node::partitions(
            &cars().slice(0, 6),
            "origin",
            PartitionOrder::Ascending,
            |region| {
                let by_weight =
                    Node::partitions(&region, "weight", PartitionOrder::Ascending, |cell| {
                        let layer = CartesianLayer::symbol(
                            cell,
                            SymbolMark::builder().x("weight").y("mpg"),
                        )
                        .id("points");
                        Ok(Chart::builder(Plot::cartesian([layer]))
                            .build()?
                            .with_panel_scope(
                                "probe",
                                ScopeKind::Tool,
                                if nested { &[] } else { &keys },
                            )
                            .focusable())
                    })?;
                let card = Chart::builder(
                    Concat::new(Direction::Row)
                        .facet("weight")
                        .children(by_weight),
                )
                .build()?;
                Ok(if nested {
                    card.with_panel_scope("card", ScopeKind::Component, &keys)
                } else {
                    card
                })
            },
        )
        .unwrap();
        let chart = Chart::builder(
            Concat::new(Direction::Column)
                .facet("origin")
                .children(by_origin),
        )
        .build()
        .unwrap();
        let mut app = capturing(chart).await;
        let mut panels = std::collections::HashSet::new();
        let name = if nested { "card.probe" } else { "probe" };
        for i in 0..3 {
            send(&mut app, [tab(), press(Key::Character('a'))]).await;
            let rows = app.state_mut().take_events();
            let key = rows.last().unwrap();
            assert_eq!(key.focused.as_deref(), Some(name));
            for plot in &app.state().plots()[2 * i..2 * i + 2] {
                assert_eq!(plot.panel, key.focus_panel);
            }
            assert!(panels.insert(key.focus_panel.clone().unwrap()));
            assert_eq!(
                key.domain_marks,
                [
                    Some(format!("{name}.points")),
                    Some(format!("{name}.points"))
                ]
            );
            assert_eq!(rings(&app).len(), 2);
        }
        assert!(!app.state().kept_keys().tab);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_press_in_empty_space_or_on_a_host_mark_requires_one_distinct_tool() {
    use avenger_chart::proto::ScopeKind;
    for (nested, on_host_mark) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut tool = if on_host_mark {
            let mark = CanvasLayer::rect(
                cars().slice(0, 1),
                CanvasRectMark::builder()
                    .x(Encoding::direct_value(0.0))
                    .y(Encoding::direct_value(0.0))
                    .width(5.0)
                    .height(5.0),
            )
            .id("a");
            Chart::builder(Plot::canvas([mark]))
                .build()
                .unwrap()
                .with_scope("inner", ScopeKind::Tool)
                .focusable()
        } else {
            let layer = |id: &str| {
                CartesianLayer::symbol(cars(), SymbolMark::builder().x("weight").y("mpg")).id(id)
            };
            Chart::builder(Plot::cartesian([layer("a"), layer("b")]))
                .build()
                .unwrap()
                .with_scope("inner", ScopeKind::Tool)
                .focusable()
        };
        if nested {
            tool = tool.with_scope("outer", ScopeKind::Tool).focusable();
        }
        let body = if on_host_mark {
            let bg = CanvasLayer::rect(cars().slice(0, 1), CanvasRectMark::builder())
                .interactive(true)
                .id("bg");
            Chart::builder(Plot::overlay([
                NodeBuilder::from(Plot::canvas([bg])),
                NodeBuilder::from(tool),
            ]))
            .build()
            .unwrap()
        } else {
            tool
        };
        let chart = body.with_scope("card", ScopeKind::Component).focusable();
        let mut app = capturing(chart).await;
        let [x, y, w, h] = app.state().plots()[0].rect;
        let at = if on_host_mark {
            [x + w / 2., y + h / 2.]
        } else {
            [x + w - 1., y + 1.]
        };
        send(
            &mut app,
            [
                moved(at),
                mouse(ElementState::Pressed),
                mouse(ElementState::Released),
            ],
        )
        .await;
        let all = app.state_mut().take_events();
        if on_host_mark {
            let down = all.iter().find(|e| e.ty == types::MOUSE_DOWN).unwrap();
            assert_eq!(down.mark_id.as_deref(), Some("card.bg"));
        }
        let rows: Vec<_> = all
            .into_iter()
            .filter(|e| {
                [types::FOCUS, types::BLUR, types::KEY_PRESS].contains(&e.ty.as_str())
                    && e.key.as_deref() != Some("Shift")
            })
            .map(|e| (e.ty, e.mark_id, e.focused))
            .collect();
        let wanted = if nested { "card" } else { "card.inner" };
        assert_eq!(rows, [row(types::FOCUS, Some(wanted), Some(wanted))]);
        if nested {
            assert_eq!(
                moves(&mut app, [tab(), tab()]).await.last(),
                Some(&row(
                    types::FOCUS,
                    Some("card.outer.inner"),
                    Some("card.outer.inner")
                ))
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn host_shortcuts_do_not_traverse_the_chart() {
    let mut app = capturing(instance(cars(), "button", true)).await;
    for key in [NamedKey::Control, NamedKey::Alt, NamedKey::Super] {
        send(&mut app, [press(Key::Named(key)), tab()]).await;
        assert!(!app.state().kept_keys().focused);
        send(&mut app, [WindowEvent::WindowFocused(false)]).await;
    }
}
