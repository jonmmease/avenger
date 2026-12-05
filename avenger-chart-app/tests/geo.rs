//! A chart app of geo plots, with the `geo` feature: navigations of projections and boxes on geo
//! plots.

mod support;

use std::{sync::Arc, time::Duration};

use arrow::array::{ArrayRef, Float64Array, RecordBatch, StringArray};
use avenger_app::app::AvengerApp;
use avenger_chart::prelude::*;
use avenger_chart_app::ChartAppState;

use support::*;

/// Cities with their longitudes and latitudes.
fn cities() -> RecordBatch {
    let rows = [
        ("London", -0.13, 51.51),
        ("New York", -74.01, 40.71),
        ("Lagos", 3.38, 6.52),
        ("Mumbai", 72.88, 19.08),
        ("Tokyo", 139.69, 35.69),
        ("Sydney", 151.21, -33.87),
        ("Lima", -77.04, -12.05),
    ];
    RecordBatch::try_from_iter([
        (
            "name",
            Arc::new(StringArray::from_iter_values(rows.iter().map(|row| row.0))) as ArrayRef,
        ),
        (
            "lon",
            Arc::new(Float64Array::from_iter_values(rows.iter().map(|row| row.1))),
        ),
        (
            "lat",
            Arc::new(Float64Array::from_iter_values(rows.iter().map(|row| row.2))),
        ),
    ])
    .unwrap()
}

/// A world map `world` of the cities, with `tools`.
fn world(tools: Vec<ToolBuilder>) -> Chart {
    let places = GeoLayer::symbol(
        cities(),
        GeoSymbolMark::builder().longitude("lon").latitude("lat"),
    );
    let options = Geo::new(Projection::builtin(ProjectionType::EqualEarth).whole_sphere());
    Chart::builder(
        Plot::geo(GeoPlot::new(options, [places]))
            .id("world")
            .tools(tools),
    )
    .selections([Selection::new("brush", SelectionResolution::Union)])
    .build()
    .unwrap()
}

/// The pixel of longitude 0 and latitude 0 in the plot.
fn origin(app: &AvengerApp<ChartAppState>) -> [f32; 2] {
    let [x, y] = (app.state().plots()[0].coords)
        .pixels([
            &(Arc::new(Float64Array::from(vec![0.0])) as ArrayRef),
            &(Arc::new(Float64Array::from(vec![0.0])) as ArrayRef),
        ])
        .unwrap();
    [x.value(0), y.value(0)]
}

#[tokio::test(flavor = "multi_thread")]
async fn a_drag_pans_the_projection_of_a_geo_plot_and_a_double_click_returns_it() {
    let (mut app, _, changes) = app(world(navigate())).await;
    let fitted = origin(&app);
    let at = center(&app, 0);
    send(&mut app, drag(at, [at[0] + 40.0, at[1]])).await;
    assert_ne!(origin(&app), fitted);
    assert!(app.state().evaluator().projection_view(0).is_some());
    assert!((changes.lock().unwrap().iter()).any(|change| !change.projections.is_empty()));

    std::thread::sleep(Duration::from_millis(600));
    send(&mut app, double_click(at)).await;
    assert_eq!(origin(&app), fitted);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_box_on_a_geo_plot_selects_ranges_of_longitude_and_latitude() {
    let select = Select::interval("brush", IntervalSelect::builder());
    let (mut app, _, _) = app(world(vec![select.into()])).await;
    let [x, y, width, height] = app.state().plots()[0].rect;
    send(
        &mut app,
        drag(
            [x + width * 0.4, y + height * 0.3],
            [x + width * 0.6, y + height * 0.6],
        ),
    )
    .await;
    let clauses = app.state().evaluator().selections()["brush"]
        .clauses
        .clone();
    assert_eq!(clauses.len(), 1);
    let columns: Vec<String> = (clauses[0].conditions.iter())
        .flat_map(|condition| condition.columns().into_iter().map(str::to_string))
        .collect();
    assert_eq!(columns, ["lon", "lat"]);
}

/// A row of the events holds the longitude and the latitude under the pointer, and no value
/// for a pointer off the globe.
#[tokio::test(flavor = "multi_thread")]
async fn a_row_of_the_events_holds_the_place_under_the_pointer() {
    let (mut app, updates, _) = app(world(Vec::new())).await;
    updates.capture_events(true);
    app.refresh().await;
    let [x, y, ..] = app.state().plots()[0].rect;
    let [at_x, at_y] = origin(&app);
    send(&mut app, [moved([x + at_x, y + at_y])]).await;
    let rows = app.state_mut().take_events();
    let place: Vec<f64> = (rows[0].inverted_texts.iter())
        .map(|text| text.as_ref().unwrap().parse().unwrap())
        .collect();
    assert!(place[0].abs() < 1.0 && place[1].abs() < 1.0, "{place:?}");
    assert_eq!(rows[0].plot_marks, [None]);

    // The corner of the plot is off the globe, and the row keeps the two places of its layer.
    send(&mut app, [moved([x + 1.0, y + 1.0])]).await;
    let rows = app.state_mut().take_events();
    assert_eq!(rows[0].inverted_texts, [None, None]);
    assert_eq!(rows[0].plot_marks, [None]);
}
