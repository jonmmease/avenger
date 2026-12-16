//! `avenger quarto2-engine`: the cells of a Quarto 2 document for the avenger engine extension of
//! q2, which runs it. It reads one request on standard input and writes one response on standard
//! output, which carries nothing else, as JSON.
//!
//! The request names the document, whose project the cells run in, and holds its text as q2 passes
//! it to the engine, which can differ from the file: q2 adds its front matter and writes a labeled
//! cell's figure, and a document can include another file. The cells of the text run in order as
//! one script, as `avenger render` runs a document's cells, and each value draws to SVG or PNG. The
//! response holds each cell's number, the line of its opening fence, and its outputs, in nbformat
//! 4, which the extension gives q2's core to write.
//!
//! A value draws in each color scheme of the request. A document with a light and a dark theme
//! asks for both, and each value then has an image of each scheme, on a transparent background,
//! whose class, `light-content` or `dark-content`, shows it only in its scheme.
//!
//! An interactive request, of an HTML format that runs scripts, gives each chart an
//! `<avenger-chart>` element in place of its images, which draws the chart in a canvas, with its
//! tools, as the chart nears the screen. The element takes the width of its container, or the
//! `out-width` of its cell or of the block `avenger` of its document's front matter, and the
//! height that the chart needs at that width. In a card of a dashboard that fills, it takes the
//! card. A cell's `fig-width` and `fig-height`, or its document's, fix the dimensions that they
//! name. The element keeps the room of the chart's natural height until the chart draws.
//!
//! The engine then writes the runtime of the charts to the q2 project's `_avenger/` folder, and
//! the response holds the page's `header`, which loads the runtime once, when the first chart
//! nears the screen. When the query of a chart reads a selection or a variable that a widget of
//! the document sets, the page loads the runtime's larger library, which runs the graph of the
//! document's queries with the clauses of the selections and the values of the widgets.
//! Otherwise each element holds its own chart and restyles by the other charts' selections,
//! with the smaller library.
//!
//! Interactive pages also get the files under the project's image root,
//! including those a graph may first request after a selection changes.
//!
//! A chart whose message is too large to hold in a page is an image at its natural size, and so
//! is every chart when the runtime does not write, and the response's `warnings` say so. A
//! document whose block `avenger` sets `static: true` keeps every chart an image, and its page
//! loads no runtime.
//!
//! A request in another protocol, or one whose document or project doesn't load, writes an error
//! and exits with status 1, as does a failing cell whose errors are no output.

use std::path::PathBuf;

use avenger_chart::{results::Shape, Chart};
use avenger_sql_project::{
    qmd::{FigFormat, OutWidth, Qmd},
    ChartQuery,
};
use avenger_style::ColorScheme;
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    cells, quarto2_runtime,
    render::{
        collect_target, plan_target, plan_units, result_image, Failure, Format, Image, Options,
        Planned, Project, Renderer, Target,
    },
    report::{Output, Report},
};

/// The protocol of the requests and the responses, which a change of either raises after the
/// first release of avenger with `quarto2-init`.
pub const PROTOCOL: u32 = 2;

/// Pixels to the inch of a cell's `fig-width` and `fig-height`, as CSS has it.
const PIXELS_PER_INCH: f64 = 96.0;

/// A request of the extension, whose `protocol` the request's text answers first.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Request {
    document: PathBuf,
    text: String,
    #[serde(default)]
    image: ImageDefault,
    /// The color schemes of the document's themes, each `light` or `dark`.
    color_schemes: Vec<String>,
    /// The document's `execute: error`.
    #[serde(default)]
    error: bool,
    /// Whether the output format runs scripts, so charts draw in canvases.
    #[serde(default)]
    interactive: bool,
    /// The q2 project's folder, whose `_avenger/` holds the runtime of interactive charts.
    #[serde(default)]
    project_dir: Option<PathBuf>,
}

