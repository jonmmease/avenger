//! Async deferred tooltip tests for `avenger-chart-app`.

mod support;

use std::sync::{Arc, Mutex};

use arrow::array::{Float64Array, RecordBatch, StringArray};
use avenger_chart::{prelude::*, proto};
use avenger_chart_app::{ChartApp, ChartUpdates, TooltipReply, TooltipRequest};
use avenger_eventstream::window::WindowEvent;
use avenger_scenegraph::marks::mark::SceneMark;
use support::*;

fn scatter_with_custom_tooltip() -> Chart {
    let data = RecordBatch::try_from_iter_with_nullable(vec![
        (
            "product",
            Arc::new(StringArray::from(vec!["Atlas", "Cedar"])) as _,
            false,
        ),
        (
            "x",
            Arc::new(Float64Array::from(vec![10.0, 90.0])) as _,
            false,
        ),
        (
            "y",
            Arc::new(Float64Array::from(vec![50.0, 50.0])) as _,
            false,
        ),
    ])
    .unwrap();
    let tooltip = proto::Tooltip {
        nearest: true,
        max_radius: Some(40.0),
        content: Some(proto::TooltipContent {
            slot: 0,
            captures: vec![proto::TooltipCapture {
                column: "product".into(),
                param: "$__tooltip_0_0".into(),
                internal: true,
            }],
        }),
        ..Default::default()
    };
    let symbols = CartesianLayer::symbol(data, SymbolMark::builder().x("x").y("y").size(200.0));
    Chart::builder(Plot::cartesian([symbols]).id("plot").tools([proto::Tool {
        kind: Some(proto::tool::Kind::Tooltip(tooltip)),
    }]))
    .build()
    .unwrap()
}

fn find_symbols(marks: &[SceneMark], origin: [f32; 2], out: &mut Vec<[f32; 2]>) {
    for mark in marks {
        match mark {
            SceneMark::Group(g) => find_symbols(
                &g.marks,
                [origin[0] + g.origin[0], origin[1] + g.origin[1]],
                out,
            ),
            SceneMark::Symbol(s) => {
                let (xs, ys) = (
                    s.x.as_vec(s.len as usize, s.indices.as_ref()),
                    s.y.as_vec(s.len as usize, s.indices.as_ref()),
                );
                out.extend(
                    xs.into_iter()
                        .zip(ys)
                        .map(|(x, y)| [origin[0] + x, origin[1] + y]),
                );
            }
            _ => {}
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn custom_tooltip_async_lifecycle_keeps_layer0_untouched() {
    let requests: Arc<Mutex<Vec<Option<TooltipRequest>>>> = Arc::default();
    let recorded = requests.clone();
    let updates = ChartUpdates::new();
    let mut app = ChartApp::new(scatter_with_custom_tooltip(), cascade(), engine())
        .size(SIZE)
        .updates(&updates)
        .on_tooltip_request(move |req| recorded.lock().unwrap().push(req))
        .build()
        .await
        .unwrap();
    app.refresh().await;
    let mut pts = Vec::new();
    find_symbols(&app.scenes()[0].marks, app.scenes()[0].origin, &mut pts);
    assert_eq!(pts.len(), 2);
    let atlas = pts[0];
    let layer0_before = Arc::clone(&app.scenes()[0]);
    let now = avenger_common::time::Instant::now();
    let visible = |a: &avenger_app::app::AvengerApp<avenger_chart_app::ChartAppState>| {
        !a.scenes()[4].marks.is_empty()
    };
    let reply = |gen, result| TooltipReply {
        generation: gen,
        slot: 0,
        result,
    };
    let text_chart = |s| Chart::builder(TextBox::new(s)).build().unwrap();

    // Hover Atlas -> generation 1 request with captured "Atlas" param.
    app.update(&moved(atlas), now).await;
    app.refresh().await;
    let req1 = requests.lock().unwrap()[0].clone().unwrap();
    assert_eq!(
        (req1.generation, req1.slot, req1.params[0].0.as_str()),
        (1, 0, "__tooltip_0_0")
    );
    assert_eq!(
        req1.params[0]
            .1
            .as_any()
            .downcast_ref::<StringArray>()
            .unwrap()
            .value(0),
        "Atlas"
    );
    assert!(!visible(&app));

    // Same-hit move emits no new request.
    app.update(&moved([atlas[0] + 1.0, atlas[1] + 1.0]), now)
        .await;
    app.refresh().await;
    assert_eq!(requests.lock().unwrap().len(), 1);

    // Stale reply ignored; matching reply renders without touching Layer 0.
    updates.send_tooltip(reply(99, Ok(Some(text_chart("Stale")))));
    app.refresh().await;
    assert!(!visible(&app));
    updates.send_tooltip(reply(1, Ok(Some(text_chart("Atlas Spark")))));
    app.refresh().await;
    assert!(visible(&app) && Arc::ptr_eq(&app.scenes()[0], &layer0_before));

    // Recoverable error hides card; leaving emits None.
    updates.send_tooltip(reply(1, Err("boom".into())));
    app.refresh().await;
    assert!(!visible(&app));
    app.update(&WindowEvent::CursorLeft, now).await;
    app.refresh().await;
    assert!(!visible(&app) && requests.lock().unwrap().last().unwrap().is_none());
}
