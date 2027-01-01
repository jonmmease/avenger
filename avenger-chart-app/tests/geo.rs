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

/// An orthogonal Web Mercator geo plot produces a `SelectionFocus` with `PixelGrid`s for both
/// `longitude` and `latitude` (on both box `interval()` and `lasso()`), dragging a box writes
/// `Condition::CyclicRange { cells: Some(...), .. }`, and `Focus::with_cells` restores cells
/// after stripping them on both whole-sphere and fitted (offset-origin) views.
#[tokio::test(flavor = "multi_thread")]
async fn mercator_geo_plot_focuses_and_writes_cyclic_cells() {
    use avenger_chart_app::{ChartApp, SelectionFocus};
    use avenger_eventstream::window::ElementState;
    use avenger_selection::{Condition, Resolution, SelectionState};
    use std::sync::Mutex;

    let focus_app = |chart: Chart| async move {
        let foci: Arc<Mutex<Vec<Option<SelectionFocus>>>> = Arc::new(Mutex::new(Vec::new()));
        let heard = foci.clone();
        let app = ChartApp::new(chart, cascade(), engine())
            .size(SIZE)
            .on_focus(move |focus| heard.lock().unwrap().push(focus.cloned()))
            .build()
            .await
            .unwrap()
            .with_runtime(tokio::runtime::Handle::current())
            .unwrap();
        (app, foci)
    };
    let mercator = |whole_sphere: bool, tools: Vec<ToolBuilder>| {
        let places = GeoLayer::symbol(
            cities(),
            GeoSymbolMark::builder().longitude("lon").latitude("lat"),
        );
        let projection = Projection::builtin(ProjectionType::Mercator);
        let projection = if whole_sphere {
            projection.whole_sphere()
        } else {
            projection
        };
        Chart::builder(
            Plot::geo(GeoPlot::new(Geo::new(projection), [places]))
                .id("map")
                .tools(tools),
        )
        .selections([Selection::new("brush", SelectionResolution::Intersect)])
        .build()
        .unwrap()
    };

    // 1. Box interval on both whole-sphere and fitted Mercator (fractional extent origin != 0).
    for whole_sphere in [true, false] {
        let interval = Select::interval("brush", IntervalSelect::builder());
        let (mut box_app, foci) = focus_app(mercator(whole_sphere, vec![interval.into()])).await;
        let [x, y, width, height] = box_app.state().plots()[0].rect;
        send(
            &mut box_app,
            drag(
                [x + width * 0.3, y + height * 0.3],
                [x + width * 0.7, y + height * 0.6],
            ),
        )
        .await;
        let focus = foci
            .lock()
            .unwrap()
            .iter()
            .flatten()
            .next()
            .unwrap_or_else(|| panic!("expected SelectionFocus (whole_sphere={whole_sphere})"))
            .clone()
            .focus()
            .unwrap();
        assert_eq!(focus.dimensions.len(), 2);
        assert!(focus.dimensions.iter().all(|d| d.grid.is_some()));

        let clauses = box_app.state().evaluator().selections()["brush"]
            .clauses
            .clone();
        assert_eq!(clauses.len(), 1);
        assert!(clauses[0].conditions.iter().any(|c| matches!(
            c,
            Condition::CyclicRange {
                column,
                cells: Some(span),
                ..
            } if column == "lon" && !span.ranges.is_empty()
        )));
        assert!(clauses[0].conditions.iter().any(|c| matches!(
            c,
            Condition::Range {
                column,
                cells: Some(_),
                ..
            } if column == "lat"
        )));

        // Strip cells (simulating chart-format transport) and verify `Focus::with_cells` restores both.
        let mut stripped = clauses.clone();
        for condition in &mut stripped[0].conditions {
            match condition {
                Condition::CyclicRange { cells, .. } => *cells = None,
                Condition::Range { cells, .. } => *cells = None,
                _ => {}
            }
        }
        let restored = focus.with_cells(&stripped);
        assert!(
            restored[0].conditions.iter().any(|c| matches!(
                c,
                Condition::CyclicRange {
                    column,
                    cells: Some(_),
                    ..
                } if column == "lon"
            )),
            "expected restored CyclicRange cells (whole_sphere={whole_sphere}), got {:?}",
            restored[0].conditions
        );
        assert!(
            restored[0].conditions.iter().any(|c| matches!(
                c,
                Condition::Range {
                    column,
                    cells: Some(_),
                    ..
                } if column == "lat"
            )),
            "expected restored Range cells (whole_sphere={whole_sphere}), got {:?}",
            restored[0].conditions
        );
        assert!(focus.serves(&SelectionState::new(Resolution::Intersect, restored)));
    }

    // 2. Lasso focuses with both Mercator grids and writes PolygonCells.
    let lasso_tool = Select::lasso("brush", LassoSelect::builder());
    let (mut lasso_app, foci) = focus_app(mercator(true, vec![lasso_tool.into()])).await;
    let [lx, ly, lw, lh] = lasso_app.state().plots()[0].rect;
    let path = [
        [lx + lw * 0.25, ly + lh * 0.25],
        [lx + lw * 0.75, ly + lh * 0.25],
        [lx + lw * 0.75, ly + lh * 0.75],
        [lx + lw * 0.25, ly + lh * 0.75],
    ];
    send(
        &mut lasso_app,
        [
            moved(path[0]),
            mouse(ElementState::Pressed),
            moved(path[1]),
            moved(path[2]),
            moved(path[3]),
            mouse(ElementState::Released),
        ],
    )
    .await;
    let focus = foci
        .lock()
        .unwrap()
        .iter()
        .flatten()
        .next()
        .expect("expected lasso SelectionFocus")
        .clone()
        .focus()
        .unwrap();
    assert_eq!(focus.dimensions.len(), 2);
    assert!(focus.dimensions.iter().all(|d| d.grid.is_some()));

    let l_clauses = lasso_app.state().evaluator().selections()["brush"]
        .clauses
        .clone();
    assert_eq!(l_clauses.len(), 1);
    assert!(l_clauses[0]
        .conditions
        .iter()
        .any(|c| matches!(c, Condition::Polygon { cells: Some(_), .. })));
    assert!(focus.serves(&SelectionState::new(Resolution::Intersect, l_clauses)));
}