/// The answer to a request: each cell's outputs, the header of a page with interactive charts,
/// and warnings, such as of a chart that stays an image.
struct Answer {
    cells: Vec<Value>,
    header: Option<String>,
    warnings: Vec<String>,
}

/// The largest message of a chart that a page holds inline for its canvas. A larger chart, whose
/// data would weigh the page down, stays an image.
const MAX_INTERACTIVE_BYTES: usize = 100 * 1024 * 1024;

/// The image of a cell without its own `fig-format`.
#[derive(Debug, Deserialize)]
struct ImageDefault {
    format: String,
    #[serde(default = "one")]
    scale: f32,
}

fn one() -> f32 {
    1.0
}

impl Default for ImageDefault {
    fn default() -> Self {
        ImageDefault {
            format: "svg".to_string(),
            scale: 1.0,
        }
    }
}

/// The response to the request on standard input, and whether it succeeded.
pub(crate) fn answer() -> (Value, bool) {
    match serve() {
        Ok(Answer {
            cells,
            header,
            warnings,
        }) => {
            let mut response = json!({"protocol": PROTOCOL, "cells": cells});
            if let Some(header) = header {
                response["header"] = Value::String(header);
            }
            if !warnings.is_empty() {
                response["warnings"] = json!(warnings);
            }
            (response, true)
        }
        Err(error) => (json!({"protocol": PROTOCOL, "error": error}), false),
    }
}

/// The answer to the request on standard input.
fn serve() -> Result<Answer, String> {
    use std::io::Read;
    let mut input = String::new();
    (std::io::stdin().read_to_string(&mut input)).map_err(|error| error.to_string())?;
    // The futures of a loaded project are not `Send`, so they run on this thread, and the chart
    // apps prepare their charts on threads of their own.
    let error = |error: std::io::Error| error.to_string();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .map_err(error)?;
    let apps = (tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build())
    .map_err(error)?;
    let cells = runtime.block_on(run(&input, apps.handle().clone()));
    apps.shutdown_background();
    cells
}

