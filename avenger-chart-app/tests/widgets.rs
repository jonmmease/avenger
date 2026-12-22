//! Widget rendering, input and variable reports.

mod support;

use std::sync::Arc;

use arrow::array::{Array, ArrayRef, AsArray, Int64Array, RecordBatch, StringArray};
use avenger_app::app::AvengerApp;
use avenger_chart::prelude::*;
use avenger_chart_app::{
    ChartAppState, ChartChange, ChartUpdate, WidgetSpec, WidgetValue, CHART_SCENE, WIDGET_SCENE,
};
use avenger_eventstream::window::{ElementState, Key, NamedKey, WindowEvent, WindowKeyboardInput};
use avenger_scenegraph::{marks::mark::SceneMark, scene_graph::SceneGraph};

use support::*;

fn cars_with(cars: RecordBatch, widgets: Vec<WidgetBuilder>) -> Chart {
    let vars = [
        Variable::new("origin", "Europe"),
        Variable::new("search", ""),
    ];
    let color = Encoding::scaled_field("origin");
    let symbols = CartesianLayer::symbol(
        cars,
        SymbolMark::builder().x("weight").y("mpg").color(color),
    );
    Chart::builder(Plot::cartesian([symbols]).widgets(widgets))
        .variables(vars)
        .build()
        .unwrap()
}

fn text_field(target: &str, id: &str) -> WidgetBuilder {
    Widget::text_input(TextInputWidget::builder().variable(target)).id(id)
}

/// The scene of the widgets, or with `chart`, the scene of the chart.
fn scene(app: &AvengerApp<ChartAppState>, chart: bool) -> Arc<SceneGraph> {
    let name = if chart { CHART_SCENE } else { WIDGET_SCENE };
    app.scene(name).unwrap().clone()
}

/// Each mark of `marks` with the origin of the groups that hold it.
fn flatten(marks: &[SceneMark], origin: [f32; 2], out: &mut Vec<(SceneMark, [f32; 2])>) {
    for mark in marks {
        match mark {
            SceneMark::Group(group) => flatten(
                &group.marks,
                [origin[0] + group.origin[0], origin[1] + group.origin[1]],
                out,
            ),
            mark => out.push((mark.clone(), origin)),
        }
    }
}

/// The marks of a scene, with their origins.
fn marks(scene: &SceneGraph) -> Vec<(SceneMark, [f32; 2])> {
    let mut out = Vec::new();
    flatten(&scene.marks, scene.origin, &mut out);
    out
}

/// The position of the text `text` in the scene.
fn text_at(scene: &SceneGraph, text: &str) -> Option<[f32; 2]> {
    marks(scene)
        .into_iter()
        .find_map(|(mark, origin)| match mark {
            SceneMark::Text(mark) if mark.text.as_vec(1, None)[0] == text => {
                let [x, y] = [mark.x.as_vec(1, None)[0], mark.y.as_vec(1, None)[0]];
                Some([origin[0] + x, origin[1] + y])
            }
            _ => None,
        })
}

#[tokio::test(flavor = "multi_thread")]
async fn the_widgets_draw_in_their_own_scene() {
    let (app, _, _) = app(cars_with(cars(), vec![text_field("origin", "origin")])).await;
    let [_] = app.state().widgets() else {
        panic!("one widget");
    };
    assert!(!scene(&app, false).marks.is_empty());
    assert!(!scene(&app, true).marks.is_empty());
}

/// A scalar of one value.
fn scalar<T: Array + 'static>(array: T) -> ArrayRef {
    Arc::new(array)
}

/// A column of leaves of `widgets`, in a chart with `variables`.
fn leaves(widgets: Vec<WidgetBuilder>, variables: Vec<VariableBuilder>) -> Chart {
    let leaves = (widgets.into_iter()).map(|widget| NodeBuilder::from(WidgetNode::new(widget)));
    Chart::builder(Concat::new(Direction::Column).children(leaves))
        .variables(variables)
        .build()
        .unwrap()
}

/// The widget of the app that sets the variable `name`.
fn widget_of(app: &AvengerApp<ChartAppState>, name: &str) -> usize {
    (app.state().widgets().iter())
        .position(|widget| widget.variable() == Some(name))
        .unwrap_or_else(|| panic!("a widget of `{name}`"))
}

/// The value that the widget of the variable `name` shows.
fn shown(app: &AvengerApp<ChartAppState>, name: &str) -> WidgetValue {
    let widget = &app.state().widgets()[widget_of(app, name)];
    app.state().evaluator().widget_value(widget)
}

