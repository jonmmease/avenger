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
//! An interactive request, of an HTML format that runs scripts, gives each chart that declares a
//! tool, a widget, or a mode an `<avenger-chart>` element too, after its images, which draws the
//! chart in a canvas with its tools. The engine then writes the runtime of interactive charts to
//! the q2 project's `_avenger/` folder, and the response holds the page's `header`, which loads
//! the runtime once, when the first chart nears the screen. A chart whose cell names a selection,
//! which it restyles by or filters by, acts in the page too, and so does a chart whose query
//! reads a variable that a widget of the document sets, in a cell before the widget's or after it. When the query of one
//! of them reads the selection or the variable, the page loads the runtime's larger library,
//! which runs the graph of the document's queries with the clauses of the selections and the
//! values of the widgets. Otherwise each element holds its own chart and restyles by the other
//! charts' selections, with the smaller library. A chart whose message is too large to
//! hold in a page, or a runtime that does not write, leaves the charts as images, and the
//! response's `warnings` say so.
//!
//! A chart of an interactive request also gets an element when it fills: its cell, or the block
//! `avenger` of its document's front matter, sets an `out-width`, so its element takes that
//! width of its container and the height that the chart needs at it. In a dashboard, every chart
//! gets an element, which fills a card that fills. A cell's `fig-width` and `fig-height`, or its
//! document's, fix the dimensions that they name. A document whose block `avenger` sets
//! `static: true` keeps every chart an image, and its page loads no runtime.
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
        collect_target, plan_target, result_image, Failure, Format, Image, Options, Planned,
        Project, Renderer, Target,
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
    /// Whether the output format runs scripts, so charts with tools draw in canvases.
    #[serde(default)]
    interactive: bool,
    /// The q2 project's folder, whose `_avenger/` holds the runtime of interactive charts.
    #[serde(default)]
    project_dir: Option<PathBuf>,
    /// Whether the format stretches a figure that is alone on a slide, as revealjs does, which
    /// lifts its image out and drops its other outputs unless the image has a set size.
    #[serde(default)]
    auto_stretch: bool,
    /// Whether the output is a dashboard, whose cards give their charts their sizes, so every
    /// chart draws in a canvas.
    #[serde(default)]
    dashboard: bool,
}

/// The answer to a request: each cell's outputs, the header of a page with interactive charts,
/// and warnings, such as of a chart that stays an image.
struct Answer {
    cells: Vec<Value>,
    header: Option<String>,
    warnings: Vec<String>,
}