async fn run(input: &str, runtime: tokio::runtime::Handle) -> Result<Answer, String> {
    let value: Value =
        serde_json::from_str(input).map_err(|error| format!("the request is not JSON: {error}"))?;
    match value.get("protocol").and_then(Value::as_u64) {
        Some(protocol) if protocol == u64::from(PROTOCOL) => {}
        Some(protocol) if protocol > u64::from(PROTOCOL) => {
            return Err(format!(
                "this project's extension speaks protocol {protocol}, newer than this avenger's \
                 {PROTOCOL}: upgrade avenger"
            ))
        }
        Some(protocol) => {
            return Err(format!(
                "this project's extension speaks protocol {protocol}, and this avenger speaks \
                 {PROTOCOL}: run `avenger quarto2-init` to update it"
            ))
        }
        None => return Err("the request names no protocol".to_string()),
    }
    let request: Request =
        serde_json::from_value(value).map_err(|error| format!("the request: {error}"))?;
    let file = std::fs::canonicalize(&request.document)
        .map_err(|error| format!("{}: {error}", request.document.display()))?;
    if !avenger_sql_project::qmd::is_document(&file.to_string_lossy()) {
        return Err(format!("{}: expected an .av.qmd document", file.display()));
    }
    let schemes = color_schemes(&request.color_schemes)?;
    let default = match request.image.format.as_str() {
        "svg" => (Format::Svg, 1.0),
        "png" => (Format::Png, request.image.scale),
        other => return Err(format!("`image.format` `{other}`: svg or png")),
    };
    let document = Qmd::parse(request.text.as_str());
    let mut project = Project::open(&file, false, Some(request.text.clone())).await?;
    let statements = cells::statements(&document);
    let mut options = Options {
        size: [None, None],
        scale: 1.0,
        wgpu: false,
        color_scheme: schemes[0],
        // Images of several schemes take the color of the page around them.
        transparent: schemes.len() > 1,
        style: None,
        modes: Vec::new(),
        chart: None,
        rows: 20,
        timeout: std::time::Duration::from_secs(30),
        runtime,
    };
    let renderer = Renderer::new(&options, &project.files)?;
    let chart = file.to_string_lossy().into_owned();
    let mut warnings = Vec::new();
    // The q2 project that holds the runtime, for an interactive request of a document that does
    // not keep its charts static. A folder that does not resolve leaves the charts as images.
    let live = request.interactive && document.options.static_charts != Some(true);
    let project_dir = match (live, &request.project_dir) {
        (true, Some(dir)) if !dir.as_os_str().is_empty() => match std::fs::canonicalize(dir) {
            Ok(dir) => Some(dir),
            Err(error) => {
                warnings.push(format!(
                    "the charts stay images, since the project's folder {} does not resolve: \
                     {error}",
                    dir.display()
                ));
                None
            }
        },
        _ => None,
    };
    // The cells whose charts a page can draw, which get their elements once every cell has run,
    // since a chart follows the widget of a later cell too.
    let mut drawable: Vec<Drawable> = Vec::new();
    let mut plans = None;
    let mut responses = Vec::with_capacity(document.cells.len());
    for (index, cell) in document.cells.iter().enumerate() {
        let number = index + 1;
        let line = document.text[..cell.range.start].matches('\n').count();
        let mut response = json!({"number": number, "line": line, "outputs": []});
        // A cell that `eval: false` keeps from running, or without a query, has no outputs.
        let runs = cell.options.eval != Some(false) && cells::value(&statements, index).is_some();
        if !runs {
            responses.push(response);
            continue;
        }
        let (format, scale) = match cell.options.fig_format {
            None => default,
            Some(FigFormat::Svg) => (Format::Svg, 1.0),
            Some(FigFormat::Png) => (Format::Png, request.image.scale),
            Some(FigFormat::Retina) => (Format::Png, 2.0),
        };
        let scale = match (format, cell.options.fig_dpi) {
            (Format::Png, Some(dpi)) => (dpi / PIXELS_PER_INCH) as f32,
            _ => scale,
        };
        let inches = |side: Option<f64>| side.map(|inches| (inches * PIXELS_PER_INCH) as f32);
        // An option of the cell takes the place of the document's.
        options.size = [
            inches(cell.options.fig_width.or(document.options.fig_width)),
            inches(cell.options.fig_height.or(document.options.fig_height)),
        ];
        let out_width = cell.options.out_width.or(document.options.out_width);
        options.scale = scale;
        let drawn = match project.aim(&format!("{chart}#{number}")) {
            Ok(aim) => {
                let mut target = aim.target(project);
                if plans.is_none() && target.has_writers() {
                    let mut units = target.units();
                    units.retain(|u| {
                        u.cell
                            .is_some_and(|i| document.cells[i].options.eval != Some(false))
                    });
                    let queries = plan_units(&mut target, &units).await;
                    plans = Some(
                        units
                            .into_iter()
                            .zip(queries)
                            .filter_map(|(u, q)| Some((u.cell?, q)))
                            .collect::<std::collections::BTreeMap<_, _>>(),
                    );
                }
                let planned = match plans.as_mut().and_then(|p| p.remove(&index)) {
                    Some(query) => query,
                    None => plan_target(&target).await,
                };
                let drawn =
                    images(&target, planned, format, &mut options, &schemes, &renderer).await;
                project = target.into_project();
                drawn
            }
            Err(failure) => Err(failure),
        };
        let outputs = match drawn {
            Ok((images, value, query)) => {
                let tagged = images.len() > 1;
                let size = images.first().map(|image| image.size);
                let outputs: Vec<Value> = (images.into_iter().zip(&schemes))
                    .map(|(drawn, scheme)| {
                        let mut output = display(format, drawn.bytes, drawn.size);
                        if tagged {
                            output["metadata"]["quarto_attrs"] =
                                json!({"classes": [content_class(*scheme)]});
                        }
                        output
                    })
                    .collect();
                // The browser's library draws the chart of an interactive request.
                if live && project_dir.is_none() {
                    if let Some(q) = &query {
                        let plan = q.frame().logical_plan();
                        let graph = q.chart_graph();
                        if avenger_js::contains_js(plan).unwrap_or(true)
                            || graph.as_ref().is_ok_and(|g| g.has_javascript())
                        {
                            return Err(
                                "A live JavaScript report needs a publication directory".into()
                            );
                        }
                        if avenger_wasm::contains_wasm(plan).unwrap_or(true)
                            || graph.as_ref().is_ok_and(|g| g.has_wasm())
                        {
                            crate::WASM
                                .get()
                                .ok_or("Wasm publication requires AVENGER_ALLOW_WASM=1")?;
                            let graph = graph.map_err(|e| e.to_string())?;
                            let session =
                                avenger_sql::bake::baked_session().map_err(|e| e.to_string())?;
                            let baked = graph
                                .bake(&session.state())
                                .await
                                .map_err(|e| e.to_string())?;
                            if baked.has_wasm() {
                                return Err(
                                    "A live Wasm report needs a publication directory".into()
                                );
                            }
                        }
                    }
                }
                let chart = value.filter(|_| project_dir.is_some());
                if let (Some(chart), Some(size)) = (chart, size) {
                    let fixed = options.size.map(|side| side.is_some());
                    let sized = size_attributes(size, fixed, out_width);
                    drawable.push(Drawable {
                        number,
                        response: responses.len(),
                        chart,
                        query,
                        sized,
                    });
                }
                outputs
            }
            Err(failure) => {
                let reports = match failure {
                    Failure::Reports(reports) => reports,
                    Failure::Usage(error) => {
                        vec![Report::file(
                            &file,
                            crate::report::Severity::Error,
                            error,
                            "run",
                        )]
                    }
                };
                if !cell.options.error.unwrap_or(request.error) {
                    return Err(traceback(&reports));
                }
                vec![error_output(&reports)]
            }
        };
        response["outputs"] = Value::Array(outputs);
        responses.push(response);
    }
    warnings.extend(renderer.warnings());
    let mut acting = elements(drawable, &mut warnings)?;
    let header = if let Some(dir) = project_dir.filter(|_| !acting.is_empty()) {
        let library = graph(&dir, &mut acting, &mut warnings).await?;
        let header =
            crate::quarto2_images::publish(&dir, &project, &mut warnings).and_then(|images| {
                let entry = project.files.manifest().style.entry();
                let styles = quarto2_runtime::styles(&project.root, &entry, &project.stylesheet);
                quarto2_runtime::header(&file, &dir, &images, &library, &schemes, styles)
            });
        match header {
            Ok(header) => {
                for element in acting {
                    responses[element.response]["outputs"] = json!([element.output]);
                }
                Some(header)
            }
            Err(error) if library.has_functions() => return Err(error),
            Err(error) => {
                warnings.push(format!("the charts stay images: {error}"));
                None
            }
        }
    } else {
        None
    };
    Ok(Answer {
        cells: responses,
        header,
        warnings,
    })
}

