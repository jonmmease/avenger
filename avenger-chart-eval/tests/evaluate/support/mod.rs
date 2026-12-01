//! What the tests share: the label engine, the cascades of the base stylesheet, and the evaluation
//! and rendering of charts against image baselines.

use std::sync::Arc;

use avenger_chart::Chart;
use avenger_chart_eval::{ChartEvaluator, EvaluatedChart, PreparedChart, Registry, UpdateOptions};
use avenger_format_datetime_d3::D3DateTimeFormatProvider;
use avenger_format_number_d3::D3NumberFormatProvider;
use avenger_render_fixtures::raster::{assert_baseline, svg_to_png};
use avenger_style::{
    Cascade, ColorScheme, Env, HostInputs, ParseOptions, Preferences, Sheet, SourceId, StyleTable,
};
use avenger_svg::SvgRenderer;
use avenger_typst_label::{EngineOptions, LabelEngine};

mod data;
mod scenes;

pub(crate) use data::*;
pub(crate) use scenes::*;

/// A summary of the values of `column` of `table`, which the domain of a widget fits by its fit
/// fields.
pub(crate) fn summary_of(
    table: &arrow::array::RecordBatch,
    column: &str,
) -> avenger_chart::builder::Builder<avenger_chart::proto::WidgetSummaryDomain> {
    let values = table.column_by_name(column).unwrap().clone();
    avenger_chart::proto::WidgetSummaryDomain::new(avenger_chart::builder::Value::list(values))
}

pub(crate) fn engine() -> LabelEngine {
    LabelEngine::new(EngineOptions {
        fonts: avenger_render_fixtures::scene::fonts(),
    })
    .with_number_formatting(Arc::new(D3NumberFormatProvider::new()))
    .with_datetime_formatting(Arc::new(D3DateTimeFormatProvider::new()))
}

/// The cascade of a table whose stylesheet imports the base stylesheet, then holds `css`.
pub(crate) fn cascade_with(css: &str) -> Arc<Cascade> {
    let mut no_files = |url: &str, _: Option<&str>| Err(format!("no file `{url}`"));
    let options = ParseOptions {
        allow_import: true,
        ..Default::default()
    };
    let text = format!("@import 'std:base.css';\n{css}");
    let (sheet, diagnostics) = Sheet::load(&text, None, SourceId(1), options, &mut no_files);
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    Arc::new(Cascade::new(
        &StyleTable::new().with_author(sheet, Env::new()),
    ))
}

pub(crate) fn cascade() -> Arc<Cascade> {
    cascade_with("")
}

/// The background of a dark host, such as a dark editor's panels.
pub(crate) const DARK_BACKGROUND: &str = "#1b1b1b";

/// The cascade of the base stylesheet on the background of a dark host.
pub(crate) fn dark_cascade() -> Arc<Cascade> {
    let mut no_files = |url: &str, _: Option<&str>| Err(format!("no file `{url}`"));
    let options = ParseOptions {
        allow_import: true,
        ..Default::default()
    };
    let (sheet, diagnostics) = Sheet::load(
        "@import 'std:base.css';",
        None,
        SourceId(1),
        options,
        &mut no_files,
    );
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
    let env = Env::from([("background".to_string(), DARK_BACKGROUND.to_string())]);
    Arc::new(Cascade::new(&StyleTable::new().with_author(sheet, env)))
}

/// A host box of `size` whose reader prefers the dark color scheme.
pub(crate) fn dark_host([width, height]: [f32; 2]) -> HostInputs {
    HostInputs {
        preferences: Preferences {
            color_scheme: ColorScheme::Dark,
            ..Default::default()
        },
        ..HostInputs::sized(width, height)
    }
}

/// Evaluates `chart` on a dark host at `size`, renders it, and compares it with the baseline
/// `name`.
pub(crate) fn render_dark(chart: &Chart, size: [f32; 2], name: &str) -> EvaluatedChart {
    let mut evaluator =
        ChartEvaluator::new(chart.clone(), dark_cascade(), engine(), Registry::new()).unwrap();
    let evaluated = evaluator.evaluate(&dark_host(size)).unwrap();
    assert_image(&evaluated, name);
    evaluated
}

pub(crate) fn evaluator(chart: &Chart) -> ChartEvaluator {
    ChartEvaluator::new(chart.clone(), cascade(), engine(), Registry::new()).unwrap()
}

pub(crate) fn host([width, height]: [f32; 2]) -> HostInputs {
    HostInputs::sized(width, height)
}

/// The evaluator of `chart`, evaluated at 320 by 240, with `chart` updated to `next` by `options`
/// and evaluated again.
pub(crate) fn updated(
    chart: &Chart,
    next: &Chart,
    options: &UpdateOptions,
) -> (ChartEvaluator, EvaluatedChart) {
    let mut evaluator = evaluator(chart);
    evaluator.evaluate(&host([320.0, 240.0])).unwrap();
    let prepared = PreparedChart::new(next.clone(), &engine(), &Registry::new()).unwrap();
    evaluator.install(prepared, options).unwrap();
    let evaluated = evaluator.evaluate(&host([320.0, 240.0])).unwrap();
    (evaluator, evaluated)
}

/// Evaluates `chart` at `size`.
pub(crate) fn evaluate(chart: &Chart, size: [f32; 2]) -> EvaluatedChart {
    evaluator(chart).evaluate(&host(size)).unwrap()
}

/// Renders an evaluation and compares it with the baseline `name`.
pub(crate) fn assert_image(evaluated: &EvaluatedChart, name: &str) {
    let svg = SvgRenderer::new()
        .render_scene_graph(&evaluated.scene, &engine())
        .unwrap();
    assert_baseline(env!("CARGO_MANIFEST_DIR"), &svg_to_png(&svg, 2.0), name);
}

/// Evaluates `chart` at `size`, renders it, and compares it with the baseline `name`.
pub(crate) fn render(chart: &Chart, size: [f32; 2], name: &str) -> EvaluatedChart {
    let evaluated = evaluate(chart, size);
    assert_image(&evaluated, name);
    evaluated
}

/// Renders `chart` at 320 by 240 and at 640 by 360, writing both images before a failure of
/// either.
pub(crate) fn render_both(chart: &Chart, name: &str) {
    let results: Vec<_> = [[320.0, 240.0], [640.0, 360.0]]
        .iter()
        .map(|size| {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                render(chart, *size, &format!("{name}-{}x{}", size[0], size[1]));
            }))
        })
        .collect();
    for result in results {
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
    }
}