/// The largest message of a chart that a page holds inline for its canvas. A larger chart, whose
/// data would weigh the page down beside its images, stays an image.
const MAX_INTERACTIVE_BYTES: usize = 4 * 1024 * 1024;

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
    let renderer = Renderer::new(&options)?;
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
                let target = aim.target(project);
                let drawn = images(&target, format, &mut options, &schemes, &renderer).await;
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
                let chart =
                    value.filter(|chart| project_dir.is_some() && browser_draws(chart.root()));
                if let (Some(chart), Some(size)) = (chart, size) {
                    let fixed = options.size.map(|side| side.is_some());
                    let sized = size_attributes(&chart, size, fixed, out_width);
                    drawable.push(Drawable {
                        number,
                        response: responses.len(),
                        chart,
                        query,
                        size,
                        sized,
                        svg: format != Format::Png,
                        // A chart fills the width that its `out-width` names, unless a
                        // `fig-width` fixes its width, and the card of a dashboard.
                        fills: request.dashboard || (out_width.is_some() && !fixed[0]),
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
    let graphed = elements(
        drawable,
        request.auto_stretch,
        &mut responses,
        &mut warnings,
    )?;
    let interactive = !graphed.is_empty();
    // A runtime that does not write leaves the page without its loader, so the charts show their
    // images.
    let header = match (interactive, project_dir) {
        (true, Some(dir)) => match quarto2_runtime::write(&dir) {
            Ok(folder) => {
                let library = graph(&dir, &graphed, &mut responses, &mut warnings).await;
                let entry = &project.files.manifest().style.stylesheet;
                let styles = (project.root.as_deref())
                    .and_then(|root| quarto2_runtime::styles(root, entry, &project.stylesheet));
                Some(quarto2_runtime::header(
                    &file, &folder, library, &schemes, styles,
                ))
            }
            Err(error) => {
                warnings.push(format!("the charts stay images: {error}"));
                None
            }
        },
        _ => None,
    };
    Ok(Answer {
        cells: responses,
        header,
        warnings,
    })
}

/// A cell whose chart a page can draw: its number, its response, its chart, its query, the size
/// of its image, the size attributes of its element, whether its images are SVG, and whether its
/// chart fills its container in the page.
struct Drawable {
    number: usize,
    response: usize,
    chart: Chart,
    query: Option<ChartQuery>,
    size: [f32; 2],
    sized: String,
    svg: bool,
    fills: bool,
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

    /// Whether the cell's chart draws in the page by what it is: it declares a tool or a widget,
    /// its part names a selection, or it fills its container, which a canvas lays out at the
    /// size that it gets.
    fn acts(&self) -> bool {
        self.chart.is_interactive() || self.selects() || self.fills
    }
}

/// A cell whose chart acts in the page: its response and the output of its element there, its
/// query, when it has one, and the size attributes of its element.
struct Element {
    response: usize,
    at: usize,
    query: Option<ChartQuery>,
    sized: String,
}

/// The size attributes of the `<avenger-chart>` element of `chart`, whose image has the size
/// `size`, in a cell whose `fig-width` and `fig-height` set the dimensions of `fixed`, and whose
/// `out-width` is `out_width`.
///
/// An element has the width and the height of its image, and takes less width on a narrower
/// page. With `out-width`, it takes that width of its container, and the height that its chart
/// needs at the width that it gets, which the page lays out: a wrap stands its panels in more
/// rows, and the items of a check box list stand in a row where they fit and in a column where
/// they do not. Its `height` is then the room that the element keeps until the page has laid the
/// chart out. A chart of widgets alone has an `out-width` of the whole width without one of its
/// cell. A width that a `fig-width` fixes takes no `out-width`, and `fixed` names the dimensions
/// that the element keeps in every container, a card of a dashboard too.
fn size_attributes(
    chart: &Chart,
    size: [f32; 2],
    fixed: [bool; 2],
    out_width: Option<OutWidth>,
) -> String {
    let [width, height] = size.map(f32::round);
    let mut attributes = format!("width=\"{width}\" height=\"{height}\"");
    let widgets = avenger_chart::table::widgets_alone([chart.root()]);
    let out_width = out_width.or(widgets.then_some(OutWidth::Percent(100.0)));
    match out_width.filter(|_| !fixed[0]) {
        Some(OutWidth::Percent(share)) => attributes.push_str(&format!(" out-width=\"{share}%\"")),
        Some(OutWidth::Pixels(pixels)) => attributes.push_str(&format!(" out-width=\"{pixels}\"")),
        None => {}
    }
    match fixed {
        [true, true] => attributes.push_str(" fixed=\"width height\""),
        [true, false] => attributes.push_str(" fixed=\"width\""),
        [false, true] => attributes.push_str(" fixed=\"height\""),
        [false, false] => {}
    }
    attributes
}

/// Gives each cell of `drawable` whose chart acts in the page its `<avenger-chart>` element,
/// after its images in its response of `responses`, and returns those cells.
///
/// A chart that declares a tool or a widget acts in the page, and so does a chart whose part
/// names a selection, which it restyles by or filters by, and a chart that fills its container.
/// A chart whose query
/// reads a variable that a widget of one of those charts sets acts too, wherever its cell stands,
/// since the page runs it again when the widget moves. A chart whose message is too large for a
/// page stays an image, with a warning.
fn elements(
    drawable: Vec<Drawable>,
    auto_stretch: bool,
    responses: &mut [Value],
    warnings: &mut Vec<String>,
) -> Result<Vec<Element>, String> {
    // The elements of the charts that act by what they declare, and the variables that their
    // widgets set.
    let mut built: Vec<Option<Value>> = Vec::with_capacity(drawable.len());
    let mut set: std::collections::BTreeSet<String> = Default::default();
    for cell in &drawable {
        let chart = &cell.chart;
        let acts = cell.acts();
        let element = match acts {
            true => element(chart, &cell.sized, cell.selects())?,
            false => None,
        };
        if let (true, Some(query)) = (element.is_some(), &cell.query) {
            set.extend(query.widget_variables().map(str::to_string));
        }
        if acts && element.is_none() {
            warnings.push(too_large(cell.number));
        }
        built.push(element);
    }
    // The elements of the charts that read one of those variables.
    let mut acting = Vec::new();
    for (cell, element_of) in drawable.into_iter().zip(built) {
        let chart = &cell.chart;
        let acts = cell.acts();
        let follows = (cell.query.as_ref())
            .is_some_and(|query| query.variable_reads().iter().any(|name| set.contains(name)));
        let element_of = match (element_of, acts, follows) {
            (Some(element), _, _) => Some(element),
            (None, false, true) => {
                let element = element(chart, &cell.sized, cell.selects())?;
                if element.is_none() {
                    warnings.push(too_large(cell.number));
                }
                element
            }
            _ => None,
        };
        let Some(element) = element_of else {
            continue;
        };
        let Some(outputs) = responses[cell.response]["outputs"].as_array_mut() else {
            continue;
        };
        // An image of a set size is one that revealjs's auto-stretch leaves in its figure, where
        // it would otherwise lift the image out and drop the element. Elsewhere an image keeps no
        // set size, which would keep it from shrinking to a narrow page. A PNG has its size
        // already.
        if auto_stretch && cell.svg {
            for output in outputs.iter_mut() {
                if let Some(metadata) = output["metadata"].as_object_mut() {
                    let size = json!({
                        "width": cell.size[0].round(),
                        "height": cell.size[1].round(),
                    });
                    metadata.insert("image/svg+xml".to_string(), size);
                }
            }
        }
        acting.push(Element {
            response: cell.response,
            at: outputs.len(),
            query: cell.query,
            sized: cell.sized,
        });
        outputs.push(element);
    }
    Ok(acting)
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
    acting: &[Element],
    responses: &mut [Value],
    warnings: &mut Vec<String>,
) -> quarto2_runtime::Library {
    use quarto2_runtime::Library;
    let graphed: Vec<(&Element, &ChartQuery)> = (acting.iter())
        .filter_map(|element| Some((element, element.query.as_ref()?)))
        .collect();
    if graphed.is_empty() {
        return Library::Chart;
    }
    let queries: Vec<ChartQuery> = graphed.iter().map(|(_, query)| (*query).clone()).collect();
    // The graph of the cells' charts, baked in the session of a page, as a file.
    let encoded = async {
        let session = avenger_sql::bake::baked_session()?;
        let graph = ChartQuery::chart_graph_of(&queries)?;
        graph.bake(&session.state()).await?.encode().await
    };
    let name = match encoded.await {
        Ok(encoded) => {
            for warning in encoded.warnings {
                warnings.push(format!("a chart does not follow in the page: {warning}"));
            }
            // No chart runs again in the page, so each element draws its own chart.
            if encoded.plans == 0 {
                return Library::Chart;
            }
            quarto2_runtime::write_graph(dir, &encoded.bytes)
        }
        Err(error) => Err(error.to_string()),
    };
    let name = match name {
        Ok(name) => name,
        Err(error) => {
            warnings.push(format!(
                "the charts restyle by their selections but do not filter or follow their \
                 widgets in the page: {error}"
            ));
            return Library::Chart;
        }
    };
    for (output, (element, _)) in graphed.iter().enumerate() {
        let html = format!(
            "<avenger-chart {} graph=\"{name}\" output=\"{output}\"></avenger-chart>",
            element.sized,
        );
        responses[element.response]["outputs"][element.at] = json!({
            "output_type": "display_data",
            "data": {"text/html": html},
            "metadata": {},
        });
    }
    Library::Query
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
    format: Format,
    options: &mut Options,
    schemes: &[ColorScheme],
    renderer: &Renderer,
) -> Result<Drawn, Failure> {
    let planned = plan_target(target).await?;
    let query = match &planned {
        Planned::Query(query) => Some((**query).clone()),
        Planned::Step(_) => None,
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

/// Whether the browser's library draws the node `node` as its image draws it: it leaves out geo
/// plots, whose projections and tiles it does not build, and fetches no images, so a chart with
/// either stays an image.
fn browser_draws(node: &avenger_chart::proto::Node) -> bool {
    use avenger_chart::proto::{cartesian_layer, node::Node, plot::Coord};
    match &node.node {
        Some(Node::Plot(plot)) => match &plot.coord {
            Some(Coord::Geo(_)) => false,
            Some(Coord::Cartesian(cartesian)) => (cartesian.layers.iter())
                .all(|layer| !matches!(layer.mark, Some(cartesian_layer::Mark::Image(_)))),
            Some(Coord::Polar(_)) | None => true,
        },
        Some(Node::Concat(concat)) => concat.children.iter().all(browser_draws),
        Some(Node::Wrap(wrap)) => wrap.children.iter().all(browser_draws),
        Some(Node::Widget(_) | Node::Empty(_)) | None => true,
    }
}

/// The `display_data` output of the `<avenger-chart>` element of `chart`, with the size
/// attributes `sized`, which holds the chart's bytes as base64, or none for a chart whose message
/// is above [`MAX_INTERACTIVE_BYTES`]. A chart that `selects`, as [`Drawable::selects`] tells, or
/// with the variables of widgets is of the document's group, whose elements restyle by each
/// other's selections and show the values of each other's widgets.
fn element(chart: &Chart, sized: &str, selects: bool) -> Result<Option<Value>, String> {
    let bytes = chart.to_bytes().map_err(|error| error.to_string())?;
    if bytes.len() > MAX_INTERACTIVE_BYTES {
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
        assert!(element(&points(10), sized, false).unwrap().is_some());
        let large = points(MAX_INTERACTIVE_BYTES / 8);
        assert!(large.to_bytes().unwrap().len() > MAX_INTERACTIVE_BYTES);
        assert!(element(&large, sized, false).unwrap().is_none());
    }
}