/// A cell whose chart a page can draw: its number, its response, its chart, its query, and the
/// size attributes of its element.
struct Drawable {
    number: usize,
    response: usize,
    chart: Chart,
    query: Option<ChartQuery>,
    sized: String,
}

impl Drawable {
    /// Whether the cell's chart acts on a selection: a statement of its part names one, which
    /// a tool or a widget of the chart writes, a mark restyles by, or the query reads. Each
    /// chart of a document declares every selection that the document declares before it, so
    /// the selections of the chart alone do not tell.
    fn selects(&self) -> bool {
        match &self.query {
            Some(query) => !query.named_selections().is_empty(),
            None => !self.chart.selections().is_empty(),
        }
    }
}

/// A cell whose chart draws in the page: its response, the output of its element, which takes the
/// place of its images there, its query, when it has one, and the size attributes of its element.
struct Element {
    response: usize,
    output: Value,
    query: Option<ChartQuery>,
    sized: String,
}

/// The size attributes of the `<avenger-chart>` element of a chart whose image has the size
/// `size`, in a cell whose `fig-width` and `fig-height` set the dimensions of `fixed`, and whose
/// `out-width` is `out_width`.
///
/// An element has the width and the height of its chart's image as its natural size. Its style
/// gives it the room of that height before the page defines the element, which then keeps the
/// room until its chart draws. The element takes the width of its container, or its `out-width`
/// of it, and the height that its chart needs at the width that it gets, which the page lays
/// out: a plot alone in its chart is taller in a wider element, a wrap stands its panels in more
/// rows, and the items of a check box list stand in a row where they fit and in a column where
/// they do not. A width that a `fig-width` fixes takes no `out-width`, and `fixed` names the
/// dimensions that the element keeps in every container, a card of a dashboard too.
fn size_attributes(size: [f32; 2], fixed: [bool; 2], out_width: Option<OutWidth>) -> String {
    let [width, height] = size.map(f32::round);
    let mut attributes = format!(
        "width=\"{width}\" height=\"{height}\" style=\"display: block; height: {height}px\""
    );
    if !fixed[0] {
        match out_width.unwrap_or(OutWidth::Percent(100.0)) {
            OutWidth::Percent(share) => attributes.push_str(&format!(" out-width=\"{share}%\"")),
            OutWidth::Pixels(pixels) => attributes.push_str(&format!(" out-width=\"{pixels}\"")),
        }
    }
    match fixed {
        [true, true] => attributes.push_str(" fixed=\"width height\""),
        [true, false] => attributes.push_str(" fixed=\"width\""),
        [false, true] => attributes.push_str(" fixed=\"height\""),
        [false, false] => {}
    }
    attributes
}