/// The last change that the app reported.
fn last(changes: &Changes) -> ChartChange {
    changes.lock().unwrap().last().cloned().expect("a change")
}

/// A host sets a variable through the handle of the app: the widget draws the value, and the app
/// reports no change. A value of another type and a variable that the chart does not declare set
/// nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_host_sets_a_variable_without_a_report() {
    let chart = leaves(
        vec![text_field("origin", "origin"), text_field("query", "query")],
        vec![
            Variable::new("origin", "Japan"),
            Variable::new("query", "cars"),
        ],
    );
    let (mut app, updates, changes) = app(chart).await;
    updates.set_variable("origin", scalar(StringArray::from(vec!["Europe"])));
    updates.set_variable("query", scalar(Int64Array::from(vec![5])));
    updates.set_variable("other", scalar(StringArray::from(vec!["nope"])));
    refresh_until(&mut app, |app| {
        shown(app, "origin") == WidgetValue::Text("Europe".into())
    })
    .await;
    assert_eq!(shown(&app, "query"), WidgetValue::Text("cars".into()));
    assert!(!app.state().evaluator().variables().contains_key("other"));
    assert!(changes.lock().unwrap().is_empty());
}

/// A new chart keeps the value of a variable that it still declares, and takes its own first value
/// for a new variable.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_chart_keeps_the_value_of_a_variable_that_it_still_declares() {
    let chart = leaves(
        vec![text_field("origin", "origin")],
        vec![Variable::new("origin", "Japan")],
    );
    let (mut app, updates, _) = app(chart).await;
    send(
        &mut app,
        [
            key(NamedKey::Tab, ElementState::Pressed),
            WindowEvent::Paste("USA".into()),
        ],
    )
    .await;
    assert_eq!(shown(&app, "origin"), WidgetValue::Text("USA".into()));

    let next = leaves(
        vec![text_field("origin", "origin"), text_field("query", "query")],
        vec![
            Variable::new("origin", "Japan"),
            Variable::new("query", "cars"),
        ],
    );
    updates.send(ChartUpdate::new(next));
    refresh_until(&mut app, |app| app.state().widgets().len() == 2).await;
    assert_eq!(shown(&app, "origin"), WidgetValue::Text("USA".into()));
    assert_eq!(shown(&app, "query"), WidgetValue::Text("cars".into()));
}