#[tokio::test(flavor = "multi_thread")]
async fn navigate_selection_syncs_orthogonal_geo_wrap_home_and_skips_noop_reinstall() {
    use avenger_chart_app::ChartUpdate;
    use avenger_selection::Condition;

    let vp_of = |app: &AvengerApp<ChartAppState>| {
        app.state().evaluator().selections()["vp"].clauses.clone()
    };
    let make_geo = |proj: ProjectionBuilder| {
        let places = GeoLayer::symbol(
            cities(),
            GeoSymbolMark::builder().longitude("lon").latitude("lat"),
        );
        Chart::builder(
            Plot::geo(GeoPlot::new(Geo::new(proj), [places]))
                .id("map")
                .tools([Navigate::builder().selection("vp").throttle(0)]),
        )
        .selections([Selection::new("vp", SelectionResolution::Intersect)])
        .build()
        .unwrap()
    };

    // 1. Whole-sphere Mercator emits CyclicRange [-180, 180] and ascending lat Range.
    let chart = make_geo(Projection::builtin(ProjectionType::Mercator).whole_sphere());
    let (mut merc_app, updates, changes) = app(chart.clone()).await;
    let init = &vp_of(&merc_app)[0].conditions;
    assert_eq!(init.len(), 2);
    match &init[0] {
        Condition::CyclicRange {
            column,
            start,
            end,
            period,
            cells,
            ..
        } => {
            assert_eq!(column, "lon");
            assert_eq!(*start, -180.0);
            assert_eq!(*end, 180.0);
            assert_eq!(*period, 360.0);
            assert!(cells.is_none());
        }
        other => panic!("expected CyclicRange, got {other:?}"),
    }
    match &init[1] {
        Condition::Range {
            column,
            ends,
            cells,
            ..
        } => {
            assert_eq!(column, "lat");
            let arr = ends.as_any().downcast_ref::<Float64Array>().unwrap();
            assert!(arr.value(0) < arr.value(1), "lat must be ascending");
            assert!(cells.is_none());
        }
        other => panic!("expected Range, got {other:?}"),
    }

    // Reinstalling identical chart emits zero spurious vp updates.
    changes.lock().unwrap().clear();
    updates.send(ChartUpdate::new(chart));
    tokio::task::block_in_place(|| {
        updates.settle(avenger_common::time::Instant::now() + Duration::from_secs(5))
    });
    merc_app.refresh().await;
    assert!(changes.lock().unwrap().is_empty());

    // Zoom in and pan across the antimeridian so CyclicRange wraps with start > end.
    let at = center(&merc_app, 0);
    send(&mut merc_app, [moved(at), wheel(4.0)]).await;
    std::thread::sleep(Duration::from_millis(600));
    send(&mut merc_app, drag(at, [at[0] + 250.0, at[1]])).await;
    let wrapped = &vp_of(&merc_app)[0].conditions[0];
    match wrapped {
        Condition::CyclicRange { start, end, .. } => {
            assert!(
                start > end,
                "expected antimeridian wrap start > end, got ({start}, {end})"
            );
        }
        other => panic!("expected CyclicRange, got {other:?}"),
    }

    // Double-click returns to fitted home [-180, 180].
    std::thread::sleep(Duration::from_millis(600));
    send(&mut merc_app, double_click(at)).await;
    merc_app.refresh().await;
    match &vp_of(&merc_app)[0].conditions[0] {
        Condition::CyclicRange { start, end, .. } => {
            assert_eq!((*start, *end), (-180.0, 180.0));
        }
        other => panic!("expected CyclicRange, got {other:?}"),
    }

    // 2. Fitted Mercator updates vp on resize with settled=true (even after a bare click that
    //    must not leave `navigating` stuck true); Identity emits linear Ranges.
    use avenger_eventstream::window::{ElementState, WindowEvent, WindowResizeEvent};
    let (mut fit_app, _, fit_changes) =
        app(make_geo(Projection::builtin(ProjectionType::Mercator))).await;
    assert!(matches!(
        vp_of(&fit_app)[0].conditions[0],
        Condition::CyclicRange { .. }
    ));
    let before_resize = vp_of(&fit_app)[0].conditions.clone();
    let at = center(&fit_app, 0);
    send(
        &mut fit_app,
        [
            moved(at),
            mouse(ElementState::Pressed),
            mouse(ElementState::Released),
        ],
    )
    .await;
    fit_changes.lock().unwrap().clear();
    send(
        &mut fit_app,
        [WindowEvent::WindowResize(WindowResizeEvent {
            size: [400.0, 500.0],
        })],
    )
    .await;
    let after_resize = vp_of(&fit_app)[0].conditions.clone();
    assert!(
        fit_changes
            .lock()
            .unwrap()
            .iter()
            .any(|c| c.settled && c.selection("vp").is_some()),
        "expected settled vp change on resize, got {:?}",
        *fit_changes.lock().unwrap()
    );
    assert_ne!(
        format!("{before_resize:?}"),
        format!("{after_resize:?}"),
        "expected resize to change fitted Mercator viewport bounds"
    );

    let (id_app, _, _) = app(make_geo(Projection::builtin(ProjectionType::Identity))).await;
    let id_conds = &vp_of(&id_app)[0].conditions;
    assert_eq!(id_conds.len(), 2);
    assert!(matches!(id_conds[0], Condition::Range { .. }));
    assert!(matches!(id_conds[1], Condition::Range { .. }));
}