/// The cells of `drawable`, each with its `<avenger-chart>` element. A chart whose message is too
/// large for a page stays an image, with a warning.
fn elements(drawable: Vec<Drawable>, warnings: &mut Vec<String>) -> Result<Vec<Element>, String> {
    let mut drawn = Vec::with_capacity(drawable.len());
    for cell in drawable {
        let limit = MAX_INTERACTIVE_BYTES;
        let Some(output) = element(&cell.chart, &cell.sized, cell.selects(), limit)? else {
            warnings.push(too_large(cell.number));
            continue;
        };
        drawn.push(Element {
            response: cell.response,
            output,
            query: cell.query,
            sized: cell.sized,
        });
    }
    Ok(drawn)
}

/// The warning of the cell `number`, whose chart is too large for a page.
fn too_large(number: usize) -> String {
    format!(
        "cell {number} stays an image, since its chart's message is above {} MB, the most that \
         a page holds for a canvas",
        MAX_INTERACTIVE_BYTES / (1024 * 1024)
    )
}

/// Writes the graph of the queries of the cells `acting` for the page, when one of their charts
/// runs again in the page, and points their elements at it, so the page's charts take their
/// selections and the values of their widgets from each other and follow them without a server.
/// Returns the library that the page loads: avenger-query-web's for a page with a graph, and
/// avenger-chart-web's for the others, whose elements keep their own charts and restyle by the
/// selections of the document's other charts. A graph that does not build leaves the page
/// without one, with a warning.
async fn graph(
    dir: &std::path::Path,
    acting: &mut [Element],
    warnings: &mut Vec<String>,
) -> Result<quarto2_runtime::Library, String> {
    use quarto2_runtime::Library;
    let queries: Vec<ChartQuery> = (acting.iter())
        .filter_map(|element| element.query.clone())
        .collect();
    if queries.is_empty() {
        return Ok(Library::Chart);
    }
    // The graph of the cells' charts, baked in the session of a page, as a file.
    let mut javascript = queries
        .iter()
        .any(|q| avenger_js::contains_js(q.frame().logical_plan()).unwrap_or(true));
    let mut wasm = queries
        .iter()
        .any(|q| avenger_wasm::contains_wasm(q.frame().logical_plan()).unwrap_or(true));
    let encoded = async {
        let session = avenger_sql::bake::baked_session()?;
        let graph = ChartQuery::chart_graph_of(&queries)?;
        javascript |= graph.has_javascript();
        wasm |= graph.has_wasm();
        let mut baked = graph.bake(&session.state()).await?;
        let binaries = if baked.has_wasm() {
            let policy = crate::WASM.get().ok_or_else(|| {
                datafusion::common::DataFusionError::Execution(
                    "Wasm publication requires AVENGER_ALLOW_WASM=1".into(),
                )
            })?;
            baked.authorize_wasm_export(policy.clone())?
        } else {
            Default::default()
        };
        wasm = !binaries.is_empty();
        let modules = match crate::javascript_policy() {
            Some(policy) => baked.authorize_export(policy)?,
            None if javascript => {
                return Err(datafusion::common::DataFusionError::Execution(
                    "JavaScript publication requires --allow-js".into(),
                ))
            }
            None => Default::default(),
        };
        javascript = !modules.is_empty();
        let file = baked.encode().await?;
        Ok::<_, datafusion::common::DataFusionError>((file, modules, binaries))
    }
    .await;
    let name = match encoded {
        Err(error) if javascript || wasm => return Err(error.to_string()),
        Ok((encoded, modules, binaries)) => {
            for warning in encoded.warnings {
                warnings.push(format!("a chart does not follow in the page: {warning}"));
            }
            if binaries.is_empty()
                && modules.is_empty()
                && encoded.plans == 0
                && !encoded.has_writers
            {
                return Ok(Library::Chart);
            }
            quarto2_runtime::write_graph(dir, &encoded.bytes).map(|name| (name, modules, binaries))
        }
        Err(datafusion::common::DataFusionError::External(error))
            if error.is::<avenger_query_graph::chart_graph::UnapprovedJavaScript>() =>
        {
            return Err(error.to_string())
        }
        Err(error) => Err(error.to_string()),
    };
    let (name, modules, binaries) = match name {
        Ok(result) => result,
        Err(error) if javascript || wasm => return Err(error),
        Err(error) if queries.iter().any(ChartQuery::has_selection_writers) => {
            warnings.push(format!(
                "the page keeps the first draw of SQL-written selections because their graph could not be published: {error}"
            ));
            return Ok(Library::Chart);
        }
        Err(error) => {
            warnings.push(format!(
                "the charts restyle by their selections but do not filter or follow their \
                 widgets in the page: {error}"
            ));
            return Ok(Library::Chart);
        }
    };
    let graphed = acting.iter_mut().filter(|element| element.query.is_some());
    for (output, element) in graphed.enumerate() {
        let html = format!(
            "<avenger-chart {} graph=\"{name}\" output=\"{output}\"></avenger-chart>",
            element.sized,
        );
        element.output = json!({
            "output_type": "display_data",
            "data": {"text/html": html},
            "metadata": {},
        });
    }
    Ok(Library::Query {
        graph: name,
        javascript: modules,
        wasm: binaries,
    })
}