fn key(key: NamedKey, state: ElementState) -> WindowEvent {
    WindowEvent::KeyboardInput(WindowKeyboardInput {
        physical: None,
        repeat: false,
        key: Key::Named(key),
        state,
        text: None,
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn tab_reaches_a_widget_after_the_first_64() {
    let names = (0..65).map(|i| format!("option{i}")).collect::<Vec<_>>();
    let widgets = names.iter().map(|name| text_field(name, name)).collect();
    let variables = names
        .iter()
        .map(|name| Variable::new(name.as_str(), ""))
        .collect();
    let (mut app, _, _) = app(leaves(widgets, variables)).await;
    assert_eq!(scene(&app, false).marks.len(), 65);
    send(
        &mut app,
        (0..65).map(|_| key(NamedKey::Tab, ElementState::Pressed)),
    )
    .await;
    assert!(!app.state().kept_keys().tab);
    send(&mut app, [WindowEvent::Paste("ok".into())]).await;
    assert_eq!(shown(&app, "option64"), WidgetValue::Text("ok".into()));
}

#[tokio::test(flavor = "multi_thread")]
async fn focus_follows_the_binding_across_a_reorder() {
    let chart = |first: bool, target: &str| {
        let level = text_field(target, "level");
        let other = text_field("other", "other");
        let controls = if first {
            vec![level, other]
        } else {
            vec![other, level]
        };
        leaves(
            controls,
            vec![
                Variable::new("a", ""),
                Variable::new("b", ""),
                Variable::new("other", ""),
            ],
        )
    };
    let (mut app, updates, _) = app(chart(true, "a")).await;
    send(&mut app, [key(NamedKey::Tab, ElementState::Pressed)]).await;
    updates.send(ChartUpdate::new(chart(false, "a")));
    refresh_until(&mut app, |app| {
        app.state().widgets()[1].variable() == Some("a")
    })
    .await;
    assert!(!app.state().kept_keys().tab);
    send(&mut app, [WindowEvent::Paste("hi".into())]).await;
    assert_eq!(shown(&app, "a"), WidgetValue::Text("hi".into()));
    assert_eq!(shown(&app, "other"), WidgetValue::Text("".into()));

    // Reuse the same id for another variable drops focus.
    updates.send(ChartUpdate::new(chart(false, "b")));
    refresh_until(&mut app, |app| {
        app.state().widgets()[1].variable() == Some("b")
    })
    .await;
    assert!(!app.state().kept_keys().focused);
}

#[tokio::test(flavor = "multi_thread")]
async fn popups_hide_tooltips_until_the_pointer_moves_after_dismissal() {
    use avenger_chart::proto::{ListBox, ListOption};
    use avenger_chart_app::TOOLTIP_SCENE;
    use avenger_eventstream::window::NamedKey::*;

    for select in [true, false] {
        let panel = if select {
            Layout::builder()
                .id("choices")
                .interactive(true)
                .listbox(ListBox::builder().options([ListOption::builder().token("a").label("A")]))
        } else {
            Layout::builder()
                .classes(["popup-panel"])
                .children([TextBox::new("Body")])
        };
        let menu = Layout::builder()
            .id("menu")
            .interactive(true)
            .role("popup")
            .action(Action::builder().popup(true).select_mode(select))
            .children([NodeBuilder::from(TextBox::new("Show")), panel.into()]);
        let plot = Plot::cartesian([CartesianLayer::symbol(
            cars(),
            SymbolMark::builder().x("weight").y("mpg"),
        )])
        .tools([ToolBuilder::from(
            Tooltip::builder().nearest(true).max_radius(1000.),
        )]);
        let chart =
            Chart::builder(Layout::builder().children([NodeBuilder::from(menu), plot.into()]))
                .build()
                .unwrap();
        let (mut app, _, _) = app(chart).await;
        let visible =
            |app: &AvengerApp<ChartAppState>| !app.scene(TOOLTIP_SCENE).unwrap().marks.is_empty();
        let at = center(&app, 0);
        send(&mut app, [keypress(Tab), moved(at)]).await;
        assert!(visible(&app));
        send(&mut app, [keypress(Enter)]).await;
        assert!(app.state().popup_bounds().is_some());
        assert!(!visible(&app), "opening a popup must clear the tooltip");
        send(&mut app, [moved([at[0] + 1., at[1]])]).await;
        assert!(!visible(&app));
        send(&mut app, [keypress(Escape)]).await;
        assert!(app.state().popup_bounds().is_none());
        assert!(!visible(&app), "do not reuse the pre-popup pointer");
        send(&mut app, [moved(at)]).await;
        assert!(visible(&app));
    }
}

fn keypress(key: NamedKey) -> WindowEvent {
    WindowEvent::KeyboardInput(WindowKeyboardInput {
        physical: None,
        repeat: false,
        key: Key::Named(key),
        state: ElementState::Pressed,
        text: (key == NamedKey::Enter).then(|| "\n".into()),
    })
}

fn guess_chart(prefix: bool) -> Chart {
    let field = Widget::text_input(
        TextInputWidget::builder()
            .variable("guess")
            .update(TextInputUpdate::Submit)
            .clear_on_submit(true)
            .submissions("attempts")
            .placeholder("Type"),
    )
    .id("field");
    let mut widgets = vec![field];
    if prefix {
        widgets.insert(
            0,
            Widget::text_input(TextInputWidget::builder().variable("other")).id("other"),
        );
    }
    leaves(
        widgets,
        vec![
            Variable::new("guess", ""),
            Variable::new("other", ""),
            Variable::new("attempts", 0_i64),
        ],
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn text_input_moves_with_its_draft_and_publishes_an_atomic_submission() {
    use avenger_eventstream::window::{NamedKey::*, WindowEvent::Paste};
    let (mut app, updates, changes) =
        app_reporting(guess_chart(false), avenger_chart_app::Reports::Settled).await;
    let [x, y, w, h] = app.state().widgets()[0].rect;
    send(&mut app, [moved([x + w / 2.0, y + h / 2.0])]).await;
    assert_eq!(app.cursor(), avenger_common::cursor::CursorIcon::Text);
    send(&mut app, [keypress(Tab), Paste("apple".into())]).await;
    assert!(app.text_entry().is_some());
    assert!(changes.lock().unwrap().is_empty());
    assert_eq!(shown(&app, "guess"), WidgetValue::Text("".into()));
    send(
        &mut app,
        [
            keypress(Shift),
            keypress(ArrowLeft),
            key(Shift, ElementState::Released),
        ],
    )
    .await;
    assert_eq!(app.copy_text(), "e");
    updates.send(ChartUpdate::new(guess_chart(true)));
    refresh_until(&mut app, |app| app.state().widgets().len() == 2).await;
    assert_eq!(app.copy_text(), "e");
    let caret = app.text_entry().unwrap();
    let [_, y, _, height] = app.state().widgets()[1].rect;
    assert!((y..=y + height).contains(&caret[1]));
    send(&mut app, [keypress(Enter)]).await;
    assert_eq!(shown(&app, "guess"), WidgetValue::Text("apple".into()));
    assert_eq!(changes.lock().unwrap().len(), 1);
    let first = last(&changes);
    assert!(first.settled);
    assert_eq!(first.variables.len(), 2);
    assert_eq!(
        first
            .variable("attempts")
            .unwrap()
            .as_primitive::<arrow::datatypes::Int64Type>()
            .value(0),
        1
    );
    assert!(text_at(&scene(&app, false), "Type").is_some());
    updates.set_variable("attempts", scalar(Int64Array::from(vec![7])));
    app.refresh().await;
    send(&mut app, [Paste("apple".into()), keypress(Enter)]).await;
    let repeated = last(&changes);
    assert_eq!(repeated.variables.len(), 1);
    assert_eq!(
        repeated
            .variable("attempts")
            .unwrap()
            .as_primitive::<arrow::datatypes::Int64Type>()
            .value(0),
        8
    );
    send(&mut app, [Paste("discard".into()), keypress(Escape)]).await;
    assert_eq!(changes.lock().unwrap().len(), 2);
    assert!(text_at(&scene(&app, false), "apple").is_some());
    send(&mut app, [keypress(Enter), keypress(Enter)]).await;
    assert_eq!(shown(&app, "guess"), WidgetValue::Text("".into()));
    assert_eq!(changes.lock().unwrap().len(), 4);
}

#[tokio::test(flavor = "multi_thread")]
async fn live_text_input_does_not_insert_enter_or_emit_an_extra_report() {
    use avenger_eventstream::window::{NamedKey::*, WindowEvent::Paste};
    let (mut app, _, changes) = app(guess_chart(true)).await;
    send(
        &mut app,
        [keypress(Tab), Paste("mixed\ncase".into()), keypress(Enter)],
    )
    .await;
    assert_eq!(shown(&app, "other"), WidgetValue::Text("mixed case".into()));
    assert_eq!(changes.lock().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn text_input_keeps_an_identical_draft_if_the_counter_overflows() {
    use avenger_eventstream::window::{NamedKey::*, WindowEvent::Paste};
    let (mut app, updates, changes) = app(guess_chart(false)).await;
    send(
        &mut app,
        [keypress(Tab), Paste("apple".into()), keypress(Enter)],
    )
    .await;
    updates.set_variable("attempts", scalar(Int64Array::from(vec![i64::MAX])));
    app.refresh().await;
    send(&mut app, [Paste("apple".into()), keypress(Enter)]).await;
    assert!(text_at(&scene(&app, false), "apple").is_some());
    send(&mut app, [Paste("s".into()), keypress(Enter)]).await;
    assert!(text_at(&scene(&app, false), "apples").is_some());
    assert_eq!(shown(&app, "guess"), WidgetValue::Text("apple".into()));
    assert_eq!(changes.lock().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn text_input_clears_an_unchanged_draft_without_reporting_a_write() {
    use avenger_eventstream::window::{NamedKey::*, WindowEvent::Paste};
    let field = Widget::text_input(
        TextInputWidget::builder()
            .variable("guess")
            .update(TextInputUpdate::Submit)
            .clear_on_submit(true)
            .placeholder("Type"),
    );
    let chart = leaves(vec![field], vec![Variable::new("guess", "same")]);
    let (mut app, _, changes) = app(chart).await;
    send(&mut app, [keypress(Tab), keypress(Enter)]).await;
    assert!(text_at(&scene(&app, false), "Type").is_some());
    assert!(changes.lock().unwrap().is_empty());
    send(&mut app, [Paste("same".into()), keypress(Enter)]).await;
    assert!(text_at(&scene(&app, false), "Type").is_some());
    assert!(changes.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn live_text_input_counts_enters_separately_from_edits() {
    use avenger_eventstream::window::{NamedKey::*, WindowEvent::Paste};
    let field = Widget::text_input(
        TextInputWidget::builder()
            .variable("guess")
            .submissions("n"),
    );
    let chart = leaves(
        vec![field],
        vec![Variable::new("guess", ""), Variable::new("n", 0_i64)],
    );
    let (mut app, _, changes) = app(chart).await;
    send(
        &mut app,
        [
            keypress(Tab),
            Paste("a".into()),
            Paste("b".into()),
            keypress(Enter),
            keypress(Enter),
        ],
    )
    .await;
    assert_eq!(shown(&app, "guess"), WidgetValue::Text("ab".into()));
    assert_eq!(changes.lock().unwrap().len(), 4);
    let report = last(&changes);
    assert!(report.variable("guess").is_none());
    assert_eq!(
        report
            .variable("n")
            .unwrap()
            .as_primitive::<arrow::datatypes::Int64Type>()
            .value(0),
        2
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn external_text_replaces_a_draft_even_if_the_original_value_returns() {
    use avenger_eventstream::window::{NamedKey::*, WindowEvent::Paste};
    let (mut app, updates, changes) = app(guess_chart(false)).await;
    send(&mut app, [keypress(Tab), Paste("local".into())]).await;
    for (value, visible) in [("", "local"), ("remote", "remote"), ("", "Type")] {
        updates.set_variable("guess", scalar(StringArray::from(vec![value])));
        app.refresh().await;
        assert!(
            text_at(&scene(&app, false), visible).is_some(),
            "expected {visible}"
        );
    }
    send(&mut app, [keypress(Enter)]).await;
    assert_eq!(shown(&app, "guess"), WidgetValue::Text("".into()));
    assert!(last(&changes).variable("guess").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn rebinding_only_the_submission_counter_discards_the_draft_and_focus() {
    use avenger_eventstream::window::{NamedKey::*, WindowEvent::Paste};
    let chart = |counter: &str| {
        let field = Widget::text_input(
            TextInputWidget::builder()
                .variable("guess")
                .update(TextInputUpdate::Submit)
                .submissions(counter)
                .placeholder("Type"),
        )
        .id("field");
        leaves(
            vec![field],
            vec![
                Variable::new("guess", ""),
                Variable::new("first", 0_i64),
                Variable::new("second", 0_i64),
            ],
        )
    };
    let (mut app, updates, changes) = app(chart("first")).await;
    send(&mut app, [keypress(Tab), Paste("private".into())]).await;
    updates.send(ChartUpdate::new(chart("second")));
    refresh_until(&mut app, |app| {
        matches!(
            &app.state().widgets()[0].spec,
            WidgetSpec::TextInput { submissions: Some(name), .. } if name == "second"
        )
    })
    .await;
    assert!(!app.state().kept_keys().focused);
    assert!(text_at(&scene(&app, false), "Type").is_some());
    send(&mut app, [keypress(Tab), keypress(Enter)]).await;
    let report = last(&changes);
    assert_eq!(report.variables.len(), 1);
    assert!(report.variable("second").is_some());
}

fn seeded_chart(seed: &str) -> Chart {
    leaves(
        vec![Widget::text_input(
            TextInputWidget::builder()
                .variable("guess")
                .update(TextInputUpdate::Submit)
                .initial_text(seed)
                .autofocus(true)
                .clear_on_submit(true),
        )
        .id("editor")],
        vec![Variable::new("guess", "old")],
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn initial_text_is_private_and_sampled_once_per_mount() {
    use avenger_eventstream::window::{NamedKey::*, WindowEvent::Paste};
    let nested = |seed| {
        use avenger_chart::proto::ScopeKind;
        seeded_chart(seed)
            .with_scope("field", ScopeKind::Component)
            .with_scope("card", ScopeKind::Component)
    };
    let (mut app, updates, changes) = app(nested("seed")).await;
    assert_eq!(app.state().widgets()[0].id, "card.field.editor");
    assert!(text_at(&scene(&app, false), "seed").is_some());
    assert!(!app.state().kept_keys().focused);
    send(&mut app, [keypress(Tab)]).await;
    assert_eq!(app.copy_text(), "seed");
    send(&mut app, [Paste("draft".into())]).await;
    updates.send(nested("other"));
    refresh_until(&mut app, |a| matches!(&a.state().widgets()[0].spec, WidgetSpec::TextInput {initial_text: Some(s),..} if s=="other")).await;
    assert!(text_at(&scene(&app, false), "draft").is_some());
    send(&mut app, [keypress(Escape)]).await;
    assert!(text_at(&scene(&app, false), "seed").is_some());
    assert!(changes.lock().unwrap().is_empty());
    assert_eq!(shown(&app, "guess"), WidgetValue::Text("old".into()));
    send(&mut app, [keypress(Enter)]).await;
    assert_eq!(shown(&app, "guess"), WidgetValue::Text("seed".into()));
    assert!(text_at(&scene(&app, false), "seed").is_none());
    send(&mut app, [keypress(Escape)]).await;
    assert!(text_at(&scene(&app, false), "seed").is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn autofocus_selects_before_input_and_resets_even_if_close_never_paints() {
    use avenger_eventstream::window::{NamedKey::*, WindowEvent::Paste};
    let (mut app, updates, changes) = app(guess_chart(false)).await;
    app.state_mut().set_host_focused(true);
    updates.send(seeded_chart("same"));
    refresh_until(&mut app, |a| a.state().widgets()[0].id == "editor").await;
    assert_eq!(app.copy_text(), "same");
    assert!(app.text_entry().is_some());
    send(&mut app, [Paste("do not carry".into())]).await;
    app.state_mut().set_host_focused(false);
    updates.send(guess_chart(false));
    updates.send(seeded_chart("same"));
    send(&mut app, [keypress(Enter)]).await;
    assert!(changes.lock().unwrap().is_empty());
    refresh_until(&mut app, |a| {
        !a.state().kept_keys().focused && a.state().widgets()[0].id == "editor"
    })
    .await;
    app.state_mut().set_host_focused(true);
    send(&mut app, [keypress(Tab)]).await;
    assert_eq!(app.copy_text(), "same");
    send(&mut app, [Paste("fresh".into()), keypress(Enter)]).await;
    assert_eq!(shown(&app, "guess"), WidgetValue::Text("fresh".into()));
    assert_eq!(changes.lock().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_pending_removal_rejects_both_parts_of_a_late_submission() {
    use avenger_eventstream::window::{NamedKey::*, WindowEvent::Paste};
    let (mut app, updates, changes) = app(guess_chart(false)).await;
    send(&mut app, [keypress(Tab), Paste("late".into())]).await;
    updates.send(seeded_chart("different"));
    updates.send(guess_chart(false));
    send(&mut app, [keypress(Enter)]).await;
    refresh_until(&mut app, |a| {
        !a.state().kept_keys().focused && a.state().widgets()[0].id == "field"
    })
    .await;
    assert!(changes.lock().unwrap().is_empty());
    assert_eq!(shown(&app, "guess"), WidgetValue::Text("".into()));
    send(&mut app, [keypress(Tab), Paste("valid".into())]).await;
    updates.send(guess_chart(true));
    send(&mut app, [keypress(Enter)]).await;
    assert_eq!(changes.lock().unwrap().len(), 1);
    let report = last(&changes);
    assert_eq!(report.variables.len(), 2);
    assert_eq!(
        report
            .variable("attempts")
            .unwrap()
            .as_any()
            .downcast_ref::<Int64Array>()
            .unwrap()
            .value(0),
        1
    );
    assert_eq!(shown(&app, "guess"), WidgetValue::Text("valid".into()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_replacement_keeps_the_mounted_editor_writable() {
    use avenger_eventstream::window::{NamedKey::*, WindowEvent::Paste};
    let (mut app, updates, changes) = app(seeded_chart("seed")).await;
    send(&mut app, [keypress(Tab), Paste("draft".into())]).await;
    let symbols = CartesianLayer::symbol(cars(), SymbolMark::builder().x("weight").y("mpg"));
    updates.send(
        Chart::builder(Plot::cartesian([symbols]))
            .number_format_syntax("icu")
            .datetime_format_syntax("d3")
            .build()
            .unwrap(),
    );
    refresh_until(&mut app, |_| updates.error().is_some()).await;
    app.refresh().await;
    send(&mut app, [keypress(Enter)]).await;
    assert_eq!(shown(&app, "guess"), WidgetValue::Text("draft".into()));
    assert_eq!(changes.lock().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn autofocus_picks_the_first_new_field_in_tab_order() {
    let (mut app, updates, _) = app(guess_chart(false)).await;
    app.state_mut().set_host_focused(true);
    let field = |name: &str| {
        Widget::text_input(
            TextInputWidget::builder()
                .variable(name)
                .update(TextInputUpdate::Submit)
                .initial_text(name)
                .autofocus(true),
        )
        .id(name)
    };
    let chart = leaves(
        vec![field("z"), field("a")],
        vec![Variable::new("z", ""), Variable::new("a", "")],
    );
    updates.send(chart);
    refresh_until(&mut app, |a| a.state().widgets().len() == 2).await;
    assert_eq!(app.copy_text(), "z");
    send(&mut app, [keypress(NamedKey::Tab)]).await;
    assert_eq!(app.copy_text(), "a");
}

#[tokio::test(flavor = "multi_thread")]
async fn autofocus_preserves_a_field_focused_while_the_editor_was_pending() {
    let make = |open: bool| {
        let mut fields =
            vec![Widget::text_input(TextInputWidget::builder().variable("add")).id("add")];
        if open {
            fields.insert(
                0,
                Widget::text_input(TextInputWidget::builder().variable("guess").autofocus(true))
                    .id("editor"),
            );
        }
        leaves(
            fields,
            vec![
                Variable::new("add", "adding"),
                Variable::new("guess", "editing"),
            ],
        )
    };
    let (mut app, updates, _) = app(make(false)).await;
    app.state_mut().set_host_focused(true);
    send(&mut app, [keypress(NamedKey::Tab)]).await;
    assert_eq!(app.copy_text(), "adding");
    updates.send(make(true));
    refresh_until(&mut app, |a| a.state().widgets().len() == 2).await;
    assert_eq!(app.copy_text(), "adding");
}

#[tokio::test(flavor = "multi_thread")]
async fn autofocus_checks_host_focus_at_mount_and_never_retries_on_redraw() {
    let (mut app, updates, _) = app(guess_chart(false)).await;
    app.state_mut().set_host_focused(true);
    updates.send(seeded_chart("late"));
    app.state_mut().set_host_focused(false);
    refresh_until(&mut app, |a| a.state().widgets()[0].id == "editor").await;
    assert!(!app.state().kept_keys().focused);
    app.state_mut().set_host_focused(true);
    updates.send(seeded_chart("redraw"));
    refresh_until(&mut app, |a| matches!(&a.state().widgets()[0].spec, WidgetSpec::TextInput {initial_text: Some(s),..} if s=="redraw")).await;
    assert!(!app.state().kept_keys().focused);
}

#[tokio::test(flavor = "multi_thread")]
async fn composition_keys_cannot_cancel_or_submit_an_inline_edit_in_sql() {
    use avenger_eventstream::window::{NamedKey::*, WindowComposing};
    let (mut app, updates, changes) = app(seeded_chart("seed")).await;
    updates.capture_events(true);
    app.refresh().await;
    let preedit = |s: &str| {
        WindowEvent::Composing(WindowComposing {
            text: s.into(),
            cursor: None,
        })
    };
    send(
        &mut app,
        [
            keypress(Tab),
            preedit("漢"),
            keypress(Enter),
            key(Enter, ElementState::Released),
            keypress(Escape),
            preedit(""),
            keypress(Escape),
            preedit("東"),
            WindowEvent::Paste("pasted".into()),
            keypress(Escape),
        ],
    )
    .await;
    assert!(changes.lock().unwrap().is_empty());
    let rows = app.state_mut().take_events();
    let keys: Vec<_> = rows
        .iter()
        .filter(|e| e.ty == "key_press" && e.focused.as_deref() == Some("editor"))
        .map(|e| e.key.as_deref())
        .collect();
    // Tab is logged before the editor receives focus.
    assert_eq!(rows[0].key.as_deref(), Some("Tab"));
    assert_eq!(rows[0].focused, None);
    assert_eq!(keys, [Some("Escape"), Some("Escape")]);
    // Releasing a key whose press was consumed by the IME stays canceled.
    let enter_release = rows
        .iter()
        .find(|e| e.ty == "key_release" && e.key.as_deref() == Some("Enter"))
        .expect("Enter release row");
    assert!(enter_release.canceled_key);

    // The IME consumes Enter after a pointer press. A visibility change from
    // that key must not keep an index into the old list alive after removal.
    let [x, y, w, h] = app.state().widgets()[0].rect;
    send(
        &mut app,
        [
            moved([x + w / 2., y + h / 2.]),
            mouse(ElementState::Pressed),
            mouse(ElementState::Released),
            preedit("漢"),
            keypress(Enter),
        ],
    )
    .await;
    updates.send(cars_with(cars(), vec![]));
    refresh_until(&mut app, |a| a.state().widgets().is_empty()).await;
    send(&mut app, [moved([0., 0.]), keypress(Enter)]).await;
    assert!(!app.state().kept_keys().focused);
}

#[tokio::test(flavor = "multi_thread")]
async fn controlled_text_preserves_optimistic_edits_and_accepts_a_reset() {
    use avenger_eventstream::window::{NamedKey::*, WindowEvent::Paste};
    let field = |value: &str, revision: u64| {
        Chart::builder(WidgetNode::new(
            Widget::text_input(
                TextInputWidget::builder()
                    .value(value)
                    .placeholder(format!("hint {revision}")),
            )
            .id("line"),
        ))
        .edit_revision(revision)
        .build()
        .unwrap()
    };
    let (mut app, updates, changes) = app(field("Start", 1000)).await;
    updates.capture_events(true);
    app.refresh().await;
    send(
        &mut app,
        [
            keypress(Tab),
            Paste("a".into()),
            Paste("bc".into()),
            keypress(Shift),
            keypress(ArrowLeft),
            key(Shift, ElementState::Released),
        ],
    )
    .await;
    let edits: Vec<_> = app
        .state_mut()
        .take_events()
        .into_iter()
        .filter(|e| e.ty == "input")
        .collect();
    assert_eq!(edits.len(), 2);
    let (a, b) = (edits[0].edit_revision, edits[1].edit_revision);
    assert!(b > a && a > 1000);
    updates.send(field("a", a));
    refresh_until(&mut app, |app| {
        app.state().chart().message().edit_revision == a
    })
    .await;
    assert_eq!(app.copy_text(), "c");
    updates.send(field("abc", b));
    refresh_until(&mut app, |app| {
        app.state().chart().message().edit_revision == b
    })
    .await;
    assert_eq!(app.copy_text(), "c");
    updates.send(field("a", b + 1));
    updates.send(field("abc", b));
    refresh_until(&mut app, |app| {
        app.state().chart().message().edit_revision == b + 1
    })
    .await;
    send(&mut app, [keypress(Enter)]).await;
    let rows = app.state_mut().take_events();
    let submitted = rows.iter().find(|e| e.ty == "submit").unwrap();
    let mut repeat = keypress(Enter);
    if let WindowEvent::KeyboardInput(k) = &mut repeat {
        k.repeat = true;
    }
    send(&mut app, [repeat]).await;
    assert!(app
        .state_mut()
        .take_events()
        .iter()
        .all(|e| e.ty != "submit"));
    assert!(submitted.edit_revision > b + 1);
    assert_eq!(submitted.key_texts, [Some("a".into())]);
    assert!(changes.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn popup_close_receipt_cannot_dismiss_a_later_opening() {
    use avenger_eventstream::window::NamedKey::*;
    let form = |receipt: &str| {
        let panel = Layout::builder()
            .classes(["popup-panel"])
            .children([TextBox::new("Body")]);
        Chart::builder(
            Layout::builder()
                .id("menu")
                .interactive(true)
                .role("popup")
                .action(Action::builder().popup(true).close_session(receipt))
                .children([NodeBuilder::from(TextBox::new("Show")), panel.into()]),
        )
        .build()
        .unwrap()
    };
    let (mut app, updates, _) = app(form("")).await;
    updates.capture_events(true);
    app.refresh().await;
    send(
        &mut app,
        [
            keypress(Tab),
            keypress(Enter),
            keypress(Escape),
            keypress(Enter),
        ],
    )
    .await;
    let sessions: Vec<_> = app
        .state_mut()
        .take_events()
        .into_iter()
        .filter(|e| e.ty == "popup_open")
        .map(|e| e.popup_session.unwrap())
        .collect();
    assert_eq!(sessions.len(), 2);
    assert_ne!(sessions[0], sessions[1]);
    updates.send(form("intermediate"));
    let late = form(&sessions[0]);
    updates.send(late.clone());
    refresh_until(&mut app, |app| app.state().chart() == &late).await;
    assert!(app.state().popup_bounds().is_some());
    updates.send(form(&sessions[1]));
    refresh_until(&mut app, |app| app.state().popup_bounds().is_none()).await;
    let rows = app.state_mut().take_events();
    assert_eq!(rows.iter().filter(|e| e.ty == "popup_close").count(), 1);
}
