//! The events that a chart app captures for the log of its document: a row for each input of
//! the window, with the mark under the pointer and its keys, the facets around its plot, and
//! the position of the pointer through the scales of each layer.

mod support;

use std::{sync::Arc, time::Duration};

use arrow::array::{ArrayRef, Date32Array, Float64Array, RecordBatch, StringArray};
use avenger_app::app::AvengerApp;
use avenger_chart::{
    events::{types, Event},
    prelude::*,
};
use avenger_chart_app::ChartAppState;
use avenger_eventstream::window::{ElementState, Key, NamedKey, WindowEvent, WindowKeyboardInput};

use support::*;

/// The time of the clock of each app of these tests.
const TIME: i64 = 1_700_000_000_000_000;

/// An app of `chart` that captures its events, at the time `TIME`.
async fn capturing(chart: Chart) -> AvengerApp<ChartAppState> {
    let (app, updates, _) = app(chart).await;
    let mut app = app.with_clock(|| TIME);
    updates.capture_events(true);
    app.refresh().await;
    app
}

/// The events of `app` since the last call.
fn events(app: &mut AvengerApp<ChartAppState>) -> Vec<Event> {
    app.state_mut().take_events()
}

fn types_of(events: &[Event]) -> Vec<&str> {
    events.iter().map(|event| event.ty.as_str()).collect()
}

fn texts(values: &[Option<&str>]) -> Vec<Option<String>> {
    (values.iter())
        .map(|value| value.map(String::from))
        .collect()
}