/// The color schemes `names` of a request, at least one, each once.
fn color_schemes(names: &[String]) -> Result<Vec<ColorScheme>, String> {
    let mut schemes = Vec::with_capacity(names.len());
    for name in names {
        let scheme = match name.as_str() {
            "light" => ColorScheme::Light,
            "dark" => ColorScheme::Dark,
            other => return Err(format!("`colorSchemes` `{other}`: light or dark")),
        };
        if schemes.contains(&scheme) {
            return Err(format!("`colorSchemes` names `{name}` twice"));
        }
        schemes.push(scheme);
    }
    if schemes.is_empty() {
        return Err("`colorSchemes` is empty: light, dark, or both".to_string());
    }
    Ok(schemes)
}

/// The class of q2's themes that shows an image only in the color scheme `scheme`.
fn content_class(scheme: ColorScheme) -> &'static str {
    match scheme {
        ColorScheme::Light => "light-content",
        ColorScheme::Dark => "dark-content",
    }
}

/// The images of `target`, which runs once, drawn in each of `schemes`, in order, its chart, when
/// its result is one chart, and its query.
async fn images(
    target: &Target,
    planned: Result<Planned, Failure>,
    format: Format,
    options: &mut Options,
    schemes: &[ColorScheme],
    renderer: &Renderer,
) -> Result<Drawn, Failure> {
    format.validate(options)?;
    let planned = planned?;
    let query = match &planned {
        Planned::Query(query) => Some((**query).clone()),
    };
    let result = collect_target(target, planned).await?;
    let mut images = Vec::with_capacity(schemes.len());
    for scheme in schemes {
        options.color_scheme = *scheme;
        images.push(result_image(target, &result, format, options, renderer).await?);
    }
    let chart = (result.shape() == Shape::Chart)
        .then(|| result.chart(0, 0).cloned())
        .flatten();
    Ok((images, chart, query))
}

