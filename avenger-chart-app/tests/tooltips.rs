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
                column: "product".to_string(),
                param: "$__tooltip_0_0".to_string(),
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

fn reply_chart(label: &str) -> Chart {
    Chart::builder(TextBox::new(label)).build().unwrap()
}

fn find_symbol_positions(
    app: &avenger_app::app::AvengerApp<avenger_chart_app::ChartAppState>,
) -> Vec<[f32; 2]> {
    let mut positions = Vec::new();
    fn walk(mark: &SceneMark, origin: [f32; 2], out: &mut Vec<[f32; 2]>) {
        match mark {
            SceneMark::Group(g) => {
                let next = [origin[0] + g.origin[0], origin[1] + g.origin[1]];
                for child in &g.marks {
                    walk(child, next, out);
                }
            }
            SceneMark::Symbol(s) => {
                let len = s.len as usize;
                let xs = s.x.as_vec(len, s.indices.as_ref());
                let ys = s.y.as_vec(len, s.indices.as_ref());
                for (x, y) in xs.into_iter().zip(ys) {
                    out.push([origin[0] + x, origin[1] + y]);
                }
            }
            _ => {}
        }
    }
    for m in &app.scenes()[0].marks {
        walk(m, app.scenes()[0].origin, &mut positions);
    }
    positions
}

fn tooltip_visible(app: &avenger_app::app::AvengerApp<avenger_chart_app::ChartAppState>) -> bool {
    !app.scenes()[4].marks.is_empty()
}

#[tokio::test(flavor = "multi_thread")]
async fn custom_tooltip_async_lifecycle_keeps_layer0_untouched() {
    let requests: Arc<Mutex<Vec<Option<TooltipRequest>>>> = Arc::default();
    let recorded = requests.clone();
    let updates = ChartUpdates::new();
    let mut app = ChartApp::new(scatter_with_custom_tooltip(), cascade(), engine())
        .size(SIZE)
        .updates(&updates)
        .on_tooltip_request(move |req| {
            recorded.lock().unwrap().push(req);
        })
        .build()
        .await
        .unwrap();
    app.refresh().await;
    let pts = find_symbol_positions(&app);
    assert_eq!(pts.len(), 2, "expected 2 symbol instances");
    let atlas = pts[0];
    let layer0_before = Arc::clone(&app.scenes()[0]);
    let now = avenger_common::time::Instant::now();

    // Hover Atlas -> emits generation 1 request with captured "Atlas" param.
    app.update(&moved(atlas), now).await;
    app.refresh().await;
    let req1 = {
        let reqs = requests.lock().unwrap();
        assert_eq!(reqs.len(), 1, "expected 1 tooltip request, got {reqs:?}");
        reqs[0].clone().expect("expected Some(TooltipRequest)")
    };
    assert_eq!(req1.generation, 1);
    assert_eq!(req1.slot, 0);
    assert_eq!(req1.params.len(), 1);
    assert_eq!(req1.params[0].0, "__tooltip_0_0");
    let val = req1.params[0]
        .1
        .as_any()
        .downcast_ref::<arrow::array::StringArray>()
        .unwrap()
        .value(0);
    assert_eq!(val, "Atlas");
    assert!(!tooltip_visible(&app));

    // Same-hit move emits zero additional requests.
    app.update(&moved([atlas[0] + 1.0, atlas[1] + 1.0]), now)
        .await;
    app.refresh().await;
    assert_eq!(requests.lock().unwrap().len(), 1);

    // Stale generation reply is ignored.
    updates.send_tooltip(TooltipReply {
        generation: 99,
        slot: 0,
        result: Ok(Some(reply_chart("Stale"))),
    });
    app.refresh().await;
    assert!(!tooltip_visible(&app));

    // Matching reply renders on TOOLTIP_SCENE without replacing Layer 0.
    updates.send_tooltip(TooltipReply {
        generation: 1,
        slot: 0,
        result: Ok(Some(reply_chart("Atlas Spark"))),
    });
    app.refresh().await;
    assert!(
        tooltip_visible(&app),
        "expected tooltip card visible after matching reply"
    );
    assert!(
        Arc::ptr_eq(&app.scenes()[0], &layer0_before),
        "Layer 0 (CHART_SCENE) must stay untouched when tooltip reply renders"
    );

    // Recoverable error hides card.
    updates.send_tooltip(TooltipReply {
        generation: 1,
        slot: 0,
        result: Err("boom".to_string()),
    });
    app.refresh().await;
    assert!(
        !tooltip_visible(&app),
        "error reply should hide tooltip card"
    );

    // Leaving mark emits None and keeps TOOLTIP_SCENE clear.
    app.update(&WindowEvent::CursorLeft, now).await;
    app.refresh().await;
    assert!(!tooltip_visible(&app));
    assert!(requests.lock().unwrap().last().unwrap().is_none());
}