/// The number of the text at `index` of `texts`.
fn number(texts: &[Option<String>], index: usize) -> f64 {
    texts[index].as_ref().unwrap().parse().unwrap()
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

/// The pixel of the row `row` of `cars` in the plot at `plot`.
fn car(app: &AvengerApp<ChartAppState>, plot: usize, cars: &RecordBatch, row: usize) -> [f32; 2] {
    let plot = &app.state().plots()[plot];
    let [x, y] = plot
        .coords
        .pixels([
            &cars.column_by_name("weight").unwrap().slice(row, 1),
            &cars.column_by_name("mpg").unwrap().slice(row, 1),
        ])
        .unwrap();
    [plot.rect[0] + x.value(0), plot.rect[1] + y.value(0)]
}

/// The symbols of `cars` with the `id` `points` and the keys `origin` and `weight`.
fn points(cars: RecordBatch) -> CartesianLayerBuilder {
    CartesianLayer::symbol(cars, SymbolMark::builder().x("weight").y("mpg"))
        .id("points")
        .keys(["origin", "weight"])
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_captures_nothing_until_its_host_asks() {
    let chart = Chart::builder(Plot::cartesian([points(cars())]))
        .build()
        .unwrap();
    let (mut app, updates, _) = app(chart).await;
    let at = center(&app, 0);
    send(&mut app, drag(at, [at[0] + 20.0, at[1]])).await;
    assert!(events(&mut app).is_empty());
    updates.capture_events(true);
    app.refresh().await;
    send(&mut app, [moved(at)]).await;
    assert_eq!(types_of(&events(&mut app)), [types::CURSOR_MOVED]);
    // The capture stops, and the rows that the host has not taken stay.
    send(&mut app, [moved(at)]).await;
    updates.capture_events(false);
    app.refresh().await;
    send(&mut app, [mouse(ElementState::Pressed)]).await;
    assert_eq!(types_of(&events(&mut app)), [types::CURSOR_MOVED]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_on_an_instance_writes_its_mark_its_keys_and_its_position() {
    let cars = cars();
    let chart = Chart::builder(Plot::cartesian([points(cars.clone())]))
        .build()
        .unwrap();
    let mut app = capturing(chart).await;
    let at = car(&app, 0, &cars, 0);
    send(
        &mut app,
        [
            moved(at),
            mouse(ElementState::Pressed),
            mouse(ElementState::Released),
        ],
    )
    .await;
    let rows = events(&mut app);
    // The row of the click comes after the row of its release.
    assert_eq!(
        types_of(&rows),
        [
            types::CURSOR_MOVED,
            types::MOUSE_DOWN,
            types::MOUSE_UP,
            types::CLICK
        ]
    );
    let buttons: Vec<Option<&str>> = rows.iter().map(|row| row.button.as_deref()).collect();
    assert_eq!(buttons, [None, Some("left"), Some("left"), Some("left")]);
    for row in &rows {
        assert_eq!(row.ts, TIME);
        assert_eq!((row.px, row.py), (Some(at[0].into()), Some(at[1].into())));
        assert_eq!(row.mark_id.as_deref(), Some("points"));
        assert_eq!(row.instance, Some(0));
        // The keys in the order of the layer's keys, as Arrow casts them to text.
        assert_eq!(row.key_texts, texts(&[Some("USA"), Some("1800.0")]));
        assert_eq!(row.plot_marks, texts(&[Some("points")]));
        assert!(row.plot_facets.is_empty() && row.facet_texts.is_empty());
        assert!(!row.consumed && row.key.is_none());
        assert!(!(row.shift || row.alt || row.ctrl || row.meta));
        // The position through the scales of the layer is that of the car.
        assert_eq!(row.inverted_texts.len(), 2);
        assert!(
            (number(&row.inverted_texts, 0) - 1800.0).abs() < 2.0,
            "{row:?}"
        );
        let mpg = 48.0 - 1800.0 / 140.0;
        assert!(
            (number(&row.inverted_texts, 1) - mpg).abs() < 0.1,
            "{row:?}"
        );
    }

    // A key has the position of the pointer and its mark, and the modifiers of the time.
    let shift = Key::Named(NamedKey::Shift);
    send(
        &mut app,
        [
            key(shift, ElementState::Pressed),
            key(Key::Character('a'), ElementState::Pressed),
            key(Key::Character('a'), ElementState::Released),
            key(Key::Named(NamedKey::ArrowLeft), ElementState::Pressed),
            key(shift, ElementState::Released),
        ],
    )
    .await;
    let rows = events(&mut app);
    let keys: Vec<(&str, Option<&str>, bool)> = (rows.iter())
        .map(|row| (row.ty.as_str(), row.key.as_deref(), row.shift))
        .collect();
    assert_eq!(
        keys,
        [
            (types::KEY_PRESS, Some("Shift"), true),
            (types::KEY_PRESS, Some("a"), true),
            (types::KEY_RELEASE, Some("a"), true),
            (types::KEY_PRESS, Some("ArrowLeft"), true),
            (types::KEY_RELEASE, Some("Shift"), false),
        ]
    );
    assert!(rows
        .iter()
        .all(|row| row.mark_id.as_deref() == Some("points")));
    assert!(rows.iter().all(|row| row.px == Some(at[0].into())));

    // After the pointer leaves the chart, a key has no position and no mark.
    send(
        &mut app,
        [
            WindowEvent::CursorLeft,
            key(Key::Character('b'), ElementState::Pressed),
        ],
    )
    .await;
    let rows = events(&mut app);
    assert_eq!(types_of(&rows), [types::CURSOR_LEFT, types::KEY_PRESS]);
    for row in &rows {
        assert_eq!((row.px, row.py, row.mark_id.as_deref()), (None, None, None));
        assert!(row.plot_marks.is_empty() && row.inverted_texts.is_empty());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_press_and_a_release_on_two_instances_make_no_click() {
    let cars = cars();
    let chart = Chart::builder(Plot::cartesian([points(cars.clone())]))
        .build()
        .unwrap();
    let mut app = capturing(chart).await;
    let (from, to) = (car(&app, 0, &cars, 0), car(&app, 0, &cars, 5));
    send(
        &mut app,
        [
            moved(from),
            mouse(ElementState::Pressed),
            moved(to),
            mouse(ElementState::Released),
        ],
    )
    .await;
    let rows = events(&mut app);
    assert_eq!(
        types_of(&rows),
        [
            types::CURSOR_MOVED,
            types::MOUSE_DOWN,
            types::CURSOR_MOVED,
            types::MOUSE_UP
        ]
    );
    let instances: Vec<Option<i64>> = rows.iter().map(|row| row.instance).collect();
    assert_eq!(instances, [Some(0), Some(0), Some(5), Some(5)]);
}

/// The moves of the pointer that the host has not taken make one row, the last, and a row of
/// another type between two moves keeps both.
#[tokio::test(flavor = "multi_thread")]
async fn the_moves_between_two_takes_make_one_row() {
    let chart = Chart::builder(Plot::cartesian([points(cars())]))
        .build()
        .unwrap();
    let mut app = capturing(chart).await;
    let [x, y] = center(&app, 0);
    send(&mut app, (0..5).map(|step| moved([x + step as f32, y]))).await;
    let rows = events(&mut app);
    assert_eq!(types_of(&rows), [types::CURSOR_MOVED]);
    assert_eq!(rows[0].px, Some(f64::from(x + 4.0)));

    let pressed = [
        moved([x, y]),
        moved([x + 1.0, y]),
        mouse(ElementState::Pressed),
        moved([x + 2.0, y]),
        moved([x + 3.0, y]),
        mouse(ElementState::Released),
    ];
    send(&mut app, pressed).await;
    let rows = events(&mut app);
    let moves: Vec<(&str, Option<f64>)> =
        (rows.iter()).map(|row| (row.ty.as_str(), row.px)).collect();
    let at = |offset: f32| Some(f64::from(x + offset));
    assert_eq!(
        moves[..4],
        [
            (types::CURSOR_MOVED, at(1.0)),
            (types::MOUSE_DOWN, at(1.0)),
            (types::CURSOR_MOVED, at(3.0)),
            (types::MOUSE_UP, at(3.0)),
        ]
    );
}

/// The cars with a column `size`, `light` under 3,000 and `heavy` from it.
fn sized_cars() -> RecordBatch {
    let cars = cars();
    let weight = cars.column_by_name("weight").unwrap();
    let weight = weight.as_any().downcast_ref::<Float64Array>().unwrap();
    let size = (weight.iter()).map(|weight| match weight.unwrap() < 3000.0 {
        true => "light",
        false => "heavy",
    });
    let size: ArrayRef = Arc::new(StringArray::from_iter_values(size));
    let schema = cars.schema();
    let mut columns: Vec<(&str, ArrayRef)> = vec![("size", size)];
    for (field, column) in schema.fields().iter().zip(cars.columns()) {
        columns.push((field.name(), column.clone()));
    }
    RecordBatch::try_from_iter(columns).unwrap()
}

/// A column of the origins, each a row of the sizes, of symbols with the `id` `points`. The
/// facet of the origins has the `id` `origins` and the facet of the sizes the `id` `sizes`.
fn grid() -> Chart {
    let rows = Node::partitions(
        &sized_cars(),
        "origin",
        PartitionOrder::Ascending,
        |origin| {
            let cells = Node::partitions(&origin, "size", PartitionOrder::Ascending, |cell| {
                Ok(Plot::cartesian([points(cell)]))
            })?;
            Ok(Concat::new(Direction::Row)
                .facet("size")
                .children(cells)
                .id("sizes"))
        },
    )
    .unwrap();
    let column = Concat::new(Direction::Column)
        .facet("origin")
        .children(rows)
        .id("origins");
    Chart::builder(column).build().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_on_a_mark_with_a_role_writes_its_function_and_its_roles() {
    let cars = cars();
    // A plot of the role `boxplot`, whose symbols play `outliers`, overlaid in a plot of its own.
    let boxplot = Plot::cartesian([points(cars.clone()).role("outliers")]).role("boxplot");
    let chart = Chart::builder(Plot::overlay([boxplot])).build().unwrap();
    let mut app = capturing(chart).await;
    let at = car(&app, 0, &cars, 0);
    send(&mut app, [moved(at)]).await;
    let rows = events(&mut app);
    let marks = |rows: &[Event]| -> Vec<(Option<String>, Option<String>, Option<String>)> {
        (rows.iter())
            .map(|row| {
                (
                    row.mark_id.clone(),
                    row.mark_type.clone(),
                    row.mark_role.clone(),
                )
            })
            .collect()
    };
    let some = |text: &str| Some(text.to_string());
    assert_eq!(
        marks(&rows),
        [(
            some("points"),
            some("mark_symbol"),
            some("boxplot.outliers")
        )]
    );
    // Off an instance, the three are NULL.
    let [left, top, ..] = app.state().plots()[0].rect;
    send(&mut app, [moved([left + 1.0, top + 1.0])]).await;
    assert_eq!(marks(&events(&mut app)), [(None, None, None)]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_row_holds_the_facets_around_its_plot_and_their_keys() {
    let mut app = capturing(grid()).await;
    // The plots in tree order: Europe heavy, Europe light, Japan heavy, and so on.
    let plot = 3;
    let [left, top, ..] = app.state().plots()[plot].rect;
    let at = [left + 2.0, top + 2.0];
    send(
        &mut app,
        [
            moved(at),
            mouse(ElementState::Pressed),
            mouse(ElementState::Released),
        ],
    )
    .await;
    let rows = events(&mut app);
    assert_eq!(rows.len(), 4);
    for row in &rows {
        assert_eq!(row.plot_facets, texts(&[Some("origins"), Some("sizes")]));
        assert_eq!(row.facet_texts, texts(&[Some("Japan"), Some("light")]));
        assert_eq!(row.plot_marks, texts(&[Some("points")]));
        assert_eq!((row.mark_id.as_deref(), row.instance), (None, None));
        assert!(row.key_texts.is_empty());
    }
}

/// A drag keeps the plot of its press: a pointer that leaves the plot has the facets of that
/// plot and the position of the plot's nearest edge.
#[tokio::test(flavor = "multi_thread")]
async fn a_drag_over_the_empty_part_of_a_facet_keeps_the_plot_of_its_press() {
    let mut app = capturing(grid()).await;
    let [left, top, width, _] = app.state().plots()[3].rect;
    let [other, ..] = app.state().plots()[2].rect;
    assert!(
        other + 20.0 < left,
        "the heavy cars of Japan are at the left"
    );
    let from = [left + width - 2.0, top + 2.0];
    let inside = [left + 2.0, top + 2.0];
    let outside = [other + 10.0, top + 2.0];
    send(
        &mut app,
        [
            moved(from),
            mouse(ElementState::Pressed),
            moved(inside),
            mouse(ElementState::Released),
        ],
    )
    .await;
    let edge = number(&events(&mut app)[2].inverted_texts, 0);
    std::thread::sleep(Duration::from_millis(600));
    send(
        &mut app,
        [
            moved(from),
            mouse(ElementState::Pressed),
            moved(outside),
            mouse(ElementState::Released),
            moved(outside),
        ],
    )
    .await;
    let rows = events(&mut app);
    assert_eq!(
        types_of(&rows),
        [
            types::CURSOR_MOVED,
            types::MOUSE_DOWN,
            types::CURSOR_MOVED,
            types::MOUSE_UP,
            types::CLICK,
            types::CURSOR_MOVED
        ]
    );
    for row in &rows[..5] {
        assert_eq!(row.facet_texts, texts(&[Some("Japan"), Some("light")]));
    }
    // The pointer is in the plot of the heavy cars, and the row has the left edge of the plot
    // of the press, 2 pixels to the left of the position inside it.
    assert_eq!(rows[2].px, Some(f64::from(outside[0])));
    let at_edge = number(&rows[2].inverted_texts, 0);
    assert!(at_edge < edge, "{at_edge} and {edge}");
    let per_pixel = (number(&rows[0].inverted_texts, 0) - edge) / f64::from(width - 4.0);
    assert!((edge - at_edge - 2.0 * per_pixel).abs() < per_pixel / 2.0);
    // After the release, the plot under the pointer is the plot of the row.
    assert_eq!(rows[5].facet_texts, texts(&[Some("Japan"), Some("heavy")]));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_row_holds_the_position_through_the_scales_of_each_layer() {
    // The second layer has a `y` of its own, and no `id`.
    let symbols = points(cars());
    let weights = CartesianLayer::symbol(cars(), SymbolMark::builder().x("weight").y("weight"));
    let plot =
        Plot::cartesian([symbols, weights]).resolve(Resolve::builder().y(Sharing::Independent));
    let mut app = capturing(Chart::builder(plot).build().unwrap()).await;
    let at = center(&app, 0);
    send(&mut app, [moved(at)]).await;
    let rows = events(&mut app);
    let row = &rows[0];
    assert_eq!(row.plot_marks, texts(&[Some("points"), None]));
    // Two texts for each layer, in the order of the layers.
    assert_eq!(row.inverted_texts.len(), 4);
    let x = number(&row.inverted_texts, 0);
    assert_eq!(number(&row.inverted_texts, 2), x);
    let (mpg, weight) = (
        number(&row.inverted_texts, 1),
        number(&row.inverted_texts, 3),
    );
    assert!((10.0..50.0).contains(&mpg), "{mpg}");
    assert!((1500.0..5000.0).contains(&weight), "{weight}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_position_on_a_band_is_its_category_and_on_a_time_scale_a_timestamp() {
    // Three bars, one for each origin, over the days of January 2024.
    let origins: ArrayRef = Arc::new(StringArray::from(vec!["USA", "Europe", "Japan"]));
    let days: ArrayRef = Arc::new(Date32Array::from(vec![19723, 19733, 19743]));
    let table = RecordBatch::try_from_iter([("origin", origins), ("day", days)]).unwrap();
    let bars =
        CartesianLayer::bar(table.clone(), BarMark::builder().x("origin").y("day")).id("bars");
    let mut app = capturing(Chart::builder(Plot::cartesian([bars])).build().unwrap()).await;
    let plot = app.state().plots()[0].clone();
    let [left, top, _, height] = plot.rect;
    let band = |row: usize| {
        let [x, _] = plot
            .coords
            .pixels([
                &table.column(0).slice(row, 1),
                &table.column(1).slice(row, 1),
            ])
            .unwrap();
        left + x.value(0)
    };
    assert!(height > 200.0);
    let y = top + 100.0;
    send(&mut app, [moved([band(1), y])]).await;
    let row = &events(&mut app)[0];
    assert_eq!(row.inverted_texts[0].as_deref(), Some("Europe"));
    // The time of a domain of dates is a timestamp of UTC, which holds the time of day.
    let time = row.inverted_texts[1].as_deref().unwrap();
    assert!(
        time.starts_with("2024-01-1") && time.ends_with('Z'),
        "{time}"
    );
    assert!(!time.contains("T00:00:00"), "{time}");

    // Between two bands, the position has no category, and its text holds the place.
    let mut bands = [band(0), band(1), band(2)];
    bands.sort_by(f32::total_cmp);
    // A band starts at the pixel of its category, and the padding is before it.
    let between = bands[1] - 1.0;
    send(&mut app, [moved([between, y])]).await;
    let row = &events(&mut app)[0];
    assert_eq!(row.inverted_texts.len(), 2);
    assert_eq!(row.inverted_texts[0], None);
    assert!(row.inverted_texts[1].is_some());
}

/// A scatter plot of the cars with a navigation in the mode `pan` and a box in the mode `box`.
fn tools() -> Chart {
    let tools = vec![
        ToolBuilder::from(Navigate::builder().modes(["pan"])),
        ToolBuilder::from(Select::interval("brush", IntervalSelect::builder()).modes(["box"])),
    ];
    Chart::builder(Plot::cartesian([points(cars())]).id("plot").tools(tools))
        .selections([Selection::new("brush", SelectionResolution::Union)])
        .modes([
            Mode::new("pan").group("drag"),
            Mode::new("box").group("drag"),
        ])
        .build()
        .unwrap()
}

/// The rows of a pan and of a zoom have `consumed` false, since a navigation handles their
/// inputs and consumes none. The rows of the drag of a box have `consumed` true.
#[tokio::test(flavor = "multi_thread")]
async fn a_row_tells_whether_a_tool_consumed_its_input() {
    let (app, updates, _) = app(tools()).await;
    let mut app = app.with_clock(|| TIME);
    updates.capture_events(true);
    app.refresh().await;
    let [x, y, width, height] = app.state().plots()[0].rect;
    let (from, to) = (
        [x + width * 0.25, y + height * 0.25],
        [x + width * 0.6, y + height * 0.75],
    );
    let fitted = domains(&app, 0);
    send(&mut app, drag(from, to)).await;
    send(&mut app, [wheel(2.0)]).await;
    assert_ne!(domains(&app, 0), fitted);
    let rows = events(&mut app);
    let consumed: Vec<(&str, bool)> = (rows.iter())
        .map(|row| (row.ty.as_str(), row.consumed))
        .collect();
    assert_eq!(
        consumed,
        [
            (types::CURSOR_MOVED, false),
            (types::MOUSE_DOWN, false),
            (types::CURSOR_MOVED, false),
            (types::MOUSE_UP, false),
            (types::CLICK, false),
            (types::MOUSE_WHEEL, false),
        ]
    );

    std::thread::sleep(Duration::from_millis(600));
    updates.set_mode("box", true);
    app.refresh().await;
    send(&mut app, drag(from, to)).await;
    assert_eq!(
        app.state().evaluator().selections()["brush"].clauses.len(),
        1
    );
    let rows = events(&mut app);
    let consumed: Vec<(&str, bool)> = (rows.iter())
        .map(|row| (row.ty.as_str(), row.consumed))
        .collect();
    assert_eq!(
        consumed,
        [
            (types::CURSOR_MOVED, false),
            (types::MOUSE_DOWN, true),
            (types::CURSOR_MOVED, true),
            (types::MOUSE_UP, true),
            (types::CLICK, true),
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn two_quick_clicks_write_two_clicks_and_a_double_click() {
    let cars = cars();
    let chart = Chart::builder(Plot::cartesian([points(cars.clone())]))
        .build()
        .unwrap();
    let mut app = capturing(chart).await;
    let at = car(&app, 0, &cars, 0);
    let press = [mouse(ElementState::Pressed), mouse(ElementState::Released)];
    send(&mut app, [moved(at)]).await;
    send(&mut app, press.clone().into_iter().chain(press)).await;
    let rows = events(&mut app);
    let types: Vec<&str> = (rows.iter())
        .map(|row| row.ty.as_str())
        .filter(|ty| *ty != types::CURSOR_MOVED)
        .collect();
    assert_eq!(
        types,
        [
            types::MOUSE_DOWN,
            types::MOUSE_UP,
            types::CLICK,
            types::MOUSE_DOWN,
            types::MOUSE_UP,
            types::CLICK,
            types::DOUBLE_CLICK,
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_passes_through_a_mark_that_is_not_interactive_to_the_mark_under_it() {
    let cars = cars();
    let symbol = |id: &str| {
        CartesianLayer::symbol(
            cars.slice(0, 1),
            SymbolMark::builder()
                .x(Encoding::direct_value(0.5))
                .y(Encoding::direct_value(0.5))
                .size(Encoding::direct_value(2000.0)),
        )
        .id(id)
    };
    let label = symbol("label");
    for (interactive, hit) in [(true, "label"), (false, "button")] {
        let chart = Chart::builder(Plot::cartesian([
            symbol("button"),
            label.clone().interactive(interactive),
        ]))
        .build()
        .unwrap();
        let mut app = capturing(chart).await;
        let at = center(&app, 0);
        send(
            &mut app,
            [
                moved(at),
                mouse(ElementState::Pressed),
                mouse(ElementState::Released),
            ],
        )
        .await;
        let rows = events(&mut app);
        let marks: Vec<Option<&str>> = rows.iter().map(|row| row.mark_id.as_deref()).collect();
        assert_eq!(marks, [Some(hit); 4], "interactive {interactive}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_passes_through_non_interactive_text_to_the_mark_under_it() {
    let cars = cars();
    let button = CartesianLayer::symbol(
        cars.slice(0, 1),
        SymbolMark::builder()
            .x(Encoding::direct_value(0.5))
            .y(Encoding::direct_value(0.5))
            .size(Encoding::direct_value(2000.0)),
    )
    .id("button");
    let label = CartesianLayer::text(
        cars.slice(0, 1),
        TextMark::new(Encoding::direct_value("OK"))
            .x(Encoding::direct_value(0.5))
            .y(Encoding::direct_value(0.5)),
    )
    .id("label");
    for (interactive, hit) in [(true, "label"), (false, "button")] {
        let chart = Chart::builder(Plot::cartesian([
            button.clone(),
            label.clone().interactive(interactive),
        ]))
        .build()
        .unwrap();
        let mut app = capturing(chart).await;
        let at = center(&app, 0);
        send(
            &mut app,
            [
                moved(at),
                mouse(ElementState::Pressed),
                mouse(ElementState::Released),
            ],
        )
        .await;
        let rows = events(&mut app);
        let marks: Vec<Option<&str>> = rows.iter().map(|row| row.mark_id.as_deref()).collect();
        assert_eq!(marks, [Some(hit); 4], "interactive {interactive}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_on_a_mark_at_a_direct_position_writes_its_mark() {
    let cars = cars();
    let edge = CartesianLayer::symbol(
        cars.slice(0, 1),
        SymbolMark::builder()
            .x(Encoding::direct_value(0.0))
            .y(Encoding::direct_value(0.5))
            .size(Encoding::direct_value(2000.0)),
    )
    .id("edge");
    let chart = Chart::builder(Plot::cartesian([points(cars.clone()), edge]))
        .build()
        .unwrap();
    let mut app = capturing(chart).await;
    let [left, top, _, height] = app.state().plots()[0].rect;
    let y = top + height / 2.0;
    for x in [left + 6.0, left - 6.0] {
        send(
            &mut app,
            [
                moved([x, y]),
                mouse(ElementState::Pressed),
                mouse(ElementState::Released),
            ],
        )
        .await;
        let rows = events(&mut app);
        let marks: Vec<Option<&str>> = rows.iter().map(|row| row.mark_id.as_deref()).collect();
        assert_eq!(marks, [Some("edge"); 4], "at {x}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_on_a_mark_of_a_component_writes_its_qualified_id() {
    let cars = cars();
    let chart = Chart::builder(Plot::cartesian([points(cars.clone())]))
        .build()
        .unwrap()
        .with_scope("one", avenger_chart::proto::ScopeKind::Component);
    let mut app = capturing(chart).await;
    let at = car(&app, 0, &cars, 0);
    send(
        &mut app,
        [
            moved(at),
            mouse(ElementState::Pressed),
            mouse(ElementState::Released),
        ],
    )
    .await;
    let rows = events(&mut app);
    assert_eq!(rows.len(), 4);
    for row in &rows {
        assert_eq!(row.mark_id.as_deref(), Some("one.points"));
        assert_eq!(row.plot_marks, texts(&[Some("one.points")]));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_row_holds_the_position_through_the_scales_of_a_mark_without_rows() {
    let cars = cars();
    let empty =
        CartesianLayer::symbol(cars.slice(0, 0), SymbolMark::builder().x("weight").y("mpg"))
            .id("empty");
    let chart = Chart::builder(Plot::cartesian([points(cars.clone()), empty]))
        .build()
        .unwrap();
    let mut app = capturing(chart).await;
    let at = center(&app, 0);
    send(&mut app, [moved(at)]).await;
    let rows = events(&mut app);
    let row = &rows[0];
    assert_eq!(row.plot_marks, texts(&[Some("points"), Some("empty")]));
    assert_eq!(row.inverted_texts.len(), 4);
    assert_eq!(
        number(&row.inverted_texts, 2),
        number(&row.inverted_texts, 0)
    );
    assert_eq!(
        number(&row.inverted_texts, 3),
        number(&row.inverted_texts, 1)
    );
}

/// A drag that starts on a mark of a guide keeps the guide: its rows hold the guide's marks and
/// the position through the guide's scales, at the edge of the guide where the pointer leaves it.
#[tokio::test(flavor = "multi_thread")]
async fn a_drag_from_a_mark_of_a_guide_keeps_the_guide() {
    for in_layout in [false, true] {
        for floating in [false, true] {
            drag_guide(in_layout, floating).await;
        }
    }
}

async fn drag_guide(in_layout: bool, floating: bool) {
    use avenger_chart::proto::{Layout, ScopeKind, TextBox};
    let knobs = RecordBatch::try_from_iter([
        (
            "v",
            Arc::new(Float64Array::from(vec![2.0, 10.0])) as ArrayRef,
        ),
        (
            "y",
            Arc::new(Float64Array::from(vec![0.0, 0.0])) as ArrayRef,
        ),
    ])
    .unwrap();
    let slider = Plot::cartesian([CartesianLayer::symbol(
        knobs.clone(),
        SymbolMark::builder().x("v").y("y"),
    )
    .id("knob")]);
    let (guide, mark) = if in_layout {
        let row = Layout::builder().padding(4.).children([
            NodeBuilder::from(TextBox::new("Start")),
            slider.width(120.).height(32.).into(),
            TextBox::new("End").into(),
        ]);
        (
            Chart::builder(row)
                .build()
                .unwrap()
                .with_scope("player", ScopeKind::Component),
            "player.knob",
        )
    } else {
        (Chart::builder(slider).build().unwrap(), "knob")
    };
    let mut guide = guide.as_guide(avenger_chart::proto::Side::Bottom).unwrap();
    if floating {
        guide = guide
            .with_control_item(avenger_chart::proto::LayoutItem {
                position: "absolute".into(),
                position_area: "center".into(),
                width: Some(230.),
                height: Some(50.),
                ..Default::default()
            })
            .unwrap();
    }
    let chart = Chart::builder(Plot::overlay([
        NodeBuilder::from(
            Plot::cartesian([points(cars())])
                .id("host")
                .tools([Select::interval("brush", IntervalSelect::builder())]),
        ),
        NodeBuilder::from(guide),
    ]))
    .selections([Selection::new("brush", SelectionResolution::Union)])
    .build()
    .unwrap();
    let mut app = capturing(chart).await;
    let plots = app.state().plots();
    assert_eq!(plots.len(), 2);
    let [host_left, host_top, host_width, host_height] = plots[0].rect;
    let [left, top, width, height] = plots[1].rect;
    if floating {
        assert!(top >= host_top && top + height <= host_top + host_height);
        assert!(plots[1].clip.is_some());
    } else {
        assert!(
            top >= host_top + host_height,
            "{top} under {host_top} + {host_height}"
        );
        if in_layout {
            assert!(left > host_left && left + width < host_left + host_width);
        } else {
            assert_eq!((left, width), (host_left, host_width));
        }
    }
    let [x, y] = plots[1]
        .coords
        .pixels([&knobs.column(0).slice(0, 1), &knobs.column(1).slice(0, 1)])
        .unwrap();
    let knob = [left + x.value(0), top + y.value(0)];
    // Past the right end of the guide, and up in the plot.
    let past = [left + width + 30.0, host_top + 10.0];
    send(
        &mut app,
        [
            moved(knob),
            mouse(ElementState::Pressed),
            moved(past),
            mouse(ElementState::Released),
        ],
    )
    .await;
    let rows = events(&mut app);
    assert_eq!(
        types_of(&rows[..4]),
        [
            types::CURSOR_MOVED,
            types::MOUSE_DOWN,
            types::CURSOR_MOVED,
            types::MOUSE_UP
        ]
    );
    assert!(app.state().evaluator().selections()["brush"]
        .clauses
        .is_empty());
    assert_eq!(rows[1].mark_id.as_deref(), Some(mark));
    for row in &rows[1..4] {
        assert_eq!(row.plot_marks, texts(&[Some(mark)]));
    }
    // The pointer is over the plot, and the row has the right edge of the guide, at the end of
    // its scale of `x`, past the knob at 10.
    assert_eq!(rows[2].px, Some(f64::from(past[0])));
    assert_eq!(rows[2].mark_id, None);
    let end = number(&rows[2].inverted_texts, 0);
    assert!(end >= 10.0, "{end}");
    let right = plots_x_end(&app, height);
    assert!((end - right).abs() < 1e-6, "{end} and {right}");
}

/// The value of the guide's scale of `x` at its right edge, in the middle of its height.
fn plots_x_end(app: &AvengerApp<ChartAppState>, height: f32) -> f64 {
    let guide = &app.state().plots()[1];
    let position = guide.layers.first().and_then(|layer| {
        let projection = layer.coords.projection();
        let position = projection.position([guide.rect[2], height / 2.0])?;
        let datum = layer.coords.datum(0, position[0])?;
        Some(datum.as_any().downcast_ref::<Float64Array>()?.value(0))
    });
    position.expect("a number at the right edge")
}

/// The numbers of the domain of the dimension `dimension` of the layer at `layer` in `row`.
fn domain_of(row: &Event, layer: usize, dimension: usize) -> Vec<f64> {
    let texts = row.domain_texts[layer * 2 + dimension].as_ref().unwrap();
    (texts.iter())
        .map(|text| text.as_ref().unwrap().parse().unwrap())
        .collect()
}

/// A row holds the domains of the scales of the positions of each layer of its plot, which a
/// zoom of the navigation changes: the row of the wheel holds the domains before it.
#[tokio::test(flavor = "multi_thread")]
async fn a_row_holds_the_domains_of_the_scales_of_each_layer_that_a_zoom_changes() {
    let chart = Chart::builder(Plot::cartesian([points(cars())]).tools(navigate()))
        .build()
        .unwrap();
    let mut app = capturing(chart).await;
    let fitted = domains(&app, 0);
    let at = center(&app, 0);
    send(&mut app, [moved(at), wheel(5.0)]).await;
    let zoomed = domains(&app, 0);
    let span = |(lo, hi): (f64, f64)| hi - lo;
    assert!((span(fitted[0]) / span(zoomed[0]) - 1.2_f64.powi(2)).abs() < 1e-6);
    // The layer's own scales follow the zoom, as the plot's do.
    let layer = &app.state().plots()[0].layers[0];
    let x = layer
        .coords
        .scale(0)
        .unwrap()
        .numeric_interval_domain()
        .unwrap();
    assert_eq!(x, zoomed[0]);
    send(&mut app, [moved([at[0] + 1.0, at[1]])]).await;
    let rows = events(&mut app);
    assert_eq!(
        types_of(&rows),
        [types::CURSOR_MOVED, types::MOUSE_WHEEL, types::CURSOR_MOVED]
    );
    for row in &rows {
        assert_eq!(row.domain_marks, texts(&[Some("points")]));
        assert_eq!(row.domain_texts.len(), 2);
    }
    assert_eq!(rows[1].wheel_y, Some(5.0));
    assert_eq!(domain_of(&rows[1], 0, 0), [fitted[0].0, fitted[0].1]);
    assert_eq!(domain_of(&rows[2], 0, 0), [zoomed[0].0, zoomed[0].1]);
    assert_eq!(domain_of(&rows[2], 0, 1), [zoomed[1].0, zoomed[1].1]);
}

#[tokio::test(flavor = "multi_thread")]
async fn wheel_travel_sums_until_a_move_take_or_modifier_change() {
    use avenger_eventstream::window::{MouseScrollDelta, WindowMouseWheel};
    let chart = Chart::builder(Plot::cartesian([points(cars())]))
        .build()
        .unwrap();
    let mut app = capturing(chart).await;
    let at = center(&app, 0);
    let pixels = |x, y| {
        WindowEvent::MouseWheel(WindowMouseWheel {
            delta: MouseScrollDelta::PixelDelta(x, y),
        })
    };
    send(
        &mut app,
        [
            moved(at),
            wheel(3.5),
            pixels(-50.0, -25.0),
            wheel(1.0),
            moved([-1.0, -1.0]),
            wheel(-1.0),
            pixels(0.0, 100.0),
        ],
    )
    .await;
    let rows = events(&mut app);
    assert_eq!(
        types_of(&rows),
        [
            types::CURSOR_MOVED,
            types::MOUSE_WHEEL,
            types::CURSOR_MOVED,
            types::MOUSE_WHEEL
        ]
    );
    let amounts = |row: &Event| (row.wheel_x, row.wheel_y);
    assert_eq!(amounts(&rows[0]), (None, None));
    assert_eq!(amounts(&rows[1]), (Some(-0.5), Some(4.25)));
    assert_eq!(amounts(&rows[3]), (Some(0.0), Some(0.0)));
    assert!(rows[3].plot_marks.is_empty());
    send(&mut app, [pixels(25.0, -75.0)]).await;
    app.set_modifiers(avenger_eventstream::scene::ModifiersState {
        shift: true,
        ..Default::default()
    });
    send(&mut app, [wheel(1.0)]).await;
    let next = events(&mut app);
    assert_eq!(types_of(&next), [types::MOUSE_WHEEL, types::MOUSE_WHEEL]);
    assert_eq!(amounts(&next[0]), (Some(0.25), Some(-0.75)));
    assert!(next[1].shift);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_removed_press_plot_cannot_transfer_the_drag_to_a_survivor() {
    let (mut app, updates, _) = app(grid()).await;
    updates.capture_events(true);
    app.refresh().await;
    let from = center(&app, 3);
    send(&mut app, [moved(from), mouse(ElementState::Pressed)]).await;
    let down = events(&mut app).pop().unwrap();
    assert!(down.panel.is_some());
    // Replace the faceted plots with a single plot that reuses the mark id.
    let cars = cars();
    let replacement = Chart::builder(Plot::cartesian([points(cars.clone())]))
        .build()
        .unwrap();
    updates.send(replacement);
    refresh_until(&mut app, |a| a.state().plots().len() == 1).await;
    let target = car(&app, 0, &cars, 0);
    send(
        &mut app,
        [moved(target), mouse(ElementState::Released), moved(target)],
    )
    .await;
    let rows = events(&mut app);
    let (hover, drag) = rows.split_last().unwrap();
    assert!(drag.iter().any(|r| r.ty == types::MOUSE_UP));
    assert!(
        drag.iter()
            .all(|r| r.panel.is_none() && r.mark_id.is_none() && r.inverted_texts.is_empty()),
        "{drag:?}"
    );
    assert_eq!(hover.mark_id.as_deref(), Some("points"));
}

#[tokio::test(flavor = "multi_thread")]
async fn two_gestures_in_one_delivery_keep_each_release_and_click_with_its_press() {
    let mut app = capturing(grid()).await;
    let a = center(&app, 2);
    let b = center(&app, 3);
    send(
        &mut app,
        [a, b].into_iter().flat_map(|at| {
            [
                moved(at),
                mouse(ElementState::Pressed),
                mouse(ElementState::Released),
            ]
        }),
    )
    .await;
    let rows = events(&mut app);
    assert_eq!(
        types_of(&rows),
        [
            types::CURSOR_MOVED,
            types::MOUSE_DOWN,
            types::MOUSE_UP,
            types::CLICK
        ]
        .repeat(2)
    );
    assert_ne!(rows[0].panel, rows[4].panel);
    for gesture in rows.chunks_exact(4) {
        assert!(gesture.iter().all(|r| r.panel == gesture[0].panel));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn canvas_press_uses_the_fitted_frame_and_a_held_drag_clamps_to_it() {
    let dots = CanvasLayer::symbol(
        cars().slice(0, 1),
        SymbolMark::builder()
            .x(Encoding::direct_value(50.))
            .y(Encoding::direct_value(50.))
            .size(100.)
            .filled(true),
    )
    .id("ball")
    .keys(["origin"]);
    let chart = Chart::builder(Plot::canvas(
        CanvasPlot::new([dots]).options(Canvas::builder().view_box([100., 100.])),
    ))
    .build()
    .unwrap();
    let mut app = capturing(chart).await;
    let resize =
        |size| WindowEvent::WindowResize(avenger_eventstream::window::WindowResizeEvent { size });
    send(&mut app, [resize([610., 310.])]).await;
    let [x, y, w, h] = app.state().plots()[0].rect;
    assert_eq!([w, h], [600., 300.]);
    let center = [x + 300., y + 150.];
    let gutter = [x + 50., y + 150.];
    send(&mut app, drag(center, gutter)).await;
    let rows = events(&mut app);
    let press = &rows[1];
    assert_eq!(press.mark_id.as_deref(), Some("ball"));
    assert_eq!(press.mark_type.as_deref(), Some("mark_canvas_symbol"));
    assert_eq!(press.key_texts.len(), 1);
    assert_eq!(number(&press.inverted_texts, 0), 50.);
    assert_eq!(number(&press.inverted_texts, 1), 50.);
    let release = rows.iter().find(|row| row.ty == types::MOUSE_UP).unwrap();
    assert_eq!(number(&release.inverted_texts, 0), 0.);
    send(
        &mut app,
        [
            moved(gutter),
            mouse(ElementState::Pressed),
            moved(center),
            moved(gutter),
            mouse(ElementState::Released),
        ],
    )
    .await;
    let rows = events(&mut app);
    let press = rows.iter().find(|row| row.ty == types::MOUSE_DOWN).unwrap();
    assert!(press.plot_marks.is_empty());
    let release = rows.iter().find(|row| row.ty == types::MOUSE_UP).unwrap();
    assert!(release.inverted_texts.is_empty());

    send(
        &mut app,
        [
            moved(center),
            mouse(ElementState::Pressed),
            resize([10., 310.]),
        ],
    )
    .await;
    assert!(app.state().plots()[0].input_bounds().is_none());
    send(
        &mut app,
        [
            resize([610., 310.]),
            moved(gutter),
            mouse(ElementState::Released),
        ],
    )
    .await;
    let rows = events(&mut app);
    let release = rows.iter().find(|row| row.ty == types::MOUSE_UP).unwrap();
    assert!(release.inverted_texts.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn layout_hits_include_padding_and_gaps_but_skip_space_between_items() {
    use avenger_chart::proto::{Layout, PartitionValue, TextBox};
    let item = |key: i64| {
        Layout::builder()
            .gap(6.)
            .id("choice")
            .interactive(true)
            .padding(4.)
            .keys(["id"])
            .key_values([PartitionValue::new("id", key)])
            .children([
                TextBox::new("").min_width(14.),
                TextBox::new("A").min_width(40.),
            ])
    };
    let chart = Chart::builder(
        Layout::builder()
            .gap(6.)
            .align_items(avenger_chart::proto::CrossAlignment::Start)
            .children([item(9), item(3)]),
    )
    .padding_left(0.)
    .padding_right(0.)
    .padding_top(0.)
    .build()
    .unwrap();
    check_layout_hits(chart.clone(), false).await;
    let view = chart
        .with_scope("picker", avenger_chart::proto::ScopeKind::Component)
        .as_guide(avenger_chart::proto::Side::Bottom)
        .unwrap();
    let host = Plot::cartesian(CartesianPlot::new([points(cars())]).no_guides());
    check_layout_hits(Chart::builder(host.overlay([view])).build().unwrap(), true).await;
}

async fn check_layout_hits(chart: Chart, hosted: bool) {
    let mut app = capturing(chart).await;
    let (left, top, id) = if hosted {
        let [x, y, _, height] = app.state().plots()[0].rect;
        (x, y + height + 12., "picker.choice")
    } else {
        (0., 0., "choice")
    };
    for (x, want) in [
        (1., Some("9")),
        (20., Some("9")),
        (40., Some("9")),
        (67., Some("9")),
        (70., None),
        (75., Some("3")),
    ] {
        send(
            &mut app,
            [
                moved([left + x, top + 5.]),
                mouse(ElementState::Pressed),
                mouse(ElementState::Released),
            ],
        )
        .await;
        let rows = events(&mut app);
        let click = rows
            .iter()
            .find(|e| e.ty == types::CLICK)
            .unwrap_or_else(|| panic!("missing click at {x}: {rows:?}"));
        assert_eq!(click.mark_id.as_deref(), want.map(|_| id), "{x}");
        if let Some(key) = want {
            assert_eq!(click.key_texts, texts(&[Some(key)]));
            assert_eq!(click.mark_type.as_deref(), Some("layout"));
            assert!(click.instance.is_none() && click.inverted_texts.is_empty());
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn layout_capture_follows_the_pressed_key_and_only_clicks_the_same_item() {
    use avenger_chart::proto::{CrossAlignment, Layout, PartitionValue, TextBox};
    let chart = |keys: [i64; 2]| {
        Chart::builder(
            Layout::builder()
                .gap(6.)
                .align_items(CrossAlignment::Start)
                .children(keys.map(|key| {
                    Layout::builder()
                        .gap(6.)
                        .id("pick")
                        .interactive(true)
                        .keys(["id"])
                        .key_values([PartitionValue::new("id", key)])
                        .padding(5.)
                        .children([TextBox::new("X").min_width(40.)])
                })),
        )
        .build()
        .unwrap()
    };
    let (mut app, updates, _) = app(chart([1, 2])).await;
    updates.capture_events(true);
    updates.send(avenger_chart_app::ChartUpdate::styles(cascade_with(
        "layout#pick:active { background: red; }",
    )));
    app.refresh().await;
    for (next, want) in [([2, 1], Some("1")), ([3, 4], None)] {
        send(&mut app, [moved([10., 10.]), mouse(ElementState::Pressed)]).await;
        let next = chart(next);
        updates.send(next.clone());
        refresh_until(&mut app, |app| app.state().chart() == &next).await;
        let active = app
            .scene(avenger_chart_app::CHART_SCENE)
            .unwrap()
            .marks
            .iter()
            .find_map(|mark| match mark {
                avenger_scenegraph::marks::mark::SceneMark::Rect(r)
                    if r.fill.first()
                        == Some(&avenger_color::ColorOrGradient::Color([1., 0., 0., 1.])) =>
                {
                    Some(r.name.as_str())
                }
                _ => None,
            });
        assert_eq!(active.is_some(), want.is_some());
        if let Some(name) = active {
            assert!(name.contains("children[1]"), "{name}");
        }
        send(&mut app, [mouse(ElementState::Released)]).await;
        let rows = events(&mut app);
        let up = rows.iter().find(|row| row.ty == types::MOUSE_UP).unwrap();
        assert_eq!(
            up.key_texts.first().and_then(Option::as_deref),
            want,
            "{rows:?}"
        );
        assert!(rows.iter().all(|r| r.ty != types::CLICK), "{rows:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn invalid_grid_clears_pointer_targets_and_recovers_on_resize() {
    use avenger_chart::proto::{Layout, LayoutItem};
    use avenger_chart_app::{ChartApp, ChartUpdates};
    let tile = Node::layout(Layout::builder().id("tile").interactive(true).padding(10.))
        .item(LayoutItem::builder().column_span(2));
    let chart = Chart::builder(Layout::builder().classes(["grid"]).children([tile]))
        .build()
        .unwrap();
    let updates = ChartUpdates::new();
    let css = ".grid { display:grid; grid-template-columns:1fr 1fr }
             @container (width < 600px) { .grid { grid-template-columns:1fr } }";
    let mut app = ChartApp::new(chart, cascade_with(css), engine())
        .size([600., 100.])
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
            size: [width, 100.],
        })
    };
    send(&mut app, [moved([40., 40.]), mouse(ElementState::Pressed)]).await;
    assert!(events(&mut app)
        .iter()
        .any(|e| e.mark_id.as_deref() == Some("tile")));
    send(
        &mut app,
        [
            resize(599.),
            moved([50., 40.]),
            mouse(ElementState::Released),
        ],
    )
    .await;
    assert!(!app.state().warnings().is_empty());
    assert!(events(&mut app).iter().all(|e| e.mark_id.is_none()));
    send(
        &mut app,
        [
            resize(600.),
            moved([60., 40.]),
            mouse(ElementState::Pressed),
            mouse(ElementState::Released),
        ],
    )
    .await;
    assert!(app.state().warnings().is_empty());
    assert!(events(&mut app)
        .iter()
        .any(|e| e.ty == types::CLICK && e.mark_id.as_deref() == Some("tile")));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_absolute_button_blocks_new_brushes_and_navigation_but_not_a_base_drag() {
    use avenger_chart::proto::{Layout, LayoutItem, TextBox};
    let button = Layout::builder()
        .interactive(true)
        .id("button")
        .padding(8.)
        .children([TextBox::new("Action")]);
    let chart = Chart::builder(
        Layout::builder().children([
            NodeBuilder::from(tools()).item(LayoutItem::builder().flex_grow(1.)),
            NodeBuilder::from(button).item(
                LayoutItem::builder()
                    .position("absolute")
                    .position_area("center"),
            ),
        ]),
    )
    .build()
    .unwrap();
    let (mut app, updates, _) = app(chart).await;
    updates.capture_events(true);
    app.refresh().await;
    let at = center(&app, 0);
    let away = [at[0] + 90., at[1] + 70.];
    let fitted = domains(&app, 0);
    send(&mut app, [moved(at), wheel(3.)]).await;
    send(&mut app, drag(at, away)).await;
    assert_eq!(domains(&app, 0), fitted);
    updates.set_mode("box", true);
    app.refresh().await;
    send(
        &mut app,
        [
            moved(at),
            mouse(ElementState::Pressed),
            mouse(ElementState::Released),
        ],
    )
    .await;
    assert!(events(&mut app)
        .iter()
        .any(|row| row.ty == types::CLICK && row.mark_id.as_deref() == Some("button")));
    assert!(app.state().evaluator().selections()["brush"]
        .clauses
        .is_empty());
    send(&mut app, drag(away, at)).await;
    assert_eq!(
        app.state().evaluator().selections()["brush"].clauses.len(),
        1
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn positioned_content_passes_through_decoration_and_keeps_a_base_drag() {
    use avenger_chart::proto::{Layout, LayoutItem, TextBox};
    let canvas = |id: &str, interactive| {
        Plot::canvas([CanvasLayer::rect(
            cars().slice(0, 1),
            CanvasRectMark::builder()
                .x(Encoding::direct_value(20.))
                .y(Encoding::direct_value(0.))
                .width(300.)
                .height(200.),
        )
        .id(id)
        .interactive(interactive)])
        .id(format!("{id}_plot"))
    };
    let button = Layout::builder()
        .id("button")
        .interactive(true)
        .padding(4.)
        .children([TextBox::new("Click").min_width(60.)]);
    let chart = Chart::builder(
        Layout::builder().children([
            NodeBuilder::from(button).item(
                LayoutItem::builder()
                    .position("absolute")
                    .left("10px")
                    .top("10px"),
            ),
            NodeBuilder::from(canvas("game", true)).item(LayoutItem::builder().flex_grow(1.)),
            NodeBuilder::from(canvas("paint", false)).item(
                LayoutItem::builder()
                    .position("absolute")
                    .left("0")
                    .top("0")
                    .bottom("0")
                    .right("0"),
            ),
        ]),
    )
    .padding_left(0.)
    .padding_right(0.)
    .padding_top(0.)
    .padding_bottom(0.)
    .build()
    .unwrap();
    let (mut app, updates, _) = app(chart.clone()).await;
    updates.capture_events(true);
    app.refresh().await;
    let game = [110., 60.];
    let button = [15., 15.];
    for (at, id) in [(game, "game"), (button, "button")] {
        send(
            &mut app,
            [
                moved(at),
                mouse(ElementState::Pressed),
                mouse(ElementState::Released),
            ],
        )
        .await;
        let rows = events(&mut app);
        let clicks = rows
            .iter()
            .filter(|r| r.ty == types::CLICK)
            .collect::<Vec<_>>();
        assert_eq!(clicks.len(), 1, "{rows:?}");
        assert_eq!(clicks[0].mark_id.as_deref(), Some(id));
    }
    // Cross the edge of the game mark without leaving the button.
    send(
        &mut app,
        [
            moved(button),
            mouse(ElementState::Pressed),
            moved([25., 15.]),
            mouse(ElementState::Released),
        ],
    )
    .await;
    assert!(events(&mut app)
        .iter()
        .any(|r| r.ty == types::CLICK && r.mark_id.as_deref() == Some("button")));
    send(
        &mut app,
        [
            moved(game),
            mouse(ElementState::Pressed),
            moved(button),
            mouse(ElementState::Released),
        ],
    )
    .await;
    let rows = events(&mut app);
    let up = rows.iter().find(|r| r.ty == types::MOUSE_UP).unwrap();
    assert_eq!(up.plot_marks, [Some("game".into())]);
    assert!(!rows.iter().any(|r| r.ty == types::CLICK));

    let plain = Chart::builder(canvas("game", true)).build().unwrap();
    for (at, held) in [(button, false), (game, true)] {
        send(&mut app, [moved(at), mouse(ElementState::Pressed)]).await;
        for next in [&plain, &chart] {
            updates.send(next.clone());
            refresh_until(&mut app, |app| app.state().chart() == next).await;
        }
        send(&mut app, [mouse(ElementState::Released)]).await;
        let rows = events(&mut app);
        let up = rows.iter().find(|row| row.ty == types::MOUSE_UP).unwrap();
        if held {
            assert_eq!(up.plot_marks, [Some("game".into())]);
        } else {
            assert!(up.mark_id.is_none() && up.plot_marks.is_empty());
            assert!(!rows.iter().any(|row| row.ty == types::CLICK));
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn absolute_plot_receives_clicks_in_the_space_between_its_marks() {
    use avenger_chart::proto::{Layout, LayoutItem};
    let plot = |name: &str, x| {
        NodeBuilder::from(Plot::canvas([CanvasLayer::rect(
            cars().slice(0, 1),
            CanvasRectMark::builder()
                .x(Encoding::direct_value(x))
                .y(Encoding::direct_value(0.))
                .width(120.)
                .height(120.),
        )
        .id(name)
        .interactive(true)]))
    };
    let chart = Chart::builder(
        Layout::builder().children([
            plot("front", 80.).item(
                LayoutItem::builder()
                    .position("absolute")
                    .width(150.)
                    .height(100.),
            ),
            plot("back", 0.).item(LayoutItem::builder().width(200.).height(120.)),
        ]),
    )
    .build()
    .unwrap();
    let (mut app, updates, _) = app(chart).await;
    updates.capture_events(true);
    app.refresh().await;
    send(
        &mut app,
        [
            moved([40., 40.]),
            mouse(ElementState::Pressed),
            mouse(ElementState::Released),
        ],
    )
    .await;
    let rows = events(&mut app);
    let click = rows.iter().find(|r| r.ty == types::CLICK).unwrap();
    assert_eq!(click.plot_marks, texts(&[Some("front")]));
    assert!(click.mark_id.is_none());
    assert!(click.inverted_texts[0].is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn inset_margins_keep_raw_pixels_but_report_the_nearest_endpoint() {
    for reverse in [false, true] {
        let layer = CartesianLayer::symbol(
            cars(),
            SymbolMark::builder().x(Encoding::scaled_field("weight")
                .scale(Scale::explicit([0., 100.]).reverse(reverse))),
        )
        .id("rail");
        let chart = Chart::builder(
            Plot::cartesian(
                CartesianPlot::new([layer])
                    .options(Cartesian::builder().inset_x(7.))
                    .no_guides(),
            )
            .width(100.),
        )
        .build()
        .unwrap();
        let mut app = capturing(chart).await;
        let [x, y, width, height] = app.state().plots()[0].rect;
        assert_eq!(width, 100.);
        for (px, value) in [(3., 0.), (50., 50.), (97., 100.)] {
            send(&mut app, [moved([x + px, y + height / 2.])]).await;
            let rows = events(&mut app);
            let event = rows.last().unwrap();
            assert_eq!(event.px, Some(f64::from(x + px)));
            let expected = if reverse { 100. - value } else { value };
            assert!((number(&event.inverted_texts, 0) - expected).abs() < 1e-10);
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_collapsed_inset_cancels_a_drag_until_the_next_press() {
    let layer = CartesianLayer::symbol(cars(), SymbolMark::builder().x("weight")).id("rail");
    let plot = CartesianPlot::new([layer])
        .options(Cartesian::builder().inset_x(7.))
        .no_guides();
    let mut app = capturing(Chart::builder(Plot::cartesian(plot)).build().unwrap()).await;
    let resize = |w: f32| {
        WindowEvent::WindowResize(avenger_eventstream::window::WindowResizeEvent {
            size: [w + 10., 70.],
        })
    };
    send(
        &mut app,
        [
            resize(100.),
            moved([55., 35.]),
            mouse(ElementState::Pressed),
            resize(14.),
        ],
    )
    .await;
    assert!(app.state().plots()[0].input_bounds().is_none());
    send(&mut app, [moved([12., 35.]), mouse(ElementState::Released)]).await;
    let rows = events(&mut app);
    let press = rows.iter().find(|r| r.ty == types::MOUSE_DOWN).unwrap();
    assert!(!press.inverted_texts.is_empty());
    let release = rows.iter().find(|r| r.ty == types::MOUSE_UP).unwrap();
    assert!(release.inverted_texts.is_empty());
    send(&mut app, [resize(100.), moved([55., 35.])]).await;
    assert!(!events(&mut app).last().unwrap().inverted_texts.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hosted_button_clips_new_presses_without_changing_its_origin() {
    use avenger_chart::proto::{Layout, LayoutItem, Side};
    let badge = Chart::builder(Layout::builder().interactive(true).id("pinned"))
        .build()
        .unwrap()
        .as_guide(Side::Bottom)
        .unwrap()
        .with_control_item(LayoutItem {
            position: "absolute".into(),
            position_area: "center".into(),
            left: "-16px".into(),
            top: "8px".into(),
            width: Some(60.),
            height: Some(32.),
            ..Default::default()
        })
        .unwrap();
    let chart = Chart::builder(Plot::cartesian([points(cars())]).overlay([badge]))
        .build()
        .unwrap();
    let mut app = capturing(chart).await;
    let [x, y, _, _] = app.state().plots()[0].rect;
    for (left, hit) in [(-5., false), (6., true), (50., false)] {
        send(
            &mut app,
            [
                moved([x + left, y + 20.]),
                mouse(ElementState::Pressed),
                mouse(ElementState::Released),
            ],
        )
        .await;
        let rows = events(&mut app);
        assert_eq!(
            rows.iter()
                .any(|r| r.ty == types::MOUSE_DOWN && r.mark_id.as_deref() == Some("pinned")),
            hit,
            "{left} {rows:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn css_press_follows_the_key_while_hover_follows_the_pointer() {
    use avenger_chart_app::{ChartUpdate, CHART_SCENE};
    use avenger_color::ColorOrGradient::Color;
    use avenger_scenegraph::marks::mark::SceneMark;
    use ElementState::*;
    let table = cars();
    let build = |rows| {
        Chart::builder(Plot::cartesian([points(rows)]))
            .build()
            .unwrap()
    };
    let (mut a, updates, _) = app(build(table.clone())).await;
    updates.capture_events(true);
    updates.send(ChartUpdate::styles(cascade_with(
        "mark { fill: black; } mark:hover { fill: red; } mark:active { fill: blue; }",
    )));
    a.refresh().await;
    let colors = |a: &AvengerApp<ChartAppState>| {
        let scene = a.scene(CHART_SCENE).unwrap();
        let mark = scene
            .marks
            .iter()
            .flat_map(|m| m.children())
            .find_map(|m| match m {
                SceneMark::Symbol(s) => Some(s),
                _ => None,
            })
            .unwrap();
        mark.fill.as_vec(mark.len as usize, None)
    };
    let red = Color([1., 0., 0., 1.]);
    let blue = Color([0., 0., 1., 1.]);
    let black = Color([0., 0., 0., 1.]);
    let p = car(&a, 0, &table, 2);
    let q = car(&a, 0, &table, 4);
    send(&mut a, [moved(p)]).await;
    assert_eq!(colors(&a)[2], red);
    assert_eq!(colors(&a)[4], black);
    assert!(a
        .update(&moved(p), avenger_common::time::Instant::now())
        .await
        .scenes
        .is_empty());
    send(&mut a, [mouse(Pressed), moved(q)]).await;
    assert_eq!(colors(&a)[2], blue);
    assert_eq!(colors(&a)[4], red);
    assert!(events(&mut a).iter().any(|r| r.ty == types::MOUSE_DOWN
        && r.mark_id.as_deref() == Some("points")
        && r.instance == Some(2)));
    let reversed = arrow::compute::take_record_batch(
        &table,
        &arrow::array::UInt32Array::from_iter_values((0..24).rev()),
    )
    .unwrap();
    let next = build(reversed);
    updates.send(next.clone());
    refresh_until(&mut a, |a| a.state().chart() == &next).await;
    assert_eq!(colors(&a)[21], blue);
    assert_eq!(colors(&a)[19], red);
    events(&mut a);
    a.state_mut().set_style_pointer(None);
    a.refresh().await;
    assert_eq!(colors(&a)[21], blue);
    assert_eq!(colors(&a)[19], black);
    // Repeated off-canvas scroll updates do not trigger further repaints.
    a.state_mut().set_style_pointer(None);
    assert!(a.refresh().await.scenes.is_empty());
    assert!(
        events(&mut a).is_empty(),
        "scroll must not synthesize an SQL move"
    );
    let disabled = Chart::builder(Plot::cartesian([points(table).interactive(false)]))
        .build()
        .unwrap();
    updates.send(disabled.clone());
    refresh_until(&mut a, |a| a.state().chart() == &disabled).await;
    assert_eq!(colors(&a), vec![black; 24]);
}

#[tokio::test(flavor = "multi_thread")]
async fn css_hover_preserves_variant_opacity_and_restores_the_previous_row() {
    use avenger_chart_app::{ChartUpdate, CHART_SCENE};
    use avenger_color::ColorOrGradient::Color;
    use avenger_scenegraph::marks::mark::SceneMark;
    let data = RecordBatch::try_from_iter([
        (
            "name",
            Arc::new(StringArray::from(vec![Some("A"), None])) as ArrayRef,
        ),
        (
            "n",
            Arc::new(Float64Array::from(vec![10., 10.])) as ArrayRef,
        ),
    ])
    .unwrap();
    let bars = CartesianLayer::bar(data, BarMark::builder().x("name").y("n"));
    let chart = Chart::builder(Plot::cartesian([bars])).build().unwrap();
    let (mut a, updates, _) = app(chart).await;
    updates.send(ChartUpdate::styles(cascade_with(
        "mark { stroke: none; stroke-width: 8px; }
         mark > null { opacity: 0.25; color: black; }
         mark:hover > null { color: red; }
         mark:hover { stroke: blue; }",
    )));
    a.refresh().await;
    let paint = |a: &AvengerApp<ChartAppState>| {
        a.scene(CHART_SCENE)
            .unwrap()
            .marks
            .iter()
            .flat_map(|m| m.children())
            .find_map(|m| match m {
                SceneMark::Rect(r) if r.len == 2 => Some((
                    r.fill.as_vec(2, None)[1].clone(),
                    r.stroke.as_vec(2, None)[1].clone(),
                    r.stroke_width.as_vec(2, None)[1],
                )),
                _ => None,
            })
            .unwrap()
    };
    let [x, y, w, h] = a.state().plots()[0].rect;
    let rest = paint(&a);
    assert_eq!(rest.0, Color([0., 0., 0., 0.25]));
    send(&mut a, [moved([x + 0.75 * w, y + 0.5 * h])]).await;
    assert_eq!(
        paint(&a),
        (Color([1., 0., 0., 0.25]), Color([0., 0., 1., 0.25]), 8.)
    );
    send(&mut a, [moved([x + 0.25 * w, y + 0.5 * h])]).await;
    assert_eq!(paint(&a), rest);
}

#[tokio::test(flavor = "multi_thread")]
async fn css_text_input_uses_the_frame_for_hits_and_the_line_for_editing() {
    use avenger_chart::proto::{FlexDirection, Focus, Layout, Scope, ScopeKind, TextBox};
    use avenger_chart_app::{ChartUpdate, CHART_SCENE};
    use avenger_color::ColorOrGradient::Color;
    use avenger_scenegraph::marks::mark::SceneMark;
    use ElementState::*;
    let line = Layout::builder()
        .id("line")
        .interactive(true)
        .text_input(TextInput::builder().value("abc"));
    let frame = Layout::builder()
        .id("editor")
        .flex_direction(FlexDirection::Column)
        .children([line]);
    let chart = Chart::builder(
        Layout::builder()
            .flex_direction(FlexDirection::Column)
            .children([NodeBuilder::from(TextBox::new("Search")), frame.into()]),
    )
    .build()
    .unwrap()
    .with_instance_scope(
        ScopeKind::Component,
        &Scope {
            id: "search".into(),
            focus: Focus::Delegated as i32,
            type_name: "text_input".into(),
            module: Some("avenger.controls".into()),
            classes: vec!["filter".into()],
            ..Default::default()
        },
    );
    use avenger_chart::proto::{LayoutItem, Side};
    let hosted = chart
        .as_guide(Side::Bottom)
        .unwrap()
        .with_control_item(LayoutItem {
            position: "absolute".into(),
            position_area: "center".into(),
            top: "8px".into(),
            left: "10px".into(),
            width: Some(210.),
            ..Default::default()
        })
        .unwrap();
    let chart = Chart::builder(Plot::cartesian([points(cars())]).overlay([hosted]))
        .build()
        .unwrap();
    let (mut a, updates, _) = app(chart).await;
    updates.capture_events(true);
    updates.send(ChartUpdate::styles(cascade_with(
        "component.filter { font-size: 16px; }
         #editor { border: 2px solid black; padding: 4px 12px 6px 18px; background: white; }
         component:hover #editor { background: red; }
         component #editor:hover { background: blue; }
         component:active #editor { background: lime; }",
    )));
    a.refresh().await;
    let field = a
        .state()
        .boxes()
        .iter()
        .find(|b| b.text_input.is_some())
        .expect("text_input box");
    let [x, y, w, h] = field.rect;
    assert_eq!(field.text_input.as_ref().unwrap().font_size, 16.);
    let has_fill = |a: &AvengerApp<ChartAppState>, color| {
        fn has(marks: &[SceneMark], color: [f32; 4]) -> bool {
            marks.iter().any(|m| match m {
                SceneMark::Rect(r) => {
                    r.name.ends_with(".layout/item") && r.fill.first() == Some(&Color(color))
                }
                SceneMark::Group(g) => has(&g.marks, color),
                _ => false,
            })
        }
        has(&a.scene(CHART_SCENE).unwrap().marks, color)
    };
    send(&mut a, [moved([x + 4., y - 10.])]).await;
    assert!(has_fill(&a, [1., 0., 0., 1.]));
    send(&mut a, [moved([x + w / 2., y + h / 2.])]).await;
    assert!(has_fill(&a, [0., 0., 1., 1.]));
    send(&mut a, [moved([x + 3., y + h / 2.]), mouse(Pressed)]).await;
    assert!(has_fill(&a, [0., 1., 0., 1.]));
    let rows = events(&mut a);
    let down = rows.iter().find(|r| r.ty == types::MOUSE_DOWN).unwrap();
    assert!(
        down.consumed && down.mark_id.is_none() && down.inverted_texts.is_empty(),
        "{down:?}"
    );
    let caret = a.text_entry().unwrap();
    let field_rect = a
        .state()
        .boxes()
        .iter()
        .find(|b| b.text_input.is_some())
        .unwrap()
        .rect;
    assert!(
        (caret[0] - x).abs() < 1. && caret[1] >= y && caret[1] + caret[3] <= y + h,
        "{caret:?} in {field_rect:?}",
    );
    send(&mut a, [moved([x + w + 30., y]), mouse(Released)]).await;
    assert!(!has_fill(&a, [0., 1., 0., 1.]));
}

#[tokio::test(flavor = "multi_thread")]
async fn css_passive_layout_can_highlight_without_a_dispatch_target() {
    use avenger_chart::proto::{Focus, Layout, Scope, ScopeKind};
    use avenger_chart_app::{ChartUpdate, CHART_SCENE};
    use avenger_color::ColorOrGradient::Color;
    use avenger_scenegraph::marks::mark::SceneMark;
    use ElementState::*;
    let chart = Chart::builder(Layout::builder().padding(22.))
        .build()
        .unwrap()
        .with_instance_scope(
            ScopeKind::Component,
            &Scope {
                id: "button".into(),
                focus: Focus::Ring as i32,
                activation_keys: vec!["Space".into()],
                ..Default::default()
            },
        );
    let (mut a, updates, _) = app(chart).await;
    updates.capture_events(true);
    updates.send(ChartUpdate::styles(cascade_with(
        "layout:hover { background: red; } component:active > layout { background: blue; }",
    )));
    a.refresh().await;
    let fill = |a: &AvengerApp<ChartAppState>| {
        a.scene(CHART_SCENE)
            .unwrap()
            .marks
            .iter()
            .find_map(|m| match m {
                SceneMark::Rect(r) if r.name.ends_with(".layout/item") => r.fill.first().cloned(),
                _ => None,
            })
            .unwrap()
    };
    let red = Color([1., 0., 0., 1.]);
    let blue = Color([0., 0., 1., 1.]);
    let space = |state| key(Key::Named(NamedKey::Space), state);
    send(&mut a, [moved([12., 12.])]).await;
    assert_eq!(fill(&a), red);
    send(&mut a, [mouse(Pressed)]).await;
    assert_eq!(fill(&a), blue);
    assert!(events(&mut a)
        .iter()
        .find(|r| r.ty == types::MOUSE_DOWN)
        .expect("the press still reaches the event stream")
        .mark_id
        .is_none());
    send(&mut a, [space(Pressed), WindowEvent::MouseCancel]).await;
    assert_eq!(fill(&a), blue, "pointer cancellation leaves Space held");
    send(&mut a, [space(Released)]).await;
    assert_eq!(fill(&a), red);
    send(&mut a, [mouse(Pressed), space(Pressed), mouse(Released)]).await;
    assert_eq!(fill(&a), blue);
    send(&mut a, [key(Key::Named(NamedKey::Escape), Pressed)]).await;
    assert_eq!(fill(&a), red);
    send(
        &mut a,
        [
            space(Released),
            space(Pressed),
            key(Key::Named(NamedKey::Tab), Pressed),
        ],
    )
    .await;
    assert_eq!(fill(&a), red);
}

#[tokio::test(flavor = "multi_thread")]
async fn css_paint_respects_inline_values_and_does_not_change_clicks() {
    use avenger_chart_app::{ChartUpdate, CHART_SCENE};
    use avenger_color::ColorOrGradient::Color;
    use avenger_scenegraph::marks::mark::SceneMark;
    use ElementState::*;
    let layer = |id: &str| {
        CartesianLayer::symbol(
            cars().slice(0, 1),
            SymbolMark::builder()
                .x(Encoding::direct_value(0.5))
                .y(Encoding::direct_value(0.5))
                .fill(Encoding::direct_value("#ffffff"))
                .size(Encoding::direct_value(900.)),
        )
        .id(id)
    };
    let chart = Chart::builder(Plot::cartesian([
        layer("button"),
        layer("decoration").interactive(false),
    ]))
    .build()
    .unwrap();
    let (mut a, updates, _) = app(chart).await;
    updates.capture_events(true);
    updates.send(ChartUpdate::styles(cascade_with(
        "mark:hover { fill: red; } mark:active { fill: transparent !important; }",
    )));
    a.refresh().await;
    let colors = |a: &AvengerApp<ChartAppState>| {
        a.scene(CHART_SCENE)
            .unwrap()
            .marks
            .iter()
            .flat_map(|m| m.children())
            .filter_map(|m| match m {
                SceneMark::Symbol(s) => s.fill.first().cloned(),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let white = Color([1.; 4]);
    let p = center(&a, 0);
    send(&mut a, [moved(p)]).await;
    assert_eq!(colors(&a), vec![white.clone(); 2]);
    send(&mut a, [mouse(Pressed)]).await;
    assert_eq!(colors(&a), [Color([0.; 4]), white.clone()]);
    send(&mut a, [mouse(Released)]).await;
    assert_eq!(colors(&a), vec![white; 2]);
    let rows = events(&mut a);
    assert_eq!(rows.last().unwrap().ty, types::CLICK);
    assert!(rows
        .iter()
        .all(|row| row.mark_id.as_deref() == Some("button")));
}

#[tokio::test(flavor = "multi_thread")]
async fn css_hover_paints_one_whole_line_and_restores_its_scaled_color() {
    use avenger_chart_app::{ChartUpdate, CHART_SCENE};
    use avenger_color::ColorOrGradient::Color;
    use avenger_scenegraph::marks::mark::SceneMark;
    use ElementState::*;
    let table = cars();
    let build = |rows: RecordBatch| {
        let lines = CartesianLayer::line(
            rows,
            LineMark::builder().x("weight").y("mpg").color("origin"),
        )
        .keys(["origin"]);
        Chart::builder(Plot::cartesian([lines])).build().unwrap()
    };
    let (mut a, updates, _) = app(build(table.clone())).await;
    updates.send(ChartUpdate::styles(cascade_with(
        "mark:hover { stroke: red; } mark:active { stroke: blue; }",
    )));
    a.refresh().await;
    let colors = |a: &AvengerApp<ChartAppState>| {
        a.scene(CHART_SCENE)
            .unwrap()
            .marks
            .iter()
            .flat_map(|m| m.children())
            .filter_map(|m| match m {
                SceneMark::Line(line) => Some(line.stroke.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let start = colors(&a);
    assert!(start.len() > 1);
    for row in [2, 10, 20] {
        let p = car(&a, 0, &table, row);
        send(&mut a, [moved(p)]).await;
        let after = colors(&a);
        assert_eq!(
            after
                .iter()
                .filter(|c| **c == Color([1., 0., 0., 1.]))
                .count(),
            1
        );
        assert_eq!(after.iter().zip(&start).filter(|(a, b)| a != b).count(), 1);
    }
    // Pressing a keyed series retains :active even when rows reorder across an update.
    let p = car(&a, 0, &table, 2);
    send(&mut a, [moved(p), mouse(Pressed), WindowEvent::CursorLeft]).await;
    assert_eq!(
        colors(&a)
            .iter()
            .filter(|c| **c == Color([0., 0., 1., 1.]))
            .count(),
        1
    );
    let reversed = arrow::compute::take_record_batch(
        &table,
        &arrow::array::UInt32Array::from_iter_values((0..table.num_rows() as u32).rev()),
    )
    .unwrap();
    let next = build(reversed);
    updates.send(next.clone());
    refresh_until(&mut a, |a| a.state().chart() == &next).await;
    assert_eq!(
        colors(&a)
            .iter()
            .filter(|c| **c == Color([0., 0., 1., 1.]))
            .count(),
        1
    );
    send(&mut a, [mouse(Released)]).await;
    assert_eq!(
        colors(&a)
            .iter()
            .filter(|c| **c == Color([0., 0., 1., 1.]))
            .count(),
        0
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn css_cursor_pointer_applies_to_hovered_mark_without_hover_rule() {
    use avenger_chart_app::ChartUpdate;
    use avenger_common::cursor::CursorIcon;

    let table = cars();
    let chart = Chart::builder(Plot::cartesian([points(table.clone())]))
        .build()
        .unwrap();
    let (mut a, updates, _) = app(chart).await;
    updates.send(ChartUpdate::styles(cascade_with(
        "mark#points { cursor: pointer; }",
    )));
    a.refresh().await;
    assert_eq!(a.cursor(), CursorIcon::Default);

    let p = car(&a, 0, &table, 2);
    send(&mut a, [moved(p)]).await;
    assert_eq!(a.cursor(), CursorIcon::Pointer);

    send(&mut a, [WindowEvent::CursorLeft]).await;
    assert_eq!(a.cursor(), CursorIcon::Default);
}

#[tokio::test(flavor = "multi_thread")]
async fn inline_cursor_on_layer_and_layout_overrides_stylesheet() {
    use avenger_chart::proto::{Cursor, Layout, TextBox};
    use avenger_chart_app::ChartUpdate;
    use avenger_common::cursor::CursorIcon;

    let table = cars();
    let chart = Chart::builder(Plot::cartesian(
        [points(table.clone()).cursor(Cursor::Grab)],
    ))
    .build()
    .unwrap();
    let (mut a, updates, _) = app(chart).await;
    updates.send(ChartUpdate::styles(cascade_with(
        "mark#points { cursor: pointer; }",
    )));
    a.refresh().await;
    let p = car(&a, 0, &table, 2);
    send(&mut a, [moved(p)]).await;
    assert_eq!(a.cursor(), CursorIcon::Grab);

    let layout_chart = Chart::builder(
        Layout::builder()
            .id("btn")
            .interactive(true)
            .cursor(Cursor::Pointer)
            .children([TextBox::new("Click").min_width(80.)]),
    )
    .build()
    .unwrap();
    let (mut lapp, lupdates, _) = app(layout_chart).await;
    lupdates.send(ChartUpdate::styles(cascade_with(
        "layout#btn { cursor: crosshair; }",
    )));
    lapp.refresh().await;
    send(&mut lapp, [moved([30.0, 15.0])]).await;
    assert_eq!(lapp.cursor(), CursorIcon::Pointer);
    send(&mut lapp, [WindowEvent::CursorLeft]).await;
    assert_eq!(lapp.cursor(), CursorIcon::Default);
}

#[tokio::test(flavor = "multi_thread")]
async fn viewport_capture_diffing_threshold_coalescing_and_domain_pairing() {
    use avenger_chart::events::ViewportSubscription;
    use avenger_chart::proto::{Layout, TextBox};
    use avenger_chart_eval::ScaleIdentity;
    use avenger_eventstream::window::WindowResizeEvent;

    let layout_chart = Chart::builder(
        Layout::builder()
            .id("frame")
            .padding(10.)
            .children([TextBox::new("hello").min_width(40.)]),
    )
    .padding_left(0.)
    .padding_right(0.)
    .padding_top(0.)
    .padding_bottom(0.)
    .build()
    .unwrap();

    // Unsubscribed chart emits zero viewport rows.
    let mut unsub = capturing(layout_chart.clone()).await;
    assert!(events(&mut unsub).is_empty());

    // Subscribed layout emits once on initial mount, suppresses < 0.5 px change,
    // emits >= 0.5 px change, emits on pixel_ratio change, and coalesces repeated resizes.
    let (mut lapp, updates, _) = app(layout_chart).await;
    lapp = lapp.with_clock(|| TIME);
    updates.capture_events(true);
    updates.set_viewport_subscription(ViewportSubscription::Ids(["frame".into()].into()));
    updates.set_pixel_ratio(1.0);
    lapp.refresh().await;
    let initial = events(&mut lapp);
    assert_eq!(types_of(&initial), [types::VIEWPORT]);
    assert_eq!(initial[0].mark_id.as_deref(), Some("frame"));
    assert_eq!(initial[0].panel, None);
    assert_eq!(initial[0].pixel_ratio, Some(1.0));
    assert!(initial[0].settled);
    assert_eq!(initial[0].plot_widths, [None]);
    assert_eq!(initial[0].plot_heights, [None]);
    let w0 = initial[0].size_widths[0].unwrap();
    let h0 = initial[0].size_heights[0].unwrap();

    // Sub-0.5 px resize emits nothing.
    let size = lapp.size();
    let now = std::time::Instant::now();
    lapp.update(
        &WindowEvent::WindowResize(WindowResizeEvent {
            size: [size[0] + 0.4, size[1]],
        }),
        now,
    )
    .await;
    assert!(events(&mut lapp).is_empty());

    // Multiple resizes before taking coalesce into a single latest row.
    lapp.update(
        &WindowEvent::WindowResize(WindowResizeEvent {
            size: [size[0] + 20.0, size[1]],
        }),
        now,
    )
    .await;
    lapp.update(
        &WindowEvent::WindowResize(WindowResizeEvent {
            size: [size[0] + 50.0, size[1]],
        }),
        now,
    )
    .await;
    let coalesced = events(&mut lapp);
    assert_eq!(coalesced.len(), 1);
    assert!(coalesced[0].settled);
    assert!((coalesced[0].size_widths[0].unwrap() - (w0 + 50.0)).abs() < 0.5);
    assert!((coalesced[0].size_heights[0].unwrap() - h0).abs() < 0.5);

    // pixel_ratio change emits even without geometry change.
    updates.set_pixel_ratio(2.0);
    lapp.refresh().await;
    let pr = events(&mut lapp);
    assert_eq!(pr.len(), 1);
    assert!(pr[0].settled);
    assert_eq!(pr[0].pixel_ratio, Some(2.0));

    // Plot viewport row pairs plot_area with domain_marks/domain_texts from the same snapshot.
    let plot_chart = Chart::builder(Plot::cartesian([points(cars())]).tools([Navigate::builder()]))
        .build()
        .unwrap();
    let (mut papp, pupdates, _) = app(plot_chart).await;
    papp = papp.with_clock(|| TIME);
    pupdates.capture_events(true);
    pupdates.set_viewport_subscription(ViewportSubscription::Ids(["points".into()].into()));
    papp.refresh().await;
    let first = events(&mut papp);
    assert_eq!(first.len(), 1);
    assert!(first[0].plot_widths[0].unwrap() > 0.0);
    assert!(first[0].plot_heights[0].unwrap() > 0.0);
    assert_eq!(first[0].domain_marks, [Some("points".into())]);
    let old_domain = first[0].domain_texts.clone();

    let plot_id = papp.state().plots()[0].identity.clone();
    let x_scale = ScaleIdentity::Plot {
        plot: plot_id,
        channel: Channel::X,
        index: 0,
    };
    pupdates.set_views(vec![(
        x_scale,
        Arc::new(Float64Array::from(vec![2000.0, 4000.0])) as ArrayRef,
    )]);
    papp.refresh().await;
    let nav = events(&mut papp);
    assert_eq!(nav.len(), 1);
    assert!(!nav[0].settled);
    assert_eq!(nav[0].domain_marks, [Some("points".into())]);
    assert_ne!(nav[0].domain_texts, old_domain);
    assert_eq!(
        nav[0].domain_texts[0].as_deref().unwrap(),
        &[Some("2000.0".into()), Some("4000.0".into())]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn domain_only_viewport_change_does_not_require_layout_settle() {
    use avenger_chart::events::ViewportSubscription;
    use avenger_chart_eval::ScaleIdentity;

    let plot_chart = Chart::builder(Plot::cartesian([points(cars())]).tools([Navigate::builder()]))
        .build()
        .unwrap();
    let (mut papp, pupdates, _) = app(plot_chart).await;
    papp = papp.with_clock(|| TIME);
    pupdates.capture_events(true);
    pupdates.set_viewport_subscription(ViewportSubscription::Ids(["points".into()].into()));
    papp.refresh().await;

    assert!(papp.state().has_pending_viewports());
    assert!(papp.state().has_pending_viewport_settle());
    let initial = papp.state_mut().take_viewport_events();
    assert_eq!(initial.len(), 1);
    assert!(initial[0].settled);
    assert!(!papp.state().has_pending_viewports());
    assert!(!papp.state().has_pending_viewport_settle());

    // Domain-only change emits a viewport event without requesting layout settle.
    let plot_id = papp.state().plots()[0].identity.clone();
    let x_scale = ScaleIdentity::Plot {
        plot: plot_id,
        channel: Channel::X,
        index: 0,
    };
    pupdates.set_views(vec![(
        x_scale,
        Arc::new(Float64Array::from(vec![2000.0, 4000.0])) as ArrayRef,
    )]);
    papp.refresh().await;
    assert!(papp.state().has_pending_viewports());
    assert!(!papp.state().has_pending_viewport_settle());
    let nav = events(&mut papp);
    assert_eq!(nav.len(), 1);
    assert_eq!(types_of(&nav), [types::VIEWPORT]);
    assert!(!nav[0].settled);
    assert_eq!(
        nav[0].domain_texts[0].as_deref().unwrap(),
        &[Some("2000.0".into()), Some("4000.0".into())]
    );
    assert!(!papp.state().has_pending_viewports());
    assert!(!papp.state().has_pending_viewport_settle());

    // pixel_ratio change requires layout settle again.
    pupdates.set_pixel_ratio(2.0);
    papp.refresh().await;
    assert!(papp.state().has_pending_viewports());
    assert!(papp.state().has_pending_viewport_settle());
}

#[tokio::test(flavor = "multi_thread")]
async fn faceted_viewport_events_carry_facet_keys_and_do_not_oscillate() {
    use avenger_chart::events::ViewportSubscription;
    use avenger_chart_eval::ScaleIdentity;
    use std::collections::BTreeSet;

    let (mut fapp, fupdates, _) = app(grid()).await;
    fapp = fapp.with_clock(|| TIME);
    fupdates.capture_events(true);
    fupdates.set_viewport_subscription(ViewportSubscription::Ids(["points".into()].into()));
    fapp.refresh().await;

    let initial = fapp.state_mut().take_viewport_events();
    let plot_count = fapp.state().plots().len();
    assert!(plot_count > 1);
    assert_eq!(initial.len(), plot_count);

    let mut panels = BTreeSet::new();
    let mut facet_vals = BTreeSet::new();
    for row in &initial {
        assert_eq!(types_of(std::slice::from_ref(row)), [types::VIEWPORT]);
        assert_eq!(row.mark_id.as_deref(), Some("points"));
        assert_eq!(row.plot_facets, texts(&[Some("origins"), Some("sizes")]));
        assert!(row.plot_widths[0].unwrap() > 0.0);
        assert!(row.plot_heights[0].unwrap() > 0.0);
        panels.insert(row.panel.clone().expect("faceted panel key"));
        facet_vals.insert(row.facet_texts.clone());
    }
    assert_eq!(panels.len(), plot_count);
    assert_eq!(facet_vals.len(), plot_count);

    // Unchanged refresh emits no viewport rows (no key-collision oscillation).
    fapp.refresh().await;
    assert!(events(&mut fapp).is_empty());

    // Independent-scale facet: changing one panel's domain emits only that panel's row
    // without requiring layout settle.
    let cells = Node::partitions(&sized_cars(), "origin", PartitionOrder::Ascending, |cell| {
        Ok(Plot::cartesian([points(cell)]))
    })
    .unwrap();
    let indep = Chart::builder(
        Concat::new(Direction::Row)
            .facet("origin")
            .resolve(Resolve::builder().x(Sharing::Independent))
            .children(cells)
            .id("origins"),
    )
    .build()
    .unwrap();
    let (mut iapp, iupdates, _) = app(indep).await;
    iapp = iapp.with_clock(|| TIME);
    iupdates.capture_events(true);
    iupdates.set_viewport_subscription(ViewportSubscription::Ids(["points".into()].into()));
    iapp.refresh().await;
    let first = iapp.state_mut().take_viewport_events();
    let indep_count = iapp.state().plots().len();
    assert!(indep_count > 1);
    assert_eq!(first.len(), indep_count);

    // Idle refresh stays quiet even when panels have distinct domains.
    iapp.refresh().await;
    assert!(events(&mut iapp).is_empty());

    let target_plot = iapp.state().plots()[0].identity.clone();
    let target_facets = first[0].facet_texts.clone();
    iupdates.set_views(vec![(
        ScaleIdentity::Plot {
            plot: target_plot,
            channel: Channel::X,
            index: 0,
        },
        Arc::new(Float64Array::from(vec![2000.0, 4000.0])) as ArrayRef,
    )]);
    iapp.refresh().await;
    assert!(iapp.state().has_pending_viewports());
    assert!(!iapp.state().has_pending_viewport_settle());
    let updated = events(&mut iapp);
    assert_eq!(updated.len(), 1);
    assert_eq!(updated[0].plot_facets, texts(&[Some("origins")]));
    assert_eq!(updated[0].facet_texts, target_facets);
    assert_eq!(
        updated[0].domain_texts[0].as_deref().unwrap(),
        &[Some("2000.0".into()), Some("4000.0".into())]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn viewport_settled_flag_tracks_navigation_gestures() {
    use avenger_chart::events::ViewportSubscription;

    let plot_chart = Chart::builder(Plot::cartesian([points(cars())]).tools([Navigate::builder()]))
        .build()
        .unwrap();
    let (mut papp, pupdates, _) = app(plot_chart).await;
    papp = papp.with_clock(|| TIME);
    pupdates.capture_events(true);
    pupdates.set_viewport_subscription(ViewportSubscription::Ids(["points".into()].into()));
    let mut now = std::time::Instant::now();
    papp.refresh_at(now).await;

    let mount: Vec<_> = events(&mut papp)
        .into_iter()
        .filter(|e| e.ty == types::VIEWPORT)
        .collect();
    assert_eq!(mount.len(), 1);
    assert!(mount[0].settled);
    let home_domain = mount[0].domain_texts.clone();

    let at = center(&papp, 0);
    papp.update_at(&moved(at), now).await;
    now += Duration::from_millis(10);
    papp.update_at(&wheel(2.0), now).await;
    assert!(!papp.state().has_pending_viewport_settle());
    let wheel_rows: Vec<_> = events(&mut papp)
        .into_iter()
        .filter(|e| e.ty == types::VIEWPORT)
        .collect();
    assert_eq!(wheel_rows.len(), 1);
    assert!(!wheel_rows[0].settled);
    assert_ne!(wheel_rows[0].domain_texts, home_domain);
    let zoomed_domain = wheel_rows[0].domain_texts.clone();

    // Advance past the 100 ms WheelStop delay: emits settled=true without layout settle.
    now += Duration::from_millis(150);
    papp.refresh_at(now).await;
    assert!(!papp.state().has_pending_viewport_settle());
    let wheel_settled: Vec<_> = events(&mut papp)
        .into_iter()
        .filter(|e| e.ty == types::VIEWPORT)
        .collect();
    assert_eq!(wheel_settled.len(), 1);
    assert!(wheel_settled[0].settled);
    assert_eq!(wheel_settled[0].domain_texts, zoomed_domain);

    // Drag pan (> 4 px): in-progress move emits settled=false, mouse up emits settled=true.
    papp.update_at(&mouse(ElementState::Pressed), now).await;
    now += Duration::from_millis(10);
    papp.update_at(&moved([at[0] + 30.0, at[1]]), now).await;
    let drag_rows: Vec<_> = events(&mut papp)
        .into_iter()
        .filter(|e| e.ty == types::VIEWPORT)
        .collect();
    assert_eq!(drag_rows.len(), 1);
    assert!(!drag_rows[0].settled);
    let panned_domain = drag_rows[0].domain_texts.clone();
    assert_ne!(panned_domain, zoomed_domain);

    now += Duration::from_millis(10);
    papp.update_at(&mouse(ElementState::Released), now).await;
    let release_rows: Vec<_> = events(&mut papp)
        .into_iter()
        .filter(|e| e.ty == types::VIEWPORT)
        .collect();
    assert_eq!(release_rows.len(), 1);
    assert!(release_rows[0].settled);
    assert_eq!(release_rows[0].domain_texts, panned_domain);

    // Double-click returns home with settled=true; a second double-click at home emits nothing.
    for ev in double_click(at) {
        now += Duration::from_millis(10);
        papp.update_at(&ev, now).await;
    }
    let home_rows: Vec<_> = events(&mut papp)
        .into_iter()
        .filter(|e| e.ty == types::VIEWPORT)
        .collect();
    assert_eq!(home_rows.len(), 1);
    assert!(home_rows[0].settled);
    assert_eq!(home_rows[0].domain_texts, home_domain);

    for ev in double_click(at) {
        now += Duration::from_millis(10);
        papp.update_at(&ev, now).await;
    }
    let noop_rows: Vec<_> = events(&mut papp)
        .into_iter()
        .filter(|e| e.ty == types::VIEWPORT)
        .collect();
    assert!(
        noop_rows.is_empty(),
        "expected no event at home, got {noop_rows:?}"
    );
}