/// A cell's images, its chart when its result is one chart, and its query.
type Drawn = (Vec<Image>, Option<Chart>, Option<ChartQuery>);

/// The `display_data` output of the `<avenger-chart>` element of `chart`, with the size
/// attributes `sized`, which holds the chart's bytes as base64, or none for a chart whose message
/// is above `limit` bytes. A chart that `selects`, as [`Drawable::selects`] tells, or with the
/// variables of widgets is of the document's group, whose elements restyle by each other's
/// selections and show the values of each other's widgets.
fn element(
    chart: &Chart,
    sized: &str,
    selects: bool,
    limit: usize,
) -> Result<Option<Value>, String> {
    let bytes = chart.to_bytes().map_err(|error| error.to_string())?;
    if bytes.len() > limit {
        return Ok(None);
    }
    let group = match !selects && chart.variables().is_empty() {
        true => "",
        false => " group=\"document\"",
    };
    let html = format!(
        "<avenger-chart {sized}{group}>\n<script type=\"application/vnd.avenger.chart+base64\">{}</script>\n</avenger-chart>",
        base64::engine::general_purpose::STANDARD.encode(bytes),
    );
    Ok(Some(json!({
        "output_type": "display_data",
        "data": {"text/html": html},
        "metadata": {},
    })))
}

/// The `display_data` output of an image in `format`, whose bytes are `bytes` and whose size in
/// CSS pixels is `size`.
fn display(format: Format, bytes: Vec<u8>, size: [f32; 2]) -> Value {
    match format {
        Format::Png => json!({
            "output_type": "display_data",
            "data": {
                "image/png": base64::engine::general_purpose::STANDARD.encode(bytes),
                "text/plain": "chart",
            },
            "metadata": {"image/png": {"width": size[0], "height": size[1]}},
        }),
        _ => json!({
            "output_type": "display_data",
            "data": {
                "image/svg+xml": String::from_utf8_lossy(&bytes),
                "text/plain": "chart",
            },
            "metadata": {},
        }),
    }
}

/// The `error` output of a cell whose errors are `reports`.
fn error_output(reports: &[Report]) -> Value {
    let evalue = reports.first().map_or("", |report| report.message.as_str());
    let traceback: Vec<String> = traceback(reports).lines().map(str::to_string).collect();
    json!({
        "output_type": "error",
        "ename": "avenger",
        "evalue": evalue,
        "traceback": traceback,
    })
}

/// `reports` as `avenger check` prints them, without colors.
fn traceback(reports: &[Report]) -> String {
    let mut text = Vec::new();
    Output::new(false).write_diagnostics(&mut text, reports.to_vec());
    String::from_utf8_lossy(&text).trim_end().to_string()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use arrow::{array::Float64Array, record_batch::RecordBatch};
    use avenger_chart::prelude::*;

    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn a_page_with_only_a_style_writer_uses_the_query_library() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("avenger.toml"), "").unwrap();
        let path = root.path().join("page.av.qmd");
        let text = "```{avenger-sql}\nIMPORT MODULE avenger.controls.slider;
