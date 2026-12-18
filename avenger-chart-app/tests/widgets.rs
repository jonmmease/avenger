//! The widgets of a chart in its app: they draw in their own scene, a click or a drag writes the
//! clause of the widget to its selection or sets its variable, and the app reports the selection
//! or the variable.

mod support;

use std::sync::Arc;

use arrow::array::{
    Array, ArrayRef, AsArray, BooleanArray, Float64Array, Int64Array, RecordBatch, StringArray,
};
use arrow::datatypes::{DataType, Field, Float64Type};
use avenger_app::app::AvengerApp;
use avenger_chart::prelude::*;
use avenger_chart_app::{
    ChartAppState, ChartChange, ChartUpdate, WidgetSpec, WidgetValue, CHART_SCENE, WIDGET_SCENE,
};
use avenger_eventstream::window::{ElementState, Key, NamedKey, WindowEvent, WindowKeyboardInput};
use avenger_scenegraph::{marks::mark::SceneMark, scene_graph::SceneGraph};

use support::*;

/// A plot of the cars, gray outside the selection `filter`, which declares `widgets`.
fn cars_with(cars: RecordBatch, widgets: Vec<WidgetBuilder>) -> Chart {
    let color = Encoding::scaled_field("origin").conditional([ConditionalValue::direct_value(
        Predicate::negate(Predicate::selected("filter")),
        "lightgray",
    )]);
    let symbols = CartesianLayer::symbol(
        cars,
        SymbolMark::builder().x("weight").y("mpg").color(color),
    );
    Chart::builder(Plot::cartesian([symbols]).widgets(widgets))
        .number_format_syntax("d3")
        .datetime_format_syntax("d3")
        .selections([Selection::new("filter", SelectionResolution::Intersect)])
        .build()
        .unwrap()
}

/// A domain that fits a summary of the values of `column` of `table`.
fn fit(table: &RecordBatch, column: &str) -> WidgetDomainBuilder {
    let values = table.column_by_name(column).unwrap().clone();
    WidgetDomain::summary(WidgetSummaryDomain::new(Value::list(values)))
}

fn radio() -> WidgetBuilder {
    let origins = fit(&cars(), "origin");
    Widget::radio(
        RadioWidget::new(SelectionTarget::new("filter", "origin"), origins).clear_label("All"),
    )
    .id("origin")
}