DECLARE b SELECTION;
DECLARE n INT64 DEFAULT 1;
FROM one_row |> AGGREGATE slider(&n,domain => [0,5]) AS control\n```\n
```{avenger-sql}\nFROM UNNEST([1,2]) AS x |> AGGREGATE mark_symbol(x => x,y => x,opacity => IF(b,value(1.0),value(0.1))) AS chart\n```\n
```{avenger-sql}\nSET b = x = n OPTIONS (id='pick')\n```\n";
        std::fs::write(&path, text).unwrap();
        let request = json!({"protocol":PROTOCOL,"document":path,"text":text,
            "projectDir":root.path(),"interactive":true,"colorSchemes":["light"],
            "image":{"format":"svg","scale":1.0},"error":false});
        let answer = run(&request.to_string(), tokio::runtime::Handle::current())
            .await
            .unwrap();
        assert!(answer.warnings.is_empty(), "{:?}", answer.warnings);
        assert!(answer.header.unwrap().contains("\"worker\""));
        for index in 0..2 {
            let html = answer.cells[index]["outputs"][0]["data"]["text/html"]
                .as_str()
                .unwrap();
            assert!(html.contains(&format!("output=\"{index}\"")));
            let name = html
                .split("graph=\"")
                .nth(1)
                .unwrap()
                .split('"')
                .next()
                .unwrap();
            assert!(root
                .path()
                .join("_avenger/published/graphs")
                .join(name)
                .is_file());
        }

        // A graph that cannot be published leaves the original inline first draw intact.
        let mut blocked = request;
        let site = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(site.path().join("_avenger/published")).unwrap();
        std::fs::write(site.path().join("_avenger/published/graphs"), "blocked").unwrap();
        blocked["projectDir"] = json!(site.path());
        let fallback = run(&blocked.to_string(), tokio::runtime::Handle::current())
            .await
            .unwrap();
        assert!(!fallback.header.unwrap().contains("\"worker\""));
        assert!(
            fallback
                .warnings
                .iter()
                .any(|w| w.contains("SQL-written selections")),
            "{:?}",
            fallback.warnings
        );
        let inline = fallback.cells[1]["outputs"][0]["data"]["text/html"]
            .as_str()
            .unwrap();
        let encoded = inline
            .split("base64\">")
            .nth(1)
            .unwrap()
            .split('<')
            .next()
            .unwrap();
        let chart = Chart::from_bytes(
            base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(chart.selections()[0].initial.len(), 1);
    }

    /// A chart of symbols at `rows` points.
    fn points(rows: usize) -> Chart {
        let values = Arc::new(Float64Array::from_iter_values(
            (0..rows).map(|row| row as f64),
        ));
        let table =
            RecordBatch::try_from_iter([("x", values.clone() as _), ("y", values as _)]).unwrap();
        let symbols = CartesianLayer::symbol(table, SymbolMark::builder().x("x").y("y"));
        Chart::builder(Plot::cartesian([symbols])).build().unwrap()
    }

    #[test]
    fn a_chart_whose_message_is_too_large_for_a_page_has_no_element() {
        let sized = "width=\"300\" height=\"200\"";
        let limit = 64 * 1024;
        assert!(element(&points(10), sized, false, limit).unwrap().is_some());
        let large = points(limit / 8);
        assert!(large.to_bytes().unwrap().len() > limit);
        assert!(element(&large, sized, false, limit).unwrap().is_none());
        // A page holds a chart of up to 100 MB.
        assert_eq!(MAX_INTERACTIVE_BYTES, 100 * 1024 * 1024);
        assert!(too_large(3).contains("above 100 MB"));
    }
}