fn slider() -> WidgetBuilder {
    let weights = fit(&cars(), "weight");
    Widget::slider(
        SliderWidget::new(SelectionTarget::new("filter", "weight"), weights)
            .comparison(SliderComparison::AtLeast)
            .step(100.0),
    )
    .id("weight")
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

/// The center of the rectangle named `name` in the scene.
fn rect_center(scene: &SceneGraph, name: &str) -> Option<[f32; 2]> {
    marks(scene)
        .into_iter()
        .find_map(|(mark, origin)| match mark {
            SceneMark::Rect(mark) if mark.name == name => {
                let x = mark.x.as_vec(1, None)[0];
                let y = mark.y.as_vec(1, None)[0];
                let width = mark
                    .width
                    .as_ref()
                    .map_or(0.0, |width| width.as_vec(1, None)[0]);
                let height = mark
                    .height
                    .as_ref()
                    .map_or(0.0, |height| height.as_vec(1, None)[0]);
                Some([origin[0] + x + width / 2.0, origin[1] + y + height / 2.0])
            }
            _ => None,
        })
}

fn click(at: [f32; 2]) -> [avenger_eventstream::window::WindowEvent; 3] {
    [
        moved(at),
        mouse(ElementState::Pressed),
        mouse(ElementState::Released),
    ]
}

#[tokio::test(flavor = "multi_thread")]
async fn the_widgets_draw_in_their_own_scene() {
    let (app, _, _) = app(cars_with(cars(), vec![slider()])).await;
    let [_] = app.state().widgets() else {
        panic!("one widget");
    };
    assert!(rect_center(&scene(&app, false), "thumb").is_some());
    assert!(rect_center(&scene(&app, true), "thumb").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_on_an_item_of_a_radio_group_writes_its_clause() {
    let (mut app, _, changes) = app(cars_with(cars(), vec![radio()])).await;
    let at = text_at(&scene(&app, false), "Japan").expect("the item's label");
    send(&mut app, click([at[0], at[1]])).await;

    let widget = &app.state().widgets()[0];
    let evaluator = app.state().evaluator();
    assert_eq!(evaluator.widget_value(widget), WidgetValue::Item(Some(1)));
    let filter = evaluator.selections().get("filter");
    let clauses = &filter.unwrap().clauses;
    assert_eq!(clauses.len(), 1);
    assert_eq!(clauses[0].owner, widget.id);
    // The click is a gesture of its own, which settles.
    let last = changes.lock().unwrap().last().cloned();
    let Some(ChartChange {
        selections,
        settled: true,
        ..
    }) = last
    else {
        panic!("a settled change, and not {last:?}");
    };
    assert_eq!(selections[0].0, "filter");

    // The clearing item removes the clause.
    let at = text_at(&scene(&app, false), "All").expect("the clearing item's label");
    send(&mut app, click(at)).await;
    let filter = app.state().evaluator().selections().get("filter");
    assert!(filter.unwrap().clauses.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_drag_of_a_slider_writes_its_clause_and_settles_at_its_end() {
    let (mut app, _, changes) = app(cars_with(cars(), vec![slider()])).await;
    let from = rect_center(&scene(&app, false), "thumb").expect("the thumb");
    let rect = app.state().widgets()[0].rect;
    let to = [rect[0] + rect[2] * 0.4, from[1]];
    send(&mut app, drag(from, to)).await;

    let widget = &app.state().widgets()[0];
    let WidgetValue::Number(value) = app.state().evaluator().widget_value(widget) else {
        panic!("a slider's value");
    };
    assert!(value > 1800.0, "{value}");
    // The drag reports as it moves and settles at its release.
    let changes = changes.lock().unwrap().clone();
    assert!(changes.len() >= 2, "{changes:?}");
    assert!(changes[..changes.len() - 1]
        .iter()
        .all(|change| !change.settled));
    assert!(changes.last().unwrap().settled);
    // The thumb moved.
    let thumb = rect_center(&scene(&app, false), "thumb").unwrap();
    assert!(thumb[0] > from[0] + 10.0, "{thumb:?} {from:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slider_inside_an_inline_guide_owns_its_drag() {
    use avenger_chart::proto::{Layout, Side, TextBox};
    let toolbar = Chart::builder(Layout::builder().children([
        NodeBuilder::from(TextBox::new("Minimum")),
        WidgetNode::new(slider()).into(),
    ]))
    .selections([Selection::new("filter", SelectionResolution::Intersect)])
    .build()
    .unwrap()
    .as_guide(Side::Bottom)
    .unwrap();
    let host = Plot::cartesian([CartesianLayer::symbol(
        cars(),
        SymbolMark::builder().x("weight"),
    )]);
    let chart = Chart::builder(host.overlay([toolbar])).build().unwrap();
    let (mut app, _, changes) = app(chart).await;
    let from = rect_center(&scene(&app, false), "thumb").unwrap();
    let [x, y, w, _] = app.state().widgets()[0].rect;
    assert!(y > app.state().plots()[0].rect[1]);
    send(&mut app, drag(from, [x + w * 0.75, y - 30.])).await;
    let selection = &app.state().evaluator().selections()["filter"];
    assert_eq!(selection.clauses[0].owner, "weight");
    assert!(changes.lock().unwrap().last().unwrap().settled);
}

/// A drag of a slider over dates moves its thumb by whole days, writes a clause whose low end is
/// the date at the thumb, and shows the date in its readout.
#[tokio::test(flavor = "multi_thread")]
async fn a_drag_of_a_slider_over_dates_writes_a_clause_of_dates() {
    use arrow::array::{Date32Array, DurationMillisecondArray};
    use arrow::datatypes::Date32Type;

    // A day for each car, every tenth day from the first of January of 2020.
    let (first, last) = (18262, 18262 + 230);
    let cars = cars();
    let days =
        Date32Array::from_iter_values((0..cars.num_rows() as i32).map(|row| first + row * 10));
    let schema = cars.schema();
    let columns = (schema.fields().iter().zip(cars.columns()))
        .map(|(field, column)| (field.name().clone(), column.clone()))
        .chain([("day".to_string(), Arc::new(days) as ArrayRef)]);
    let cars = RecordBatch::try_from_iter(columns).unwrap();
    let day = Value::scalar(Arc::new(DurationMillisecondArray::from(vec![86_400_000])));
    let slider = Widget::slider(
        SliderWidget::new(SelectionTarget::new("filter", "day"), fit(&cars, "day"))
            .comparison(SliderComparison::AtLeast)
            .step(day)
            .readout(Labels::builder().format("%Y-%m-%d")),
    )
    .id("day");
    let (mut app, _, _) = app(cars_with(cars, vec![slider])).await;
    let widgets = scene(&app, false);
    // The thumb starts at the first day, which the readout shows.
    assert!(text_at(&widgets, "2020-01-01").is_some());
    let from = rect_center(&widgets, "thumb").expect("the thumb");
    let rect = app.state().widgets()[0].rect;
    let to = [rect[0] + rect[2] * 0.4, from[1]];
    send(&mut app, drag(from, to)).await;

    let widget = &app.state().widgets()[0];
    assert!(matches!(
        &widget.spec,
        WidgetSpec::Slider { domain, step: Some(step), data_type, .. }
            if *domain == [f64::from(first), f64::from(last)]
                && *step == 1.0
                && data_type == &DataType::Date32
    ));
    let evaluator = app.state().evaluator();
    let WidgetValue::Number(value) = evaluator.widget_value(widget) else {
        panic!("a slider's value");
    };
    assert!(
        value > f64::from(first) && value < f64::from(last) && value.fract() == 0.0,
        "{value}"
    );
    let clauses = &evaluator.selections()["filter"].clauses;
    let [avenger_selection::Condition::Range { ends, .. }] = &clauses[0].conditions[..] else {
        panic!("a range: {clauses:?}");
    };
    assert_eq!(
        ends.as_ref(),
        &Date32Array::from(vec![Some(value as i32), None]) as &dyn Array
    );
    // The readout shows the date of the thumb, and the thumb moved.
    let date = (ends.as_primitive::<Date32Type>().value_as_date(0)).unwrap();
    let widgets = scene(&app, false);
    assert!(
        text_at(&widgets, &date.to_string()).is_some(),
        "the readout {date}"
    );
    let thumb = rect_center(&widgets, "thumb").unwrap();
    assert!(thumb[0] > from[0] + 10.0, "{thumb:?} {from:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_chart_with_other_widgets_draws_them() {
    let (mut app, updates, _) = app(cars_with(cars(), vec![slider()])).await;
    updates.send(ChartUpdate::new(cars_with(cars(), vec![radio()])));
    refresh_until(&mut app, |app| {
        (app.state().widgets().first()).is_some_and(|widget| widget.id == "origin")
    })
    .await;
    let widgets = scene(&app, false);
    assert!(text_at(&widgets, "Japan").is_some());
    assert!(rect_center(&widgets, "thumb").is_none());

    // A chart without widgets draws none.
    updates.send(ChartUpdate::new(cars_with(cars(), Vec::new())));
    refresh_until(&mut app, |app| app.state().widgets().is_empty()).await;
    assert!(marks(&scene(&app, false)).is_empty());
}

/// A new chart keeps the clause of a widget that it still declares, so the widget keeps its value
/// when a query sends the chart again, and it drops the clause of a widget that it no longer
/// declares, which nothing could draw or clear.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_chart_keeps_the_clause_of_a_widget_that_it_still_declares() {
    let (mut app, updates, _) = app(cars_with(cars(), vec![radio()])).await;
    let at = text_at(&scene(&app, false), "Japan").expect("the item's label");
    send(&mut app, click(at)).await;

    updates.send(ChartUpdate::new(cars_with(cars(), vec![radio(), slider()])));
    refresh_until(&mut app, |app| app.state().widgets().len() == 2).await;
    let widgets = app.state().widgets();
    let radio = (widgets.iter()).find(|widget| widget.id == "origin");
    let radio = radio.expect("the radio group");
    let evaluator = app.state().evaluator();
    assert_eq!(evaluator.widget_value(radio), WidgetValue::Item(Some(1)));
    let clauses = &evaluator.selections()["filter"].clauses;
    assert_eq!(clauses.len(), 1);
    assert_eq!(clauses[0].owner, radio.id);

    updates.send(ChartUpdate::new(cars_with(cars(), vec![slider()])));
    refresh_until(&mut app, |app| app.state().widgets().len() == 1).await;
    let filter = app.state().evaluator().selections().get("filter");
    assert!(filter.unwrap().clauses.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn clicks_on_mode_widgets_turn_the_modes_that_decide_the_active_tools() {
    let tools = [
        ToolBuilder::from(Navigate::builder().modes(["pan"])),
        ToolBuilder::from(Select::interval("filter", IntervalSelect::builder()).modes(["box"])),
    ];
    let symbols = CartesianLayer::symbol(cars(), SymbolMark::builder().x("weight").y("mpg"))
        .id("points")
        .tools([LayerToolBuilder::from(
            Tooltip::builder().modes(["tooltips"]),
        )]);
    let widgets = [
        Widget::mode(ModeWidget::group("drag"))
            .id("drag")
            .orient(Side::Right),
        Widget::mode(ModeWidget::toggle("tooltips"))
            .id("tooltips")
            .orient(Side::Right),
    ];
    let plot = Plot::cartesian([symbols]).id("cars").tools(tools);
    let chart = Chart::builder(plot.widgets(widgets))
        .selections([Selection::new("filter", SelectionResolution::Global)])
        .modes([
            Mode::new("pan").label("Pan").group("drag"),
            Mode::new("box").label("Box").group("drag"),
            Mode::new("tooltips").label("Tooltips").on(true),
        ])
        .build()
        .unwrap();
    let (mut app, _, changes) = app(chart).await;
    assert_eq!(app.state().modes(), ["pan", "tooltips"]);
    let last_modes = || {
        let last = changes.lock().unwrap().last().cloned();
        last.and_then(|change| change.modes)
    };
    let at = text_at(&scene(&app, false), "Box").expect("the mode's label");
    send(&mut app, click(at)).await;
    assert_eq!(app.state().modes(), ["box", "tooltips"]);
    assert_eq!(
        last_modes(),
        Some(vec!["box".to_string(), "tooltips".to_string()])
    );

    // The check box turns the tooltips off.
    let at = text_at(&scene(&app, false), "Tooltips").expect("the toggle's label");
    std::thread::sleep(std::time::Duration::from_millis(600));
    send(&mut app, click(at)).await;
    assert_eq!(app.state().modes(), ["box"]);
    assert_eq!(last_modes(), Some(vec!["box".to_string()]));

    // In the mode `box`, a drag draws a box and pans nothing.
    let fitted = domains(&app, 0);
    let [x, y, width, height] = app.state().plots()[0].rect;
    let (from, to) = (
        [x + width * 0.25, y + height * 0.25],
        [x + width * 0.6, y + height * 0.75],
    );
    std::thread::sleep(std::time::Duration::from_millis(600));
    send(&mut app, drag(from, to)).await;
    assert_eq!(domains(&app, 0), fitted);
    let clauses = &app.state().evaluator().selections()["filter"].clauses;
    assert_eq!(clauses.len(), 1);
}

/// A chart update that arrives during a drag of a slider keeps the drag: the app builds the
/// controls of its widgets again for the new domain, the thumb stays under the pointer, and the
/// next move writes the next value.
#[tokio::test(flavor = "multi_thread")]
async fn a_chart_update_during_a_drag_of_a_slider_keeps_the_drag() {
    // A slider of a selection, and a slider of a variable.
    for variable in [false, true] {
        a_drag_across_an_update(variable).await;
    }
}

/// The drag of a slider of the selection `filter`, or with `variable`, of the variable `weight`,
/// across a chart update that changes the domain of the slider.
async fn a_drag_across_an_update(variable: bool) {
    let slider = |domain: [f64; 2]| {
        let domain = WidgetDomain::explicit(domain.to_vec());
        let slider = match variable {
            true => SliderWidget::new(WidgetTarget::variable("weight"), domain),
            false => SliderWidget::new(SelectionTarget::new("filter", "weight"), domain)
                .comparison(SliderComparison::AtLeast),
        };
        Widget::slider(slider).id("weight")
    };
    let chart = |domain: [f64; 2]| {
        let color = Encoding::scaled_field("origin").conditional([ConditionalValue::direct_value(
            Predicate::negate(Predicate::selected("filter")),
            "lightgray",
        )]);
        let symbols = CartesianLayer::symbol(
            cars(),
            SymbolMark::builder().x("weight").y("mpg").color(color),
        );
        Chart::builder(Plot::cartesian([symbols]).widgets([slider(domain)]))
            .selections([Selection::new("filter", SelectionResolution::Intersect)])
            .variables(variable.then(|| Variable::new("weight", 1000.0)))
            .build()
            .unwrap()
    };
    let (mut app, updates, changes) = app(chart([1000.0, 5000.0])).await;
    let from = rect_center(&scene(&app, false), "thumb").expect("the thumb");
    let rect = app.state().widgets()[0].rect;
    let at = |fraction: f32| [rect[0] + rect[2] * fraction, from[1]];
    send(
        &mut app,
        [moved(from), mouse(ElementState::Pressed), moved(at(0.3))],
    )
    .await;
    let value = |app: &AvengerApp<ChartAppState>| {
        let widget = &app.state().widgets()[0];
        match app.state().evaluator().widget_value(widget) {
            WidgetValue::Number(value) => value,
            other => panic!("a slider's value, and not {other:?}"),
        }
    };
    let first = value(&app);
    assert!(first > 1500.0 && first < 3000.0, "{first}");

    // A chart with another domain of the slider arrives, as from a query that the drag started.
    updates.send(ChartUpdate::new(chart([1000.0, 9000.0])));
    refresh_until(&mut app, |app| {
        let widgets = app.state().widgets();
        matches!(
            widgets.first().map(|widget| &widget.spec),
            Some(WidgetSpec::Slider { domain, .. }) if domain[1] == 9000.0
        )
    })
    .await;
    // The slider keeps its value, and its thumb stands at the value in the new domain.
    assert_eq!(value(&app), first);

    // The next move of the same drag writes the value under the pointer in the new domain, and
    // the thumb stands under the pointer.
    send(&mut app, [moved(at(0.6))]).await;
    let second = value(&app);
    assert!(second > 4500.0 && second < 7000.0, "{second}");
    let thumb = rect_center(&scene(&app, false), "thumb").unwrap();
    assert!((thumb[0] - at(0.6)[0]).abs() < 12.0, "{thumb:?}");
    // The drag settles at its release.
    send(&mut app, [mouse(ElementState::Released)]).await;
    assert!(changes.lock().unwrap().last().unwrap().settled);
    assert_eq!(value(&app), second);
}

/// A scalar of one value.
fn scalar<T: Array + 'static>(array: T) -> ArrayRef {
    Arc::new(array)
}

/// The struct of the two ends of a range slider's variable.
fn ends(low: f64, high: f64) -> ArrayRef {
    let end = |name: &str, value: f64| {
        (
            Arc::new(Field::new(name, DataType::Float64, true)),
            scalar(Float64Array::from(vec![value])),
        )
    };
    scalar(arrow::array::StructArray::from(vec![
        end("low", low),
        end("high", high),
    ]))
}

/// A list of strings, the value of a check box list's variable.
fn strings(values: &[&str]) -> ArrayRef {
    let field = Arc::new(Field::new_list_field(DataType::Utf8, true));
    let offsets = arrow::buffer::OffsetBuffer::from_lengths([values.len()]);
    let values = scalar(StringArray::from(values.to_vec()));
    scalar(arrow::array::ListArray::new(field, offsets, values, None))
}

/// A column of leaves of `widgets`, in a chart with `variables`.
fn leaves(widgets: Vec<WidgetBuilder>, variables: Vec<VariableBuilder>) -> Chart {
    let leaves = (widgets.into_iter()).map(|widget| NodeBuilder::from(WidgetNode::new(widget)));
    Chart::builder(Concat::new(Direction::Column).children(leaves))
        .variables(variables)
        .build()
        .unwrap()
}

/// A widget of each kind, each of a variable of its own.
fn variable_widgets() -> Vec<WidgetBuilder> {
    let numbers = || WidgetDomain::explicit(vec![0.0, 100.0]);
    let items = || WidgetDomain::explicit(vec!["Europe", "Japan", "USA"]);
    vec![
        Widget::slider(SliderWidget::new(
            WidgetTarget::variable("level"),
            numbers(),
        )),
        Widget::range_slider(RangeSliderWidget::new(
            WidgetTarget::variable("span"),
            numbers(),
        )),
        Widget::radio(
            RadioWidget::new(WidgetTarget::variable("origin"), items()).clear_label("All"),
        ),
        Widget::checkboxes(CheckboxesWidget::new(
            WidgetTarget::variable("origins"),
            items(),
        )),
        Widget::checkbox(CheckboxWidget::new(WidgetTarget::variable("trend"))),
    ]
}

/// The first values of the variables of [`variable_widgets`].
fn variable_values() -> Vec<VariableBuilder> {
    vec![
        Variable::new("level", 20.0),
        Variable::new("span", Value::scalar(ends(10.0, 90.0))),
        Variable::new("origin", "Japan"),
        Variable::new("origins", Value::scalar(strings(&["Europe", "USA"]))),
        Variable::new("trend", false),
    ]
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

/// The value of the variable `name` in the state of the app.
fn variable(app: &AvengerApp<ChartAppState>, name: &str) -> ArrayRef {
    app.state().evaluator().variables()[name].clone()
}

/// The last change that the app reported.
fn last(changes: &Changes) -> ChartChange {
    changes.lock().unwrap().last().cloned().expect("a change")
}

/// A widget of each kind sets its variable: the state of the app holds the value, and the app
/// reports a change that holds the variable alone, with its value.
#[tokio::test(flavor = "multi_thread")]
async fn widgets_of_each_kind_set_their_variables_and_report_them() {
    let (mut app, _, changes) = app(leaves(variable_widgets(), variable_values())).await;
    assert_eq!(app.state().widgets().len(), 5);
    assert!(changes.lock().unwrap().is_empty());
    // The widgets show the first values of their variables.
    assert_eq!(shown(&app, "level"), WidgetValue::Number(20.0));
    assert_eq!(shown(&app, "span"), WidgetValue::Range([10.0, 90.0]));
    assert_eq!(shown(&app, "origin"), WidgetValue::Item(Some(1)));
    assert_eq!(shown(&app, "origins"), WidgetValue::Items(vec![0, 2]));
    assert_eq!(shown(&app, "trend"), WidgetValue::Checked(false));

    // A drag of the slider reports the variable as it moves, and settles at its release.
    let rect = app.state().widgets()[widget_of(&app, "level")].rect;
    let thumbs = |app: &AvengerApp<ChartAppState>| -> Vec<[f32; 2]> {
        (marks(&scene(app, false)).into_iter())
            .filter_map(|(mark, origin)| match mark {
                SceneMark::Rect(mark) if mark.name == "thumb" => {
                    let size = mark.width.as_ref().map_or(0.0, |w| w.as_vec(1, None)[0]);
                    let [x, y] = [mark.x.as_vec(1, None)[0], mark.y.as_vec(1, None)[0]];
                    Some([origin[0] + x + size / 2.0, origin[1] + y + size / 2.0])
                }
                _ => None,
            })
            .collect()
    };
    let from = thumbs(&app)[0];
    assert!(from[1] > rect[1] && from[1] < rect[1] + rect[3], "{from:?}");
    let to = [rect[0] + rect[2] * 0.75, from[1]];
    send(&mut app, drag(from, to)).await;
    let WidgetValue::Number(level) = shown(&app, "level") else {
        panic!("a slider's value");
    };
    assert!(level > 60.0 && level < 90.0, "{level}");
    // The scene of the widgets draws the thumb at its new value.
    let moved = thumbs(&app)[0];
    assert!((moved[0] - to[0]).abs() < 12.0, "{moved:?} {to:?}");
    let reported = changes.lock().unwrap().clone();
    assert!(reported.len() >= 2, "{reported:?}");
    assert!(reported[..reported.len() - 1]
        .iter()
        .all(|change| !change.settled));
    let settled = last(&changes);
    assert!(settled.settled);
    assert!(settled.selections.is_empty() && settled.modes.is_none());
    let [(name, value)] = &settled.variables[..] else {
        panic!("one variable: {:?}", settled.variables);
    };
    assert_eq!(name, "level");
    assert_eq!(value.as_primitive::<Float64Type>().value(0), level);
    assert_eq!(settled.variable("level"), Some(&variable(&app, "level")));
    // The change keeps its variable through the bytes of its message.
    let bytes = settled.to_message().unwrap().to_bytes().unwrap();
    let message = avenger_chart::ChangeMessage::from_bytes(bytes).unwrap();
    let read = ChartChange::from_message(&message).unwrap();
    assert_eq!(
        read.variable("level").map(|value| value.to_data()),
        Some(value.to_data())
    );

    // A drag of the low thumb of the range slider sets the struct of its ends.
    let low = thumbs(&app)[1];
    send(&mut app, drag(low, [low[0] + 40.0, low[1]])).await;
    let WidgetValue::Range([start, end]) = shown(&app, "span") else {
        panic!("a range slider's value");
    };
    assert!(start > 10.0 && end == 90.0, "{start} {end}");
    let span = last(&changes);
    let ends = span
        .variable("span")
        .expect("the variable `span`")
        .as_struct();
    let end_of = |name: &str| {
        let column = ends.column_by_name(name).unwrap();
        column.as_primitive::<Float64Type>().value(0)
    };
    assert_eq!([end_of("low"), end_of("high")], [start, end]);

    // A click on an item of the radio group sets the item, and the item that clears sets a null.
    let texts_at = |app: &AvengerApp<ChartAppState>, text: &str| -> Vec<[f32; 2]> {
        (marks(&scene(app, false)).into_iter())
            .filter_map(|(mark, origin)| match mark {
                SceneMark::Text(mark) if mark.text.as_vec(1, None)[0] == text => {
                    let [x, y] = [mark.x.as_vec(1, None)[0], mark.y.as_vec(1, None)[0]];
                    Some([origin[0] + x, origin[1] + y])
                }
                _ => None,
            })
            .collect()
    };
    // The radio group stands above the check box list, so its labels come first.
    let at = texts_at(&app, "USA")[0];
    send(&mut app, click(at)).await;
    assert_eq!(shown(&app, "origin"), WidgetValue::Item(Some(2)));
    let origin = last(&changes);
    assert!(origin.settled);
    assert_eq!(
        origin.variable("origin").map(|value| value.to_data()),
        Some(StringArray::from(vec!["USA"]).to_data())
    );
    let at = texts_at(&app, "All")[0];
    send(&mut app, click(at)).await;
    assert_eq!(shown(&app, "origin"), WidgetValue::Item(None));
    let cleared = last(&changes);
    let value = cleared.variable("origin").expect("the variable `origin`");
    assert_eq!(value.data_type(), &DataType::Utf8);
    assert!(value.is_null(0));

    // A click on a box of the check box list sets the list of the checked items, in the order of
    // the domain.
    let at = texts_at(&app, "Japan")[1];
    send(&mut app, click(at)).await;
    assert_eq!(shown(&app, "origins"), WidgetValue::Items(vec![0, 1, 2]));
    let origins = last(&changes);
    assert_eq!(
        origins.variable("origins").map(|value| value.to_data()),
        Some(strings(&["Europe", "Japan", "USA"]).to_data())
    );

    // A click on the check box sets its Boolean.
    let at = texts_at(&app, "trend")[0];
    send(&mut app, click(at)).await;
    assert_eq!(shown(&app, "trend"), WidgetValue::Checked(true));
    let trend = last(&changes);
    assert_eq!(
        trend.variable("trend").map(|value| value.to_data()),
        Some(BooleanArray::from(vec![true]).to_data())
    );
    // Each change holds the one variable that its gesture set.
    assert_eq!(trend.variables.len(), 1);
}

/// A host sets a variable through the handle of the app: the widget draws the value, and the app
/// reports no change. A value of another type and a variable that the chart does not declare set
/// nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_host_sets_a_variable_without_a_report() {
    let (mut app, updates, changes) = app(leaves(variable_widgets(), variable_values())).await;
    updates.set_variable("level", scalar(Float64Array::from(vec![55.0])));
    updates.set_variable("origin", scalar(StringArray::from(vec!["Europe"])));
    updates.set_variable("trend", scalar(BooleanArray::from(vec![true])));
    updates.set_variable("span", scalar(Int64Array::from(vec![5])));
    updates.set_variable("other", scalar(Float64Array::from(vec![5.0])));
    refresh_until(&mut app, |app| {
        shown(app, "level") == WidgetValue::Number(55.0)
    })
    .await;
    assert_eq!(shown(&app, "origin"), WidgetValue::Item(Some(0)));
    assert_eq!(shown(&app, "trend"), WidgetValue::Checked(true));
    assert_eq!(shown(&app, "span"), WidgetValue::Range([10.0, 90.0]));
    assert!(!app.state().evaluator().variables().contains_key("other"));
    assert!(changes.lock().unwrap().is_empty());

    // A value outside the domain of the slider extends the extent of the slider.
    updates.set_variable("level", scalar(Float64Array::from(vec![150.0])));
    refresh_until(&mut app, |app| {
        shown(app, "level") == WidgetValue::Number(150.0)
    })
    .await;
    let widget = &app.state().widgets()[widget_of(&app, "level")];
    let WidgetSpec::Slider { domain, .. } = &widget.spec else {
        panic!("a slider");
    };
    assert_eq!(*domain, [0.0, 150.0]);
}

/// A new chart keeps the value of a variable that it still declares, as when a query that reads
/// the variable sends the chart again, and takes its own first value for a new variable.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_chart_keeps_the_value_of_a_variable_that_it_still_declares() {
    let (mut app, updates, _) = app(leaves(variable_widgets(), variable_values())).await;
    let at = text_at(&scene(&app, false), "trend").expect("the label of the check box");
    send(&mut app, click(at)).await;
    assert_eq!(shown(&app, "trend"), WidgetValue::Checked(true));

    let mut widgets = variable_widgets();
    widgets.push(Widget::checkbox(CheckboxWidget::new(
        WidgetTarget::variable("grid"),
    )));
    let mut values = variable_values();
    values.push(Variable::new("grid", true));
    updates.send(ChartUpdate::new(leaves(widgets, values)));
    refresh_until(&mut app, |app| app.state().widgets().len() == 6).await;
    assert_eq!(shown(&app, "trend"), WidgetValue::Checked(true));
    assert_eq!(shown(&app, "grid"), WidgetValue::Checked(true));
    assert_eq!(shown(&app, "level"), WidgetValue::Number(20.0));
}

/// The first values that a widget draws without a value: a null of each kind, a value past the
/// domain of a slider, which the slider's extent holds, and a value that is no item of a radio
/// group, which draws no chosen item. A null stays until the reader moves its widget.
#[tokio::test(flavor = "multi_thread")]
async fn nulls_and_first_values_outside_a_domain_draw_without_a_value() {
    use arrow::array::new_null_array;
    let span = DataType::Struct(
        vec![
            Field::new("low", DataType::Float64, true),
            Field::new("high", DataType::Float64, true),
        ]
        .into(),
    );
    let list = DataType::List(Arc::new(Field::new_list_field(DataType::Utf8, true)));
    let null = |data_type: &DataType| Value::scalar(new_null_array(data_type, 1));
    let nulls = vec![
        Variable::new("level", null(&DataType::Float64)),
        Variable::new("span", null(&span)),
        Variable::new("origin", null(&DataType::Utf8)),
        Variable::new("origins", null(&list)),
        Variable::new("trend", null(&DataType::Boolean)),
    ];
    let (mut app, updates, changes) = app(leaves(variable_widgets(), nulls)).await;
    assert_eq!(shown(&app, "level"), WidgetValue::Number(0.0));
    assert_eq!(shown(&app, "span"), WidgetValue::Range([0.0, 100.0]));
    assert_eq!(shown(&app, "origin"), WidgetValue::Item(None));
    assert_eq!(shown(&app, "origins"), WidgetValue::Items(Vec::new()));
    assert_eq!(shown(&app, "trend"), WidgetValue::Checked(false));
    let names = ["level", "span", "origin", "origins", "trend"];
    assert!(names.iter().all(|name| variable(&app, name).is_null(0)));
    // The initial display is numeric, but Escape must restore the stored null.
    for name in ["level", "span"] {
        let [x, y, w, h] = app.state().widgets()[widget_of(&app, name)].rect;
        let from = rect_center(&scene(&app, false), "thumb").unwrap();
        let center = marks(&scene(&app, false))
            .into_iter()
            .find_map(|(mark, origin)| match mark {
                SceneMark::Rect(mark) if mark.name == "thumb" => {
                    let top = origin[1] + mark.y.as_vec(1, None)[0];
                    (top >= y && top < y + h)
                        .then(|| top + mark.height.as_ref().unwrap().as_vec(1, None)[0] / 2.0)
                }
                _ => None,
            })
            .unwrap();
        send(
            &mut app,
            [
                moved([from[0], center]),
                mouse(ElementState::Pressed),
                moved([x + w * 0.4, center]),
            ],
        )
        .await;
        assert!(!variable(&app, name).is_null(0));
        send(
            &mut app,
            [keypress(NamedKey::Escape), mouse(ElementState::Released)],
        )
        .await;
        assert!(variable(&app, name).is_null(0));
        assert!(last(&changes).variable(name).unwrap().is_null(0));
        assert!(last(&changes).settled);
    }
    // A click on the check box sets its variable, and the others stay null.
    let at = text_at(&scene(&app, false), "trend").expect("the label of the check box");
    send(&mut app, click(at)).await;
    assert!(!variable(&app, "trend").is_null(0));
    assert!(names[..4]
        .iter()
        .all(|name| variable(&app, name).is_null(0)));
    assert_eq!(last(&changes).variables.len(), 1);

    // First values outside the domains.
    let outside = vec![
        Variable::new("level", 250.0),
        Variable::new("span", Value::scalar(ends(-50.0, 40.0))),
        Variable::new("origin", "Mars"),
        Variable::new("origins", Value::scalar(strings(&["Mars", "USA"]))),
        Variable::new("trend", true),
    ];
    let (app, _, _) = self::app(leaves(variable_widgets(), outside)).await;
    drop(updates);
    let domain_of = |name: &str| match &app.state().widgets()[widget_of(&app, name)].spec {
        WidgetSpec::Slider { domain, .. } | WidgetSpec::RangeSlider { domain, .. } => *domain,
        other => panic!("a slider, and not {other:?}"),
    };
    assert_eq!(domain_of("level"), [0.0, 250.0]);
    assert_eq!(shown(&app, "level"), WidgetValue::Number(250.0));
    assert_eq!(domain_of("span"), [-50.0, 100.0]);
    assert_eq!(shown(&app, "span"), WidgetValue::Range([-50.0, 40.0]));
    // No item of the radio group is chosen: the value is past its three items.
    assert_eq!(shown(&app, "origin"), WidgetValue::Item(Some(3)));
    assert_eq!(shown(&app, "origins"), WidgetValue::Items(vec![2]));
}

/// A leaf beside a plot draws in its own cell, and its clause restyles the marks of the plot.
#[tokio::test(flavor = "multi_thread")]
async fn a_leaf_beside_a_plot_writes_the_clause_that_restyles_the_plot() {
    let color = Encoding::scaled_field("origin").conditional([ConditionalValue::direct_value(
        Predicate::negate(Predicate::selected("filter")),
        "lightgray",
    )]);
    let symbols = CartesianLayer::symbol(
        cars(),
        SymbolMark::builder().x("weight").y("mpg").color(color),
    );
    let origins = Widget::radio(
        RadioWidget::new(
            SelectionTarget::new("filter", "origin"),
            WidgetDomain::explicit(vec!["Europe", "Japan", "USA"]),
        )
        .clear_label("All"),
    )
    .id("origin");
    let row = Concat::new(Direction::Row).children([
        NodeBuilder::from(WidgetNode::new(origins)),
        Plot::cartesian([symbols]).into(),
    ]);
    let chart = Chart::builder(row)
        .selections([Selection::new("filter", SelectionResolution::Intersect)])
        .build()
        .unwrap();
    let (mut app, _, changes) = app(chart).await;
    let [widget] = app.state().widgets() else {
        panic!("one widget");
    };
    assert_eq!(
        widget.leaf.as_deref(),
        Some("root.concat.children[0].widget")
    );
    // The leaf stands left of the plot.
    let plot = app.state().plots()[0].rect;
    assert!(widget.rect[0] + widget.rect[2] <= plot[0]);
    let at = text_at(&scene(&app, false), "Japan").expect("the item's label");
    send(&mut app, click(at)).await;
    let clauses = &app.state().evaluator().selections()["filter"].clauses;
    assert_eq!(clauses.len(), 1);
    assert_eq!(clauses[0].owner, app.state().widgets()[0].id);
    assert_eq!(last(&changes).selections[0].0, "filter");
}

fn key(key: NamedKey, state: ElementState) -> WindowEvent {
    WindowEvent::KeyboardInput(WindowKeyboardInput {
        key: Key::Named(key),
        state,
        text: None,
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn tab_reaches_a_widget_after_the_first_64() {
    let names = (0..65).map(|i| format!("option{i}")).collect::<Vec<_>>();
    let widgets = names
        .iter()
        .map(|name| {
            Widget::checkbox(CheckboxWidget::new(WidgetTarget::variable(name.as_str())))
                .id(name.as_str())
        })
        .collect();
    let variables = names
        .iter()
        .map(|name| Variable::new(name.as_str(), false))
        .collect();
    let (mut app, _, _) = app(leaves(widgets, variables)).await;
    assert_eq!(scene(&app, false).marks.len(), 65);
    send(
        &mut app,
        (0..65).map(|_| key(NamedKey::Tab, ElementState::Pressed)),
    )
    .await;
    assert!(!app.state().kept_keys().tab);
    send(
        &mut app,
        [
            key(NamedKey::Space, ElementState::Pressed),
            key(NamedKey::Space, ElementState::Released),
        ],
    )
    .await;
    assert_eq!(shown(&app, "option64"), WidgetValue::Checked(true));
}

#[tokio::test(flavor = "multi_thread")]
async fn focus_and_a_held_key_follow_the_binding_across_a_reorder() {
    let chart = |first: bool, target: &str| {
        let toggle =
            Widget::checkbox(CheckboxWidget::new(WidgetTarget::variable(target))).id("toggle");
        let other =
            Widget::checkbox(CheckboxWidget::new(WidgetTarget::variable("other"))).id("other");
        let controls = if first {
            vec![toggle, other]
        } else {
            vec![other, toggle]
        };
        leaves(
            controls,
            vec![
                Variable::new("a", false),
                Variable::new("b", false),
                Variable::new("other", false),
            ],
        )
    };
    let (mut app, updates, _) = app(chart(true, "a")).await;
    updates.capture_events(true);
    app.refresh().await;
    send(
        &mut app,
        [
            key(NamedKey::Tab, ElementState::Pressed),
            key(NamedKey::Space, ElementState::Pressed),
        ],
    )
    .await;
    updates.send(ChartUpdate::new(chart(false, "a")));
    refresh_until(&mut app, |app| {
        app.state().widgets()[1].variable() == Some("a")
    })
    .await;
    assert!(!app.state().kept_keys().tab);
    send(&mut app, [key(NamedKey::Space, ElementState::Released)]).await;
    let events = app.state_mut().take_events();
    let release = events
        .iter()
        .find(|row| row.ty == avenger_chart::events::types::KEY_RELEASE)
        .unwrap();
    assert_eq!(release.focused.as_deref(), Some("toggle"));
    assert_eq!(shown(&app, "a"), WidgetValue::Checked(true));
    assert_eq!(shown(&app, "other"), WidgetValue::Checked(false));

    // Reuse the same id for another variable while Space is down.
    send(&mut app, [key(NamedKey::Space, ElementState::Pressed)]).await;
    updates.send(ChartUpdate::new(chart(false, "b")));
    refresh_until(&mut app, |app| {
        app.state().widgets()[1].variable() == Some("b")
    })
    .await;
    assert!(!app.state().kept_keys().focused);
    send(&mut app, [key(NamedKey::Space, ElementState::Released)]).await;
    assert_eq!(shown(&app, "b"), WidgetValue::Checked(false));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_held_key_cannot_toggle_a_different_mode_after_a_chart_update() {
    let chart = |target: &str| {
        let widget = Widget::mode(ModeWidget::toggle(target)).id("toggle");
        Chart::builder(WidgetNode::new(widget))
            .modes([Mode::new("one"), Mode::new("two")])
            .build()
            .unwrap()
    };
    let (mut app, updates, _) = app(chart("one")).await;
    send(
        &mut app,
        [
            key(NamedKey::Tab, ElementState::Pressed),
            key(NamedKey::Space, ElementState::Pressed),
        ],
    )
    .await;
    assert!(app.state().kept_keys().focused);
    updates.send(ChartUpdate::new(chart("two")));
    refresh_until(&mut app, |app| matches!(&app.state().widgets()[0].spec, WidgetSpec::ModeToggle {mode} if mode == "two")).await;
    send(&mut app, [key(NamedKey::Space, ElementState::Released)]).await;
    assert!(app.state().modes().is_empty());
    assert!(!app.state().kept_keys().focused);
}

fn keypress(key: NamedKey) -> WindowEvent {
    WindowEvent::KeyboardInput(WindowKeyboardInput {
        key: Key::Named(key),
        state: ElementState::Pressed,
        text: (key == NamedKey::Enter).then(|| "\n".into()),
    })
}

fn guess_chart(prefix: bool) -> Chart {
    let field = Widget::text_input(
        TextInputWidget::new(WidgetTarget::variable("guess"))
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
            Widget::text_input(TextInputWidget::new(WidgetTarget::variable("other"))).id("other"),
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
        TextInputWidget::new(WidgetTarget::variable("guess"))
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
    let field =
        Widget::text_input(TextInputWidget::new(WidgetTarget::variable("guess")).submissions("n"));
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
            TextInputWidget::new(WidgetTarget::variable("guess"))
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
            TextInputWidget::new(WidgetTarget::variable("guess"))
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
    let (mut app, updates, changes) = app(seeded_chart("seed")).await;
    assert!(text_at(&scene(&app, false), "seed").is_some());
    assert!(!app.state().kept_keys().focused);
    send(&mut app, [keypress(Tab)]).await;
    assert_eq!(app.copy_text(), "seed");
    send(&mut app, [Paste("draft".into())]).await;
    updates.send(seeded_chart("other"));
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
async fn autofocus_respects_a_focused_checkbox() {
    let make = |open: bool| {
        let mut fields =
            vec![
                Widget::checkbox(CheckboxWidget::new(WidgetTarget::variable("check"))).id("check"),
            ];
        if open {
            fields.push(
                Widget::text_input(
                    TextInputWidget::new(WidgetTarget::variable("guess")).autofocus(true),
                )
                .id("editor"),
            );
        }
        leaves(
            fields,
            vec![
                Variable::new("check", false),
                Variable::new("guess", "select me"),
            ],
        )
    };
    let (mut app, updates, _) = app(make(false)).await;
    app.state_mut().set_host_focused(true);
    send(
        &mut app,
        [keypress(NamedKey::Tab), keypress(NamedKey::Enter)],
    )
    .await;
    updates.send(make(true));
    refresh_until(&mut app, |a| a.state().widgets().len() == 2).await;
    assert!(app.state().kept_keys().focused);
    assert!(!app.state().kept_keys().text_input);
}

#[tokio::test(flavor = "multi_thread")]
async fn autofocus_picks_the_first_new_field_in_tab_order() {
    let (mut app, updates, _) = app(guess_chart(false)).await;
    app.state_mut().set_host_focused(true);
    let field = |name: &str| {
        Widget::text_input(
            TextInputWidget::new(WidgetTarget::variable(name))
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
            vec![Widget::text_input(TextInputWidget::new(WidgetTarget::variable("add"))).id("add")];
        if open {
            fields.insert(
                0,
                Widget::text_input(
                    TextInputWidget::new(WidgetTarget::variable("guess")).autofocus(true),
                )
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
    assert_eq!(keys, [Some("Tab"), Some("Escape"), Some("Escape")]);
}
